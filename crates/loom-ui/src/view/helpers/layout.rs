use super::*;

#[cfg(test)]
pub(crate) fn responsive_layout(width: Pixels) -> ResponsiveLayout {
    responsive_layout_for_size(width, px(800.), false)
}

/// Computes the responsive layout from the window's full viewport dimensions
/// and active input modality, so phones rotated to landscape keep touch-sized
/// controls even when their width crosses the portrait breakpoint.
pub(crate) fn responsive_layout_for(window: &Window) -> ResponsiveLayout {
    let bounds = window.bounds().size;
    responsive_layout_for_size(bounds.width, bounds.height, window.last_input_was_touch())
}

pub(crate) fn responsive_layout_for_size(
    width: Pixels,
    height: Pixels,
    last_input_was_touch: bool,
) -> ResponsiveLayout {
    let compact_height = height < PHONE_LANDSCAPE_HEIGHT;
    if width < PHONE_LAYOUT_WIDTH {
        ResponsiveLayout {
            phone: true,
            touch: true,
            compact_height,
            // The phone session drawer is the primary navigation surface, so it
            // fills the screen instead of leaving a sliver of the timeline
            // visible behind it.
            sidebar_width: width,
            review_width: width,
        }
    } else if width < COMPACT_LAYOUT_WIDTH {
        ResponsiveLayout {
            phone: false,
            touch: compact_height || last_input_was_touch,
            compact_height,
            sidebar_width: COMPACT_SIDEBAR_WIDTH,
            review_width: (width - COMPACT_SIDEBAR_WIDTH - px(220.))
                .max(px(300.))
                .min(COMPACT_REVIEW_WIDTH),
        }
    } else {
        ResponsiveLayout {
            phone: false,
            touch: compact_height || last_input_was_touch,
            compact_height,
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
        if self.touch {
            PHONE_TOUCH_TARGET
        } else {
            px(24.)
        }
    }

    /// The vertical padding for a navigation list row.
    pub(crate) fn nav_row_padding(self) -> Pixels {
        if self.phone {
            px(16.)
        } else if self.touch {
            px(12.)
        } else {
            px(8.)
        }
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
    /// to the glyph, so the whole square reacts to a tap. Touch layouts (phones
    /// in portrait or landscape, or touch input) use the finger-sized target;
    /// pointer desktop layouts keep a smaller but still touchable square.
    pub(crate) fn pane_action_size(self) -> Pixels {
        if self.touch {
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
        .when(layout.touch, |button| button.large())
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
