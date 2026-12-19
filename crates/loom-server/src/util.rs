use super::*;
use crate::connection::project::child::result::{
    PROJECT_MESSAGE_NAME, ProjectChildResultDelivery, manager_was_notified_of_child,
};

pub(crate) fn json_value<T: Serialize>(value: T) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| {
        LoomError::new(
            ErrorCode::Persistence,
            format!("could not serialize persistence section: {error}"),
            false,
        )
    })
}

pub(crate) fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(crate) fn should_prune_worker_feed(
    next_sequence: u64,
    last_pruned_sequence: u64,
    accumulated_bytes: usize,
    pending_bytes: usize,
) -> bool {
    next_sequence.saturating_sub(last_pruned_sequence) >= FEED_PRUNE_AFTER_NEW_SEQUENCES
        || accumulated_bytes.saturating_add(pending_bytes) >= FEED_PRUNE_AFTER_NEW_BYTES
}

pub(crate) fn from_json<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|error| {
        LoomError::new(
            ErrorCode::MalformedPayload,
            format!("persisted state contains malformed JSON: {error}"),
            false,
        )
    })
}

pub(crate) fn worker_node_url_is_safe(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    // An `ssh://user@host` node names a login, not a credential: the user is
    // part of how the client reaches the host, and no password is ever allowed.
    let login_allowed = url.scheme() == "ssh";
    if !matches!(url.scheme(), "ws" | "wss" | "ssh")
        || url.host_str().is_none_or(str::is_empty)
        || (!login_allowed && !url.username().is_empty())
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    !url.query_pairs().any(|(key, _)| {
        matches!(
            key.to_ascii_lowercase().as_str(),
            "token"
                | "access_token"
                | "auth"
                | "authorization"
                | "password"
                | "api_key"
                | "secret"
                | "credential"
                | "bearer"
        )
    })
}

pub(crate) fn filesystem_history_pruned(
    after: Option<loom_core::EventSequence>,
    changes: &[SessionFilesystemChange],
) -> bool {
    after.is_some_and(|after| {
        changes
            .first()
            .is_some_and(|first| first.sequence.value() > after.value().saturating_add(1))
    })
}

pub(crate) fn checked_session_relative_path(relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    if relative.trim().is_empty()
        || relative.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(LoomError::invalid_request(
            "session repository path must be a normalized relative path",
        ));
    }
    Ok(path.to_path_buf())
}

pub(crate) fn checked_session_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let relative = checked_session_relative_path(relative)?;
    let root = fs::canonicalize(root).map_err(|error| {
        LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("could not resolve session filesystem root: {error}"),
            false,
        )
    })?;
    let path = root.join(relative);
    let canonical = fs::canonicalize(&path).map_err(|error| {
        LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("could not resolve session repository path: {error}"),
            false,
        )
    })?;
    if !canonical.starts_with(&root) || canonical == root {
        return Err(LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            "session repository path escapes its filesystem root",
            false,
        ));
    }
    Ok(canonical)
}

pub(crate) fn repository_display_name(source: &str) -> Result<String> {
    if Path::new(source).is_absolute() {
        let repository = GitService::open(source)?;
        return Ok(repository
            .root()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "local repository".to_owned()));
    }
    let parsed = url::Url::parse(source).map_err(|_| {
        LoomError::invalid_request("repository source must be an absolute path or URL")
    })?;
    if !matches!(parsed.scheme(), "https" | "ssh")
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.password().unwrap_or_default().is_empty()
        || parsed.query_pairs().any(|(key, _)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "token" | "access_token" | "auth" | "password" | "api_key" | "secret"
            )
        })
    {
        return Err(LoomError::invalid_request(
            "repository URLs must use HTTPS or SSH and must not embed credentials",
        ));
    }
    let name = parsed
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|name| !name.is_empty())
        .unwrap_or(parsed.host_str().unwrap_or("repository"))
        .trim_end_matches(".git");
    Ok(name.to_owned())
}

pub(crate) fn github_copilot_credentials() -> Result<Arc<FileCredentialStore>> {
    let credentials = Arc::new(FileCredentialStore::open(
        FileCredentialStore::default_path(),
    )?);
    if let Ok(token) = std::env::var("LOOM_GITHUB_TOKEN")
        && !token.trim().is_empty()
    {
        credentials.insert(CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF), token)?;
    }
    Ok(credentials)
}

pub(crate) fn default_event_retention() -> usize {
    DEFAULT_EVENT_RETENTION
}

pub(crate) fn deduplicate_events(events: Vec<ServerEventEnvelope>) -> Vec<ServerEventEnvelope> {
    let mut by_sequence = BTreeMap::new();
    for event in events {
        by_sequence.insert(event.sequence.value(), event);
    }
    by_sequence.into_values().collect()
}

/// Combines client-supplied repository instructions with the workspace's own
/// instruction files (AGENTS.md and similar). Client text is preserved and the
/// workspace files are appended, so a client default can no longer shadow the
/// repository's instructions.
pub(crate) fn merge_repository_instructions(
    client: Option<String>,
    workspace: &str,
) -> Option<String> {
    let workspace = workspace.trim();
    if workspace.is_empty() {
        return client.filter(|text| !text.trim().is_empty());
    }
    Some(match client.filter(|text| !text.trim().is_empty()) {
        Some(client) => format!("{client}\n\n{workspace}"),
        None => workspace.to_owned(),
    })
}

pub(crate) fn hydrate_run_context_checkpoint(
    persistence: &dyn Persistence,
    run_id: loom_core::RunId,
    state: &mut AgentRuntimeState,
) -> Result<()> {
    let Some(checkpoint) = persistence.load_run_context_checkpoint(run_id)? else {
        state.context_checkpoint = None;
        if let Some(inspection) = &mut state.context_inspection {
            inspection.summary = None;
        }
        return Ok(());
    };
    if checkpoint.session_id != state.session_id {
        return Err(LoomError::new(
            ErrorCode::MalformedPayload,
            "run context checkpoint belongs to a different session",
            false,
        ));
    }
    state.context_checkpoint = Some(checkpoint.summary.clone());
    if let Some(inspection) = &mut state.context_inspection {
        inspection.summary = Some(checkpoint.summary);
    }
    Ok(())
}

pub(crate) fn sync_cached_run_attempt(state: &mut AgentRuntimeState) {
    let Some(attempt) = state
        .attempts
        .iter_mut()
        .rfind(|attempt| attempt.id == state.run.attempt_id)
    else {
        return;
    };
    attempt.state = state.run.state;
    attempt.completed_at = if matches!(
        state.run.state,
        AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
    ) {
        Some(state.run.completed_at.unwrap_or(state.run.updated_at))
    } else {
        None
    };
}

/// Pages of durable inbox messages read when counting what a member has not
/// consumed, so an unread backlog cannot make one count unbounded.
const PROJECT_INBOX_PAGE_SIZE: usize = 512;

/// How a durable project message reaches its recipient.
///
/// The variants are the delivery states a sender is told about: a message
/// either reaches a live turn, resumes the recipient, waits for a parked wait
/// to resolve, or stays in the durable inbox until the recipient's next turn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectMessageRoute {
    /// The recipient run is active, so its own worker reads the durable inbox at
    /// the next safe model-turn boundary.
    LiveTurn,
    /// The recipient is parked on a durable project child wait; the wait
    /// scheduler resumes it with its pending inbox.
    ParkedWait,
    /// The recipient run was idle, and accepting the message resumed it.
    Woken,
    /// The recipient is not running and was not woken, so the message waits in
    /// its durable inbox for the recipient's next turn.
    Queued,
}

impl ProjectMessageRoute {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::LiveTurn => "live_turn",
            Self::ParkedWait => "parked_wait",
            Self::Woken => "woken",
            Self::Queued => "queued",
        }
    }

    pub(crate) fn note(self) -> &'static str {
        match self {
            Self::LiveTurn => {
                "the recipient run is active and reads the message at its next safe model-turn boundary"
            }
            Self::ParkedWait => {
                "the recipient is parked on a durable child wait and reads the message when that wait resolves"
            }
            Self::Woken => {
                "the recipient run was idle and this message resumed it, so the recipient reads the message now"
            }
            Self::Queued => {
                "the recipient is not running and was not woken, so the message waits in its durable inbox until the recipient's next turn"
            }
        }
    }
}

/// Why a project member is being woken.
///
/// A member is woken for a durable message it has not read yet, or because a
/// child finished and still owes it a report that never reached its transcript.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectWake {
    /// Wake the member only when a durable inbox message is waiting for it.
    OnInboxMessage,
    /// Wake the member even when its inbox is empty, so a run worker reads the
    /// child-finish state at its next safe model-turn boundary.
    OnChildFinished,
}

/// A durably accepted project message together with how it will be read, so the
/// sender can tell a delivered message from one that is still waiting.
pub(crate) struct AcceptedProjectMessage {
    pub(crate) message: loom_core::AgentMessageRecord,
    pub(crate) route: ProjectMessageRoute,
}

/// The project a member belongs to: the project of the task that delegated it,
/// or the member's own session as the root of a project it coordinates.
pub(crate) fn project_member_project_id(
    persistence: &dyn Persistence,
    session_id: AgentSessionId,
) -> Result<ProjectId> {
    Ok(persistence
        .load_delegated_task_for_target(session_id)?
        .map(|task| task.project_id)
        .unwrap_or_else(|| ProjectId::from_uuid(*session_id.as_uuid())))
}

/// The project a member belongs to and the message sequence its durable inbox is
/// read from: everything after the delivered cursor of its newest run.
pub(crate) fn project_member_inbox_position(
    persistence: &dyn Persistence,
    session_id: AgentSessionId,
) -> Result<(ProjectId, u64)> {
    let project_id = project_member_project_id(persistence, session_id)?;
    let cursor = match persistence.load_latest_run_summary_for_session(session_id)? {
        Some(summary) => persistence
            .load_run_execution_state(summary.snapshot.id)?
            .map(|state| state.last_project_message_sequence)
            .unwrap_or(0),
        None => 0,
    };
    Ok((project_id, cursor))
}

/// Counts the durable inbox messages a member's run has not consumed yet, so a
/// sender can tell a delivered message from one that is still pending.
pub(crate) fn project_member_undelivered_message_count(
    persistence: &dyn Persistence,
    session_id: AgentSessionId,
) -> Result<u64> {
    let (project_id, mut cursor) = project_member_inbox_position(persistence, session_id)?;
    let mut undelivered = 0;
    loop {
        let messages = persistence.list_agent_messages(
            project_id,
            session_id,
            cursor,
            PROJECT_INBOX_PAGE_SIZE,
        )?;
        undelivered += messages.len() as u64;
        let Some(last) = messages.last() else {
            break;
        };
        if messages.len() < PROJECT_INBOX_PAGE_SIZE {
            break;
        }
        cursor = last.project_sequence;
    }
    Ok(undelivered)
}

pub(crate) fn deliver_project_agent_messages(
    persistence: &dyn Persistence,
    runtime: &mut AgentRuntime,
) -> Result<bool> {
    let session_id = runtime.session_id();
    let project_id = project_member_project_id(persistence, session_id)?;
    let messages = persistence.list_agent_messages(
        project_id,
        session_id,
        runtime.last_project_message_sequence(),
        32,
    )?;
    let mut delivered = false;
    for message in messages {
        if !runtime.append_project_message(&message)? {
            break;
        }
        delivered = true;
    }
    Ok(delivered)
}

/// Whether a durable manager wait already hands this child's outcome to the
/// manager, so no separate finish notice is owed.
///
/// A manager that parked on `wait_for_project_children` receives the child's
/// task state and result in that call's tool result. The wait is claimed before
/// that result is appended, so a claimed or finished wait means the manager is
/// already being told, and a notice on top of it would only repeat the outcome.
pub(crate) fn project_child_outcome_is_joined(
    persistence: &dyn Persistence,
    manager_session_id: AgentSessionId,
    task_id: loom_core::TaskId,
) -> Result<bool> {
    Ok(persistence
        .list_project_manager_waits_by_child(task_id)?
        .iter()
        .any(|wait| {
            wait.manager_session_id == manager_session_id
                && matches!(
                    wait.status,
                    loom_core::ProjectManagerWaitStatus::Resuming
                        | loom_core::ProjectManagerWaitStatus::Consumed
                )
        }))
}

/// Appends the child-finish notices this manager still owes at the safe
/// model-turn boundary the run worker reached.
///
/// A notice is offered only after durable inbox delivery, so a child whose own
/// result message just arrived is not announced twice. It is offered at every
/// boundary until the transcript carries it, which makes delivery survive a
/// restart without a second durable record: the notice names its task id and the
/// transcript is the record that it was appended. A run that still owes a tool
/// result, a project join, an approval, or an input answer refuses the turn and
/// keeps the notice owed instead of splitting a tool call from its result.
pub(crate) fn deliver_project_child_notices(
    persistence: &dyn Persistence,
    runtime: &mut AgentRuntime,
) -> Result<bool> {
    let session_id = runtime.session_id();
    let project_id = project_member_project_id(persistence, session_id)?;
    // One borrowed pass over the project turns in the transcript: each candidate
    // task is then checked against those contents instead of copying the whole
    // transcript once per task at every model-turn boundary.
    let project_turns: Vec<String> = runtime
        .transcript()
        .iter()
        .filter(|message| message.name.as_deref() == Some(PROJECT_MESSAGE_NAME))
        .map(|message| message.content.clone())
        .collect();
    let mut delivered = false;
    for task in persistence.list_project_tasks(project_id)? {
        if task.requester_session_id != session_id {
            continue;
        }
        if manager_was_notified_of_child(&project_turns, task.task_id) {
            continue;
        }
        let delivery = ProjectChildResultDelivery {
            message: persistence.load_project_task_result(task.task_id, session_id)?,
            delivered_through: runtime.last_project_message_sequence(),
        };
        let Some(notice) = delivery.finished_notice(&task) else {
            continue;
        };
        if project_child_outcome_is_joined(persistence, session_id, task.task_id)? {
            continue;
        }
        if runtime.notify_project_child_finished(notice) {
            delivered = true;
        }
    }
    Ok(delivered)
}

/// Delivers user directions queued while the run was executing at the next
/// safe model-turn boundary. Mirrors project-agent inbox delivery: the cursor
/// advances with the transcript checkpoint, so a crash redelivers rather than
/// dropping a direction.
pub(crate) fn deliver_queued_run_directions(
    persistence: &dyn Persistence,
    runtime: &mut AgentRuntime,
) -> Result<bool> {
    let run_id = runtime.run_id();
    let directions =
        persistence.list_run_directions(run_id, runtime.last_queued_direction_sequence(), 32)?;
    let mut delivered = false;
    for (sequence, body) in directions {
        if !runtime.deliver_queued_direction(sequence, &body)? {
            break;
        }
        delivered = true;
    }
    Ok(delivered)
}

/// Drops the directions queued for a run that were not delivered yet.
///
/// An interrupt ends the work they were queued behind. They are discarded
/// rather than left to arrive when the run next continues, which is what makes
/// "interrupt and send" safe: the new message is the only one the agent gets.
pub(crate) fn discard_queued_run_directions(
    persistence: &dyn Persistence,
    runtime: &mut AgentRuntime,
) -> Result<()> {
    let queued = persistence.list_run_directions(
        runtime.run_id(),
        runtime.last_queued_direction_sequence(),
        1024,
    )?;
    if let Some((sequence, _)) = queued.last() {
        runtime.discard_queued_directions_through(*sequence);
    }
    Ok(())
}

pub(crate) fn project_member_branch_messaging_enabled(
    persistence: &dyn Persistence,
    root_session_id: AgentSessionId,
    member_session_id: AgentSessionId,
) -> Result<bool> {
    let task_grant = if member_session_id == root_session_id {
        None
    } else {
        persistence
            .load_delegated_task_for_target(member_session_id)?
            .map(|task| task.permissions.branch_messaging)
    };
    if member_session_id != root_session_id && !task_grant.unwrap_or(false) {
        return Ok(false);
    }
    let Some(summary) = persistence.load_latest_run_summary_for_session(member_session_id)? else {
        return Ok(task_grant.unwrap_or(false));
    };
    let Some(config) = persistence.load_run_runtime_config(summary.snapshot.id)? else {
        return Ok(false);
    };
    Ok(config.project_branch_messaging_enabled)
}

pub(crate) fn execution_state_from_runtime(
    state: &AgentRuntimeState,
) -> Result<AgentExecutionStateRecord> {
    Ok(AgentExecutionStateRecord {
        run_id: state.run.id,
        session_id: state.session_id,
        attempt_id: state.run.attempt_id,
        control_revision: state.run.control_revision,
        state: state.run.state,
        step_id: state.step_id,
        step_index: state.step_index,
        provider_cursor: u64::try_from(state.provider_cursor).map_err(|_| {
            LoomError::new(
                ErrorCode::Persistence,
                "provider cursor is out of range",
                false,
            )
        })?,
        next_message_id: state.next_message_id,
        active_message_id: state.active_message_id,
        last_project_message_sequence: state.last_project_message_sequence,
        last_queued_direction_sequence: state.last_queued_direction_sequence,
        pending_tool_execution: state.pending_tool_execution.clone(),
        pending_project_join: state.pending_project_join.clone(),
        pending_approval: state.pending_approval.clone(),
        pending_input: state.pending_input.clone(),
        last_failed_call: state.last_failed_call.clone(),
    })
}

pub(crate) fn runtime_state_from_durable_config(
    summary: &PersistedRunSummary,
    config: DurableRunRuntimeConfig,
) -> Result<AgentRuntimeState> {
    let options = AgentRuntimeOptions {
        limits: config.limits,
        context: config.context_options,
        checkpoint_id: config.checkpoint_id,
        input_cost_micros_per_1k: config.input_cost_micros_per_1k,
        output_cost_micros_per_1k: config.output_cost_micros_per_1k,
        project_delegation_enabled: config.project_delegation_enabled,
        project_messaging_enabled: config.project_messaging_enabled,
        project_inspection_enabled: config.project_inspection_enabled,
        project_child_control_enabled: config.project_child_control_enabled,
        project_worktree_enabled: config.project_worktree_enabled,
        project_review_enabled: config.project_review_enabled,
        project_integration_enabled: config.project_integration_enabled,
        project_branch_messaging_enabled: config.project_branch_messaging_enabled,
    };
    let mut run = summary.snapshot.clone();
    // A persisted run summary keeps one column per snapshot field and carries no
    // approval policy, so the policy this run pinned at creation comes from the
    // durable runtime configuration it was created with.
    run.approval_policy = Some(config.approval_policy.clone());
    Ok(AgentRuntimeState {
        session_id: summary.snapshot.session_id,
        task: AgentTask {
            task: summary.snapshot.task.clone(),
            model: summary.snapshot.model.clone(),
            system_instructions: config.system_instructions,
            repository_instructions: config.repository_instructions,
        },
        run,
        plan: loom_agent::AgentPlan {
            steps: Vec::new(),
            title: None,
        },
        messages: Vec::new(),
        message_timeline_ordinals: Vec::new(),
        last_project_message_sequence: 0,
        last_queued_direction_sequence: 0,
        attempts: Vec::new(),
        pending_approval: None,
        pending_tool_execution: None,
        pending_project_join: None,
        pending_input: None,
        last_failed_call: None,
        next_message_id: 0,
        active_message_id: None,
        approval_policy: config.approval_policy,
        options,
        usage: summary.usage.clone(),
        context_inspection: config.context_inspection,
        context_checkpoint: None,
        provider_cursor: 0,
        step_id: None,
        step_index: 0,
        activities: Vec::new(),
        interactions: Vec::new(),
    })
}

pub(crate) fn hydrate_runtime_execution_state(
    state: &mut AgentRuntimeState,
    execution: AgentExecutionStateRecord,
) -> Result<()> {
    if execution.run_id != state.run.id
        || execution.session_id != state.session_id
        || execution.attempt_id != state.run.attempt_id
        || execution.control_revision != state.run.control_revision
        || execution.state != state.run.state
    {
        return Err(LoomError::new(
            ErrorCode::MalformedPayload,
            "persisted execution state does not match its run snapshot",
            false,
        ));
    }
    state.step_id = execution.step_id;
    state.step_index = execution.step_index;
    state.provider_cursor = usize::try_from(execution.provider_cursor).map_err(|_| {
        LoomError::new(
            ErrorCode::MalformedPayload,
            "persisted provider cursor is out of range",
            false,
        )
    })?;
    state.next_message_id = execution.next_message_id;
    state.active_message_id = execution.active_message_id;
    state.last_project_message_sequence = execution.last_project_message_sequence;
    state.last_queued_direction_sequence = execution.last_queued_direction_sequence;
    state.pending_tool_execution = execution.pending_tool_execution;
    state.pending_project_join = execution.pending_project_join;
    state.pending_approval = execution.pending_approval;
    state.pending_input = execution.pending_input;
    state.last_failed_call = execution.last_failed_call;
    Ok(())
}

pub(crate) fn run_can_be_deferred_during_restore(
    state: AgentRunState,
    has_pending_tool_execution: Option<bool>,
    has_pending_project_join: Option<bool>,
) -> bool {
    matches!(
        state,
        AgentRunState::Planning
            | AgentRunState::Executing
            | AgentRunState::AwaitingApproval
            | AgentRunState::Paused
            | AgentRunState::NeedsInput
            | AgentRunState::Evaluating
    ) && has_pending_tool_execution == Some(false)
        && has_pending_project_join == Some(false)
}

/// Chooses a delegated child's model from the model the delegating agent
/// named, the kind of work, and the project's child model policy, falling back
/// to the delegating agent's current model.
pub(crate) fn delegated_child_model(
    requested: Option<&str>,
    kind: Option<&str>,
    policy: &loom_core::ProjectChildModelPolicy,
    current_model: &ModelId,
) -> loom_core::ChildModelChoice {
    policy.resolve(requested, kind, current_model.as_str())
}

pub(crate) fn project_permissions_are_subset(
    requested: loom_core::ProjectAgentPermissions,
    granted: loom_core::ProjectAgentPermissions,
) -> bool {
    (!requested.delegation || granted.delegation)
        && (!requested.branch_messaging || granted.branch_messaging)
        && (!requested.child_control || granted.child_control)
        && (!requested.inspection || granted.inspection)
        && (!requested.worktree_creation || granted.worktree_creation)
        && (!requested.review || granted.review)
        && (!requested.integration || granted.integration)
}

pub(crate) fn cpu_usage_percent(usage: f32) -> Option<u8> {
    usage
        .is_finite()
        .then(|| usage.clamp(0.0, 100.0).round() as u8)
}

pub(crate) fn memory_usage_percent(total: Option<u64>, available: Option<u64>) -> Option<u8> {
    let (Some(total), Some(available)) = (total.filter(|total| *total > 0), available) else {
        return None;
    };
    let usage = total.saturating_sub(available.min(total)) as f64 / total as f64 * 100.0;
    Some(usage.round() as u8)
}

/// The flag that names this worker in client status lines.
pub const NODE_NAME_FLAG: &str = "--node-name";
/// The environment variable that names this worker when the flag is absent.
pub const NODE_NAME_ENV: &str = "LOOM_NODE_NAME";
/// Longest accepted node name, in bytes.
pub const MAX_NODE_NAME_BYTES: usize = 64;

/// Resolves the operator-set node name from an explicit flag and its
/// environment fallback.
///
/// An explicit flag always wins over the variable it falls back to. `None`
/// means neither was given, so the backend keeps deriving its display name from
/// the hostname and the node id. A supplied value is trimmed and must be a
/// non-empty name of at most [`MAX_NODE_NAME_BYTES`] bytes without control
/// characters; a rejected value fails the start and names the input to fix.
pub fn resolve_node_name(flag: Option<&str>, env: Option<&str>) -> Result<Option<String>> {
    match (flag, env) {
        (Some(value), _) => parse_node_name(value, NODE_NAME_FLAG).map(Some),
        (None, Some(value)) => parse_node_name(value, NODE_NAME_ENV).map(Some),
        (None, None) => Ok(None),
    }
}

/// Validates one node-name input. `source` names the flag or environment
/// variable the value came from, so the error names the input to fix.
fn parse_node_name(value: &str, source: &str) -> Result<String> {
    let name = value.trim();
    if name.is_empty() {
        return Err(LoomError::invalid_request(format!(
            "{source} must not be empty"
        )));
    }
    if name.len() > MAX_NODE_NAME_BYTES {
        return Err(LoomError::invalid_request(format!(
            "{source} must be at most {MAX_NODE_NAME_BYTES} bytes; got {} bytes",
            name.len()
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(LoomError::invalid_request(format!(
            "{source} must not contain control characters"
        )));
    }
    Ok(name.to_owned())
}

/// The node id of this backend and the name it reports to clients.
///
/// An operator-set name replaces the derived display name; the id is always
/// generated the same way, so it is unaffected by the name.
pub(crate) fn worker_node_identity(configured_name: Option<&str>) -> (String, String) {
    let node_id = uuid::Uuid::new_v4().to_string();
    let node_name = match configured_name {
        Some(name) => name.to_owned(),
        None => {
            let hostname = ["HOSTNAME", "COMPUTERNAME"]
                .iter()
                .find_map(|key| {
                    std::env::var(key)
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                })
                .unwrap_or_else(|| "Loom backend".to_owned());
            format!("{hostname} · {}", &node_id[..8])
        }
    };
    (node_id, node_name)
}

pub(crate) fn openai_compatible_descriptor(model: ModelId) -> ModelDescriptor {
    ModelDescriptor {
        id: model,
        provider: loom_model::ProviderId::new("openai-compatible"),
        display_name: "OpenAI-compatible model".to_owned(),
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: loom_model::ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: true,
        },
    }
}

pub(crate) fn session_state_for_event(event: &AgentEvent) -> Option<AgentSessionState> {
    let state = match event {
        AgentEvent::RunStarted { snapshot } => snapshot.state,
        AgentEvent::RunStateChanged { state, .. } => *state,
        AgentEvent::RunCompleted { snapshot } => snapshot.state,
        _ => return None,
    };
    Some(session_state_for_run_state(state))
}

pub(crate) fn session_state_for_run_state(state: AgentRunState) -> AgentSessionState {
    match state {
        AgentRunState::Planning => AgentSessionState::Planning,
        AgentRunState::Executing => AgentSessionState::Executing,
        AgentRunState::AwaitingApproval => AgentSessionState::AwaitingApproval,
        AgentRunState::Evaluating => AgentSessionState::Evaluating,
        AgentRunState::Paused => AgentSessionState::Paused,
        AgentRunState::NeedsInput => AgentSessionState::NeedsInput,
        AgentRunState::Completed => AgentSessionState::Completed,
        AgentRunState::Failed => AgentSessionState::Failed,
        AgentRunState::Cancelled => AgentSessionState::Cancelled,
    }
}

pub(crate) fn delegated_task_status_for_session_state(
    state: AgentSessionState,
) -> Option<loom_core::DelegatedTaskStatus> {
    use loom_core::DelegatedTaskStatus as Status;
    Some(match state {
        AgentSessionState::Planning
        | AgentSessionState::Executing
        | AgentSessionState::Evaluating => Status::Running,
        AgentSessionState::AwaitingApproval
        | AgentSessionState::Paused
        | AgentSessionState::NeedsInput => Status::Blocked,
        AgentSessionState::Completed => Status::Completed,
        AgentSessionState::Failed => Status::Failed,
        AgentSessionState::Cancelled => Status::Cancelled,
        AgentSessionState::Idle | AgentSessionState::Queued | AgentSessionState::Archived => {
            return None;
        }
    })
}

pub(crate) fn delegated_task_status_for_run_state(
    state: AgentRunState,
) -> loom_core::DelegatedTaskStatus {
    use loom_core::DelegatedTaskStatus as Status;
    match state {
        AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating => {
            Status::Running
        }
        AgentRunState::AwaitingApproval | AgentRunState::Paused | AgentRunState::NeedsInput => {
            Status::Blocked
        }
        AgentRunState::Completed => Status::Completed,
        AgentRunState::Failed => Status::Failed,
        AgentRunState::Cancelled => Status::Cancelled,
    }
}

pub(crate) fn project_agent_capacity_available(running_tasks: usize, limit: u8) -> bool {
    running_tasks < usize::from(limit)
}

pub(crate) fn project_agent_slot_released(state: AgentSessionState) -> bool {
    matches!(
        state,
        AgentSessionState::AwaitingApproval
            | AgentSessionState::Paused
            | AgentSessionState::NeedsInput
            | AgentSessionState::Completed
            | AgentSessionState::Failed
            | AgentSessionState::Cancelled
    )
}

pub(crate) fn project_manager_wait_result_summary(
    persistence: &dyn Persistence,
    wait: &loom_core::ProjectManagerWaitRecord,
) -> Result<Option<String>> {
    // What the wait collects is what the parked call asked for, read from the
    // continuation the run still holds, so a resumed wait answers the same way
    // a direct call would.
    let until_terminal = persistence
        .load_run_execution_state(wait.run_id)?
        .and_then(|execution| execution.pending_project_join)
        .and_then(|continuation| {
            serde_json::from_value::<WaitForProjectChildrenArguments>(continuation.call.arguments)
                .ok()
        })
        .is_some_and(|arguments| arguments.until == ProjectChildWaitUntil::Terminal);
    let mut children = Vec::with_capacity(wait.child_task_ids.len());
    let mut still_paused = Vec::new();
    for task_id in &wait.child_task_ids {
        let task = persistence
            .load_delegated_task(*task_id)?
            .ok_or_else(|| LoomError::not_found("delegated task", *task_id))?;
        if !matches!(
            task.status,
            loom_core::DelegatedTaskStatus::Blocked
                | loom_core::DelegatedTaskStatus::Completed
                | loom_core::DelegatedTaskStatus::Failed
                | loom_core::DelegatedTaskStatus::Cancelled
        ) {
            return Ok(None);
        }
        let worktree = persistence.load_project_worktree_by_task(task.task_id)?;
        let entry = serde_json::json!({
            "task_id": task.task_id,
            "child_name": task.child_name,
            "status": task.status,
            "code_change": task.code_change,
            "outcome": if matches!(
                task.status,
                loom_core::DelegatedTaskStatus::Completed
                    | loom_core::DelegatedTaskStatus::Failed
                    | loom_core::DelegatedTaskStatus::Cancelled
            ) {
                "terminal"
            } else {
                "needs_attention"
            },
            "result_revision": worktree.as_ref().and_then(|record| record.result_revision.as_ref()),
            "integrated_revision": worktree.as_ref().and_then(|record| record.integrated_revision.as_ref()),
        });
        // A child that is only blocked has not produced its final state, so a
        // terminal wait names it separately instead of collecting it.
        if until_terminal && entry["outcome"] != "terminal" {
            still_paused.push(entry);
        } else {
            children.push(entry);
        }
    }
    let summary = serde_json::to_string(&serde_json::json!({
        "return_ready": true,
        "until": if until_terminal { "terminal" } else { "ready" },
        "children": children,
        "still_paused": still_paused,
        "note": "Code child results still require review and integration before the manager reports completion. A terminal wait names the children that stopped without reaching a terminal state under still_paused, because they stay stopped until a person answers them or the manager takes a control action."
    }))
    .map_err(|error| {
        LoomError::new(
            ErrorCode::Persistence,
            format!("could not encode project manager wait result: {error}"),
            false,
        )
    })?;
    if summary.len() > 16 * 1024 {
        return Err(LoomError::new(
            ErrorCode::Persistence,
            "project manager wait result exceeds its durable size limit",
            false,
        ));
    }
    Ok(Some(summary))
}

pub(crate) fn project_child_worktree_status(
    backend: &InProcessBackend,
    worktree: &ProjectWorktreeRecord,
) -> Result<loom_vcs::GitRepositoryStatus> {
    let filesystem = backend.restore_session_filesystem(worktree.child_session_id)?;
    let relative_path = checked_session_relative_path(&worktree.relative_path)?;
    let destination = filesystem.root().join(relative_path);
    let metadata = fs::symlink_metadata(&destination).map_err(|error| {
        LoomError::new(
            ErrorCode::RecoveryRequired,
            format!("project child worktree path is unavailable: {error}"),
            true,
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            "refusing to inspect a project child worktree through a symlink",
            false,
        ));
    }
    let root = fs::canonicalize(filesystem.root()).map_err(|error| {
        LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("could not resolve child filesystem root: {error}"),
            false,
        )
    })?;
    let canonical_destination = fs::canonicalize(&destination).map_err(|error| {
        LoomError::new(
            ErrorCode::RecoveryRequired,
            format!("could not resolve project child worktree path: {error}"),
            true,
        )
    })?;
    if !canonical_destination.starts_with(root) {
        return Err(LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            "project worktree path escapes the child filesystem root",
            false,
        ));
    }
    let status = GitService::open(&destination)?.status()?;
    if status.branch.as_deref() != Some(worktree.branch_name.as_str()) || status.head.is_none() {
        return Err(LoomError::new(
            ErrorCode::RecoveryRequired,
            "linked project worktree does not match its durable branch identity",
            true,
        ));
    }
    Ok(status)
}

pub(crate) fn project_subtree_deepest_first(
    project: &ProjectSnapshot,
    root_session_id: AgentSessionId,
) -> Vec<AgentSessionId> {
    let mut children = BTreeMap::<AgentSessionId, Vec<AgentSessionId>>::new();
    for agent in &project.agents {
        if let Some(parent_session_id) = agent.parent_session_id {
            children
                .entry(parent_session_id)
                .or_default()
                .push(agent.session_id);
        }
    }
    for descendants in children.values_mut() {
        descendants.sort_unstable();
        descendants.dedup();
    }

    let mut visited = BTreeSet::new();
    let mut post_order = Vec::new();
    let mut stack = vec![(root_session_id, false)];
    while let Some((session_id, expanded)) = stack.pop() {
        if session_id != root_session_id && session_id == project.root_session_id {
            continue;
        }
        if expanded {
            post_order.push(session_id);
            continue;
        }
        if !visited.insert(session_id) {
            continue;
        }
        stack.push((session_id, true));
        if let Some(descendants) = children.get(&session_id) {
            stack.extend(
                descendants
                    .iter()
                    .rev()
                    .copied()
                    .map(|descendant| (descendant, false)),
            );
        }
    }
    post_order
}

pub(crate) fn is_terminal_agent_run_state(state: AgentRunState) -> bool {
    matches!(
        state,
        AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
    )
}

pub(crate) fn abandon_project_manager_wait_if_run_terminal(
    persistence: &dyn Persistence,
    wait: &loom_core::ProjectManagerWaitRecord,
) -> Result<bool> {
    let Some(summary) = persistence.load_run_summary(wait.run_id)? else {
        return Ok(false);
    };
    if !is_terminal_agent_run_state(summary.snapshot.state) {
        return Ok(false);
    }
    persistence.transition_project_manager_wait(
        wait.wait_id,
        wait.status,
        loom_core::ProjectManagerWaitStatus::Abandoned,
        None,
        Timestamp::now(),
    )?;
    Ok(true)
}

pub(crate) fn bounded_review_text(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    let end = value
        .char_indices()
        .map(|(index, character)| (index, index + character.len_utf8()))
        .take_while(|(_, end)| *end <= limit)
        .map(|(_, end)| end)
        .last()
        .unwrap_or_default();
    let mut result = value[..end].to_owned();
    result.push_str("\n...[review output truncated]");
    result
}

/// The newest `limit` activities before a timeline position, in their stored
/// order, and the position older ones continue from. Activities sharing the
/// boundary position stay together, so a page can exceed `limit` rather than
/// split them.
pub(crate) fn newest_activities(
    mut activities: Vec<AgentActivityRecord>,
    before: Option<u64>,
    limit: usize,
) -> (Vec<AgentActivityRecord>, Option<u64>) {
    activities.retain(|activity| before.is_none_or(|before| activity.timeline_ordinal < before));
    let mut positions = activities
        .iter()
        .map(|activity| activity.timeline_ordinal)
        .collect::<Vec<_>>();
    if positions.len() <= limit {
        return (activities, None);
    }
    positions.sort_unstable_by(|left, right| right.cmp(left));
    let boundary = positions[limit.saturating_sub(1)];
    let older = positions.last().is_some_and(|oldest| *oldest < boundary);
    activities.retain(|activity| activity.timeline_ordinal >= boundary);
    (activities, older.then_some(boundary))
}

pub(crate) fn run_snapshot_projection(state: &AgentRuntimeState) -> AgentRunSnapshotProjection {
    run_snapshot_projection_with_messages(state, true)
}

pub(crate) fn bounded_transcript_content(bytes: &[u8], content_bytes: u64) -> (String, bool) {
    let content_truncated = content_bytes > u64::from(MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES);
    let mut content = String::from_utf8_lossy(bytes).into_owned();
    if content_truncated {
        if content.ends_with('\u{fffd}') {
            content.pop();
        }
        content.push_str("\n...[message truncated]");
    }
    (content, content_truncated)
}

/// Derives plan progress from a run's model-step counters.
///
/// Plan steps advance with model steps, so the step counter plus whether a step
/// is currently in flight is enough to restore the checklist after a reconnect
/// instead of resetting it to "not started".
pub(crate) fn plan_progress_for(completed_steps: u32, step_in_flight: bool) -> AgentPlanProgress {
    AgentPlanProgress {
        completed: (0..completed_steps).collect(),
        active: step_in_flight.then_some(completed_steps),
    }
}

pub(crate) fn run_snapshot_projection_with_messages(
    state: &AgentRuntimeState,
    include_messages: bool,
) -> AgentRunSnapshotProjection {
    let mut messages = if include_messages {
        state.messages.clone()
    } else {
        Vec::new()
    };
    for message in &mut messages {
        message.content = bounded_review_text(&message.content, MAX_RUN_MESSAGE_BYTES);
    }
    let mut run = state.run.clone();
    if let Some(summary) = &mut run.summary {
        *summary = bounded_review_text(summary, MAX_RUN_MESSAGE_BYTES);
    }
    AgentRunSnapshotProjection {
        run,
        plan: state.plan.steps.clone(),
        plan_progress: plan_progress_for(state.step_index, state.step_id.is_some()),
        messages,
        pending_approval: state.pending_approval.clone(),
        pending_input: state.pending_input.clone(),
        usage: state.usage.clone(),
        activities: state.activities.clone(),
        older_activities_before: None,
        message_timeline_ordinals: if include_messages {
            state.message_timeline_ordinals.clone()
        } else {
            Vec::new()
        },
    }
}

pub(crate) fn add_usage(total: &mut UsageSnapshot, current: &UsageSnapshot) {
    total.add_tokens(
        current.input_tokens,
        current.output_tokens,
        current.cached_input_tokens,
    );
    total.tool_calls = total.tool_calls.saturating_add(current.tool_calls);
    total.cost_micros = total.cost_micros.saturating_add(current.cost_micros);
    total.elapsed_ms = total.elapsed_ms.max(current.elapsed_ms);
    total.decider.absorb(&current.decider);
}

pub(crate) fn unauthorized_session(session_id: AgentSessionId) -> LoomError {
    LoomError::new(
        ErrorCode::AuthorizationDenied,
        format!("token is not authorized for session {session_id}"),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_name_resolution_prefers_the_flag_and_validates_the_value() {
        // Neither input keeps the derived display name.
        assert_eq!(resolve_node_name(None, None).unwrap(), None);
        // Either input alone is used as given.
        assert_eq!(
            resolve_node_name(Some("prod-builder"), None).unwrap(),
            Some("prod-builder".to_owned())
        );
        assert_eq!(
            resolve_node_name(None, Some("env-builder")).unwrap(),
            Some("env-builder".to_owned())
        );
        // An explicit flag wins over the variable it falls back to.
        assert_eq!(
            resolve_node_name(Some(" flag "), Some("env")).unwrap(),
            Some("flag".to_owned())
        );
        // Surrounding whitespace is trimmed.
        assert_eq!(
            resolve_node_name(None, Some("  spaced name  ")).unwrap(),
            Some("spaced name".to_owned())
        );

        // Empty and whitespace-only values are rejected, naming the input.
        for (flag, env, source) in [
            (Some(""), None, NODE_NAME_FLAG),
            (Some("   "), None, NODE_NAME_FLAG),
            (None, Some(""), NODE_NAME_ENV),
            (None, Some("\t\n"), NODE_NAME_ENV),
        ] {
            let error = resolve_node_name(flag, env).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains(source), "{source}: {error}");
            assert!(error.message.contains("empty"), "{source}: {error}");
        }

        // The byte limit is inclusive and trimmed before it applies.
        let longest = "y".repeat(MAX_NODE_NAME_BYTES);
        assert_eq!(
            resolve_node_name(Some(&format!("  {longest}  ")), None).unwrap(),
            Some(longest.clone())
        );
        let too_long = "x".repeat(MAX_NODE_NAME_BYTES + 1);
        let error = resolve_node_name(Some(&too_long), None).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains(NODE_NAME_FLAG), "{error}");
        assert!(error.message.contains("64"), "{error}");
        let error = resolve_node_name(None, Some(&too_long)).unwrap_err();
        assert!(error.message.contains(NODE_NAME_ENV), "{error}");

        // Control characters are rejected wherever they appear.
        let error = resolve_node_name(None, Some("prod\nbuilder")).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains(NODE_NAME_ENV), "{error}");
        assert!(error.message.contains("control"), "{error}");
        let error = resolve_node_name(Some("prod\u{7}builder"), None).unwrap_err();
        assert!(error.message.contains(NODE_NAME_FLAG), "{error}");
    }

    #[test]
    fn worker_node_identity_uses_a_configured_name_and_keeps_the_derived_shape() {
        let (node_id, node_name) = worker_node_identity(Some("prod-builder"));
        assert_eq!(node_name, "prod-builder");
        assert!(uuid::Uuid::parse_str(&node_id).is_ok());

        // Without a configured name the hostname and the first eight id
        // characters are still combined, whatever this machine is called.
        let (node_id, derived) = worker_node_identity(None);
        assert!(uuid::Uuid::parse_str(&node_id).is_ok());
        let (_, short_id) = derived
            .rsplit_once(" · ")
            .unwrap_or_else(|| panic!("{derived:?} should carry the ` · short-id` suffix"));
        assert_eq!(short_id, &node_id[..8]);
    }

    #[test]
    fn worker_urls_reject_credentials_and_secure_only_where_expected() {
        assert!(worker_node_url_is_safe("wss://worker.example/socket"));
        assert!(worker_node_url_is_safe("ws://localhost:8080"));
        assert!(!worker_node_url_is_safe("http://worker.example"));
        assert!(!worker_node_url_is_safe("wss://user:pass@worker.example"));
        assert!(!worker_node_url_is_safe(
            "wss://worker.example?token=secret"
        ));
        assert!(!worker_node_url_is_safe("wss://worker.example#fragment"));
        assert!(!worker_node_url_is_safe(""));
    }

    #[test]
    fn attached_identity_prefers_source_then_the_github_account() {
        let account = GitHubAccountIdentity {
            name: "Björn Harrtell".to_owned(),
            email: "141030+bjornharrtell@users.noreply.github.com".to_owned(),
        };
        // A local import keeps the contributor identity.
        assert_eq!(
            resolve_attached_identity(
                Some(("Local Author".to_owned(), "local@example.test".to_owned())),
                false,
                None,
            ),
            Some(("Local Author".to_owned(), "local@example.test".to_owned()))
        );
        // A hosted GitHub checkout uses the authenticated account.
        assert_eq!(
            resolve_attached_identity(None, true, Some(account.clone())),
            Some((account.name.clone(), account.email.clone()))
        );
        // Without a resolvable account there is nothing to override.
        assert_eq!(resolve_attached_identity(None, true, None), None);
        // A non-GitHub host never borrows the GitHub identity.
        assert_eq!(resolve_attached_identity(None, false, Some(account)), None);
    }

    #[test]
    fn session_relative_paths_must_be_normalized() {
        assert_eq!(
            checked_session_relative_path("a/b.txt").unwrap(),
            PathBuf::from("a/b.txt")
        );
        for rejected in [
            "",
            ".",
            "..",
            "../escape",
            "a/../../escape",
            "/etc/passwd",
            "a\\b",
            "//server/share",
            "a/..",
        ] {
            assert!(
                checked_session_relative_path(rejected).is_err(),
                "{rejected:?} should be rejected"
            );
        }
        for accepted in ["a", "a/b.txt", "a/b/c/d/e", "file.with.dots"] {
            assert!(
                checked_session_relative_path(accepted).is_ok(),
                "{accepted:?} should be accepted"
            );
        }
    }

    #[test]
    fn checked_session_path_confines_to_the_root() {
        let root = std::env::temp_dir().join(format!("loom-util-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("file.txt"), b"hi").unwrap();

        let resolved = checked_session_path(&root, "file.txt").unwrap();
        assert_eq!(resolved, fs::canonicalize(root.join("file.txt")).unwrap());
        assert!(checked_session_path(&root, "missing.txt").is_err());
        assert!(checked_session_path(&root, "../escape").is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn repository_display_name_parses_urls_and_rejects_credentials() {
        assert_eq!(
            repository_display_name("https://github.com/org/repo.git").unwrap(),
            "repo"
        );
        assert_eq!(
            repository_display_name("ssh://git@github.com/org/other.git").unwrap(),
            "other"
        );
        assert!(repository_display_name("http://github.com/org/repo").is_err());
        assert!(repository_display_name("https://user:pass@github.com/org/repo").is_err());
        assert!(repository_display_name("not a path or url").is_err());
    }

    #[test]
    fn resource_percentages_are_bounded() {
        assert_eq!(cpu_usage_percent(0.0), Some(0));
        assert_eq!(cpu_usage_percent(150.0), Some(100));
        assert_eq!(cpu_usage_percent(f32::NAN), None);
        assert_eq!(cpu_usage_percent(f32::INFINITY), None);
        assert_eq!(memory_usage_percent(Some(100), Some(40)), Some(60));
        assert_eq!(memory_usage_percent(Some(0), Some(0)), None);
        assert_eq!(memory_usage_percent(None, Some(1)), None);
    }

    #[test]
    fn capacity_and_terminal_states() {
        assert!(project_agent_capacity_available(1, 2));
        assert!(!project_agent_capacity_available(2, 2));
        assert!(project_agent_slot_released(AgentSessionState::Completed));
        assert!(!project_agent_slot_released(AgentSessionState::Executing));
        assert!(is_terminal_agent_run_state(AgentRunState::Cancelled));
        assert!(!is_terminal_agent_run_state(AgentRunState::Planning));
    }

    #[test]
    fn delegated_child_model_resolves_current() {
        let current = ModelId::new("gpt-6-luna");
        let none = loom_core::ProjectChildModelPolicy::default();
        assert_eq!(
            delegated_child_model(None, None, &none, &current).model_id,
            "gpt-6-luna"
        );
        assert_eq!(
            delegated_child_model(Some("current"), None, &none, &current).model_id,
            "gpt-6-luna"
        );
        assert_eq!(
            delegated_child_model(Some("custom"), None, &none, &current).model_id,
            "custom"
        );
    }

    #[test]
    fn delegated_child_model_follows_the_project_policy() {
        use loom_core::ChildModelSource;
        let current = ModelId::new("parent/model");
        let policy = loom_core::ProjectChildModelPolicy {
            default_model_id: Some("cheap/model".to_owned()),
            by_kind: [("vision".to_owned(), "vision/model".to_owned())]
                .into_iter()
                .collect(),
        };
        let cases = [
            (
                Some("named/model"),
                Some("vision"),
                "named/model",
                ChildModelSource::Explicit,
            ),
            (None, Some("vision"), "vision/model", ChildModelSource::Kind),
            (
                Some("current"),
                Some("vision"),
                "vision/model",
                ChildModelSource::Kind,
            ),
            (
                None,
                Some("coding"),
                "cheap/model",
                ChildModelSource::ProjectDefault,
            ),
            (None, None, "cheap/model", ChildModelSource::ProjectDefault),
        ];
        for (requested, kind, model, source) in cases {
            let choice = delegated_child_model(requested, kind, &policy, &current);
            assert_eq!(choice.model_id, model, "{requested:?} {kind:?}");
            assert_eq!(choice.source, source, "{requested:?} {kind:?}");
        }
    }

    #[test]
    fn plan_progress_derives_completed_and_active_steps() {
        let idle = plan_progress_for(0, false);
        assert!(idle.completed.is_empty());
        assert_eq!(idle.active, None);

        let running = plan_progress_for(3, true);
        assert_eq!(running.completed, vec![0, 1, 2]);
        assert_eq!(running.active, Some(3));

        let finished = plan_progress_for(2, false);
        assert_eq!(finished.completed, vec![0, 1]);
        assert_eq!(finished.active, None);
    }

    #[test]
    fn bounded_review_text_truncates_with_marker() {
        assert_eq!(bounded_review_text("abc", 8), "abc");
        let long = "x".repeat(20);
        let bounded = bounded_review_text(&long, 5);
        assert!(bounded.starts_with("xxxxx"));
        assert!(bounded.ends_with("[review output truncated]"));
    }

    #[test]
    fn bounded_transcript_content_marks_truncation() {
        let (content, truncated) = bounded_transcript_content(b"hello", 5);
        assert_eq!(content, "hello");
        assert!(!truncated);
        let (content, truncated) = bounded_transcript_content(
            b"hello",
            u64::from(MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES) + 1,
        );
        assert!(truncated);
        assert!(content.ends_with("[message truncated]"));
    }

    #[test]
    fn add_usage_accumulates_tokens_and_cost() {
        let mut total = UsageSnapshot::default();
        let mut current = UsageSnapshot::default();
        current.add_tokens(10, 5, 2);
        current.add_cost_micros(7);
        current.tool_calls = 3;
        current.add_decider("jev-1.13", 4, 1, 0);
        add_usage(&mut total, &current);
        add_usage(&mut total, &current);
        assert_eq!(total.input_tokens, 20);
        assert_eq!(total.output_tokens, 10);
        assert_eq!(total.cached_input_tokens, 4);
        assert_eq!(total.cost_micros, 14);
        assert_eq!(total.tool_calls, 6);
        // Jev's tokens are summed in their own bucket, so a session total keeps
        // the chat model's figures and the decision model's apart.
        assert_eq!(total.decider.calls, 2);
        assert_eq!(total.decider.input_tokens, 8);
        assert_eq!(total.decider.output_tokens, 2);
        assert_eq!(total.decider.model, "jev-1.13");
        assert_eq!(total.total_tokens(), 30);
    }

    #[test]
    fn repository_instructions_merge_instead_of_shadowing() {
        assert_eq!(
            merge_repository_instructions(Some("Client text.".to_owned()), "## AGENTS.md\nRules"),
            Some("Client text.\n\n## AGENTS.md\nRules".to_owned())
        );
        assert_eq!(
            merge_repository_instructions(None, "## AGENTS.md\nRules"),
            Some("## AGENTS.md\nRules".to_owned())
        );
        assert_eq!(
            merge_repository_instructions(Some("Client text.".to_owned()), "   "),
            Some("Client text.".to_owned())
        );
        assert_eq!(
            merge_repository_instructions(Some("  ".to_owned()), "Rules"),
            Some("Rules".to_owned())
        );
        assert_eq!(merge_repository_instructions(None, "\n"), None);
    }
}
