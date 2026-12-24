use super::*;

/// Order worker nodes for a "Run on" picker, keeping the default/home worker
/// first and preserving the caller's order for the rest.
pub(crate) fn order_session_nodes(
    mut nodes: Vec<(String, String)>,
    default_node_id: &str,
) -> Vec<(String, String)> {
    nodes.sort_by_key(|(node_id, _)| node_id != default_node_id);
    nodes
}

/// The cursor and stream epoch a bounded workspace session lifecycle page names
/// for the page after it.
///
/// The lifecycle feed is bounded to one response frame like every other events
/// response, so a backlog larger than that arrives as pages: every page after the
/// first is named by the continuation cursor of the page before it, and a page
/// that reached the latest event of the feed names none — the answer's
/// `latest_sequence` then carries the cursor past the events this subscription
/// filters out. A cursor that does not move forward cannot be followed, so it
/// stops the caller's loop instead of asking for the same page forever.
pub(crate) fn workspace_lifecycle_page_continuation(
    response: &ResponseEnvelope,
    cursor: Option<EventSequence>,
) -> Option<(EventSequence, Option<String>)> {
    match &response.result {
        Ok(ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
            next_after_sequence: Some(next),
            stream_epoch,
            ..
        })) if Some(*next) > cursor => Some((*next, stream_epoch.clone())),
        _ => None,
    }
}

/// The cursor and stream epoch a bounded events page names for the page after
/// it.
///
/// The backend bounds one events batch to a single response frame, so a resync
/// of a backlog larger than that arrives as a sequence of pages: every page
/// after the first is named by the continuation cursor of the page before it,
/// and a batch that reached the latest journaled event names none. A cursor that
/// does not move forward cannot be followed, so it stops the caller's loop
/// instead of asking for the same page forever.
pub(crate) fn events_page_continuation(
    response: &ResponseEnvelope,
    cursor: Option<EventSequence>,
) -> Option<(EventSequence, Option<String>)> {
    match &response.result {
        Ok(ServerResponse::Events(EventsResponse::SessionEvents {
            next_after_sequence: Some(next),
            stream_epoch,
            ..
        })) if Some(*next) > cursor => Some((*next, stream_epoch.clone())),
        _ => None,
    }
}

/// Appends one bounded events page to the batch collected so far.
///
/// Both halves stay one [`ResponseEnvelope`], so a caller's resync ladder keeps
/// matching the response shape it already knows while the pages behind it are
/// followed. A page that is not part of the batch — the stale-cursor snapshot
/// fallback, or a failure — supersedes the collected pages, because the caller
/// rebuilds from durable state in that case instead of replaying them.
pub(crate) fn merged_event_page(
    collected: ResponseEnvelope,
    page: ResponseEnvelope,
) -> ResponseEnvelope {
    let ResponseEnvelope {
        request_id,
        result,
        replayed: _,
    } = page;
    match (collected.result, result) {
        (
            Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                mut events,
                stream_epoch,
                ..
            })),
            Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                events: page_events,
                stream_epoch: page_epoch,
                next_after_sequence,
            })),
        ) => {
            events.extend(page_events);
            ResponseEnvelope {
                request_id,
                result: Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events,
                    stream_epoch: page_epoch.or(stream_epoch),
                    next_after_sequence,
                })),
                replayed: false,
            }
        }
        (_, result) => ResponseEnvelope {
            request_id,
            result,
            replayed: false,
        },
    }
}

/// Requests session events and follows every bounded page the backend answers
/// with.
///
/// The returned response carries the events of all pages in sequence order and
/// names no continuation cursor of its own, so a caller reads one complete batch
/// however many frames it took to deliver. A response that is not a page — the
/// stale-cursor snapshot fallback, or a failure — is returned as it arrived.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn collect_session_events_sync(
    connection: &ClientConnection,
    session_id: AgentSessionId,
    after_sequence: Option<EventSequence>,
    stream_epoch: Option<String>,
    activity_detail: ActivityDetail,
) -> ResponseEnvelope {
    let mut cursor = after_sequence;
    let mut epoch = stream_epoch;
    let mut response = connection.request(session_events_request(
        session_id,
        cursor,
        epoch.clone(),
        activity_detail,
    ));
    while let Some((next, page_epoch)) = events_page_continuation(&response, cursor) {
        cursor = Some(next);
        epoch = page_epoch.or(epoch);
        let page = connection.request(session_events_request(
            session_id,
            cursor,
            epoch.clone(),
            activity_detail,
        ));
        response = merged_event_page(response, page);
    }
    response
}

/// One request for the session events after `after_sequence`.
pub(crate) fn session_events_request(
    session_id: AgentSessionId,
    after_sequence: Option<EventSequence>,
    stream_epoch: Option<String>,
    activity_detail: ActivityDetail,
) -> RequestEnvelope {
    RequestEnvelope::new(ClientRequest::Events(EventsRequest::GetSessionEvents {
        activity_detail,
        session_id: Some(session_id),
        workspace_id: None,
        after_sequence,
        stream_epoch,
    }))
}

/// The message-content bytes a reopen's transcript backfill may load before it
/// stops following older pages.
///
/// The reopen must stay bounded: a long-running session can hold thousands of
/// messages, and walking every page before the conversation is usable made the
/// open compete with a live run for the same worker and time out. The newest
/// window is enough to render; older pages stay available through scroll.
pub(crate) const REOPEN_TRANSCRIPT_BYTE_BUDGET: usize = 1024 * 1024;

/// The messages a reopen's transcript backfill may load before it stops
/// following older pages.
pub(crate) const REOPEN_TRANSCRIPT_MESSAGE_BUDGET: usize = 400;

/// Follows the older transcript pages of a reopened run.
///
/// A reopen always requests one transcript page: the newest
/// `MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE` messages. In a tool-heavy run that
/// window is assistant tool calls plus their results, with no user turn and
/// almost no assistant text, so the restored session rendered the injected task
/// row plus one tool-only assistant turn and read as an incomplete event
/// (GitHub issue #261, https://github.com/bearmuckle/loom/issues/261).
/// Scroll-triggered autoload exists, but the scroller starts at the newest row,
/// so nothing asks for the interleaved conversation on a reopen.
///
/// This state machine accumulates the pages a reopen loads and names the cursor
/// of the next older page. It stops as soon as what is loaded reads as a
/// conversation, since every page is a round trip the person waits for, and
/// otherwise at a budget so one restore cannot stream an arbitrarily long
/// transcript into the timeline. Older pages stay available by scrolling up.
#[derive(Debug, Default)]
pub(crate) struct ReopenTranscriptBackfill {
    messages: usize,
    bytes: usize,
    user_turns: usize,
    assistant_texts: usize,
}

/// Assistant messages with text that make a window read as a conversation when
/// no user message is in it.
const READABLE_ASSISTANT_TEXTS: usize = 6;

impl ReopenTranscriptBackfill {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Records one applied page and returns the cursor of the next older page,
    /// or `None` when the backfill must stop.
    ///
    /// `requested_before` is the cursor the page was requested with. A page that
    /// names a cursor which is not older than that one is not followed, so a
    /// repeated cursor cannot ask for the same page forever.
    pub(crate) fn record_page(
        &mut self,
        requested_before: Option<u64>,
        page: &[TranscriptMessage],
        next_before: Option<u64>,
        has_older: bool,
    ) -> Option<u64> {
        self.messages = self.messages.saturating_add(page.len());
        for (_, _, message) in page {
            match message.role {
                MessageRole::User => self.user_turns += 1,
                MessageRole::Assistant if !message.content.trim().is_empty() => {
                    self.assistant_texts += 1;
                }
                _ => {}
            }
        }
        self.bytes = page.iter().fold(self.bytes, |bytes, (_, _, message)| {
            bytes
                .saturating_add(message.content.len())
                .saturating_add(message.reasoning_content.as_deref().map_or(0, str::len))
        });
        if !has_older || self.exhausted() || self.readable() {
            return None;
        }
        // Ordinals start at zero, so a cursor of zero names nothing older.
        let next = next_before.filter(|next| *next > 0)?;
        if requested_before.is_some_and(|before| next >= before) {
            return None;
        }
        Some(next)
    }

    /// Whether the loaded window shows a conversation: a user message, or
    /// enough assistant text that it does not read as tool traffic alone.
    fn readable(&self) -> bool {
        self.user_turns > 0 || self.assistant_texts >= READABLE_ASSISTANT_TEXTS
    }

    fn exhausted(&self) -> bool {
        self.messages >= REOPEN_TRANSCRIPT_MESSAGE_BUDGET
            || self.bytes >= REOPEN_TRANSCRIPT_BYTE_BUDGET
    }
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn load_transcript_page_sync(
    connection: &ClientConnection,
    run_id: RunId,
    before_ordinal: Option<u64>,
    activity_detail: ActivityDetail,
) -> Result<TranscriptPage, LoomError> {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunTranscriptPage {
            activity_detail,
            run_id,
            before_ordinal,
            limit: MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE,
        },
    )));
    let (messages, next_before, has_older) = match response.result? {
        ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
            run_id: response_run_id,
            messages,
            next_before,
            has_older,
        }) if response_run_id == run_id => (messages, next_before, has_older),
        response => return Err(unexpected_response("run transcript page", response)),
    };
    Ok((
        messages
            .into_iter()
            .map(|message| (message.ordinal, message.timeline_ordinal, message.message))
            .collect(),
        next_before,
        has_older,
    ))
}

pub(crate) fn timeline_items_from_messages(
    messages: Vec<TranscriptMessage>,
    mut activities: Vec<AgentActivityRecord>,
) -> Vec<TimelineItem> {
    enum Entry {
        Message(ModelMessage),
        Activity(Box<AgentActivityRecord>),
    }
    let mut entries = messages
        .into_iter()
        .map(|(_, timeline_ordinal, message)| (timeline_ordinal, Entry::Message(message)))
        .chain(activities.drain(..).map(|activity| {
            (
                activity.timeline_ordinal,
                Entry::Activity(Box::new(activity)),
            )
        }))
        .collect::<Vec<_>>();
    entries.sort_by_key(|(timeline_ordinal, _)| *timeline_ordinal);

    let mut timeline = Vec::new();
    // A hidden project message still ends the previous agent turn, so the reply
    // that follows reads as its own entry instead of merging into the turn that
    // preceded the message.
    let mut project_boundary = false;
    for (_, entry) in entries {
        match entry {
            Entry::Message(message) => match message.role {
                // Inter-agent project messages are orchestration traffic. The
                // receiving agent decides whether the user needs to act on
                // anything, so the raw message stays out of the transcript.
                MessageRole::User if message.name.as_deref() == Some("loom_project_message") => {
                    project_boundary = true;
                }
                // A completion guard or a goal continuation is orchestration
                // traffic, but it starts a fresh assistant reply rather than
                // continuing one: the earlier reply was not final.
                MessageRole::User
                    if matches!(
                        message.name.as_deref(),
                        Some("loom_project_completion_guard" | "loom_goal_continuation")
                    ) =>
                {
                    project_boundary = true;
                }
                // Resuming an output-truncated turn is the same assistant
                // answer, so hide the scaffolding prompt without starting a new
                // turn: the continuation text merges into the turn above.
                MessageRole::User
                    if message.name.as_deref() == Some("loom_output_limit_continuation") => {}
                MessageRole::User => timeline.push(TimelineItem::User(message.content)),
                MessageRole::Assistant => {
                    let reasoning = message
                        .reasoning_content
                        .as_deref()
                        .filter(|reasoning| !reasoning.is_empty());
                    let has_content = !message.content.is_empty();
                    if project_boundary
                        && (reasoning.is_some() || has_content || !message.tool_calls.is_empty())
                    {
                        timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
                    }
                    project_boundary = false;
                    if reasoning.is_some() || has_content {
                        // Merge into the trailing assistant turn for the whole
                        // tool-using response: text, reasoning, and tool cycles
                        // stay under one agent entry. Another role starts a new
                        // turn.
                        let merges = matches!(
                            timeline.last(),
                            Some(TimelineItem::Assistant(turn))
                                if matches!(
                                    turn.parts.last(),
                                    None | Some(AssistantPart::Reasoning(_))
                                        | Some(AssistantPart::Text(_))
                                        | Some(AssistantPart::Tool(_))
                                )
                        );
                        if !merges && reasoning.is_none() {
                            // A restored text-only turn uses the standard shape
                            // so consecutive plain text still reads as one turn.
                            timeline.push(TimelineItem::Assistant(AssistantTurn::text(
                                message.content.clone(),
                            )));
                        } else {
                            if !merges {
                                timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
                            }
                            if let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() {
                                if let Some(reasoning) = reasoning {
                                    match turn.parts.last_mut() {
                                        Some(AssistantPart::Reasoning(existing)) => {
                                            existing.push_str(reasoning);
                                        }
                                        _ => turn
                                            .parts
                                            .push(AssistantPart::Reasoning(reasoning.to_owned())),
                                    }
                                }
                                if has_content {
                                    match turn.parts.last_mut() {
                                        Some(AssistantPart::Text(existing)) => {
                                            if !existing.is_empty() {
                                                existing.push_str("\n\n");
                                            }
                                            existing.push_str(&message.content);
                                        }
                                        _ => turn
                                            .parts
                                            .push(AssistantPart::Text(message.content.clone())),
                                    }
                                }
                            }
                        }
                    }
                    for call in &message.tool_calls {
                        upsert_tool_part(
                            &mut timeline,
                            tool_part_from_call(call, ToolPartStatus::Queued),
                        );
                    }
                }
                MessageRole::Tool => {
                    let call = loom_model::ToolCall {
                        id: message.tool_call_id.unwrap_or_default(),
                        name: message.name.clone().unwrap_or_else(|| "tool".to_owned()),
                        arguments: serde_json::Value::Null,
                    };
                    let mut part = tool_part_from_call(&call, ToolPartStatus::Completed);
                    // A transcript message records only the result, never the
                    // call arguments, so any title it produces is a fallback.
                    // When the activity already described the call, keep that
                    // richer description instead of the argument-less one.
                    // The message does not record whether the call succeeded,
                    // so a status the activity already reported (a failed or
                    // refused call) wins over the `Completed` fallback.
                    if let Some(status) = tool_part_status(&timeline, call.id) {
                        part.title.clear();
                        part.detail = None;
                        if matches!(
                            status,
                            ToolPartStatus::Failed
                                | ToolPartStatus::Denied
                                | ToolPartStatus::Cancelled
                        ) {
                            part.status = status;
                        }
                    }
                    part.output =
                        Some(bounded(&humanize_tool_output(&call.name, &message.content)));
                    upsert_tool_part(&mut timeline, part);
                }
                MessageRole::System => {}
            },
            Entry::Activity(activity) => {
                if let Some(part) = tool_part_from_activity(&activity) {
                    upsert_tool_part(&mut timeline, part);
                }
            }
        }
    }
    timeline
}

pub(crate) fn unseen_transcript_messages(
    messages: Vec<TranscriptMessage>,
    loaded_ordinals: &mut BTreeSet<u64>,
) -> Vec<TranscriptMessage> {
    messages
        .into_iter()
        .filter_map(|(ordinal, timeline_ordinal, message)| {
            loaded_ordinals
                .insert(ordinal)
                .then_some((ordinal, timeline_ordinal, message))
        })
        .collect()
}

/// Whether a reopen's backfill may rebuild the timeline once it stops.
///
/// The rebuild keeps only `transcript_messages` plus activities, so a timeline
/// item applied from an event while the backfill ran has no transcript ordinal
/// and would be discarded. A poll that lands between two pages advances the
/// event cursor, so a moved cursor refuses the rebuild: the per-page prepend
/// result stays, and the next reopen puts the rows in order.
pub(crate) fn transcript_rebuild_after_backfill(
    cursor_before: Option<EventSequence>,
    cursor_after: Option<EventSequence>,
) -> bool {
    cursor_before == cursor_after
}

pub(crate) fn merge_node_sessions(
    current: &[AgentSessionSnapshot],
    current_owners: &BTreeMap<AgentSessionId, String>,
    node_results: Vec<(String, Vec<AgentSessionSnapshot>)>,
) -> (Vec<AgentSessionSnapshot>, BTreeMap<AgentSessionId, String>) {
    let queried_nodes = node_results
        .iter()
        .map(|(node_id, _)| node_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut sessions = current
        .iter()
        .filter(|session| {
            current_owners
                .get(&session.id)
                .is_none_or(|owner| !queried_nodes.contains(owner.as_str()))
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut owners = current_owners.clone();
    for (node_id, node_sessions) in node_results {
        for session in node_sessions {
            if let Some(existing) = sessions
                .iter_mut()
                .find(|existing| existing.id == session.id)
            {
                *existing = session.clone();
            } else {
                sessions.push(session.clone());
            }
            owners.insert(session.id, node_id.clone());
        }
    }
    owners.retain(|session_id, _| sessions.iter().any(|session| session.id == *session_id));
    (sessions, owners)
}

/// Group sessions by the worker node that owns them for the sidebar's
/// worker-grouped view.
///
/// Every node in `node_order` gets a group, including empty ones, so the caller
/// can show a header for a connected worker that has no projects yet. A session
/// with no recorded owner falls back to `default_node_id`; sessions owned by a
/// node that is no longer configured keep their own group so they stay visible.
pub(crate) fn group_sessions_by_worker(
    sessions: &[AgentSessionSnapshot],
    owners: &BTreeMap<AgentSessionId, String>,
    node_order: &[String],
    default_node_id: &str,
) -> Vec<(String, Vec<AgentSessionSnapshot>)> {
    let mut by_owner = BTreeMap::<String, Vec<AgentSessionSnapshot>>::new();
    for session in sessions {
        let owner = owners
            .get(&session.id)
            .cloned()
            .unwrap_or_else(|| default_node_id.to_owned());
        by_owner.entry(owner).or_default().push(session.clone());
    }
    let mut groups = Vec::with_capacity(node_order.len());
    for node_id in node_order {
        let group = by_owner.remove(node_id).unwrap_or_default();
        groups.push((node_id.clone(), group));
    }
    // Removed or otherwise unknown owners come last so they never mask a known
    // worker in the grouped list.
    groups.extend(by_owner);
    groups
}

pub(crate) fn session_id_for_request(
    request: &ClientRequest,
    active_session_id: AgentSessionId,
) -> Option<AgentSessionId> {
    match request {
        ClientRequest::Session(SessionRequest::GetAgentSession { session_id })
        | ClientRequest::Session(SessionRequest::GetAgentSessionSnapshot { session_id, .. })
        | ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
            session_id,
            ..
        })
        | ClientRequest::Session(SessionRequest::GetAgentSessionInitialState {
            session_id, ..
        })
        | ClientRequest::Session(SessionRequest::RenameAgentSession { session_id, .. })
        | ClientRequest::Session(SessionRequest::SetAgentSessionGoal { session_id, .. })
        | ClientRequest::Session(SessionRequest::ArchiveAgentSession { session_id })
        | ClientRequest::Session(SessionRequest::RestoreAgentSession { session_id })
        | ClientRequest::Events(EventsRequest::GetRecentSessionEvents { session_id, .. })
        | ClientRequest::Run(RunRequest::StartSessionAgentRun { session_id, .. })
        | ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions { session_id, .. })
        | ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::AttachSessionDirectory {
            session_id, ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::ListSessionDirectories { session_id })
        | ClientRequest::Filesystem(FilesystemRequest::DetachSessionDirectory {
            session_id, ..
        })
        | ClientRequest::Repository(RepositoryRequest::ListSessionRepositories { session_id })
        | ClientRequest::Repository(RepositoryRequest::DetachSessionRepository {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::GetSessionFilesystemSnapshot {
            session_id,
        })
        | ClientRequest::Filesystem(FilesystemRequest::GetSessionFilesystemChanges {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::ReadSessionFile { session_id, .. })
        | ClientRequest::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::TakeSessionFilesystemControl {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::CreateSessionCheckpoint {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::RevertSessionCheckpoint {
            session_id,
            ..
        })
        | ClientRequest::Filesystem(FilesystemRequest::UndoSessionEdit { session_id })
        | ClientRequest::Filesystem(FilesystemRequest::GetSessionContextFiles { session_id })
        | ClientRequest::Repository(RepositoryRequest::GetSessionVcsStatus {
            session_id, ..
        })
        | ClientRequest::Repository(RepositoryRequest::GetSessionVcsDiff { session_id, .. })
        | ClientRequest::Repository(RepositoryRequest::GetSessionVcsBranches {
            session_id, ..
        })
        | ClientRequest::Repository(RepositoryRequest::GetSessionVcsConflicts {
            session_id, ..
        })
        | ClientRequest::Terminal(TerminalRequest::OpenSessionTerminal { session_id, .. })
        | ClientRequest::Terminal(TerminalRequest::WriteSessionTerminalInput {
            session_id, ..
        })
        | ClientRequest::Terminal(TerminalRequest::ResizeSessionTerminal { session_id, .. })
        | ClientRequest::Terminal(TerminalRequest::GetSessionTerminalEvents {
            session_id, ..
        })
        | ClientRequest::Terminal(TerminalRequest::CancelSessionTerminal { session_id, .. })
        | ClientRequest::Task(TaskRequest::StartSessionTask { session_id, .. })
        | ClientRequest::Task(TaskRequest::ListSessionTasks { session_id })
        | ClientRequest::Task(TaskRequest::GetSessionTask { session_id, .. })
        | ClientRequest::Task(TaskRequest::GetSessionTaskEvents { session_id, .. })
        | ClientRequest::Task(TaskRequest::CancelSessionTask { session_id, .. })
        | ClientRequest::Task(TaskRequest::GetSessionTaskEvidence { session_id, .. })
        | ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy { session_id, .. })
        | ClientRequest::Session(SessionRequest::SetAgentSessionTitleSource {
            session_id, ..
        })
        | ClientRequest::Session(SessionRequest::ForkAgentSession { session_id, .. })
        | ClientRequest::Usage(UsageRequest::GetSessionUsage { session_id }) => Some(*session_id),
        ClientRequest::Project(ProjectRequest::ControlProjectChild {
            manager_session_id, ..
        })
        | ClientRequest::Project(ProjectRequest::GetProjectChildReview {
            manager_session_id,
            ..
        })
        | ClientRequest::Project(ProjectRequest::IntegrateProjectChild {
            manager_session_id,
            ..
        })
        | ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree {
            manager_session_id,
            ..
        }) => Some(*manager_session_id),
        ClientRequest::Events(EventsRequest::GetSessionEvents { session_id, .. }) => {
            Some(session_id.unwrap_or(active_session_id))
        }
        ClientRequest::Run(RunRequest::GetAgentRun { .. })
        | ClientRequest::Run(RunRequest::GetAgentRunSnapshot { .. })
        | ClientRequest::Run(RunRequest::GetRunCheckpoint { .. })
        | ClientRequest::Run(RunRequest::ApproveAgentAction { .. })
        | ClientRequest::Run(RunRequest::RejectAgentAction { .. })
        | ClientRequest::Run(RunRequest::SendAgentMessage { .. })
        | ClientRequest::Run(RunRequest::SetAgentRunModel { .. })
        | ClientRequest::Run(RunRequest::InterruptAgentRun { .. })
        | ClientRequest::Run(RunRequest::RetryAgentStep { .. })
        | ClientRequest::Run(RunRequest::PauseAgentRun { .. })
        | ClientRequest::Run(RunRequest::ResumeAgentRun { .. })
        | ClientRequest::Run(RunRequest::RetryAgentFromCheckpoint { .. })
        | ClientRequest::Usage(UsageRequest::GetRunUsage { .. })
        | ClientRequest::Context(ContextRequest::InspectAgentContext { .. })
        | ClientRequest::Run(RunRequest::AttachRunEvidence { .. })
        | ClientRequest::Collaboration(_)
        | ClientRequest::Access(_) => Some(active_session_id),
        _ => None,
    }
}
