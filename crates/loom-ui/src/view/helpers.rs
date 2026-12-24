use super::*;

pub(crate) fn responsive_layout(width: Pixels) -> ResponsiveLayout {
    if width < PHONE_LAYOUT_WIDTH {
        ResponsiveLayout {
            phone: true,
            // The phone session drawer is the primary navigation surface, so it
            // fills the screen instead of leaving a sliver of the timeline
            // visible behind it.
            sidebar_width: width,
            review_width: width,
        }
    } else if width < COMPACT_LAYOUT_WIDTH {
        ResponsiveLayout {
            phone: false,
            sidebar_width: COMPACT_SIDEBAR_WIDTH,
            review_width: (width - COMPACT_SIDEBAR_WIDTH - px(220.))
                .max(px(300.))
                .min(COMPACT_REVIEW_WIDTH),
        }
    } else {
        ResponsiveLayout {
            phone: false,
            sidebar_width: FULL_SIDEBAR_WIDTH,
            review_width: (width - FULL_SIDEBAR_WIDTH - px(280.))
                .max(px(360.))
                .min(FULL_REVIEW_WIDTH),
        }
    }
}

/// The recommended minimum touch target for phone controls. Phone layouts use
/// this for navigation rows, header actions, and the composer so the interface
/// stays usable with a finger instead of a pointer.
pub(crate) const PHONE_TOUCH_TARGET: Pixels = px(44.);

/// The project name's pixel size in the pane, which is `0.8125rem` at the
/// compact base of 14 that predates the current default base.
const PROJECT_ROW_FONT_SIZE_PX: f32 = 0.8125 * 14.;

/// The smallest square kept for an icon-only action in the projects pane header
/// on layouts that are not phone-sized. The three actions there are bare glyphs,
/// and a phone in landscape, or a tablet, reports a desktop width, so the square
/// stays comfortable for a finger instead of shrinking to the text-row size.
const PANE_ACTION_MIN_SIZE: Pixels = px(32.);

/// A short context label for the source a project's files come from.
///
/// A clone URL becomes `owner/repository` and a local folder becomes its last
/// two path segments, so the second line of a project row says where the
/// project lives without growing unboundedly.
pub(crate) fn source_context_label(source: &str) -> String {
    let trimmed = source.trim().trim_end_matches(['/', '\\']);
    let without_git_suffix = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    // Drop the scheme and host of a URL, so only the repository path remains.
    let path = without_git_suffix
        .split_once("://")
        .map_or(without_git_suffix, |(_, path)| path);
    let segments = path
        .split(['/', '\\', ':'])
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    match segments.as_slice() {
        [] => "Unknown source".to_owned(),
        [only] => (*only).to_owned(),
        [.., parent, name] => format!("{parent}/{name}"),
    }
}

impl ResponsiveLayout {
    /// The interactive control height for this layout.
    pub(crate) fn control_size(self) -> Pixels {
        if self.phone {
            PHONE_TOUCH_TARGET
        } else {
            px(24.)
        }
    }

    /// The vertical padding for a navigation list row.
    pub(crate) fn nav_row_padding(self) -> Pixels {
        if self.phone { px(16.) } else { px(8.) }
    }

    /// The font size for navigation list labels.
    pub(crate) fn nav_row_font_size(self) -> gpui_kit::Rems {
        if self.phone {
            gpui_kit::rems(14. / BASE_FONT_SIZE)
        } else {
            gpui_kit::rems(0.8125)
        }
    }

    /// The square hit box for an icon-only action in the projects pane header.
    ///
    /// Each of those actions shows only a glyph, so the square around the icon
    /// is what a user aims at. The square is applied to the control itself, not
    /// to the glyph, so the whole square reacts to a tap. Phone layouts use the
    /// finger-sized target; wider layouts keep a smaller but still touchable
    /// square.
    pub(crate) fn pane_action_size(self) -> Pixels {
        if self.phone {
            PHONE_TOUCH_TARGET
        } else {
            self.control_size().max(PANE_ACTION_MIN_SIZE)
        }
    }

    /// The font size for a project name in the side pane.
    ///
    /// The default UI base is 5% larger than the compact base it replaced, so
    /// the project name is held at the pixel size it had before that change:
    /// the larger default applies to the rest of the interface, not to the
    /// pane's project names. The phone row already pins its label to 14px, so
    /// it needs no adjustment.
    pub(crate) fn project_row_font_size(self) -> gpui_kit::Rems {
        if self.phone {
            self.nav_row_font_size()
        } else {
            gpui_kit::rems(PROJECT_ROW_FONT_SIZE_PX / BASE_FONT_SIZE)
        }
    }
}

/// The part of the layout viewport hidden behind an on-screen keyboard or other
/// platform overlay. The browser keeps the layout viewport full height while
/// only the visual viewport shrinks, so the composer must reserve this space to
/// stay above the keyboard.
pub(crate) fn bottom_occlusion(window: &Window) -> Pixels {
    let visible = window.fully_visible_bounds();
    (window.viewport_size().height - visible.bottom()).max(px(0.))
}

pub(crate) fn commands_matching(query: &str) -> Vec<&'static CommandSpec> {
    let query = query.trim_start_matches('/').to_ascii_lowercase();
    COMMANDS
        .iter()
        .filter(|command| {
            query.is_empty()
                || command.name.starts_with(&query)
                || command.title.to_ascii_lowercase().contains(&query)
        })
        .collect()
}

/// Derives the composer's inline completion from its current text.
pub(crate) fn completion_for_value(value: &str) -> Option<ComposerCompletion> {
    let trimmed = value.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        if trimmed.split_once(char::is_whitespace).is_none() {
            let token = trimmed.split_whitespace().next().unwrap_or_default();
            return Some(ComposerCompletion {
                kind: CompletionKind::Command,
                query: token.to_string(),
                selected: 0,
            });
        }
        return None;
    }
    let last = value.split_whitespace().last().unwrap_or_default();
    if let Some(query) = last.strip_prefix('@') {
        return Some(ComposerCompletion {
            kind: CompletionKind::File,
            query: query.to_string(),
            selected: 0,
        });
    }
    None
}

/// Rewrites the leading `/command` token of the composer text.
pub(crate) fn replace_command_token(value: &str, name: &str) -> String {
    let rest = value
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if rest.is_empty() {
        format!("/{name} ")
    } else {
        format!("/{name} {rest}")
    }
}

/// Replaces the final whitespace-delimited token of the composer text.
pub(crate) fn replace_last_token(value: &str, replacement: &str) -> String {
    let start = value
        .char_indices()
        .rev()
        .find(|(_, character)| character.is_whitespace())
        .map(|(index, character)| index + character.len_utf8())
        .unwrap_or(0);
    format!("{}{}", &value[..start], replacement)
}

/// A compact relative time for a session, e.g. `2h ago`.
pub(crate) fn relative_time(millis: u64, now: u64) -> String {
    let seconds = now.saturating_sub(millis) / 1000;
    match seconds {
        0..=45 => "just now".to_owned(),
        46..=90 => "1m ago".to_owned(),
        91..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        86_400..604_800 => format!("{}d ago", seconds / 86_400),
        _ => format!("{}w ago", seconds / 604_800),
    }
}

/// A rough auto-grow height for the composer, in pixels. Phone layouts use a
/// taller minimum so the field stays a comfortable touch target without
/// changing the line growth on larger screens.
pub(crate) fn composer_height(value: &str, phone: bool) -> f32 {
    let lines = value.lines().count().clamp(1, 8);
    let min_height = if phone { 44. } else { 28. };
    min_height + (lines as f32 - 1.) * 20.
}

/// The accent color for a run state.
pub(crate) fn run_state_color(state: AgentRunState) -> gpui_kit::Rgba {
    match state {
        AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating => {
            theme::accent()
        }
        AgentRunState::AwaitingApproval | AgentRunState::NeedsInput => theme::warning(),
        AgentRunState::Paused => theme::muted(),
        AgentRunState::Completed => theme::success(),
        AgentRunState::Failed | AgentRunState::Cancelled => theme::danger(),
    }
}

/// Whether a session state represents work actually in progress.
///
/// Waiting states (approval, input, queued, paused) are excluded so the sidebar
/// activity light only animates while an agent is running, not while it is
/// blocked or already finished.
pub(crate) fn session_is_active(state: AgentSessionState) -> bool {
    matches!(
        state,
        AgentSessionState::Planning | AgentSessionState::Executing | AgentSessionState::Evaluating
    )
}

pub(crate) fn review_panel_is_visible(
    layout: ResponsiveLayout,
    review_open: bool,
    session_count: usize,
    covering_surface: Option<CoveringSurface>,
) -> bool {
    !layout.phone
        && review_open
        && session_count > 0
        && !covering_surface.is_some_and(CoveringSurface::hides_review_panel)
}

pub(crate) fn session_header_title() -> gpui_kit::Div {
    div().flex().flex_1().min_w(px(0.)).flex_col()
}

/// The goal line the session header shows, or `None` when no goal is set.
pub(crate) fn session_goal_label(goal: Option<&str>) -> Option<String> {
    goal.map(|goal| format!("Goal: {goal}"))
}

/// The header's goal row, or `None` when the session has no goal.
pub(crate) fn session_header_goal(goal: Option<&str>) -> Option<gpui_kit::AnyElement> {
    session_goal_label(goal).map(|label| {
        div()
            .id("session-header-goal")
            .test_support()
            .truncate()
            .text_xs()
            .text_color(theme::muted())
            .child(label)
            .into_any_element()
    })
}

pub(crate) fn session_header_actions() -> gpui_kit::Div {
    div().flex().flex_shrink_0().items_center().gap_1()
}

pub(crate) fn empty_session_snapshot(workspace_id: WorkspaceId) -> AgentSessionSnapshot {
    let now = loom_core::Timestamp::now();
    AgentSessionSnapshot {
        id: AgentSessionId::new(),
        workspace_id,
        name: "No session selected".to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: now,
        updated_at: now,
        title_source: loom_core::SessionTitleSource::Auto,
        backend: None,
    }
}

/// Applies the projects pane's icon-action square to a session header action.
///
/// Both pane headers draw bare glyphs, so they share one square and one glyph
/// size: the projects pane pins its actions to [`ResponsiveLayout::pane_action_size`]
/// and leaves the button at the default size, which is also the glyph size. The
/// session header used to call `small()` instead, which shrank its actions to
/// the text-row size and left the two headers visibly out of step, so the
/// shared sizing lives here rather than being repeated at each call site.
pub(crate) fn header_icon_action(button: Button, layout: ResponsiveLayout) -> Button {
    button
        .when(layout.phone, |button| button.large())
        .h(layout.pane_action_size())
        .w(layout.pane_action_size())
}

/// Wraps `child` in a header tooltip. `text` is owned because a chip names the
/// object it opens, and a tooltip may carry that name.
pub(crate) fn header_tooltip(
    id: &'static str,
    text: impl Into<String>,
    child: impl IntoElement,
) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .tooltip(move |_, cx| {
            let text = text.clone();
            cx.new(|_| LoomTooltip { text }).into()
        })
        .child(child)
}

pub(crate) fn format_bytes(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "n/a".to_owned();
    };
    let (value, suffix) = if value >= 1 << 30 {
        (value as f64 / (1 << 30) as f64, "GiB")
    } else if value >= 1 << 20 {
        (value as f64 / (1 << 20) as f64, "MiB")
    } else {
        (value as f64 / (1 << 10) as f64, "KiB")
    };
    format!("{value:.1} {suffix}")
}

pub(crate) fn format_percentage(value: Option<u8>) -> String {
    value
        .filter(|value| *value <= 100)
        .map_or_else(|| "n/a".to_owned(), |value| format!("{value}%"))
}

pub(crate) fn format_worker_node_resources(resources: &WorkerNodeResources) -> String {
    let cpu_usage = if resources.cpu_count > 0 {
        format!(
            "CPU {} of {} cores",
            format_percentage(resources.cpu_usage_percent),
            resources.cpu_count
        )
    } else {
        "CPU n/a".to_owned()
    };
    format!(
        "{cpu_usage} · RAM {} of {} · disk {} available",
        format_percentage(resources.memory_usage_percent),
        format_bytes(resources.memory_total_bytes),
        format_bytes(resources.disk_available_bytes),
    )
}

/// The pane's one-line summary: live usage and free disk, without the core
/// count and totals the settings pane already spells out.
pub(crate) fn format_worker_node_resources_compact(resources: &WorkerNodeResources) -> String {
    format!(
        "CPU {} · RAM {} · {} free",
        format_percentage(resources.cpu_usage_percent),
        format_percentage(resources.memory_usage_percent),
        format_bytes_compact(resources.disk_available_bytes),
    )
}

/// Bytes rounded for a narrow summary line.
fn format_bytes_compact(value: Option<u64>) -> String {
    let Some(value) = value else {
        return "n/a".to_owned();
    };
    let (value, suffix) = if value >= 1 << 30 {
        (value as f64 / (1 << 30) as f64, "GiB")
    } else if value >= 1 << 20 {
        (value as f64 / (1 << 20) as f64, "MiB")
    } else {
        (value as f64 / (1 << 10) as f64, "KiB")
    };
    if value >= 10.0 {
        format!("{value:.0} {suffix}")
    } else {
        format!("{value:.1} {suffix}")
    }
}

/// Whether `url` names an SSH deploy target rather than a WebSocket endpoint.
///
/// SSH installs and starts a worker; it is not a transport. Only the native
/// client can use it (it provisions the host and tunnels to the worker), so an
/// `ssh://` URL must never become a shared worker-node address that a browser
/// client would try to open.
pub(crate) fn is_ssh_worker_url(url: &str) -> bool {
    url.starts_with("ssh://")
}

pub(crate) fn worker_node_display_name(node: &WorkerNodeEntry) -> String {
    if node.is_local && !node.remote_startup {
        // The worker on this machine needs no identity line: its address and
        // node id are noise beside every project it owns.
        return "This machine".to_owned();
    }
    short_worker_name(&node.status.name)
}

/// Whether a worker endpoint is on another machine than this client.
pub(crate) fn endpoint_is_remote(endpoint: &str) -> bool {
    let Some(rest) = endpoint.split_once("://").map(|(_, rest)| rest) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    !(host.is_empty() || host == "localhost" || host == "::1" || host.starts_with("127."))
}

/// Drops the generated ` · <8 hex>` node id from a derived worker name, so a
/// derived `hostname · 1a2b3c4d` reads as `hostname`. An operator-set name is
/// returned unchanged.
fn short_worker_name(name: &str) -> String {
    if let Some((host, id)) = name.rsplit_once(" · ")
        && id.len() == 8
        && id.chars().all(|character| character.is_ascii_hexdigit())
    {
        return host.to_owned();
    }
    name.to_owned()
}

/// The workspace a worker creates projects in and stores settings in. A
/// workspace belongs to exactly one worker, so this is chosen per node rather
/// than shared across the fleet. When a worker has several, the most recently
/// updated one wins.
pub(crate) fn active_workspace(workspaces: &[WorkspaceRecord]) -> Option<&WorkspaceRecord> {
    workspaces
        .iter()
        .max_by_key(|workspace| workspace.updated_at.as_unix_millis())
}

pub(crate) fn next_severe_load_streak(current: u8, resources: &WorkerNodeResources) -> u8 {
    match (resources.cpu_usage_percent, resources.memory_usage_percent) {
        (Some(cpu), Some(memory)) if cpu > 90 && cpu <= 100 && memory > 90 && memory <= 100 => {
            current.saturating_add(1)
        }
        _ => 0,
    }
}

pub(crate) fn adjusted_cpu_pulse_threshold(current: u8, delta: i8) -> u8 {
    (i16::from(current.min(100)) + i16::from(delta)).clamp(0, 100) as u8
}

pub(crate) fn adjusted_project_agent_concurrency(current: u8, delta: i8) -> u8 {
    (i16::from(current) + i16::from(delta)).clamp(
        i16::from(loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY),
        i16::from(loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY),
    ) as u8
}

/// Applies a minute delta to the queued-run timeout, clamped to the range the
/// worker accepts.
pub(crate) fn adjusted_run_admission_timeout_secs(current: u32, delta_minutes: i8) -> u32 {
    let next = i64::from(current) + i64::from(delta_minutes) * 60;
    next.clamp(
        i64::from(loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS),
        i64::from(loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS),
    ) as u32
}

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

pub(crate) fn assigned_node_id(
    session_node_ids: &BTreeMap<AgentSessionId, String>,
    session_id: AgentSessionId,
) -> Result<&str, LoomError> {
    session_node_ids
        .get(&session_id)
        .map(String::as_str)
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::NotFound,
                format!("session {session_id} has no assigned worker node"),
                false,
            )
        })
}

/// Resolve legacy raw IDs only when exactly one provider offers the model.
/// Explicit provider selections never fall back to another provider.
pub(crate) fn resolve_model_choice(models: &[ModelId], model: &ModelId) -> Option<ModelId> {
    if models.contains(model) {
        return Some(model.clone());
    }
    if model.provider_model().is_some() {
        return None;
    }
    let mut matches = models.iter().filter(|candidate| {
        candidate
            .provider_model()
            .is_some_and(|(_, raw)| raw == *model)
    });
    let first = matches.next()?;
    matches.next().is_none().then(|| first.clone())
}

/// Preserve unavailable explicit selections and ambiguous legacy IDs so they
/// cannot silently switch providers. Only an absent legacy default may reset.
pub(crate) fn preferred_model_choice(models: &[ModelId], model: &ModelId) -> ModelId {
    resolve_model_choice(models, model).unwrap_or_else(|| {
        if model.provider_model().is_some()
            || models.iter().any(|candidate| {
                candidate
                    .provider_model()
                    .is_some_and(|(_, raw)| raw == *model)
            })
        {
            model.clone()
        } else {
            models.first().cloned().unwrap_or_else(|| model.clone())
        }
    })
}

pub(crate) fn validate_model_for_node(
    node_model_catalogs: &BTreeMap<String, Vec<ModelId>>,
    node_id: &str,
    model: &ModelId,
) -> Result<(), String> {
    let Some(models) = node_model_catalogs.get(node_id) else {
        return Err("model availability has not been checked".to_owned());
    };
    if resolve_model_choice(models, model).is_some() {
        Ok(())
    } else {
        Err(format!(
            "model '{}' is not configured or is ambiguous; select a provider",
            model.as_str()
        ))
    }
}

/// The human-readable provider label for `model`.
pub(crate) fn model_provider_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider = provider_names.and_then(|names| names.get(model));
    if let Some((provider_id, _)) = model.provider_model() {
        provider
            .cloned()
            .unwrap_or_else(|| crate::connection::provider_name_for_id(provider_id.as_str()))
    } else {
        provider.cloned().unwrap_or_else(|| "Provider".to_owned())
    }
}

/// The short model name shown in compact surfaces like the prompt composer,
/// stripping redundant provider/harness prefixes (e.g. `antigravity:`,
/// `claude-code:`, `github-copilot/`, `openai/`) that are only needed while
/// choosing a provider in the dropdown.
pub(crate) fn model_short_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider_model = model.provider_model();
    let provider_id = provider_model
        .as_ref()
        .map(|(provider, _)| provider.as_str().to_owned());
    let raw_owned = provider_model
        .map(|(_, raw)| raw.as_str().to_owned())
        .unwrap_or_else(|| model.as_str().to_owned());
    let mut raw = raw_owned.trim();
    if let Some(pid) = provider_id.as_deref() {
        let colon_prefix = format!("{pid}:");
        if let Some(rest) = raw.strip_prefix(&colon_prefix) {
            raw = rest.trim();
        }
    }
    if let Some(rest) = raw.strip_prefix("antigravity:") {
        if rest.trim() == "default" || rest.trim().is_empty() {
            return "Antigravity (default)".to_owned();
        }
        return rest.trim().to_owned();
    }
    if let Some(rest) = raw.strip_prefix("claude-code:") {
        if rest.trim() == "default" || rest.trim().is_empty() {
            return "Claude Code (default)".to_owned();
        }
        return rest.trim().to_owned();
    }
    if let Some((_, rest)) = raw.rsplit_once('/')
        && !rest.trim().is_empty()
    {
        raw = rest.trim();
    }
    if raw == "default" || raw.is_empty() {
        return format!("{} (default)", model_provider_label(model, provider_names));
    }
    raw.to_owned()
}

/// Keep the provider visible in both Select options and the selected value.
/// Model IDs remain untouched because they carry provider-specific routing.
pub(crate) fn model_choice_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider = model_provider_label(model, provider_names);
    if let Some((_, raw_model)) = model.provider_model() {
        format!("{provider} · {}", raw_model.as_str())
    } else {
        format!("{provider} · {}", model.as_str())
    }
}

pub(crate) fn model_choice_labels(
    models: &[ModelId],
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> BTreeMap<String, ModelId> {
    models
        .iter()
        .map(|model| (model_choice_label(model, provider_names), model.clone()))
        .collect()
}

/// Opens a URL in a new tab/window. Natively this shells out to the OS's
/// "open" handler; in the browser it's just `window.open`.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn open_external_url(url: &str) -> Result<(), std::io::Error> {
    open::that(url)
}

#[cfg(target_family = "wasm")]
pub(crate) fn open_external_url(url: &str) -> Result<(), std::io::Error> {
    let opened = web_sys::window().and_then(|window| window.open_with_url(url).ok().flatten());
    if opened.is_some() {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "the browser blocked opening a new tab",
        ))
    }
}

/// The canonical repository URL. Every other project link is derived from it
/// so a moved repository only needs one edit.
pub(crate) const LOOM_REPOSITORY_URL: &str = "https://github.com/bearmuckle/loom";

/// One external link row in the About pane. The absolute URL is derived from
/// [`LOOM_REPOSITORY_URL`] plus a relative `path`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AboutLink {
    /// Stable test-support id for the row's "Open" control.
    pub(crate) id: &'static str,
    /// The visible label.
    pub(crate) label: &'static str,
    /// Repository-relative path, empty for the repository root.
    path: &'static str,
}

impl AboutLink {
    /// The absolute URL, derived from [`LOOM_REPOSITORY_URL`].
    pub(crate) fn url(&self) -> String {
        format!("{LOOM_REPOSITORY_URL}{}", self.path)
    }
}

/// The external links shown in the About pane, in display order.
pub(crate) fn about_links() -> [AboutLink; 4] {
    [
        AboutLink {
            id: "about-link-docs",
            label: "Documentation",
            path: "/tree/main/docs",
        },
        AboutLink {
            id: "about-link-source",
            label: "Source",
            path: "",
        },
        AboutLink {
            id: "about-link-releases",
            label: "Releases",
            path: "/releases",
        },
        AboutLink {
            id: "about-link-security",
            label: "Report a security issue",
            path: "/security/advisories/new",
        },
    ]
}

/// Where the client routes requests, derived from the same state the rest of
/// the view uses so the About subtitle never asserts "local" for a remote or
/// demo backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AboutBackend {
    /// Native in-process backend, no network endpoint.
    Local,
    /// Deterministic demo provider.
    Demo,
    /// Native `--remote` WebSocket backend.
    Remote,
    /// Browser client, which always talks to a remote worker.
    Browser,
}

pub(crate) fn about_backend(demo: bool, browser: bool, endpoint: Option<&str>) -> AboutBackend {
    if demo {
        AboutBackend::Demo
    } else if browser {
        AboutBackend::Browser
    } else if endpoint.is_some() {
        AboutBackend::Remote
    } else {
        AboutBackend::Local
    }
}

/// The one-line About subtitle describing where requests are routed.
pub(crate) fn about_backend_label(demo: bool, browser: bool, endpoint: Option<&str>) -> String {
    let target = || {
        endpoint
            .map(endpoint_label)
            .unwrap_or_else(|| "not connected".to_owned())
    };
    match about_backend(demo, browser, endpoint) {
        AboutBackend::Local => "Local · in-process backend".to_owned(),
        AboutBackend::Demo => "Demo · deterministic provider".to_owned(),
        AboutBackend::Remote => format!("Remote · {}", target()),
        AboutBackend::Browser => format!("Browser · {}", target()),
    }
}

/// The endpoint's host and port with the scheme, any userinfo, the path, the
/// query, and the fragment stripped, so credentials or tokens are never shown.
pub(crate) fn endpoint_host(url: &str) -> String {
    let trimmed = url.trim();
    let authority = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        return trimmed.to_owned();
    }
    host.to_owned()
}

/// The endpoint's scheme, host, and port, with userinfo, path, and query
/// removed. This is the form shown in the About subtitle.
pub(crate) fn endpoint_label(url: &str) -> String {
    let trimmed = url.trim();
    let host = endpoint_host(trimmed);
    match trimmed.split_once("://") {
        Some((scheme, _)) if !scheme.is_empty() && !host.is_empty() => {
            format!("{scheme}://{host}")
        }
        _ => host,
    }
}

/// The revision stamped by `build.rs`, or the literal `unknown` when none was
/// available at build time.
pub(crate) fn about_git_revision() -> &'static str {
    option_env!("LOOM_GIT_REVISION").unwrap_or("unknown")
}

/// The release version stamped by `build.rs`, or the crate version when the
/// build did not stamp one. Releases are tagged `v0.8.x` while the workspace
/// version is `0.1.0`, so the stamped value is what a released binary reports.
pub(crate) fn about_build_version() -> &'static str {
    option_env!("LOOM_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The Version row: the crate version, plus the revision when one was stamped.
pub(crate) fn about_version_label(version: &str, revision: &str) -> String {
    let revision = revision.trim();
    if revision.is_empty() || revision == "unknown" {
        version.to_owned()
    } else {
        format!("{version} · {revision}")
    }
}

/// The Platform row: the target OS and architecture, plus the runtime kind.
pub(crate) fn about_platform_label(os: &str, arch: &str, browser: bool) -> String {
    let runtime = if browser { "browser" } else { "native" };
    format!("{os} {arch} · {runtime}")
}

/// The rendered Protocol row: the client and server versions, plus whether
/// they differ.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AboutProtocol {
    pub(crate) text: String,
    pub(crate) mismatch: bool,
}

/// Formats the client and (optionally negotiated) server protocol versions.
pub(crate) fn about_protocol(
    client: ProtocolVersion,
    server: Option<ProtocolVersion>,
) -> AboutProtocol {
    match server {
        Some(server) => AboutProtocol {
            text: format!(
                "client {}.{} · server {}.{}",
                client.major, client.minor, server.major, server.minor
            ),
            mismatch: server != client,
        },
        None => AboutProtocol {
            text: format!("client {}.{} · server unknown", client.major, client.minor),
            mismatch: false,
        },
    }
}

pub(crate) fn format_duration(elapsed_ms: u64) -> String {
    if elapsed_ms < 1_000 {
        format!("{elapsed_ms}ms")
    } else if elapsed_ms < 60_000 {
        format!("{:.1}s", elapsed_ms as f64 / 1_000.0)
    } else {
        format!(
            "{}m {}s",
            elapsed_ms / 60_000,
            (elapsed_ms % 60_000) / 1_000
        )
    }
}

pub(crate) fn run_state_label(state: Option<AgentRunState>) -> &'static str {
    match state {
        None => "Ready",
        Some(AgentRunState::Planning) => "Planning",
        Some(AgentRunState::Executing) => "Working",
        Some(AgentRunState::AwaitingApproval) => "Needs approval",
        Some(AgentRunState::Paused) => "Paused",
        Some(AgentRunState::NeedsInput) => "Needs your input",
        Some(AgentRunState::Evaluating) => "Reviewing",
        Some(AgentRunState::Completed) => "Complete",
        Some(AgentRunState::Failed) => "Something went wrong",
        Some(AgentRunState::Cancelled) => "Cancelled",
    }
}

/// The longest failure reason shown in the run status row. The row is one line,
/// so a longer reason is cut off instead of wrapping it.
pub(crate) const MAX_RUN_FAILURE_REASON_CHARS: usize = 200;

/// Appended to a failure reason that was cut off at
/// [`MAX_RUN_FAILURE_REASON_CHARS`].
const RUN_FAILURE_REASON_ELLIPSIS: char = '…';

/// The reason a failed run recorded, as the status row can show it.
///
/// Returns `None` when the summary is absent, is not a failure summary, or has
/// no reason after the prefix. The reason is collapsed onto a single line and
/// bounded, because it shares a line with the run state label.
pub(crate) fn run_failure_reason(summary: Option<&str>) -> Option<String> {
    let reason = summary?.strip_prefix(loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX)?;
    let normalized = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    let mut reason = normalized
        .chars()
        .take(MAX_RUN_FAILURE_REASON_CHARS)
        .collect::<String>();
    if normalized.chars().count() > MAX_RUN_FAILURE_REASON_CHARS {
        reason.push(RUN_FAILURE_REASON_ELLIPSIS);
    }
    Some(reason)
}

/// Appended to an approval-settings status text when the backend reports that
/// the change only reaches the next run while a run is executing.
const APPROVAL_POLICY_NEXT_RUN_NOTE: &str =
    " · the change applies from the next run; the running run keeps the policy it started with";

/// The status text a session approval-settings change reports.
///
/// The backend decides which steps a change reaches and reports it as
/// `applies_from`: a run evaluates the approval policy it pinned when it was
/// created, so a change made while a run executes is stored for the session and
/// reaches the next run. The note therefore comes from the reported scope rather
/// than from local state; `run_is_active` only decides whether a note is needed
/// at all, so a change with no run executing keeps the plain wording.
pub(crate) fn approval_policy_status_text(
    base: &str,
    applies_from: loom_protocol::ApprovalPolicyApplyScope,
    run_is_active: bool,
) -> String {
    if run_is_active && applies_from == loom_protocol::ApprovalPolicyApplyScope::NextRun {
        format!("{base}{APPROVAL_POLICY_NEXT_RUN_NOTE}")
    } else {
        base.to_owned()
    }
}

pub(crate) fn change_kind_label(kind: loom_protocol::WorkspaceChangeKind) -> &'static str {
    match kind {
        loom_protocol::WorkspaceChangeKind::Created => "New",
        loom_protocol::WorkspaceChangeKind::Deleted => "Removed",
        loom_protocol::WorkspaceChangeKind::Modified => "Updated",
    }
}

pub(crate) fn belongs_to_repository(path: &str, repositories: &[SessionRepository]) -> bool {
    repositories.iter().any(|repository| {
        path == repository.path || path.starts_with(&format!("{}/", repository.path))
    })
}

/// A readable, filesystem-safe mount path for an attached source, so workspace
/// listings show `sources/my-repo/...` instead of an opaque id. A numeric
/// suffix is added when the name is already mounted.
pub(crate) fn source_mount_path(prefix: &str, source: &str, existing: &[String]) -> String {
    let name = source
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(".git");
    let mut slug = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(['-', '.'])
        .to_ascii_lowercase();
    if slug.is_empty() {
        slug = "source".to_owned();
    }
    let base = format!("{prefix}/{slug}");
    if !existing.iter().any(|path| path == &base) {
        return base;
    }
    let mut counter = 2;
    loop {
        let candidate = format!("{base}-{counter}");
        if !existing.iter().any(|path| path == &candidate) {
            return candidate;
        }
        counter += 1;
    }
}

pub(crate) fn tool_element_id(index: usize, part_index: usize) -> u64 {
    ((index as u64) << 32) | part_index as u64
}

/// The element id of one choice of a question, kept clear of the id the question
/// itself and its other parts carry so each choice is its own target.
pub(crate) fn question_choice_id(index: usize, part_index: usize, choice_index: usize) -> u64 {
    ((index as u64) << 48) | ((part_index as u64) << 16) | choice_index as u64
}

pub(crate) fn reasoning_preview(text: &str) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut preview = normalized.chars().take(96).collect::<String>();
    if normalized.chars().count() > 96 {
        preview.push('…');
    }
    preview
}

pub(crate) fn streaming_caret(index: usize) -> gpui_kit::AnyElement {
    div()
        .w(px(9.))
        .h(px(16.))
        .rounded_sm()
        .bg(theme::accent())
        .with_animation(
            ("assistant-streaming", index),
            Animation::new(Duration::from_millis(900))
                .repeat_synced()
                .with_max_fps(12.),
            |element, progress| element.opacity(0.2 + 0.8 * (1. - progress)),
        )
        .into_any()
}

pub(crate) fn assistant_turn_matches(
    timeline: &[TimelineItem],
    predicate: impl Fn(&AssistantPart) -> bool,
) -> bool {
    timeline.iter().any(
        |item| matches!(item, TimelineItem::Assistant(turn) if turn.parts.iter().any(&predicate)),
    )
}

pub(crate) fn render_timeline_text(
    id: String,
    text: String,
    color: gpui_kit::Rgba,
) -> gpui_kit::AnyElement {
    render_timeline_text_at(id, text, color, CONVERSATION_FONT_SIZE)
}

/// Transcript text at a given size in pixels.
pub(crate) fn render_timeline_text_at(
    id: String,
    text: String,
    color: gpui_kit::Rgba,
    size: f32,
) -> gpui_kit::AnyElement {
    let has_markdown = text.lines().any(|line| {
        let line = line.trim_start();
        (line.starts_with('#')
            && line
                .strip_prefix('#')
                .is_some_and(|rest| rest.trim_start_matches('#').starts_with(' ')))
            || line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line.starts_with("> ")
            || line.starts_with("```")
            || line.starts_with("~~~")
            || line.starts_with("1. ")
    }) || text.contains("**")
        || text.contains("__")
        || text.contains('`')
        || text.contains("~~")
        || text.contains("![")
        || text.contains("](");

    if !has_markdown {
        // TextView owns the copy/select-all key handlers as well as the
        // selection participant. SelectableText alone only paints and tracks
        // the selection; it does not install clipboard actions.
        TextView::markdown(id, text)
            .selectable(true)
            .w_full()
            .text_size(gpui_kit::rems(size / BASE_FONT_SIZE))
            .text_color(color)
            .into_any()
    } else {
        TextView::markdown(id, text)
            .style(
                gpui_kit::component::text::TextViewStyle::default().inline_code(HighlightStyle {
                    background_color: Some(theme::control().alpha(0.).into()),
                    ..Default::default()
                }),
            )
            .selectable(true)
            .w_full()
            .text_size(gpui_kit::rems(size / BASE_FONT_SIZE))
            .text_color(color)
            .into_any()
    }
}

/// Whether text contains block-level Markdown whose intrinsic width collapses
/// inside a content-sized container (lists, fenced code, tables). A list body
/// uses `flex_1`, which contributes nothing to a parent's max-content width, so
/// a right-aligned chat bubble sized to its content shrinks to the item marker
/// and character-wraps. Callers give such a container a definite width.
// Nothing calls it since the transcript dropped its chat bubbles; kept with its
// tests until a content-sized container needs it again.
#[allow(dead_code)]
pub(crate) fn has_block_markdown(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line.starts_with("```")
            || line.starts_with("~~~")
            || line.starts_with('|')
            || ordered_list_marker(line)
    })
}

#[allow(dead_code)]
fn ordered_list_marker(line: &str) -> bool {
    let digits = line
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    digits > 0 && (line[digits..].starts_with(". ") || line[digits..].starts_with(") "))
}

/// A monospace code block with a line-number gutter and horizontal scrolling.
pub(crate) fn render_code_block(
    id: impl Into<gpui_kit::ElementId>,
    code: &str,
    language: Language,
    numbered: bool,
) -> gpui_kit::AnyElement {
    let spans = syntax::highlight(code, language);
    let mut lines = code.split('\n').collect::<Vec<_>>();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    let mut column = div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .font_family(mono_font())
        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
        .overflow_x_scroll();
    let mut offset = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let line_start = offset;
        let line_end = line_start + line.len();
        let highlights = syntax::line_highlights(&spans, line_start..line_end);
        let mut row = div().flex().flex_row().items_start().whitespace_nowrap();
        if numbered {
            row = row.child(
                div()
                    .w(px(34.))
                    .flex_shrink_0()
                    .pr_2()
                    .text_right()
                    .text_color(theme::muted())
                    .child(format!("{}", index + 1)),
            );
        }
        column =
            column.child(row.child(StyledText::new(line.to_string()).with_highlights(highlights)));
        offset = line_end + 1;
    }
    column.into_any()
}

/// A diff rendered as colored, monospace lines.
pub(crate) fn render_patch_block(
    id: impl Into<gpui_kit::ElementId>,
    patch: &str,
) -> gpui_kit::AnyElement {
    let mut column = div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .font_family(mono_font())
        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
        .overflow_x_scroll();
    for line in patch.split('\n') {
        let (background, foreground) = syntax::diff_line_style(syntax::classify_diff_line(line));
        column = column.child(
            div()
                .px_1()
                .whitespace_nowrap()
                .when_some(background, |element, background| element.bg(background))
                .text_color(foreground)
                .child(line.to_string()),
        );
    }
    column.into_any()
}

/// Picks a language for a tool result from its name and argument hint.
pub(crate) fn tool_output_language(part: &ToolPart) -> Language {
    match part.name.as_str() {
        "run_command" => Language::Bash,
        "glob" | "search_text" | "web_search" => Language::Text,
        _ => {
            let hint = part.detail.as_deref().unwrap_or(&part.title);
            let language = Language::from_path(hint);
            if language == Language::Text {
                Language::from_hint(&part.name)
            } else {
                language
            }
        }
    }
}

/// The chevron for a collapsible row: pointing down when expanded and right
/// when collapsed.
///
/// Drawn as an SVG icon rather than the Unicode down-arrowhead/angle glyphs
/// those rows used to show. The browser build has no system font fallback for
/// geometric symbols, and the bundled faces do not cover the down-arrowhead,
/// so the browser client rendered it blank.
pub(crate) fn disclosure_chevron(expanded: bool, color: Rgba) -> Icon {
    Icon::new(if expanded {
        AssetIconName::ChevronDown
    } else {
        AssetIconName::ChevronRight
    })
    .size_3()
    .flex_shrink_0()
    .text_color(color)
}

/// The icon shown for a tool, by tool name.
pub(crate) fn tool_icon(name: &str) -> AssetIconName {
    match name {
        "read_file" => AssetIconName::FileText,
        "write_file" | "apply_patch" => AssetIconName::Pencil,
        "list_files" => AssetIconName::FolderOpen,
        "glob" => AssetIconName::FolderOpen,
        "search_text" => AssetIconName::Search,
        "github_list_pull_requests" => AssetIconName::List,
        "github_get_pull_request" => AssetIconName::GitBranch,
        "github_create_pull_request" => AssetIconName::GitMerge,
        "github_push_branch" => AssetIconName::ArrowUp,
        "github_list_remote_refs" => AssetIconName::List,
        "github_fetch" => AssetIconName::RefreshCw,
        "github_list_issues" => AssetIconName::List,
        "github_get_issue" => AssetIconName::FileText,
        "github_get_comments" => AssetIconName::MessageSquare,
        "github_create_issue" => AssetIconName::List,
        "github_update_issue" => AssetIconName::Pencil,
        "github_comment" => AssetIconName::MessageSquare,
        "github_update_pull_request" => AssetIconName::Pencil,
        "github_mark_pull_request_ready_for_review" => AssetIconName::Check,
        "github_convert_pull_request_to_draft" => AssetIconName::Pencil,
        "github_add_labels" => AssetIconName::List,
        "github_remove_labels" => AssetIconName::List,
        "web_search" => AssetIconName::Globe,
        "run_command" => AssetIconName::SquareTerminal,
        "propose_plan" => AssetIconName::ListChecks,
        "claim_goal_reached" => AssetIconName::Check,
        "delegate_project_task" => AssetIconName::UserPlus,
        "delegate_project_code_task" => AssetIconName::GitBranch,
        "wait_for_project_children" => AssetIconName::Clock,
        "control_project_child" => AssetIconName::Workflow,
        "send_project_agent_message" => AssetIconName::MessageSquare,
        "list_project_message_recipients" => AssetIconName::Users,
        "list_project_children" => AssetIconName::List,
        "review_project_child" => AssetIconName::Eye,
        "integrate_project_child" => AssetIconName::GitMerge,
        _ => AssetIconName::Wrench,
    }
}

/// The summary title for a collapsed group of same-kind tool calls.
pub(crate) fn tool_group_label(name: &str, count: usize) -> String {
    match name {
        "read_file" => format!("Read {count} files"),
        "write_file" | "apply_patch" => format!("Edited {count} files"),
        "list_files" => format!("Listed {count} directories"),
        "glob" => format!("Matched {count} globs"),
        "search_text" => format!("Searched {count} times"),
        "github_list_pull_requests" => format!("Listed pull requests {count} times"),
        "github_get_pull_request" => format!("Read {count} pull requests"),
        "github_create_pull_request" => format!("Opened {count} pull requests"),
        "github_push_branch" => format!("Pushed {count} branches"),
        "github_list_remote_refs" => format!("Listed remote refs {count} times"),
        "github_fetch" => format!("Refreshed origin {count} times"),
        "github_list_issues" => format!("Listed issues {count} times"),
        "github_get_issue" => format!("Read {count} issues"),
        "github_get_comments" => format!("Read comments {count} times"),
        "github_create_issue" => format!("Opened {count} issues"),
        "github_update_issue" => format!("Updated {count} issues"),
        "github_comment" => format!("Commented {count} times"),
        "github_update_pull_request" => format!("Updated {count} pull requests"),
        "github_mark_pull_request_ready_for_review" => {
            format!("Marked {count} pull requests ready")
        }
        "github_convert_pull_request_to_draft" => {
            format!("Converted {count} pull requests to draft")
        }
        "github_add_labels" => format!("Labeled {count} times"),
        "github_remove_labels" => format!("Unlabeled {count} times"),
        "run_command" => format!("Ran {count} commands"),
        "web_search" => format!("Searched the web {count} times"),
        "propose_plan" => format!("Proposed {count} plans"),
        "claim_goal_reached" => format!("Claimed the goal {count} times"),
        "ask_user" => format!("Asked the user {count} times"),
        "decide" => format!("Asked Jev {count} times"),
        "delegate_project_task" => format!("Delegated {count} sub-agents"),
        "delegate_project_code_task" => format!("Delegated {count} code sub-agents"),
        "wait_for_project_children" => format!("Waited on sub-agents {count} times"),
        "control_project_child" => format!("Controlled sub-agents {count} times"),
        "send_project_agent_message" => format!("Messaged sub-agents {count} times"),
        "list_project_message_recipients" => {
            format!("Listed message recipients {count} times")
        }
        "list_project_children" => format!("Listed sub-agents {count} times"),
        "review_project_child" => format!("Reviewed {count} sub-agents"),
        "integrate_project_child" => format!("Integrated {count} sub-agents"),
        other => format!("{other} × {count}"),
    }
}

/// A compact noun for one tool type, used by the transcript's usage summary.
pub(crate) fn tool_usage_label(name: &str) -> &str {
    match name {
        "read_file" => "Read",
        "write_file" | "apply_patch" => "Edit",
        "list_files" => "List",
        "glob" => "Glob",
        "search_text" => "Search",
        "github_list_pull_requests" => "List PRs",
        "github_get_pull_request" => "Read PR",
        "github_create_pull_request" => "Open PR",
        "github_push_branch" => "Push",
        "github_list_remote_refs" => "Read refs",
        "github_fetch" => "Fetch",
        "github_list_issues" => "List issues",
        "github_get_issue" => "Read issue",
        "github_get_comments" => "Read comments",
        "github_create_issue" => "Open issue",
        "github_update_issue" => "Update issue",
        "github_comment" => "Comment",
        "github_update_pull_request" => "Update PR",
        "github_mark_pull_request_ready_for_review" => "Ready PR",
        "github_convert_pull_request_to_draft" => "Draft PR",
        "github_add_labels" => "Label",
        "github_remove_labels" => "Unlabel",
        "run_command" => "Run",
        "web_search" => "Web search",
        "propose_plan" => "Plan",
        "claim_goal_reached" => "Goal",
        "ask_user" => "Ask",
        "decide" => "Jev",
        "delegate_project_task" => "Delegate",
        "delegate_project_code_task" => "Delegate code",
        "wait_for_project_children" => "Wait",
        "control_project_child" => "Control",
        "send_project_agent_message" => "Message",
        "list_project_message_recipients" => "List recipients",
        "list_project_children" => "List agents",
        "review_project_child" => "Review",
        "integrate_project_child" => "Integrate",
        other => other,
    }
}

/// Summarizes a run of tool calls by type and invocation count, keeping the
/// order in which each type first appears. The transcript shows this as the
/// single collapsed line above the detailed tool presentation.
pub(crate) fn tool_usage_summary(tools: &[&ToolPart]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for tool in tools {
        let name = tool.name.as_str();
        if let Some(entry) = counts.iter_mut().find(|(existing, _)| *existing == name) {
            entry.1 += 1;
        } else {
            counts.push((name, 1));
        }
    }
    counts
        .into_iter()
        .map(|(name, count)| format!("{} ×{count}", tool_usage_label(name)))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The aggregate status for a collapsed group of tool calls. Active work and
/// pending calls keep the group from reading as done until every call has
/// settled. At that point a failure only dominates when nothing succeeded: a
/// response that recovered from a failed call reads as done, with the failures
/// called out by `tool_failure_count` instead of condemning the whole run. A
/// policy denial settles the group the same way: it is the outcome only when
/// nothing succeeded, and otherwise it is reported as a denial note.
pub(crate) fn tool_group_status(tools: &[&ToolPart]) -> ToolPartStatus {
    let has = |status| tools.iter().any(|tool| tool.status == status);
    let active = tools.iter().any(|tool| {
        matches!(
            tool.status,
            ToolPartStatus::Running
                | ToolPartStatus::AwaitingApproval
                | ToolPartStatus::AwaitingInput
        )
    });
    if active {
        ToolPartStatus::Running
    } else if has(ToolPartStatus::Queued) {
        ToolPartStatus::Queued
    } else if has(ToolPartStatus::Failed) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Failed
    } else if has(ToolPartStatus::Denied) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Denied
    } else if has(ToolPartStatus::Cancelled) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Cancelled
    } else {
        ToolPartStatus::Completed
    }
}

/// How many calls in a run failed. Paired with an aggregate status of `Completed`
/// this keeps individual failures visible without reading the run as failed.
pub(crate) fn tool_failure_count(tools: &[&ToolPart]) -> usize {
    tools
        .iter()
        .filter(|tool| tool.status == ToolPartStatus::Failed)
        .count()
}

/// How many calls in a run the workspace policy denied. A denial is a decision,
/// not a failure, so it is counted separately and never reported as a failure.
pub(crate) fn tool_denial_count(tools: &[&ToolPart]) -> usize {
    tools
        .iter()
        .filter(|tool| tool.status == ToolPartStatus::Denied)
        .count()
}

/// The notes a collapsed run's aggregate status does not already report: how
/// many calls failed and how many the policy denied. A run that recovered still
/// says what happened to the calls that did not succeed.
pub(crate) fn tool_outcome_notes(
    tools: &[&ToolPart],
    status: ToolPartStatus,
) -> Vec<(ToolPartStatus, String)> {
    let mut notes = Vec::new();
    let failed = tool_failure_count(tools);
    if failed > 0 && status != ToolPartStatus::Failed {
        notes.push((ToolPartStatus::Failed, format!("{failed} failed")));
    }
    let denied = tool_denial_count(tools);
    if denied > 0 && status != ToolPartStatus::Denied {
        notes.push((ToolPartStatus::Denied, format!("{denied} denied by policy")));
    }
    notes
}

/// Whether a run of tool calls contains one that is blocked on the user. The
/// approval and input controls live inside the individual tool blocks, so a run
/// that contains one must open even though the summary is collapsed by default.
pub(crate) fn tool_needs_attention(tools: &[&ToolPart]) -> bool {
    tools.iter().any(|tool| {
        matches!(
            tool.status,
            ToolPartStatus::AwaitingApproval | ToolPartStatus::AwaitingInput
        )
    })
}

/// The tool calls of one gathered run, in the order they arrived.
pub(crate) fn run_tool_parts(parts: &[AssistantPart]) -> Vec<&ToolPart> {
    parts
        .iter()
        .filter_map(|part| match part {
            AssistantPart::Tool(tool) => Some(tool.as_ref()),
            _ => None,
        })
        .collect()
}

/// Whether a transcript disclosure is open. A choice the user recorded wins
/// over `automatic`, which is the state the output detail level or a running,
/// approval-gated, or input-gated tool would open on its own. Without that
/// precedence the disclosure would spring back open after every click.
pub(crate) fn disclosure_expanded<K: Ord>(
    choices: &BTreeMap<K, bool>,
    key: &K,
    automatic: bool,
) -> bool {
    choices.get(key).copied().unwrap_or(automatic)
}

/// Renders a tool result as a patch when it looks like one, otherwise as code.
pub(crate) fn render_tool_output(
    id: impl Into<gpui_kit::ElementId>,
    part: &ToolPart,
) -> gpui_kit::AnyElement {
    let Some(output) = &part.output else {
        return div().into_any();
    };
    if syntax::looks_like_patch(output) {
        render_patch_block(id, output)
    } else {
        let language = tool_output_language(part);
        let numbered = !matches!(language, Language::Bash | Language::Text);
        render_code_block(id, output, language, numbered)
    }
}

/// The structured arguments shown under a tool block. Returns `None` for the
/// argument shapes that carry no information (`null` or an empty object) so the
/// transcript never renders a bare `null`. Known tools get a readable summary
/// instead of their raw JSON arguments; only unknown/extension tools fall back
/// to serialized JSON.
pub(crate) fn tool_detail(call: &loom_model::ToolCall) -> Option<String> {
    match call.name.as_str() {
        "delegate_project_task" | "delegate_project_code_task" => {
            string_argument(&call.arguments, "intent")
                .map(|intent| bounded_to(intent.trim(), 600))
                .filter(|intent| !intent.is_empty())
        }
        "wait_for_project_children" => {
            let ids = call
                .arguments
                .get("task_ids")
                .and_then(serde_json::Value::as_array)?;
            let joined = ids
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(|id| id.chars().take(8).collect::<String>())
                .collect::<Vec<_>>()
                .join(", ");
            Some(if joined.is_empty() {
                format!("{} child tasks", ids.len())
            } else {
                format!("Waiting on {joined}")
            })
        }
        "send_project_agent_message" => {
            let kind = string_argument(&call.arguments, "kind").unwrap_or_default();
            let body = bounded_to(
                string_argument(&call.arguments, "body")
                    .unwrap_or_default()
                    .trim(),
                600,
            );
            if body.is_empty() {
                None
            } else if kind.is_empty() {
                Some(body)
            } else {
                Some(format!("[{kind}] {body}"))
            }
        }
        "control_project_child"
        | "review_project_child"
        | "integrate_project_child"
        | "list_project_children"
        | "list_project_message_recipients" => None,
        // Core tools summarize their arguments instead of dumping raw JSON, and
        // omit the detail when the title already carries the same information.
        "read_file" => {
            let start = call
                .arguments
                .get("line_start")
                .and_then(serde_json::Value::as_u64);
            let end = call
                .arguments
                .get("line_end")
                .and_then(serde_json::Value::as_u64);
            match (start, end) {
                (Some(start), Some(end)) => Some(format!("Lines {start}–{end}")),
                (Some(start), None) => Some(format!("From line {start}")),
                (None, Some(end)) => Some(format!("Through line {end}")),
                (None, None) => None,
            }
        }
        "list_files" => {
            let mut parts = Vec::new();
            if let Some(glob) = string_argument(&call.arguments, "glob") {
                parts.push(format!("glob {glob}"));
            }
            if let Some(depth) = call
                .arguments
                .get("depth")
                .and_then(serde_json::Value::as_u64)
            {
                parts.push(format!("depth {depth}"));
            }
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        "search_text" => {
            let mut parts = Vec::new();
            if let Some(path) = string_argument(&call.arguments, "path") {
                parts.push(format!("in {path}"));
            }
            if let Some(glob) = string_argument(&call.arguments, "glob") {
                parts.push(format!("glob {glob}"));
            }
            if call
                .arguments
                .get("regex")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                parts.push("regex".to_owned());
            }
            if call
                .arguments
                .get("case_sensitive")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                parts.push("case-sensitive".to_owned());
            }
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        "web_search" => {
            let domains = call
                .arguments
                .get("domains")
                .and_then(serde_json::Value::as_array)
                .map(|domains| {
                    domains
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            (!domains.is_empty()).then(|| format!("Domains: {domains}"))
        }
        "propose_plan" => {
            let steps = call
                .arguments
                .get("steps")
                .and_then(serde_json::Value::as_array)?;
            if steps.is_empty() {
                return None;
            }
            let detail = steps
                .iter()
                .enumerate()
                .map(|(index, step)| {
                    format!("{}. {}", index + 1, step.as_str().unwrap_or_default())
                })
                .collect::<Vec<_>>()
                .join("\n");
            Some(bounded_to(&detail, 600))
        }
        "ask_user" => string_argument(&call.arguments, "prompt")
            .map(|prompt| bounded_to(prompt.trim(), 600))
            .filter(|prompt| !prompt.is_empty()),
        "decide" => decide_display_detail(&call.arguments),
        "claim_goal_reached" => string_argument(&call.arguments, "summary")
            .map(|summary| bounded_to(summary.trim(), 600))
            .filter(|summary| !summary.is_empty()),
        "apply_patch" => {
            let edits = call
                .arguments
                .get("edits")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            (edits > 0).then(|| format!("{edits} edit{}", if edits == 1 { "" } else { "s" }))
        }
        "run_command" => {
            let command = string_argument(&call.arguments, "command")?;
            let args = call
                .arguments
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut detail = command_line(&command, &args);
            if let Some(cwd) = string_argument(&call.arguments, "cwd") {
                detail.push_str(&format!("\nDirectory: {cwd}"));
            }
            Some(detail)
        }
        // These arguments are already summarized in the title.
        "glob"
        | "github_list_pull_requests"
        | "github_get_pull_request"
        | "github_create_pull_request"
        | "github_push_branch"
        | "github_list_remote_refs"
        | "github_fetch"
        | "github_list_issues"
        | "github_get_issue"
        | "github_get_comments"
        | "github_create_issue"
        | "github_update_issue"
        | "github_comment"
        | "github_update_pull_request"
        | "github_mark_pull_request_ready_for_review"
        | "github_convert_pull_request_to_draft"
        | "github_add_labels"
        | "github_remove_labels" => None,
        _ => match &call.arguments {
            serde_json::Value::Null => None,
            serde_json::Value::Object(map) if map.is_empty() => None,
            arguments => Some(bounded_to(
                &serde_json::to_string(arguments).unwrap_or_default(),
                180,
            )),
        },
    }
}

/// The question an `ask_user` call asks, or `None` for any other call. The
/// prompt and its choices are read from the call's own arguments, so the
/// transcript can render the question from the call that asked it.
pub(crate) fn agent_question(call: &loom_model::ToolCall) -> Option<AgentQuestion> {
    if call.name != ASK_USER_TOOL {
        return None;
    }
    let prompt = string_argument(&call.arguments, "prompt")?
        .trim()
        .to_owned();
    if prompt.is_empty() {
        return None;
    }
    Some(AgentQuestion {
        prompt,
        choices: question_choices(&call.arguments),
    })
}

/// The choices a question offers, in the order the call listed them. Blank
/// repeats and choices over the length bound are dropped, and the list stops at
/// the count bound, so a model cannot flood the question with answers no reader
/// could take in.
fn question_choices(arguments: &serde_json::Value) -> Vec<String> {
    let Some(offered) = arguments
        .get("options")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut choices: Vec<String> = Vec::new();
    for offered in offered {
        let Some(choice) = offered
            .as_str()
            .map(str::trim)
            .filter(|choice| !choice.is_empty() && choice.len() <= MAX_QUESTION_CHOICE_BYTES)
        else {
            continue;
        };
        if choices.iter().any(|existing| existing == choice) {
            continue;
        }
        if choices.len() == MAX_QUESTION_CHOICES {
            break;
        }
        choices.push(choice.to_owned());
    }
    choices
}

impl LoomView {
    /// The call an activity recorded for `id`, when the activity is known. A
    /// tool part keeps only what it presents, so the arguments the call ran with
    /// are read back from the activity that recorded them.
    pub(crate) fn recorded_call(&self, id: loom_core::ToolCallId) -> Option<&loom_model::ToolCall> {
        self.activity_records
            .values()
            .find_map(|activity| activity_call(activity).filter(|call| call.id == id))
    }

    /// The question a tool part asks. The call's own arguments are the source,
    /// so the prompt and its choices survive a reload; the part's detail stands
    /// in for the prompt when no activity records the call, which is all a
    /// transcript message rebuilt without its arguments can offer.
    pub(crate) fn question_for(&self, part: &ToolPart) -> Option<AgentQuestion> {
        if let Some(question) = self.recorded_call(part.id).and_then(agent_question) {
            return Some(question);
        }
        Some(AgentQuestion {
            prompt: part.detail.clone()?,
            choices: Vec::new(),
        })
    }
}

/// The question a `decide` call asked, as the expanded block reads it.
///
/// The state the answer was grounded in and every question with its offered
/// options are shown, because the answer is only readable next to the options it
/// chose between. A malformed call with neither has no detail to show.
fn decide_display_detail(arguments: &serde_json::Value) -> Option<String> {
    let state = string_argument(arguments, "state")
        .map(|state| state.trim().to_owned())
        .filter(|state| !state.is_empty());
    let questions = arguments
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .filter_map(|question| {
                    let label = string_argument(question, "instructions")
                        .or_else(|| string_argument(question, "id"))?;
                    let options = question
                        .get("options")
                        .and_then(serde_json::Value::as_array)
                        .map(|options| {
                            options
                                .iter()
                                .filter_map(|option| string_argument(option, "label"))
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default();
                    Some(if options.is_empty() {
                        label
                    } else {
                        format!("{label}: {options}")
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if state.is_none() && questions.is_empty() {
        return None;
    }
    let mut detail = String::new();
    if let Some(state) = state {
        detail.push_str(&format!("State: {state}"));
    }
    for question in questions {
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(&question);
    }
    Some(bounded_to(&detail, 600))
}

/// Rewrites a `decide` result into the answer it carries: the chosen option with
/// Jev's confidence, and the model and tokens the call cost. A failed call or a
/// result that is not a decision document keeps its raw output.
fn decide_display_output(value: &serde_json::Value, raw: &str) -> String {
    let Some(answers) = value.get("answers").and_then(serde_json::Value::as_object) else {
        return raw.to_owned();
    };
    if answers.is_empty() {
        return raw.to_owned();
    }
    let mut lines = answers
        .iter()
        .map(|(question, answer)| {
            let choice = string_field(answer, "choice").unwrap_or_else(|| "-".to_owned());
            match answer.get("confidence").and_then(serde_json::Value::as_f64) {
                Some(confidence) => format!("{question}: {choice} ({confidence:.2})"),
                None => format!("{question}: {choice}"),
            }
        })
        .collect::<Vec<_>>();
    let model = string_field(value, "model").filter(|model| !model.trim().is_empty());
    let usage = value.get("usage");
    let tokens = usage.map(|usage| {
        let count = |field: &str| {
            usage
                .get(field)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        format!(
            "{} in / {} out",
            count("input_tokens"),
            count("output_tokens")
        )
    });
    let mut facts = Vec::new();
    if let Some(model) = model {
        facts.push(format!("Jev {model}"));
    }
    if let Some(tokens) = tokens {
        facts.push(tokens);
    }
    if !facts.is_empty() {
        lines.push(facts.join(" · "));
    }
    lines.join("\n")
}

/// Rewrites a project-agent tool's JSON result into a short human-readable
/// summary. Other tools keep their raw output.
pub(crate) fn humanize_tool_output(name: &str, output: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return output.to_owned();
    };
    match name {
        "decide" => decide_display_output(&value, output),
        "delegate_project_task" | "delegate_project_code_task" => {
            let child =
                string_field(&value, "child_name").unwrap_or_else(|| "sub-agent".to_owned());
            let status = string_field(&value, "status").unwrap_or_else(|| "created".to_owned());
            let mut summary = format!("Created sub-agent \"{child}\" · {status}");
            if let Some(task_id) = string_field(&value, "task_id") {
                let short = task_id.chars().take(8).collect::<String>();
                summary.push_str(&format!("\ntask {short}"));
            }
            summary
        }
        "wait_for_project_children" => {
            let ready = value
                .get("return_ready")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let children = value
                .get("children")
                .and_then(serde_json::Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut summary = if ready {
                "All selected children are return-ready".to_owned()
            } else {
                "Selected children are not ready yet".to_owned()
            };
            summary.push_str(&format!(
                "\n{} child{}:",
                children.len(),
                if children.len() == 1 { "" } else { "ren" }
            ));
            for child in children {
                let name =
                    string_field(child, "child_name").unwrap_or_else(|| "sub-agent".to_owned());
                let status = string_field(child, "status").unwrap_or_else(|| "unknown".to_owned());
                let code = child
                    .get("code_change")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                summary.push_str(&format!(
                    "\n  {name}: {status}{}",
                    if code { " (code)" } else { "" }
                ));
            }
            summary
        }
        "control_project_child" => match string_field(&value, "status") {
            Some(status) => format!("Sub-agent now {status}"),
            None => output.to_owned(),
        },
        "send_project_agent_message" => match value
            .get("project_sequence")
            .and_then(serde_json::Value::as_u64)
        {
            Some(sequence) => format!("Message accepted · #{sequence}"),
            None => output.to_owned(),
        },
        "integrate_project_child" => match string_field(&value, "status") {
            Some(status) => format!("Integrated · {status}"),
            None => output.to_owned(),
        },
        _ => output.to_owned(),
    }
}

/// The detail lines shown under a tool block. A command's own line is already
/// the row title, so only its extra lines (a working directory) remain.
pub(crate) fn tool_display_detail(part: &ToolPart) -> Option<String> {
    let detail = part.detail.as_deref()?;
    if part.name != "run_command" {
        return Some(detail.to_owned());
    }
    let rest = detail.split_once('\n').map_or("", |(_, rest)| rest);
    (!rest.trim().is_empty()).then(|| rest.to_owned())
}

/// Whether expanding a tool block would reveal anything. A block whose result is
/// only the action already shown on the row has nothing to expand, so it offers
/// no disclosure control.
/// Whether a result that exists nowhere else is shown. A failed call's output
/// is shown as well: the row summarizes the reason in a note, so expanding the
/// row has to reach the whole error that note was cut from. A denial's reason
/// is the policy's own statement and is shown by `tool_policy_note` instead of
/// as tool output.
pub(crate) fn tool_shows_output(part: &ToolPart) -> bool {
    part.status != ToolPartStatus::Denied
        && part
            .output
            .as_deref()
            .is_some_and(|output| !output.is_empty())
        && loom_protocol::tool_result_kind(&part.name).keeps_body()
}

/// Whether expanding a tool block would reveal anything. A block whose result is
/// only the action already shown on the row has nothing to expand, so it offers
/// no disclosure control.
pub(crate) fn tool_has_body(part: &ToolPart) -> bool {
    tool_display_detail(part).is_some() || tool_shows_output(part)
}

/// The small badge that marks a `decide` call as Jev in the transcript.
///
/// The component library's badge overlays a dot, a count, or an icon on its
/// child, and what a decide row needs is the model's name as a word, so this is
/// a plain rounded label.
pub(crate) fn jev_badge(id: (&'static str, u64)) -> gpui_kit::AnyElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label("Jev decision model")
        .flex_shrink_0()
        .rounded_full()
        .bg(theme::accent_hover())
        .px_1()
        .text_xs()
        .text_color(theme::accent_foreground())
        .child("Jev")
        .into_any()
}

/// A long command is cut to keep the tool row on one line.
const COMMAND_TITLE_LIMIT: usize = 80;

/// The single-line label shown for a tool block. A search is summarized as the
/// query plus how many hits it found, and a command as the command itself,
/// because the bare action does not say whether anything matched or which
/// program ran.
pub(crate) fn tool_display_title(part: &ToolPart) -> String {
    match part.name.as_str() {
        "search_text" => search_display_title(part),
        "run_command" => command_display_title(part),
        _ => part.title.clone(),
    }
}

fn search_display_title(part: &ToolPart) -> String {
    let Some(query) = search_query(part) else {
        return part.title.clone();
    };
    let Some(output) = part.output.as_deref() else {
        return format!("Search \"{query}\"");
    };
    match search_hit_count(output) {
        0 => format!("Search \"{query}\" · no hits"),
        1 => format!("Search \"{query}\" · 1 hit"),
        hits => format!("Search \"{query}\" · {hits} hits"),
    }
}

/// Shows the command on one line; the full command and working directory stay in
/// the expanded detail.
fn command_display_title(part: &ToolPart) -> String {
    let command = part
        .detail
        .as_deref()
        .and_then(|detail| detail.lines().next())
        .map(str::trim)
        .filter(|command| !command.is_empty());
    match command {
        Some(command) => compact_activity_text(command, COMMAND_TITLE_LIMIT),
        None => part.title.clone(),
    }
}

/// Recovers the search query from a tool block. The title carries it when the
/// call arguments are known; after a restore the query survives in the detail
/// line instead.
fn search_query(part: &ToolPart) -> Option<String> {
    let from_quoted = |text: &str| {
        let rest = text.strip_prefix('"')?;
        let end = rest.find('"')?;
        Some(rest[..end].to_owned())
    };
    if let Some(rest) = part.title.strip_prefix("Search ")
        && let Some(query) = from_quoted(rest)
    {
        return Some(query);
    }
    part.detail.as_deref().and_then(from_quoted)
}

/// Counts the matching lines in a `search_text` result. Matches render as
/// `path:line:content`; context lines use `-` in place of the colons.
pub(crate) fn search_hit_count(output: &str) -> usize {
    output
        .lines()
        .filter(|line| {
            let Some((_path, rest)) = line.split_once(':') else {
                return false;
            };
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            digits > 0 && rest[digits..].starts_with(':')
        })
        .count()
}

pub(crate) fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

pub(crate) fn string_argument(arguments: &serde_json::Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// A short human intent for a tool call, used as the tool block title.
pub(crate) fn tool_title(name: &str, arguments: &serde_json::Value) -> String {
    let path = || string_argument(arguments, "path");
    match name {
        "read_file" => path().map_or_else(|| "Read file".to_owned(), |p| format!("Read {p}")),
        "write_file" => path().map_or_else(|| "Edit file".to_owned(), |p| format!("Edit {p}")),
        "list_files" => path().map_or_else(|| "List files".to_owned(), |p| format!("List {p}")),
        "glob" => {
            let Some(pattern) = string_argument(arguments, "pattern") else {
                return "Find files".to_owned();
            };
            let pattern = compact_activity_text(&pattern, 40);
            string_argument(arguments, "path").map_or_else(
                || format!("Find \"{pattern}\""),
                |path| format!("Find \"{pattern}\" in {path}"),
            )
        }
        "search_text" => string_argument(arguments, "query").map_or_else(
            || "Search text".to_owned(),
            |query| format!("Search \"{}\"", compact_activity_text(&query, 40)),
        ),
        "web_search" => string_argument(arguments, "query").map_or_else(
            || "Web search".to_owned(),
            |query| format!("Web search \"{}\"", compact_activity_text(&query, 40)),
        ),
        "apply_patch" => path().map_or_else(|| "Apply patch".to_owned(), |p| format!("Edit {p}")),
        "run_command" => {
            let Some(command) = string_argument(arguments, "command") else {
                return "Run command".to_owned();
            };
            let args = arguments
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            command_purpose(&command, &args)
        }
        "propose_plan" => "Propose a plan".to_owned(),
        "claim_goal_reached" => "Claim goal reached".to_owned(),
        "ask_user" => "Ask the user".to_owned(),
        // A decide call is Jev, the read-only decision model, so the row names it
        // and quotes what it was asked rather than showing a bare tool name.
        "decide" => match arguments
            .get("questions")
            .and_then(serde_json::Value::as_array)
            .and_then(|questions| questions.first())
            .and_then(|question| {
                string_argument(question, "instructions")
                    .or_else(|| string_argument(question, "id"))
            }) {
            Some(question) => format!("Ask Jev \"{}\"", compact_activity_text(&question, 40)),
            None => "Ask Jev".to_owned(),
        },
        "delegate_project_task" | "delegate_project_code_task" => {
            let code = name == "delegate_project_code_task";
            match string_argument(arguments, "child_name") {
                Some(child) => format!(
                    "Delegate {}sub-agent \"{}\"",
                    if code { "code " } else { "" },
                    compact_activity_text(&child, 40)
                ),
                None => format!("Delegate {}sub-agent", if code { "code " } else { "" }),
            }
        }
        "wait_for_project_children" => {
            let count = arguments
                .get("task_ids")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            match count {
                0 => "Wait for sub-agents".to_owned(),
                1 => "Wait for 1 sub-agent".to_owned(),
                count => format!("Wait for {count} sub-agents"),
            }
        }
        "control_project_child" => match string_argument(arguments, "action").as_deref() {
            Some("continue") => "Continue sub-agent".to_owned(),
            Some("retry_failed_step") => "Retry sub-agent step".to_owned(),
            Some("cancel") => "Cancel sub-agent".to_owned(),
            Some("abandon") => "Abandon sub-agent result".to_owned(),
            _ => "Control sub-agent".to_owned(),
        },
        "send_project_agent_message" => "Message sub-agent".to_owned(),
        "list_project_message_recipients" => "List message recipients".to_owned(),
        "list_project_children" => "List sub-agents".to_owned(),
        "review_project_child" => "Review sub-agent".to_owned(),
        "integrate_project_child" => "Integrate sub-agent".to_owned(),
        "github_list_pull_requests" => string_argument(arguments, "repository").map_or_else(
            || "List pull requests".to_owned(),
            |repository| format!("List pull requests in {repository}"),
        ),
        "github_get_pull_request" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => format!("Read {repository}#{number}"),
                (Some(repository), None) => format!("Read pull request in {repository}"),
                _ => "Read pull request".to_owned(),
            }
        }
        "github_create_pull_request" => match (
            string_argument(arguments, "repository"),
            string_argument(arguments, "head"),
            string_argument(arguments, "base"),
        ) {
            (Some(repository), Some(head), Some(base)) => {
                format!("Open {head} -> {base} in {repository}")
            }
            (Some(repository), _, _) => format!("Open pull request in {repository}"),
            _ => "Open pull request".to_owned(),
        },
        "github_push_branch" => {
            let repository = string_argument(arguments, "repository");
            let branch = string_argument(arguments, "branch");
            let remote_branch = string_argument(arguments, "remote_branch");
            let tag = arguments
                .get("tag")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let delete = arguments
                .get("delete")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let target = branch.as_deref().or(remote_branch.as_deref());
            if delete {
                match (repository, target) {
                    (Some(repository), Some(target)) => {
                        format!("Delete {target} from {repository}")
                    }
                    (Some(repository), None) => format!("Delete remote ref in {repository}"),
                    (None, Some(target)) => format!("Delete {target}"),
                    (None, None) => "Delete remote ref".to_owned(),
                }
            } else if tag {
                match (repository, target) {
                    (Some(repository), Some(tag)) => format!("Push tag {tag} to {repository}"),
                    (Some(repository), None) => format!("Push tag to {repository}"),
                    (None, Some(tag)) => format!("Push tag {tag}"),
                    (None, None) => "Push tag".to_owned(),
                }
            } else {
                match (repository, branch) {
                    (Some(repository), Some(branch)) => match remote_branch {
                        Some(remote) => format!("Push {branch} to {remote} in {repository}"),
                        None => format!("Push {branch} to {repository}"),
                    },
                    (Some(repository), None) => match remote_branch {
                        Some(remote) => format!("Push to {remote} in {repository}"),
                        None => format!("Push branch to {repository}"),
                    },
                    (None, Some(branch)) => match remote_branch {
                        Some(remote) => format!("Push {branch} to {remote}"),
                        None => format!("Push {branch}"),
                    },
                    (None, None) => match remote_branch {
                        Some(remote) => format!("Push to {remote}"),
                        None => "Push branch".to_owned(),
                    },
                }
            }
        }
        "github_list_remote_refs" => {
            let repository = string_argument(arguments, "repository");
            let branch = string_argument(arguments, "branch");
            match (repository, branch) {
                (Some(repository), Some(branch)) => {
                    format!("Read refs of {repository} for {branch}")
                }
                (Some(repository), None) => format!("Read refs of {repository}"),
                (None, Some(branch)) => format!("Read remote refs for {branch}"),
                (None, None) => "Read remote refs".to_owned(),
            }
        }
        "github_fetch" => string_argument(arguments, "repository").map_or_else(
            || "Refresh origin".to_owned(),
            |repository| format!("Refresh origin for {repository}"),
        ),
        "github_list_issues" => string_argument(arguments, "repository").map_or_else(
            || "List issues".to_owned(),
            |repository| format!("List issues in {repository}"),
        ),
        "github_get_issue" => github_number_title(arguments, "Read"),
        "github_get_comments" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Read comments on {repository}#{number}")
                }
                (Some(repository), None) => format!("Read comments in {repository}"),
                _ => "Read comments".to_owned(),
            }
        }
        "github_create_issue" => string_argument(arguments, "repository").map_or_else(
            || "Open issue".to_owned(),
            |repository| format!("Open issue in {repository}"),
        ),
        "github_update_issue" => github_number_title(arguments, "Update"),
        "github_comment" => github_number_title(arguments, "Comment on"),
        "github_update_pull_request" => github_number_title(arguments, "Update"),
        "github_mark_pull_request_ready_for_review" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Mark {repository}#{number} ready for review")
                }
                (Some(repository), None) => format!("Mark pull request in {repository} ready"),
                _ => "Mark pull request ready for review".to_owned(),
            }
        }
        "github_convert_pull_request_to_draft" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Convert {repository}#{number} to draft")
                }
                (Some(repository), None) => {
                    format!("Convert pull request in {repository} to draft")
                }
                _ => "Convert pull request to draft".to_owned(),
            }
        }
        "github_add_labels" => github_number_title(arguments, "Label"),
        "github_remove_labels" => github_number_title(arguments, "Remove labels from"),
        other => other.to_owned(),
    }
}

/// Renders `verb owner/name#number`, degrading gracefully when either field is
/// missing from the arguments.
fn github_number_title(arguments: &serde_json::Value, verb: &str) -> String {
    let repository = string_argument(arguments, "repository");
    let number = arguments.get("number").and_then(serde_json::Value::as_u64);
    match (repository, number) {
        (Some(repository), Some(number)) => format!("{verb} {repository}#{number}"),
        (Some(repository), None) => format!("{verb} {repository}"),
        _ => verb.to_owned(),
    }
}

pub(crate) fn tool_title_for_activity(activity: &AgentActivityRecord) -> String {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => String::new(),
        AgentActivityData::ToolCall { call, .. } => tool_title(&call.name, &call.arguments),
        AgentActivityData::File {
            operation, path, ..
        } => match operation {
            FileActivityOperation::List => path
                .clone()
                .map_or_else(|| "List files".to_owned(), |path| format!("List {path}")),
            FileActivityOperation::Read => path
                .clone()
                .map_or_else(|| "Read file".to_owned(), |path| format!("Read {path}")),
            FileActivityOperation::Write => path
                .clone()
                .map_or_else(|| "Edit file".to_owned(), |path| format!("Edit {path}")),
        },
        AgentActivityData::Search { query, path, .. } => {
            let suffix = path
                .as_deref()
                .map_or_else(String::new, |path| format!(" in {path}"));
            format!("Search \"{}\"{suffix}", compact_activity_text(query, 40))
        }
        AgentActivityData::Command { command, args, .. } => command_purpose(command, args),
    }
}

pub(crate) fn tool_status(status: AgentActivityStatus) -> ToolPartStatus {
    match status {
        AgentActivityStatus::Started => ToolPartStatus::Running,
        AgentActivityStatus::Completed => ToolPartStatus::Completed,
        AgentActivityStatus::Failed => ToolPartStatus::Failed,
        AgentActivityStatus::AwaitingApproval => ToolPartStatus::AwaitingApproval,
        AgentActivityStatus::AwaitingInput => ToolPartStatus::AwaitingInput,
        AgentActivityStatus::Cancelled => ToolPartStatus::Cancelled,
    }
}

pub(crate) fn tool_part_from_call(call: &loom_model::ToolCall, status: ToolPartStatus) -> ToolPart {
    ToolPart {
        id: call.id,
        name: call.name.clone(),
        title: tool_title(&call.name, &call.arguments),
        status,
        detail: tool_detail(call),
        output: None,
        elapsed_ms: None,
        approval_pending: status == ToolPartStatus::AwaitingApproval,
        policy: None,
    }
}

/// The tool block for a policy decision, which the backend journals before it
/// acts on the decision.
///
/// A denial is projected as its own status as soon as the decision arrives, so
/// a refusal the policy made is never presented as a tool that merely failed.
/// A decision the run still has to act on keeps the call's pending status; the
/// start, approval and completion events that follow settle it.
pub(crate) fn tool_part_from_policy(
    call: &loom_model::ToolCall,
    evaluation: &loom_core::PolicyEvaluation,
) -> ToolPart {
    let status = match evaluation.decision {
        loom_core::PolicyDecision::Deny => ToolPartStatus::Denied,
        loom_core::PolicyDecision::Allow | loom_core::PolicyDecision::RequireApproval => {
            ToolPartStatus::Queued
        }
    };
    let mut part = tool_part_from_call(call, status);
    part.policy = Some(evaluation.clone());
    part
}

/// The lowercase name of an action kind, for the policy note a denied call
/// shows next to the reason the policy gave.
pub(crate) const fn action_kind_label(action: loom_core::ActionKind) -> &'static str {
    match action {
        loom_core::ActionKind::Read => "read",
        loom_core::ActionKind::Write => "write",
        loom_core::ActionKind::Command => "command",
        loom_core::ActionKind::Network => "network",
        loom_core::ActionKind::Destructive => "destructive",
    }
}

/// The policy note for a call the policy denied: the action kind that was
/// evaluated and the reason the policy gave. Nothing else records the action
/// kind, and a denial is the decision rather than a failure, so the note is
/// what makes the refusal legible. A call with no denial has no note, which is
/// how a failure without a prior evaluation keeps its plain failed rendition.
pub(crate) fn tool_policy_note(part: &ToolPart) -> Option<String> {
    let policy = part
        .policy
        .as_ref()
        .filter(|policy| policy.decision == loom_core::PolicyDecision::Deny)?;
    let mut note = format!("{} action", action_kind_label(policy.action));
    let reason = policy.reason.trim();
    if !reason.is_empty() {
        note.push_str(" · ");
        note.push_str(reason);
    }
    Some(note)
}

/// The longest failure reason shown in the note under a tool row. The note
/// summarizes an output the row can also expand, so it stays short enough to
/// read at a glance.
pub(crate) const MAX_TOOL_FAILURE_REASON_CHARS: usize = 200;

/// The reason a failed call gave, as the always-visible note under its row can
/// show it.
///
/// A failed row reported only its status label, which left the reason behind
/// the disclosure. The note carries the reason itself, collapsed onto one line
/// because the row it belongs to is one line, and bounded because the expanded
/// row still holds the whole output. `None` when the call did not fail or its
/// result carried no reason, so a failure with nothing to say gains no empty
/// note.
pub(crate) fn tool_failure_reason(part: &ToolPart) -> Option<String> {
    if part.status != ToolPartStatus::Failed {
        return None;
    }
    let collapsed = part
        .output
        .as_deref()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    // Bounding marks a cut with a line of its own, which the one-line note folds
    // back into the text it summarizes.
    let reason = bounded_to(&collapsed, MAX_TOOL_FAILURE_REASON_CHARS);
    Some(reason.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The call an activity records, or `None` for a model turn. Every tool activity
/// shape carries the call it ran, which is what keeps the call's arguments
/// available after a reload.
pub(crate) fn activity_call(activity: &AgentActivityRecord) -> Option<&loom_model::ToolCall> {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => None,
        AgentActivityData::ToolCall { call, .. }
        | AgentActivityData::File { call, .. }
        | AgentActivityData::Search { call, .. }
        | AgentActivityData::Command { call, .. } => Some(call),
    }
}

pub(crate) fn tool_part_from_activity(activity: &AgentActivityRecord) -> Option<ToolPart> {
    let call = activity_call(activity)?;
    let detail = match &activity.data {
        // These activity shapes carry the call, which already summarizes the
        // arguments; the title names the target, so the detail adds whatever the
        // title omits (a line range, a glob, a depth) and nothing more.
        AgentActivityData::ToolCall { .. }
        | AgentActivityData::File { .. }
        | AgentActivityData::Search { .. } => tool_detail(call),
        AgentActivityData::Command {
            command, args, cwd, ..
        } => {
            let mut detail = command_line(command, args);
            if let Some(cwd) = cwd {
                detail.push_str(&format!("\nDirectory: {cwd}"));
            }
            Some(detail)
        }
        AgentActivityData::ModelTurn { .. } => None,
    };
    Some(ToolPart {
        id: call.id,
        name: call.name.clone(),
        title: tool_title_for_activity(activity),
        status: tool_status(activity.status),
        detail,
        output: activity_output(activity)
            .map(|output| bounded(&humanize_tool_output(&call.name, output))),
        elapsed_ms: activity.elapsed_ms,
        approval_pending: activity.status == AgentActivityStatus::AwaitingApproval,
        policy: None,
    })
}

pub(crate) fn activity_output(activity: &AgentActivityRecord) -> Option<&str> {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => None,
        AgentActivityData::ToolCall { result, .. }
        | AgentActivityData::File { result, .. }
        | AgentActivityData::Search { result, .. }
        | AgentActivityData::Command { result, .. } => result
            .as_ref()
            .map(|result| result.output.as_str())
            .filter(|output| !output.is_empty()),
    }
}

pub(crate) fn compact_activity_text(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut label = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

pub(crate) fn command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command.to_owned())
        .chain(args.iter().map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_/.:=".contains(c))
            {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn command_purpose(command: &str, args: &[String]) -> String {
    let executable = command.rsplit(['/', '\\']).next().unwrap_or(command);
    // Shell wrappers are common; use their script to recognize familiar work.
    if matches!(executable, "sh" | "bash" | "zsh")
        && let Some(script) = args
            .windows(2)
            .find_map(|pair| matches!(pair[0].as_str(), "-c" | "-lc").then_some(pair[1].as_str()))
    {
        let mut words = script.split_whitespace();
        if let Some(program) = words.next() {
            return command_purpose(program, &words.map(str::to_owned).collect::<Vec<_>>());
        }
    }
    let action = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str);
    match (executable, action) {
        ("cargo", Some("test" | "llvm-cov")) => "Run tests".to_owned(),
        ("cargo", Some("clippy")) => "Check code quality".to_owned(),
        ("cargo", Some("fmt")) if args.iter().any(|arg| arg == "--check") => {
            "Check formatting".to_owned()
        }
        ("cargo", Some("fmt")) => "Format code".to_owned(),
        ("cargo", Some("build" | "check")) => "Check the build".to_owned(),
        ("npm" | "pnpm" | "yarn", Some("test")) | ("pytest", _) => "Run tests".to_owned(),
        ("git", Some("status" | "diff" | "log" | "show")) => {
            "Inspect repository changes".to_owned()
        }
        ("rg" | "grep" | "find", _) => "Search the workspace".to_owned(),
        ("ls" | "cat" | "sed" | "head" | "tail" | "pwd", _) => "Inspect workspace files".to_owned(),
        _ => {
            let program = if executable.is_empty() {
                "command"
            } else {
                executable
            };
            let detail = action.map_or_else(String::new, |action| format!(" {action}"));
            format!(
                "Run {}",
                compact_activity_text(&format!("{program}{detail}"), 40)
            )
        }
    }
}

pub(crate) fn is_redundant_completion_summary(summary: &str) -> bool {
    summary.starts_with("Completed task:")
}

/// The stage a failed transport belongs to.
///
/// An SSH worker fails while Loom provisions the host or opens the tunnel, not
/// while it opens a WebSocket, so the reason `ssh` gave is reported instead of
/// the WebSocket-oriented wording.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn transport_failure_stage(url: &str) -> WorkerConnectionStage {
    if crate::ssh_worker::is_ssh_url(url) {
        WorkerConnectionStage::SshProvision
    } else {
        WorkerConnectionStage::Transport
    }
}

pub(crate) fn worker_connection_failure_detail(
    stage: WorkerConnectionStage,
    error: &LoomError,
    secret: Option<&str>,
) -> String {
    let lower_message = error.message.to_ascii_lowercase();
    if stage == WorkerConnectionStage::LocalProvision {
        // The installer says which step failed and why; keep that instead of
        // rewriting it as a WebSocket problem.
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Installing a worker on this machine failed: {}",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::SshProvision {
        // `loom-local` already says which step failed, why, and what to do
        // about it; keep that instead of rewriting it as a WebSocket problem.
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "SSH worker setup failed: {}",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::CredentialSave {
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Connected for this session, but could not save reconnect credentials securely: {}. Re-enter the URL and token after restart.",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::BootstrapSave {
        let detail = redact_secret(&error.message, secret.unwrap_or_default());
        return format!(
            "Connected for this session, but the browser could not save its bootstrap connection: {}. The worker must be opened again manually after restart.",
            detail
                .chars()
                .filter(|character| !character.is_control())
                .take(240)
                .collect::<String>()
        );
    }
    if stage == WorkerConnectionStage::CredentialRead {
        return "Could not read this worker's saved credential from the OS credential store. Re-enter its URL and access token.".to_owned();
    }
    if stage == WorkerConnectionStage::InputValidation {
        return "Enter the worker URL, for example ws://127.0.0.1:8765/ws.".to_owned();
    }
    if matches!(
        error.code,
        ErrorCode::AuthenticationFailed
            | ErrorCode::AuthenticationRequired
            | ErrorCode::AuthorizationDenied
    ) {
        return "The worker denied authentication. Check the access token and the worker's authentication configuration.".to_owned();
    }
    if error.code == ErrorCode::RequestCancelled {
        return match stage {
            WorkerConnectionStage::Transport | WorkerConnectionStage::Negotiation => {
                "The worker closed the connection before negotiation completed. Check that it is running, the URL is correct, and the access token is valid."
                    .to_owned()
            }
            _ => "The worker closed the connection before returning status. Check that it is running and reachable, then retry.".to_owned(),
        };
    }
    if stage == WorkerConnectionStage::Transport
        && error.code == ErrorCode::InvalidRequest
        && lower_message.contains("bearer token")
    {
        return "The access token contains unsupported characters. Verify the token value and retry."
            .to_owned();
    }
    if stage == WorkerConnectionStage::Transport && error.code == ErrorCode::InvalidRequest {
        return "Invalid worker URL. Use a ws:// or wss:// WebSocket URL with the worker's WebSocket path.".to_owned();
    }
    if error.code == ErrorCode::DeadlineExceeded
        || lower_message.contains("timed out")
        || lower_message.contains("timeout")
    {
        return "The connection timed out. Check that the worker is reachable and retry."
            .to_owned();
    }
    if lower_message.contains("connection refused")
        || lower_message.contains("actively refused")
        || lower_message.contains("os error 111")
    {
        return "The worker refused the connection. Check that its server is running and the URL and port are correct.".to_owned();
    }
    match stage {
        #[cfg(target_family = "wasm")]
        WorkerConnectionStage::Bootstrap => {
            let detail = redact_secret(&error.message, secret.unwrap_or_default());
            format!(
                "Connected to the worker, but could not open its workspace: {}",
                detail
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(240)
                    .collect::<String>()
            )
        }
        WorkerConnectionStage::Transport => {
            "Could not connect to the worker. Check the WebSocket URL, network access, and firewall, then retry.".to_owned()
        }
        WorkerConnectionStage::Negotiation => format!(
            "The WebSocket opened, but protocol negotiation failed ({}). Update the worker and UI to compatible versions.",
            error.code
        ),
        WorkerConnectionStage::Status => format!(
            "Protocol negotiation succeeded, but the worker status request failed ({}). Check that a compatible Loom worker is running.",
            error.code
        ),
        WorkerConnectionStage::CredentialRead
        | WorkerConnectionStage::InputValidation
        | WorkerConnectionStage::SshProvision
        | WorkerConnectionStage::LocalProvision => unreachable!(),
        WorkerConnectionStage::CredentialSave | WorkerConnectionStage::BootstrapSave => {
            unreachable!()
        }
    }
}

pub(crate) fn connection_placeholder(
    id: u64,
    url: String,
    connection_state: WorkerConnectionState,
    connection_detail: Option<String>,
) -> WorkerNodeEntry {
    WorkerNodeEntry {
        id,
        status: WorkerNodeStatus {
            node_id: url.clone(),
            name: safe_worker_url_label(&url),
            online: false,
            capabilities: CapabilitySet::default(),
            resources: WorkerNodeResources {
                cpu_count: 0,
                cpu_usage_percent: None,
                memory_usage_percent: None,
                memory_total_bytes: None,
                memory_available_bytes: None,
                disk_total_bytes: None,
                disk_available_bytes: None,
            },
        },
        is_local: false,
        remote_startup: false,
        url: Some(url),
        connection: None,
        connection_state,
        connection_detail,
        severe_load_streak: 0,
    }
}

pub(crate) fn transition_worker_connection_to_connecting(
    state: &mut WorkerConnectionState,
    has_connection: bool,
) -> Result<(), &'static str> {
    match (*state, has_connection) {
        (WorkerConnectionState::Connecting, _) => {
            Err("A connection attempt for this worker is already in progress.")
        }
        (WorkerConnectionState::Connected, true) => Err("This worker is already connected."),
        _ => {
            *state = WorkerConnectionState::Connecting;
            Ok(())
        }
    }
}

pub(crate) fn mark_worker_connection_failed(node: &mut WorkerNodeEntry, detail: String) -> bool {
    let cleanup_failed = node
        .connection
        .take()
        .is_some_and(|connection| connection.close().is_err());
    node.status.online = false;
    node.connection_state = WorkerConnectionState::Failed;
    node.connection_detail = Some(detail);
    cleanup_failed
}

pub(crate) fn safe_worker_url_label(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or_default();
    if let Some((scheme, remainder)) = without_query.split_once("://") {
        if let Some((authority, path)) = remainder.split_once('/') {
            let authority = authority.rsplit('@').next().unwrap_or(authority);
            return format!("{scheme}://{authority}/{path}");
        }
        let authority = remainder.rsplit('@').next().unwrap_or(remainder);
        return format!("{scheme}://{authority}");
    }
    without_query
        .rsplit('@')
        .next()
        .unwrap_or(without_query)
        .to_owned()
}

/// Validates a worker URL entered in the first-run setup or Settings -> Workers
/// form. The access token lives in its own masked field, so URLs carrying
/// whitespace or embedded credentials are rejected before any connection row is
/// created.
pub(crate) fn validate_worker_connect_url(url: &str, allow_ssh: bool) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Enter the worker URL, for example ws://127.0.0.1:8765/ws.".to_owned());
    }
    if url.split_whitespace().count() > 1 {
        return Err(
            "Enter only the worker URL here. Enter the access token in its own field.".to_owned(),
        );
    }
    if worker_url_embeds_credential(url) {
        return Err(
            "Do not include credentials in the URL. Enter the access token in its own field."
                .to_owned(),
        );
    }
    if !allow_ssh && is_ssh_worker_url(url) {
        return Err(
            "SSH deployment is only available in the native client. Connect the browser to a \
             ws:// or wss:// worker instead."
                .to_owned(),
        );
    }
    let valid_scheme = url.starts_with("ws://")
        || url.starts_with("wss://")
        || (allow_ssh && is_ssh_worker_url(url));
    if !valid_scheme {
        return Err(if allow_ssh {
            "Invalid worker URL. Use a ws:// or wss:// WebSocket URL, or ssh://user@host."
        } else {
            "Invalid worker URL. Use a ws:// or wss:// WebSocket URL with the worker's WebSocket \
             path."
        }
        .to_owned());
    }
    Ok(())
}

pub(crate) fn worker_url_embeds_credential(url: &str) -> bool {
    let Some((_, remainder)) = url.split_once("://") else {
        return false;
    };
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    // The user in an `ssh://` URL is a login name, not a secret.
    if authority.contains('@') && !url.starts_with("ssh://") {
        return true;
    }
    let Some(query) = url.split_once('?').map(|(_, query)| query) else {
        return false;
    };
    query.split('&').any(|parameter| {
        let key = parameter.split('=').next().unwrap_or_default();
        matches!(
            key.to_ascii_lowercase().as_str(),
            "token"
                | "access_token"
                | "auth"
                | "authorization"
                | "bearer"
                | "key"
                | "api_key"
                | "password"
                | "secret"
                | "client_secret"
        )
    })
}

pub(crate) fn remove_worker_node_entry(
    nodes: &mut Vec<WorkerNodeEntry>,
    id: u64,
) -> Option<WorkerNodeEntry> {
    let index = nodes.iter().position(|node| node.id == id)?;
    if nodes[index].is_local() {
        return None;
    }
    Some(nodes.remove(index))
}

pub(crate) fn update_worker_node_status(
    nodes: &mut [WorkerNodeEntry],
    id: u64,
    mut status: WorkerNodeStatus,
) -> Option<String> {
    let node = nodes.iter_mut().find(|node| node.id == id)?;
    // An omitted list means the one this node already holds.
    if status.capabilities.is_empty() {
        status.capabilities = std::mem::take(&mut node.status.capabilities);
    }
    let recovered = !node.status.online && status.online;
    let message = recovered.then(|| format!("Worker node {} is online", status.name));
    node.status = status;
    message
}

/// The durable key a worker's remembered GitHub identity is stored under.
///
/// The startup connection is named by the endpoint it was reached at; every
/// other worker node is named by its address. A node with neither falls back to
/// its instance id, so it can never alias another worker.
pub(crate) fn worker_entry_identity_key(
    startup_endpoint: Option<&str>,
    node: &WorkerNodeEntry,
) -> String {
    if node.is_local {
        return crate::identity_store::worker_key(startup_endpoint);
    }
    node.url.as_deref().map_or_else(
        || node.status.node_id.clone(),
        |url| crate::identity_store::worker_key(Some(url)),
    )
}

pub(crate) fn initial_worker_nodes(
    local_status: WorkerNodeStatus,
    local_connection: ClientConnection,
    config: &WorkspaceConfig,
    local_url: Option<&str>,
) -> Vec<WorkerNodeEntry> {
    let nodes = vec![WorkerNodeEntry {
        id: ACTIVE_BACKEND_NODE_ENTRY_ID,
        status: local_status,
        is_local: true,
        remote_startup: local_url.is_some_and(endpoint_is_remote),
        url: None,
        connection: Some(local_connection),
        connection_state: WorkerConnectionState::Connected,
        connection_detail: None,
        severe_load_streak: 0,
    }];
    let _ = config;
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;
    use loom_protocol::WorkspaceChangeKind;

    #[test]
    fn a_low_detail_read_asks_for_replies_only() {
        let request = session_events_request(
            AgentSessionId::new(),
            None,
            None,
            OutputDetail::Low.activity_detail(false),
        );
        let ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail, ..
        }) = request.request
        else {
            panic!("expected a session events request");
        };
        assert_eq!(activity_detail, loom_protocol::ActivityDetail::Replies);
    }

    #[test]
    fn source_labels_stay_short_and_name_the_owner() {
        assert_eq!(
            source_context_label("https://github.com/bearmuckle/loom.git"),
            "bearmuckle/loom"
        );
        assert_eq!(
            source_context_label("git@github.com:bearmuckle/loom.git"),
            "bearmuckle/loom"
        );
        assert_eq!(source_context_label("/home/bjorn/src/loom"), "src/loom");
        assert_eq!(source_context_label("/srv/project/"), "srv/project");
        assert_eq!(source_context_label("loom"), "loom");
        assert_eq!(source_context_label("   "), "Unknown source");
    }

    #[test]
    fn relative_time_buckets() {
        let now = 1_000_000_000u64;
        assert_eq!(relative_time(now, now), "just now");
        assert_eq!(relative_time(now - 60_000, now), "1m ago");
        assert_eq!(relative_time(now - 120_000, now), "2m ago");
        assert_eq!(relative_time(now - 3_600_000, now), "1h ago");
        assert_eq!(relative_time(now - 86_400_000, now), "1d ago");
        assert_eq!(relative_time(now - 604_800_000, now), "1w ago");
    }

    #[test]
    fn sizing_and_formatting_helpers() {
        assert_eq!(composer_height("", false), 28.0);
        assert_eq!(composer_height("a\nb", false), 48.0);
        // Both layouts clamp a long draft to their own maximum height.
        assert_eq!(composer_height(&"x\n".repeat(20), false), 168.0);
        assert_eq!(composer_height("", true), 44.0);
        assert_eq!(composer_height("a\nb", true), 64.0);
        assert_eq!(composer_height(&"x\n".repeat(20), true), 184.0);
        assert_eq!(format_bytes(None), "n/a");
        assert_eq!(format_bytes(Some(1024)), "1.0 KiB");
        assert_eq!(format_bytes(Some(1 << 20)), "1.0 MiB");
        assert_eq!(format_bytes(Some(1 << 30)), "1.0 GiB");
        assert_eq!(format_percentage(None), "n/a");
        assert_eq!(format_percentage(Some(50)), "50%");
        assert_eq!(format_percentage(Some(101)), "n/a");
        assert_eq!(format_duration(500), "500ms");
        assert_eq!(format_duration(1_500), "1.5s");
        assert_eq!(format_duration(65_000), "1m 5s");
    }

    #[test]
    fn labels_and_pulse_adjustments() {
        assert_eq!(run_state_label(None), "Ready");
        assert_eq!(run_state_label(Some(AgentRunState::Executing)), "Working");
        assert_eq!(run_state_label(Some(AgentRunState::Completed)), "Complete");
        assert_eq!(change_kind_label(WorkspaceChangeKind::Created), "New");
        assert_eq!(change_kind_label(WorkspaceChangeKind::Deleted), "Removed");
        assert_eq!(change_kind_label(WorkspaceChangeKind::Modified), "Updated");
        assert_eq!(adjusted_cpu_pulse_threshold(50, 100), 100);
        assert_eq!(adjusted_cpu_pulse_threshold(10, -100), 0);
    }

    #[test]
    fn run_queue_timeout_steps_in_minutes_and_clamps() {
        assert_eq!(adjusted_run_admission_timeout_secs(1800, 5), 2100);
        assert_eq!(adjusted_run_admission_timeout_secs(1800, -5), 1500);
        assert_eq!(
            adjusted_run_admission_timeout_secs(loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS, 5),
            loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS
        );
        assert_eq!(
            adjusted_run_admission_timeout_secs(loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS, -5),
            loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS
        );
    }

    #[test]
    fn composer_token_replacement() {
        assert_eq!(replace_command_token("/old rest", "new"), "/new rest");
        assert_eq!(replace_command_token("/old", "new"), "/new ");
        assert_eq!(replace_last_token("hello wo", "world"), "hello world");
        assert_eq!(replace_last_token("", "world"), "world");
    }

    #[test]
    fn tool_helpers() {
        assert_eq!(tool_element_id(1, 2), (1u64 << 32) | 2);
        assert_eq!(tool_group_label("read_file", 3), "Read 3 files");
        assert_eq!(tool_group_label("unknown", 2), "unknown × 2");
        assert_eq!(reasoning_preview("  a   b  "), "a b");
        let long = "x".repeat(120);
        assert!(reasoning_preview(&long).ends_with('…'));
        assert_eq!(compact_activity_text("abcdef", 3), "abc…");
        assert_eq!(compact_activity_text("ab", 3), "ab");
    }

    #[test]
    fn search_hits_are_counted_and_shown_without_expanding() {
        let output =
            "src/lib.rs:12:let needle = 1;\nsrc/lib.rs-13-context\nsrc/main.rs:4:needle()\n";
        assert_eq!(search_hit_count(output), 2);
        // Context lines and content containing colons are not matches.
        assert_eq!(search_hit_count("src/lib.rs-13-let x: u32\n"), 0);
        assert_eq!(search_hit_count(""), 0);

        let part = |title: &str, detail: Option<&str>, output: Option<&str>| ToolPart {
            id: ToolCallId::new(),
            name: "search_text".to_owned(),
            title: title.to_owned(),
            status: ToolPartStatus::Completed,
            detail: detail.map(str::to_owned),
            output: output.map(str::to_owned),
            elapsed_ms: None,
            approval_pending: false,
            policy: None,
        };

        assert_eq!(
            tool_display_title(&part("Search \"needle\"", None, Some(output))),
            "Search \"needle\" · 2 hits"
        );
        // A restored title is generic; the query survives in the detail line.
        assert_eq!(
            tool_display_title(&part("Search text", Some("\"needle\""), Some(output))),
            "Search \"needle\" · 2 hits"
        );
        assert_eq!(
            tool_display_title(&part("Search \"needle\"", None, Some(""))),
            "Search \"needle\" · no hits"
        );
        // Without a result body the query still shows, with no count to invent.
        assert_eq!(
            tool_display_title(&part("Search \"needle\"", None, None)),
            "Search \"needle\""
        );
        // A query-less search has nothing to summarize and keeps its title.
        assert_eq!(
            tool_display_title(&part("Search text", None, None)),
            "Search text"
        );
    }

    #[test]
    fn command_display_is_one_truncated_line() {
        let part = |detail: Option<&str>| ToolPart {
            id: ToolCallId::new(),
            name: "run_command".to_owned(),
            title: "Run tests".to_owned(),
            status: ToolPartStatus::Completed,
            detail: detail.map(str::to_owned),
            output: Some("test result: ok".to_owned()),
            elapsed_ms: None,
            approval_pending: false,
            policy: None,
        };

        assert_eq!(
            tool_display_title(&part(Some("cargo test --workspace\nDirectory: repo"))),
            "cargo test --workspace"
        );
        // Long commands are cut to keep the row on one line.
        let long = format!("mytool {}", "x".repeat(200));
        let title = tool_display_title(&part(Some(&long)));
        assert!(title.ends_with('…'));
        assert_eq!(title.chars().count(), COMMAND_TITLE_LIMIT + 1);
        // Without a command line the human title is the fallback.
        assert_eq!(tool_display_title(&part(None)), "Run tests");
        // The command is the row title, so expansion only adds the rest.
        assert_eq!(
            tool_display_detail(&part(Some("cargo test --workspace\nDirectory: repo"))).as_deref(),
            Some("Directory: repo")
        );
        assert_eq!(tool_display_detail(&part(Some("cargo test"))), None);
        // Other tools keep their detail untouched.
        let read = ToolPart {
            id: ToolCallId::new(),
            name: "read_file".to_owned(),
            title: "Read src/lib.rs".to_owned(),
            status: ToolPartStatus::Completed,
            detail: Some("Lines 10–20".to_owned()),
            output: None,
            elapsed_ms: None,
            approval_pending: false,
            policy: None,
        };
        assert_eq!(tool_display_detail(&read).as_deref(), Some("Lines 10–20"));
    }

    #[test]
    fn only_tools_with_something_to_reveal_offer_a_disclosure() {
        let part =
            |name: &str, status: ToolPartStatus, detail: Option<&str>, output: Option<&str>| {
                ToolPart {
                    id: ToolCallId::new(),
                    name: name.to_owned(),
                    title: "row".to_owned(),
                    status,
                    detail: detail.map(str::to_owned),
                    output: output.map(str::to_owned),
                    elapsed_ms: None,
                    approval_pending: false,
                    policy: None,
                }
            };

        // A successful read hides its output and has no range: nothing to expand.
        assert!(!tool_has_body(&part(
            "read_file",
            ToolPartStatus::Completed,
            None,
            Some("fn main() {}")
        )));
        // A range is worth expanding.
        assert!(tool_has_body(&part(
            "read_file",
            ToolPartStatus::Completed,
            Some("Lines 1–2"),
            Some("fn main() {}")
        )));
        // A workspace-derived result is still not repeated, so a failed read
        // has no body: the reason note under the row carries the error.
        assert!(!tool_has_body(&part(
            "read_file",
            ToolPartStatus::Failed,
            None,
            Some("No such file or directory")
        )));
        // A failed result that exists nowhere else is shown, so the whole error
        // behind the row's reason note can be read.
        assert!(tool_has_body(&part(
            "web_search",
            ToolPartStatus::Failed,
            None,
            Some("request failed")
        )));
        // A command without a working directory is only its own row title.
        assert!(!tool_has_body(&part(
            "run_command",
            ToolPartStatus::Completed,
            Some("cargo test"),
            Some("test result: ok")
        )));
        assert!(tool_has_body(&part(
            "run_command",
            ToolPartStatus::Completed,
            Some("cargo test\nDirectory: repo"),
            Some("test result: ok")
        )));
        // A result that exists nowhere else is always kept.
        assert!(tool_has_body(&part(
            "web_search",
            ToolPartStatus::Completed,
            None,
            Some(r#"{"results":[]}"#)
        )));
        assert!(!tool_has_body(&part(
            "web_search",
            ToolPartStatus::Completed,
            None,
            Some("")
        )));
    }

    #[test]
    fn command_formatting() {
        assert_eq!(command_line("cargo", &["test".to_owned()]), "cargo test");
        assert_eq!(
            command_line("echo", &["hello world".to_owned()]),
            "echo 'hello world'"
        );
        assert_eq!(command_purpose("cargo", &["test".to_owned()]), "Run tests");
        assert_eq!(
            command_purpose("git", &["status".to_owned()]),
            "Inspect repository changes"
        );
        assert_eq!(
            command_purpose("sh", &["-c".to_owned(), "cargo test".to_owned()]),
            "Run tests"
        );
        assert!(command_purpose("mystery", &["sub".to_owned()]).starts_with("Run mystery"));
        assert!(is_redundant_completion_summary("Completed task: x"));
        assert!(!is_redundant_completion_summary("Did x"));
    }

    #[test]
    fn worker_url_safety() {
        assert_eq!(
            safe_worker_url_label("wss://user:pass@host/ws?token=x"),
            "wss://host/ws"
        );
        assert!(worker_url_embeds_credential("wss://user:pass@host/ws"));
        assert!(worker_url_embeds_credential(
            "wss://host/ws?access_token=secret"
        ));
        assert!(!worker_url_embeds_credential("wss://host/ws"));
        assert!(!worker_url_embeds_credential("wss://host/ws?keep=1"));
    }

    #[test]
    fn json_field_extraction() {
        let value = serde_json::json!({ "a": "x", "b": 2 });
        assert_eq!(string_field(&value, "a"), Some("x".to_owned()));
        assert_eq!(string_field(&value, "b"), None);
        assert_eq!(string_argument(&value, "a"), Some("x".to_owned()));
        assert_eq!(string_argument(&value, "missing"), None);
    }
}
