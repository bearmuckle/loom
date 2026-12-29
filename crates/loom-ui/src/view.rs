//! The GPUI view: session navigator, run canvas, composer, and review drawer.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::base::{Disableable, Selectable, TextSelectionLayer};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Input as KitInput, InputContentType, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::list::{List, ListDelegate, ListEvent, ListItem, ListState};
use gpui_kit::component::scroll::ScrollableElement;
// Only the browser startup and reconnect card spins, and that card is
// compiled for the browser and for its tests.
#[cfg(any(target_family = "wasm", test))]
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    Icon, IconName, IndexPath, Sizable,
    badge::Badge,
    h_resizable,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    resizable_panel,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    switch::Switch,
    tab::{Tab, TabBar},
    text::TextView,
};
use gpui_kit::{
    Animation, AnimationExt, App, AsyncApp, ClickEvent, ClipboardItem, Context, Element, Entity,
    FocusHandle, Focusable, FontWeight, HighlightStyle, MouseButton, Pixels, Render, Rgba, Role,
    StyledText, Subscription, WeakEntity, Window, WindowAppearance, WindowControlArea, div,
    prelude::*, px,
};
use loom_core::{
    ActivityId, AgentSessionId, AgentSessionSnapshot, AgentSessionState, CapabilitySet, ErrorCode,
    EventSequence, LoomError, ParticipantIdentity, ProtocolVersion, RepositoryId, RunId, Timestamp,
    ToolCallId, UsageSnapshot, WorkspaceId, WorkspaceRecord,
};
#[cfg(not(target_family = "wasm"))]
use loom_model::GITHUB_COPILOT_DEFAULT_MODEL;
use loom_model::{MessageRole, ModelId, ModelMessage, ProviderKind, ProviderSummary, ToolCall};
use loom_protocol::GitHubCopilotLoginStatus;
use loom_protocol::{
    ActivityDetail, AgentActivityData, AgentActivityRecord, AgentActivityStatus, AgentEvent,
    AgentRunSnapshot, AgentRunSnapshotProjection, AgentRunState, CURRENT_PROTOCOL_VERSION,
    ClientRequest, ClonedRepository, ContextRequest, ContextResponse, ControlRequest,
    ControlResponse, EventsRequest, EventsResponse, FileActivityOperation, FilesystemRequest,
    FilesystemResponse, GITHUB_REPOSITORY_QUERY_MIN_CHARS, GitFileStatusKind, GitHubRepository,
    GitRepositoryStatus, MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE, ProjectChildControlAction,
    ProjectRequest, ProjectResponse, ProviderRequest, ProviderResponse, RepositoryRequest,
    RepositoryResponse, RequestEnvelope, ResponseEnvelope, RunRequest, RunResponse, ServerEvent,
    ServerResponse, SessionDirectory, SessionRepository, SessionRequest, SessionResponse,
    TaskRequest, TerminalRequest, ToolResult, UsageRequest, UsageResponse, WorkerNodeResources,
    WorkerNodeStatus, WorkspaceConfig, WorkspaceRequest, WorkspaceResponse,
};
#[cfg(not(target_family = "wasm"))]
#[cfg(not(target_family = "wasm"))]
#[cfg(not(target_family = "wasm"))]
use std::fs;

use crate::{
    MAX_REVIEW_CHANGES, MAX_REVIEW_DIFF,
    connection::{BackendWorker, ClientConnection, ConnectionCleanupGuard},
    preferences::UiPreferences,
    session_reference::{
        ReferenceCandidate, SessionReference, preferred_reference, references_from_messages,
    },
    state::{
        ASK_USER_TOOL, AgentQuestion, AssistantPart, AssistantTurn, DECIDE_TOOL, EvidenceText,
        GitHubLoginKind, GitHubLoginState, InspectorTab, MAX_QUESTION_CHOICE_BYTES,
        MAX_QUESTION_CHOICES, OutputDetail, PlanState, PlanStepStatus, ProjectDeleteDialogState,
        RenameDialogState, ReviewState, SubProjectDialogState, SystemNote, SystemTone, ThemeChoice,
        TimelineItem, ToolPart, ToolPartStatus, UsageState, bounded, bounded_to,
        finish_assistant_turn, push_assistant_evidence, push_assistant_reasoning,
        push_assistant_text, run_state_for_session, run_state_is_active, run_state_is_terminal,
        session_state_for_run, tool_part_status, upsert_tool_part,
    },
    syntax::{self, Language},
    theme::{
        self, BASE_FONT_SIZE, CONVERSATION_FONT_SIZE, ColorRole, WindowCorners as _, change_color,
        mono_font, mono_size,
    },
    view::timeline_scroller::{TimelineScroller, TimelineScrollerState},
};

#[cfg(target_family = "wasm")]
use crate::connection::{
    BrowserConnectFailure, attach_session_repository_async, connect_browser,
    create_session_in_workspace_async, create_workspace_async, current_participant_async,
    list_models_from_backend, list_workspace_sessions_async, list_workspaces_async,
    probe_worker_connection,
};
#[cfg(not(target_family = "wasm"))]
use crate::connection::{
    attach_session_repository, connect_remote, create_session_in_workspace, create_workspace,
    current_participant, list_models_from_backend, list_workspace_sessions, list_workspaces,
    redact_secret, unexpected_response,
};
#[cfg(target_family = "wasm")]
use crate::connection::{redact_secret, unexpected_response};

const COMPACT_LAYOUT_WIDTH: Pixels = px(960.);
const PHONE_LAYOUT_WIDTH: Pixels = px(700.);
const PHONE_LANDSCAPE_HEIGHT: Pixels = px(500.);
const COMPACT_SIDEBAR_WIDTH: Pixels = px(210.);
const FULL_SIDEBAR_WIDTH: Pixels = px(260.);
const COMPACT_REVIEW_WIDTH: Pixels = px(400.);
const FULL_REVIEW_WIDTH: Pixels = px(540.);
const TIMELINE_CONTENT_MAX_WIDTH: Pixels = px(680.);
pub(crate) const DEFAULT_FONT_SCALE_PERCENT: u16 = 100;
pub(crate) const MIN_FONT_SCALE_PERCENT: u16 = 75;
pub(crate) const MAX_FONT_SCALE_PERCENT: u16 = 150;
const FONT_SCALE_STEP_PERCENT: i16 = 5;
/// Consecutive tool calls of the same kind collapse into one summary row once
/// they reach this count.
const TOOL_GROUP_THRESHOLD: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResponsiveLayout {
    phone: bool,
    /// True when touch-sized hit targets should be used: narrow phone width,
    /// short landscape phone height, or active touch input.
    touch: bool,
    /// True when viewport height is short (e.g., phone rotated to landscape).
    compact_height: bool,
    sidebar_width: Pixels,
    review_width: Pixels,
}

/// The kind of inline completion the composer is offering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompletionKind {
    Command,
    File,
    /// A person in the session roster, so `@name` reaches people and is
    /// discoverable while typing.
    Person,
}

/// The active pane in the settings dialog's section navigation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingsSection {
    Agents,
    Transcript,
    Providers,
    Workers,
    Appearance,
    About,
}

const SETTINGS_SECTIONS: [(SettingsSection, &str); 6] = [
    (SettingsSection::Agents, "Agents"),
    (SettingsSection::Transcript, "Transcript"),
    (SettingsSection::Providers, "Providers"),
    (SettingsSection::Workers, "Workers"),
    (SettingsSection::Appearance, "Appearance"),
    (SettingsSection::About, "About"),
];

/// The one surface that covers the conversation, if any.
///
/// At most one of these is shown at a time, and which one is a property of the
/// view's [`CoveringSurface`] value rather than a convention the openers and the
/// renderer have to agree on: each opener sets the value, the renderer draws the
/// surface the value names, and every check for "is this on screen" asks the
/// same value. About and Providers are the settings dialog with another section,
/// so they are this one surface with its section.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CoveringSurface {
    /// The settings dialog, on the section it shows. About and Providers are
    /// this surface; only the section differs.
    Settings(SettingsSection),
    /// The archived-session management surface.
    ArchivedSessions,
    /// The new-project pane, which is also how a source is attached to a
    /// session.
    NewProject,
    /// The GitHub device-login pane.
    GitHubLogin,
    /// The rename dialog.
    Rename,
    /// The dialog that names a new sub project of the project on screen.
    SubProject,
    /// The dialog that moves a project to another worker.
    MigrateProject,
}

impl CoveringSurface {
    /// Every covering surface, so a test can open each one and each pair. The
    /// `id` match beside it is exhaustive, so a new variant has to be named
    /// there and here, and has to satisfy the exclusivity test.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 7] = [
        Self::Settings(SettingsSection::Agents),
        Self::ArchivedSessions,
        Self::NewProject,
        Self::GitHubLogin,
        Self::Rename,
        Self::SubProject,
        Self::MigrateProject,
    ];

    /// The id of the surface's own root element, which is what a render test
    /// looks for to tell which surface is on screen.
    #[cfg(test)]
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Settings(_) => "settings-dialog",
            Self::ArchivedSessions => "archived-sessions-dialog",
            Self::NewProject => "source-dialog-pane",
            Self::GitHubLogin => "github-login-dialog",
            Self::Rename => "rename-dialog",
            Self::SubProject => "sub-project-dialog",
            Self::MigrateProject => "project-migration-dialog",
        }
    }

    /// Whether this surface takes the width the review column would use, so the
    /// column stays out of the way while it is shown.
    pub(crate) fn hides_review_panel(self) -> bool {
        matches!(self, Self::Settings(_) | Self::GitHubLogin)
    }
}

/// The active inline completion in the composer, derived from the text before
/// the cursor. Slash commands and `@` file references share one popup.
#[derive(Clone, Debug)]
struct ComposerCompletion {
    kind: CompletionKind,
    query: String,
    selected: usize,
}

/// One entry in a command surface (slash menu or command palette).
#[derive(Clone, Copy, Debug)]
struct CommandSpec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    shortcut: Option<&'static str>,
}

/// Every command the composer and palette can run.
const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "new",
        title: "New session",
        description: "Start a session from a source",
        shortcut: None,
    },
    CommandSpec {
        name: "repo",
        title: "Add source",
        description: "Attach a repository or folder",
        shortcut: None,
    },
    CommandSpec {
        name: "review",
        title: "Toggle review panel",
        description: "Show the changed files and diffs",
        shortcut: Some("B"),
    },
    CommandSpec {
        name: "stop",
        title: "Stop run",
        description: "Interrupt the active run",
        shortcut: Some("esc"),
    },
    CommandSpec {
        name: "archived",
        title: "Archived sessions",
        description: "Review and delete archived sessions",
        shortcut: None,
    },
    CommandSpec {
        name: "goal",
        title: "Session goal",
        description: "Set, show, or clear the goal the manager owns",
        shortcut: None,
    },
    CommandSpec {
        name: "providers",
        title: "Providers",
        description: "Connect and configure model providers",
        shortcut: None,
    },
    CommandSpec {
        name: "settings",
        title: "Settings",
        description: "Themes, workers, and preferences",
        shortcut: Some(","),
    },
    CommandSpec {
        name: "about",
        title: "About Loom",
        description: "Build version, platform, and project links",
        shortcut: None,
    },
    CommandSpec {
        name: "help",
        title: "Help",
        description: "List the available commands",
        shortcut: None,
    },
];

/// Renders a command shortcut with the platform's primary modifier so the UI
/// does not show the macOS symbol on other operating systems.
pub(crate) fn command_shortcut_label(shortcut: &str) -> String {
    if shortcut == "esc" {
        return "esc".to_owned();
    }
    if cfg!(target_os = "macos") {
        format!("⌘{shortcut}")
    } else {
        format!("Ctrl+{shortcut}")
    }
}

/// The command palette shortcut label for the current platform.
pub(crate) fn command_palette_shortcut_label() -> String {
    if cfg!(target_os = "macos") {
        "⌘⇧P".to_owned()
    } else {
        "Ctrl+Shift+P".to_owned()
    }
}

/// The command palette icon: the macOS command glyph only on macOS, since it is
/// meaningless elsewhere.
pub(crate) fn command_palette_icon() -> AssetIconName {
    if cfg!(target_os = "macos") {
        AssetIconName::Command
    } else {
        AssetIconName::Search
    }
}

#[cfg(not(target_family = "wasm"))]
use crate::connection::{
    list_models, negotiate, set_workspace_config, start_run, worker_node_status, workspace_config,
};
#[cfg(target_family = "wasm")]
use crate::{
    browser::BrowserOptions,
    connection::{
        list_models_async, set_workspace_config_async, worker_node_status_async,
        workspace_config_async,
    },
};
#[cfg(not(target_family = "wasm"))]
use log::info;

use archive::ArchivedSessionsState;
use connectivity::{
    ConnectivityFailure, Reconnecting, classify_connectivity_failure, error_details,
};
use helpers::*;
#[cfg(not(target_family = "wasm"))]
use loom_local::{PeerCredentialStore, RemoteConnectionOptions, UiOptions, prepare_workspace};
use mark::loom_mark;

/// The native remote transport settings implied by the launcher options: the
/// additional CA to trust for `wss://`, and whether plaintext `ws://` beyond
/// loopback was explicitly allowed.
#[cfg(not(target_family = "wasm"))]
fn remote_connection_options(options: &UiOptions) -> RemoteConnectionOptions {
    RemoteConnectionOptions {
        ca_certificate: options.ca.clone(),
        allow_insecure_remote: options.allow_insecure_remote,
    }
}

#[cfg(target_family = "wasm")]
use futures_channel::oneshot;
#[cfg(target_family = "wasm")]
use wasm_bindgen::{JsCast, closure::Closure};

/// One entry in a model picker [`Select`].
///
/// The dropdown renders the short model name on the left and the provider name
/// muted on the right so models stay scannable while selecting. When
/// `compact_trigger` is set (the prompt composer), the closed trigger displays
/// only `short_name` so long provider prefixes never push the model name out of
/// view; `title()` stays the full `"Provider · model"` label for search and
/// assistive technology.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModelSelectItem {
    pub(crate) full_label: String,
    pub(crate) short_name: String,
    pub(crate) provider_name: String,
    pub(crate) compact_trigger: bool,
}

impl gpui_kit::component::select::SelectItem for ModelSelectItem {
    type Value = String;

    fn title(&self) -> gpui_kit::SharedString {
        self.full_label.clone().into()
    }

    fn display_title(&self) -> Option<gpui_kit::AnyElement> {
        if !self.compact_trigger {
            return None;
        }
        Some(
            div()
                .min_w(px(0.))
                .truncate()
                .child(self.short_name.clone())
                .into_any_element(),
        )
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = gpui_kit::component::ActiveTheme::theme(cx).muted_foreground;
        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .child(self.short_name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(self.provider_name.clone()),
            )
    }

    fn render_highlighted(&self, _: &str, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.render(window, cx)
    }

    fn value(&self) -> &Self::Value {
        &self.full_label
    }
}

type ModelSelectState = SelectState<SearchableVec<ModelSelectItem>>;

const ACTIVE_BACKEND_NODE_ENTRY_ID: u64 = 0;

#[cfg(target_family = "wasm")]
async fn browser_delay(duration: Duration) -> Result<(), LoomError> {
    let window = web_sys::window().ok_or_else(|| {
        LoomError::new(
            ErrorCode::Internal,
            "could not schedule a browser timer",
            false,
        )
    })?;
    let (sender, receiver) = oneshot::channel();
    let callback = Closure::once(move || {
        let _ = sender.send(());
    });
    window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            duration.as_millis().min(i32::MAX as u128) as i32,
        )
        .map_err(|_| {
            LoomError::new(
                ErrorCode::Internal,
                "could not schedule a browser timer",
                false,
            )
        })?;
    callback.forget();
    receiver.await.map_err(|_| {
        LoomError::new(
            ErrorCode::Internal,
            "browser timer ended before it completed",
            false,
        )
    })
}

type TranscriptMessage = (u64, u64, ModelMessage);
use session_cache::SessionCache;
use tool_detail::{ToolDetail, load_activity_page};
use transcript_cache::{PageKey, TranscriptPageCache, newest_page_revision};

type TranscriptPage = (Vec<TranscriptMessage>, Option<u64>, bool);

async fn load_transcript_page(
    backend: BackendWorker,
    run_id: RunId,
    before_ordinal: Option<u64>,
    activity_detail: ActivityDetail,
) -> Result<TranscriptPage, LoomError> {
    let response = backend
        .submit(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRunTranscriptPage {
                activity_detail,
                run_id,
                before_ordinal,
                limit: MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE,
            },
        )))
        .wait()
        .await;
    let (messages, next_before, has_older) = match response.result? {
        ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
            run_id: response_run_id,
            messages,
            next_before,
            has_older,
        }) if response_run_id == run_id => (messages, next_before, has_older),
        response => {
            return Err(unexpected_response("run transcript page", response));
        }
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

#[derive(Clone)]
struct WorkerNodeEntry {
    id: u64,
    status: WorkerNodeStatus,
    is_local: bool,
    /// The startup connection reaches a worker on another machine.
    remote_startup: bool,
    url: Option<String>,
    connection: Option<ClientConnection>,
    connection_state: WorkerConnectionState,
    connection_detail: Option<String>,
    severe_load_streak: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkerConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkerConnectionStage {
    #[cfg(target_family = "wasm")]
    Bootstrap,
    InputValidation,
    Transport,
    /// Provisioning the host or opening the tunnel of an `ssh://` worker.
    SshProvision,
    /// Installing or starting a worker on this machine.
    LocalProvision,
    Negotiation,
    Status,
    CredentialRead,
    CredentialSave,
    BootstrapSave,
}

impl WorkerNodeEntry {
    fn is_local(&self) -> bool {
        self.is_local
    }
}

pub(crate) struct LoomView {
    #[cfg(target_family = "wasm")]
    connected: bool,
    #[cfg(target_family = "wasm")]
    browser_demo_mode: bool,
    /// Used for the synchronous bootstrap before the window exists.
    pub(crate) connection: ClientConnection,
    /// The first-run worker setup, when no worker is connected yet.
    #[cfg(not(target_family = "wasm"))]
    setup: Option<crate::worker_setup::WorkerSetup>,
    /// The connection to restore when the worker connection is lost.
    #[cfg(not(target_family = "wasm"))]
    startup: Option<crate::worker_setup::StartupConnection>,
    /// Keeps an in-process test backend alive for the view's lifetime.
    #[cfg(all(test, not(target_family = "wasm")))]
    owned_backend: Option<crate::local_backend::OwnedBackend>,
    /// The negotiated protocol version of the active backend, or `None` when no
    /// negotiation result is retained (for example a disconnected browser view).
    server_protocol_version: Option<ProtocolVersion>,
    /// The active backend's endpoint URL: `Some` for a native `--remote` or a
    /// browser client, `None` for the in-process and demo backends. Only the URL
    /// is stored; the access token is never part of view state.
    backend_endpoint: Option<String>,
    /// TLS and plaintext-opt-in settings applied to every native remote
    /// connection this view opens, including later worker-node reconnects.
    #[cfg(not(target_family = "wasm"))]
    remote_options: RemoteConnectionOptions,
    /// Whether this view is the browser client. A plain field rather than `cfg!`
    /// so the About pane can render and be tested in the browser configuration
    /// on native builds too.
    browser_client: bool,
    /// Used for every request made once the view is interactive.
    pub(crate) backend: BackendWorker,
    /// The startup backend remains the default for workspace requests and new sessions.
    default_backend_node_id: String,
    /// Connections are keyed by the backend's node identity, which is stable for
    /// one worker process only; anything that has to outlive a restart is keyed
    /// by the worker's durable identity instead (see
    /// [`crate::identity_store::worker_key`]).
    node_backends: BTreeMap<String, BackendWorker>,
    /// Last known display names remain available for sessions after node removal.
    node_names: BTreeMap<String, String>,
    /// Sessions stay pinned to the node that created them.
    session_node_ids: BTreeMap<AgentSessionId, String>,
    pub(crate) workspace_id: WorkspaceId,
    workspaces: Vec<WorkspaceRecord>,
    /// Workspaces reported by each worker node. A workspace belongs to exactly
    /// one worker, so the client never shares one across nodes; this is used to
    /// target creation and config at the worker's own workspace.
    node_workspaces: BTreeMap<String, Vec<WorkspaceRecord>>,
    local_directory_sources_available: bool,
    /// Native local worker working directory used to pre-fill the New project
    /// dialog. `None` for remote and browser clients, for the demo workspace,
    /// and when the launch directory was Loom's own state directory.
    local_current_directory: Option<PathBuf>,
    pub(crate) sessions: Vec<AgentSessionSnapshot>,
    project_snapshot: Option<loom_core::ProjectSnapshot>,
    /// Retain known project hierarchies while selection changes to another root.
    project_tree_snapshots: Vec<loom_core::ProjectSnapshot>,
    project_child_review: Option<(
        loom_core::ProjectWorktreeRecord,
        loom_protocol::GitRepositoryStatus,
        loom_protocol::GitDiff,
    )>,
    project_snapshot_stale: bool,
    /// Projects a feed event invalidated, read back one at a time. A set, so a
    /// burst of events for one project leaves one read behind.
    stale_project_snapshots: BTreeSet<loom_core::ProjectId>,
    stale_project_snapshots_refreshing: bool,
    /// At most one active-pane snapshot request, across selection changes.
    project_snapshot_refreshing: Option<AgentSessionId>,
    missing_project_snapshots_refreshing: bool,
    workspace_feed_after_sequence: Option<EventSequence>,
    workspace_feed_epoch: Option<String>,
    workspace_feed_poll_scheduled: bool,
    workspace_feed_poll: lifecycle::poll::PollPace,
    session_poll: lifecycle::poll::PollPace,
    event_push: lifecycle::push::EventPush,
    /// Whether nothing of the window is shown, which stops the recurring polls.
    page_hidden: bool,
    /// The left pane's project list: one row per project, in one scrolling
    /// region shared by every worker section.
    project_list: Option<Entity<ListState<render::sidebar::ProjectListDelegate>>>,
    /// Keeps the list's own selection and confirm events wired to this view.
    project_list_subscription: Option<Subscription>,
    /// The rows, headings, layout, and shared snapshots the list was last
    /// synchronized to.
    project_list_view: Option<render::sidebar::ProjectListView>,
    /// The project row the list was last synchronized to highlight.
    project_list_active: Option<AgentSessionId>,
    /// The main source of each known project, shown as the second line of a
    /// project row: `owner/repository` for a clone, a short path for a folder.
    session_sources: BTreeMap<AgentSessionId, String>,
    /// Sources reported per session while its lookup is in flight, and the set
    /// of sessions already asked about, so a project is only looked up once.
    session_source_lookups: BTreeMap<AgentSessionId, (Option<String>, Option<String>)>,
    /// Serializes background source discovery across render-triggered refreshes.
    session_source_request_in_flight: bool,
    /// Work the client started on a project and the worker has not confirmed
    /// yet, keyed by the project's root session. The row reports it in place of
    /// its source, so a project is listed the moment the worker creates it and
    /// an archive reports progress from the click instead of from the answer.
    session_pending_work: BTreeMap<AgentSessionId, ProjectPendingWork>,
    /// Last session-list error per worker node, so a worker that failed to load
    /// is distinguishable from one that simply has no projects.
    node_session_load_errors: BTreeMap<String, String>,
    pub(crate) active_session: AgentSessionSnapshot,
    pub(crate) active_run: Option<AgentRunSnapshot>,
    pub(crate) active_run_id: Option<RunId>,
    context_inspection: Option<loom_protocol::ContextInspection>,
    pub(crate) model: ModelId,
    pub(crate) default_model: ModelId,
    pub(crate) session_models: BTreeMap<AgentSessionId, ModelId>,
    pub(crate) auto_approve_actions: bool,
    session_auto_approve_actions: BTreeMap<AgentSessionId, bool>,
    /// Whether destructive actions pause for approval in this session. Off by
    /// default, so a destructive action runs automatically unless the user asks
    /// to be prompted.
    pub(crate) ask_before_destructive_actions: bool,
    session_ask_before_destructive_actions: BTreeMap<AgentSessionId, bool>,
    pub(crate) session_task_cache: BTreeMap<AgentSessionId, String>,
    pub(crate) optimistic_messages: Vec<String>,
    /// Directions sent to a run that was busy. The worker holds them until the
    /// agent's next safe step, so they are shown apart from the transcript and
    /// move into it when the agent receives them.
    pub(crate) queued_directions: Vec<crate::view::collaboration::QueuedDirection>,
    /// The queued directions an interrupt was sent for: they go out as one
    /// message once the run has stopped, scoped to the session they came from.
    pub(crate) forced_directions: Option<(AgentSessionId, String)>,
    /// Unsent composer drafts preserved per session so switching sessions
    /// never carries one session's typed direction into another.
    pub(crate) session_composer_drafts: BTreeMap<AgentSessionId, String>,
    /// Pending composer text to synchronize on the next render after switching
    /// sessions.
    pub(crate) sync_composer_draft_on_render: Option<String>,
    pub(crate) sending_message: bool,
    /// The latest operational status or backend error, shown as a dismissible
    /// banner above the composer rather than inside the conversation.
    pub(crate) status_banner: Option<SystemNote>,
    /// The client's single reconnecting state. `Some` while the worker is
    /// unreachable, so repeated connectivity failures update one state instead
    /// of replacing the banner with a series of coded errors.
    reconnecting: Option<Reconnecting>,
    /// Prompts sent while the worker was unreachable, sent once it answers.
    offline_queue: offline::OfflineQueue,
    /// Whether an automatic reconnect attempt is already waiting on its timer,
    /// so the scheduler never stacks two attempts.
    connectivity_attempt_in_flight: bool,
    /// Whether the status banner's raw details are expanded. A connectivity
    /// failure keeps its codes one disclosure away instead of in the headline.
    pub(crate) status_details_open: bool,
    pub(crate) models: Vec<ModelId>,
    default_models: Vec<ModelId>,
    node_model_catalogs: BTreeMap<String, Vec<ModelId>>,
    node_model_provider_names: BTreeMap<String, BTreeMap<ModelId, String>>,
    model_catalog_node_id: Option<String>,
    model_refreshes_in_flight: BTreeSet<String>,
    /// Wall-clock time of the last model-catalog refresh per node that
    /// delivered a catalog. Used to throttle on-demand provider discovery from
    /// the model selection; a failed refresh records nothing, so the next one
    /// retries instead of hiding behind a stale catalog.
    model_catalog_refreshed_at: BTreeMap<String, Timestamp>,
    model_select: Option<Entity<ModelSelectState>>,
    default_model_select: Option<Entity<ModelSelectState>>,
    model_select_subscription: Option<Subscription>,
    default_model_select_subscription: Option<Subscription>,
    model_select_items: Vec<String>,
    default_model_select_items: Vec<String>,
    model_select_value: Option<String>,
    default_model_select_value: Option<String>,
    model_select_choices: BTreeMap<String, ModelId>,
    default_model_select_choices: BTreeMap<String, ModelId>,
    /// The one covering surface on screen, if any. Set by the openers and read
    /// by the renderer, so the settings dialog, the archived-session surface,
    /// the new-project pane, the GitHub login pane, and the rename dialog can
    /// never be shown at the same time.
    covering_surface: Option<CoveringSurface>,
    pub(crate) providers: Vec<ProviderSummary>,
    providers_node_id: Option<String>,
    /// Each non-home worker's own workspace config, loaded when settings are
    /// scoped to it. The worker-side values (agent concurrency, run queue
    /// timeout, auto-archive, automatic titles) are per worker; the home
    /// worker's live in `workspace_config`.
    pub(crate) node_workspace_configs: BTreeMap<String, WorkspaceConfig>,
    provider_api_key_inputs: BTreeMap<loom_model::ProviderId, Entity<InputState>>,
    provider_setup_status: BTreeMap<loom_model::ProviderId, String>,
    /// The form that adds an OpenAI-compatible provider from the Providers
    /// pane, and the status of its last attempt.
    provider_add_form: ProviderAddForm,
    pub(crate) theme_choice: ThemeChoice,
    font_scale_percent: u16,
    /// Whether provider reasoning is shown in the transcript. Off by default.
    /// The setting is never sent to a provider or a backend; it only selects
    /// whether a read asks for reasoning content.
    pub(crate) show_reasoning: bool,
    /// How much agent activity the transcript shows. `Medium` is the default and
    /// matches the transcript without this setting. Like `show_reasoning` it is
    /// a display preference, and it also decides the projection a read asks for,
    /// so a level never downloads content it would not render.
    pub(crate) output_detail: OutputDetail,
    /// Whether the session header links to the session's related issue.
    ///
    /// The reference is derived from the session's own GitHub tool calls; the
    /// preference only decides whether the header shows it, so switching it
    /// off keeps the derived reference.
    pub(crate) show_issue_references: bool,
    /// Whether the session header links to the session's related pull request.
    /// The same client-local display preference as [`Self::show_issue_references`].
    pub(crate) show_pull_request_references: bool,
    /// The most recent successful GitHub write (a create or an update) that
    /// named one issue or pull request.
    ///
    /// A write outranks a read in the header: a session that read many issues
    /// still shows the pull request it opened.
    pub(crate) latest_write_reference: Option<SessionReference>,
    /// The most recent successful GitHub read that named one issue or pull
    /// request, shown only while no write has one.
    pub(crate) latest_read_reference: Option<SessionReference>,
    /// GitHub calls seen but not completed, keyed by call.
    ///
    /// A candidate is captured when the call is first seen and promoted from
    /// here on completion, so a failed or abandoned call never reaches the
    /// header. A create call keeps its candidate here because its number only
    /// arrives with the result.
    pending_reference_calls: BTreeMap<ToolCallId, ReferenceCandidate>,
    appearance_subscription: Option<Subscription>,
    /// App-wide keystroke interceptor for shortcuts that must work regardless
    /// of which element (if any) holds focus.
    shortcut_interceptor: Option<Subscription>,
    pub(crate) after_sequence: Option<EventSequence>,
    event_stream_epoch: Option<String>,
    pub(crate) timeline: Vec<TimelineItem>,
    transcript_before_ordinal: Option<u64>,
    transcript_loaded_ordinals: BTreeSet<u64>,
    transcript_messages: BTreeMap<u64, (u64, ModelMessage)>,
    transcript_has_older: bool,
    transcript_loading: bool,
    /// Whether the open session's conversation is not on screen yet.
    ///
    /// Opening a session repaints the conversation several times: the durable
    /// projection paints first, then each transcript page the reopen backfill
    /// follows, then one reordering rebuild. Every one of those frames is a
    /// different partial transcript, so the timeline holds one neutral
    /// placeholder while this is set. Only opening a session for display sets
    /// it; the poll-driven resync rebuilds a conversation that is already on
    /// screen and must never blank it.
    conversation_opening: bool,
    /// How far that open has got.
    opening: opening::Opening,
    transcript_generation: u64,
    /// Older transcript pages already fetched, kept across session switches.
    transcript_cache: TranscriptPageCache,
    /// Rows added at the head by an older-page load, consumed by the timeline's
    /// virtual list so it can prepend them without jumping the scroll anchor.
    transcript_prepend_count: usize,
    timeline_view: Option<Entity<TimelineView>>,
    /// The active run's plan progress. Rendered in the inspector's Run tab,
    /// never as a timeline row.
    pub(crate) plan: Option<PlanState>,
    /// Whether the Run tab's plan checklist is collapsed to its heading.
    pub(crate) plan_collapsed: bool,
    pub(crate) activity_records: BTreeMap<ActivityId, AgentActivityRecord>,
    /// The user's expansion choice per transcript disclosure, where `true` is
    /// open. A recorded choice always wins over the output detail level and
    /// over a block that opens automatically because its tool is running or
    /// blocked on the user, so the disclosure the user closed stays closed.
    pub(crate) expanded_tools: BTreeMap<ToolCallId, bool>,
    /// Whole records of opened tool calls, which reduced detail levels only
    /// preview.
    pub(crate) tool_details: BTreeMap<ToolCallId, ToolDetail>,
    /// View state of recently open sessions, so reopening one follows its new
    /// events instead of rebuilding it.
    pub(crate) session_cache: SessionCache,
    /// The session whose sources and project were read when it was selected,
    /// so its load does not read them again.
    pub(crate) early_session_reads: Option<AgentSessionId>,
    /// One source read per worker node is outstanding for the sessions whose
    /// sources are still unknown.
    pub(crate) session_source_requests_outstanding: usize,
    /// One project-snapshot read per worker node is outstanding for the
    /// sessions no known project covers.
    pub(crate) missing_project_snapshots_outstanding: usize,
    /// The sessions this scan already read a project snapshot for, so a row
    /// that is still uncovered is not read again in the same scan.
    pub(crate) missing_project_snapshot_attempts: BTreeSet<AgentSessionId>,
    /// The timeline position older activities of the active run continue from,
    /// while the worker still holds some.
    pub(crate) older_activities_before: Option<u64>,
    /// Older activities waiting for the transcript page that places them.
    pub(crate) pending_page_activities: Vec<AgentActivityRecord>,
    pub(crate) expanded_tool_groups: BTreeMap<u64, bool>,
    pub(crate) expanded_tool_usage: BTreeMap<u64, bool>,
    pub(crate) expanded_reasoning: BTreeMap<u64, bool>,
    pub(crate) approval_request_in_flight: bool,
    approval_settings_request_in_flight: bool,
    pub(crate) archive_request_in_flight: bool,
    /// The archived-sessions management surface: whether it is open, what it
    /// loaded, and the user's force choice per row.
    pub(crate) archived_sessions: ArchivedSessionsState,
    pub(crate) pending_approval: Option<ToolCall>,
    pub(crate) pending_input: Option<String>,
    /// Multi-user identity, roster, composer recipient, run revision, and
    /// credential state for the active session.
    pub(crate) collaboration: crate::collaboration::CollaborationState,
    /// Worker nodes whose transport was opened without an operator token, so
    /// the connection holds no operator authority and the worker's session roles
    /// govern it. Such a node may already be signed in as a person, when the
    /// client replayed the credential it keeps for that worker; signing out
    /// returns it to the sign-in prompt.
    pub(crate) unsigned_nodes: BTreeSet<String>,
    /// Worker nodes known to await a GitHub sign-in: the connection is bound to
    /// no person and the worker refuses everything but signing in. A signed-in
    /// node leaves this set while staying in `unsigned_nodes`, so signing out
    /// returns it to the sign-in prompt.
    pub(crate) awaiting_sign_in_nodes: BTreeSet<String>,
    /// The person each node's connection was last signed in as, read from
    /// [`crate::identity_store`] when the connection settles. It names the
    /// person in a sign-in prompt and is display only: signing in again is what
    /// the credential in [`crate::credential_store`] is for. Keyed by node id,
    /// never read while rendering a request.
    pub(crate) remembered_identities: BTreeMap<String, ParticipantIdentity>,
    /// Whether the connected worker advertises `git_hub_sign_in`, which is what
    /// lets a person join the roster by signing in.
    pub(crate) github_sign_in_available: bool,
    /// The node the GitHub sign-in pane is signing in to, remembered from the
    /// control that opened it so a device flow targets one worker.
    pub(crate) github_login_node_id: Option<String>,
    composer_input: Option<Entity<TextareaState>>,
    composer_placeholder: Option<String>,
    composer_completion: Option<ComposerCompletion>,
    pending_completion_accept: bool,
    suppress_completion_once: bool,
    command_palette_open: bool,
    command_palette_input: Option<Entity<InputState>>,
    command_palette_selection: usize,
    session_filter_input: Option<Entity<InputState>>,
    review_filter_input: Option<Entity<InputState>>,
    input_subscriptions: Vec<Subscription>,
    clear_composer_on_render: bool,
    clear_node_on_render: bool,
    /// The requester's note for an access request.
    access_note_input: Option<Entity<InputState>>,
    /// Per-request deny reasons, created lazily for pending requests.
    access_deny_inputs: BTreeMap<loom_protocol::AccessRequestId, Entity<InputState>>,
    clear_access_note: bool,
    clear_access_deny_reason: Option<loom_protocol::AccessRequestId>,
    rename_input_state: Option<Entity<InputState>>,
    source_path_input: Option<Entity<InputState>>,
    repository_filter_input: Option<Entity<InputState>>,
    /// Repositories already cloned on the active worker node, shown in the
    /// source dialog without requiring a search.
    cloned_repositories: Vec<ClonedRepository>,
    cloned_repositories_loading: bool,
    /// Monotonic token that invalidates stale repository search responses.
    repository_search_generation: u64,
    /// The query text of the most recently issued search.
    repository_search_query: String,
    pending_source_path: Option<String>,
    pub(crate) composer_focus_handle: FocusHandle,
    pub(crate) session_state: AgentSessionState,
    pub(crate) run_state: Option<AgentRunState>,
    pub(crate) review: ReviewState,
    session_repositories: Vec<SessionRepository>,
    session_directories: Vec<SessionDirectory>,
    selected_repository_id: Option<RepositoryId>,
    session_drawer_open: bool,
    /// A newer client release, once a check has found one.
    client_update: Option<client_update::UpdateNotice>,
    pub(crate) rename_dialog: Option<RenameDialogState>,
    /// The sub project dialog: its parent project, while the branch is named.
    pub(crate) sub_project_dialog: Option<SubProjectDialogState>,
    /// The dialog that moves a project to another worker.
    pub(crate) migration_dialog: Option<migration::ProjectMigrationDialog>,
    sub_project_input_state: Option<Entity<InputState>>,
    /// The confirmation an archived project deletion goes through. A whole tree
    /// is never removed without it.
    pub(crate) project_delete_dialog: Option<ProjectDeleteDialogState>,
    /// Confirmation modal when archiving a project from the phone overflow menu.
    pub(crate) archive_confirm_dialog: Option<(AgentSessionId, String)>,
    /// The QR code that connects a phone to a worker, while it is shown.
    pub(crate) phone_pairing: Option<pairing::PhonePairing>,
    source_dialog: Option<SessionSourceDialog>,
    pub(crate) demo_workspace: bool,
    pub(crate) login_enabled: bool,
    pub(crate) github_connected: bool,
    pub(crate) github_repository_connected: bool,
    pub(crate) github_write_access: bool,
    pub(crate) github_login: Option<GitHubLoginState>,
    pub(crate) github_login_kind: GitHubLoginKind,
    worker_nodes: Vec<WorkerNodeEntry>,
    next_worker_node_id: u64,
    worker_node_polls_scheduled: BTreeSet<u64>,
    workspace_config: WorkspaceConfig,
    /// Replicated Fleet Mesh state last fetched from the connected worker.
    pub(crate) fleet_state: Option<loom_core::FleetState>,
    pub(crate) fleet_local_worker_id: Option<loom_core::WorkerId>,
    pub(crate) fleet_vault_summaries: Vec<loom_core::VaultSecretSummary>,
    pub(crate) fleet_devices: Vec<loom_core::DeviceRecord>,
    /// Most recently generated one-time worker join command (`install.sh ...`).
    pub(crate) fleet_join_command: Option<String>,
    /// Post-retirement secret rotation reminder banner.
    pub(crate) fleet_retire_notice: Option<String>,
    /// Remaining cached fleet worker URLs to try if browser bootstrap fails.
    #[cfg(target_family = "wasm")]
    pub(crate) browser_failover_urls: Vec<String>,
    /// Scroll state for the Settings overlay body so clipped sections stay
    /// reachable with a visible scrollbar and newly added workers scroll into view.
    /// The settings layout's page selection and search, created on the first
    /// frame because it needs the window.
    settings_state: Option<Entity<gpui_kit::component::setting::SettingsState>>,
    settings_state_subscription: Option<Subscription>,
    /// The section the settings layout was last pointed at, so a render only
    /// moves the layout's page when an opener changed the section.
    settings_synced_section: std::cell::Cell<Option<SettingsSection>>,
    /// Scroll handle for the single-column phone Settings layout so
    /// `reveal_worker_connect_form` can scroll the connect form into view.
    phone_settings_scroll: gpui_kit::ScrollHandle,
    /// Browser history `popstate` guard so mobile back gestures dismiss open
    /// overlays instead of exiting the PWA.
    #[cfg(target_family = "wasm")]
    browser_back_guard: Option<crate::browser::BrowserBackGuard>,
    /// Observes browser `online` events to trigger immediate recovery after
    /// Wi-Fi/cellular or Tailscale network handoffs.
    #[cfg(target_family = "wasm")]
    browser_online_guard: Option<crate::browser::BrowserOnlineGuard>,
    /// Monotonic generation for the active browser socket close watcher so a
    /// stale close notification from a replaced socket is ignored.
    #[cfg(target_family = "wasm")]
    browser_close_watcher_generation: u64,
    /// Monotonic generation for in-flight browser reconnect attempts so an
    /// explicit retry or `window.online` event can supersede a hung socket
    /// handshake immediately.
    #[cfg(target_family = "wasm")]
    browser_reconnect_generation: u64,
    /// True while a first quick in-place reconnect attempt is running before
    /// surfacing a visible outage banner.
    silent_reconnect_in_flight: bool,
    node_input_initial: String,
    node_token_initial: String,
    node_input_state: Option<Entity<InputState>>,
    node_token_input_state: Option<Entity<InputState>>,
    /// Inline validation error for the Settings -> Workers connect form.
    worker_connect_error: Option<String>,
    pub(crate) run_poll_scheduled: bool,
    pub(crate) replaying_events: bool,
    #[cfg(target_family = "wasm")]
    browser_workspace: Option<String>,
    #[cfg(target_family = "wasm")]
    browser_model: Option<ModelId>,
    /// The session a page's `?session=` link named, kept across the bootstrap
    /// that replaces the disconnected view with the connected one.
    #[cfg(target_family = "wasm")]
    browser_session: Option<String>,
    #[cfg(target_family = "wasm")]
    browser_window_initialized: bool,
    /// Keeps the page-visibility observer alive; a set value also marks the
    /// observer as registered so it is never registered twice.
    visibility_subscription: Option<Subscription>,
    activation_subscription: Option<Subscription>,
    /// Whether the window has focus, so the session on screen is not
    /// announced.
    window_active: bool,
    /// Whether to post system notifications.
    pub(crate) notifications: bool,
    /// Whether the workspace feed has caught up, so what it reports next is
    /// news rather than history.
    workspace_feed_live: bool,
    /// Single-flight guard for the resume probe and the reconnect bootstrap,
    /// so overlapping visibility changes cannot start two of either.
    #[cfg(target_family = "wasm")]
    browser_resume_in_flight: bool,
    browser_startup_error: Option<String>,
    /// Whether the browser client is still preparing its first workspace:
    /// connecting, or loading the project it opens. While set, the client shows
    /// one neutral startup screen instead of the settings prompt, the reconnect
    /// screen, or a workspace whose project list and conversation are still
    /// filling in. Always false on native builds, which finish the same work
    /// before the window opens. A plain field (not `cfg(wasm)`) so the shared
    /// load paths can end it without a cfg on every call.
    browser_starting: bool,
    /// Set when the browser transport is known to be closed so the disconnected
    /// screen can offer a reconnect instead of a settings prompt. A plain field
    /// (not `cfg(wasm)`) so its copy can be unit-tested on native builds.
    browser_connection_lost: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionSourceDialogPurpose {
    StartSession,
    AddToSession,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionSourceChoice {
    Empty,
    LocalDirectory,
    GitHub,
}

/// One delegated agent of a project, as listed in that project row's agent
/// status panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectAgentRow {
    pub(crate) session_id: AgentSessionId,
    pub(crate) name: String,
    pub(crate) state: AgentSessionState,
}

/// One row of the left pane: a project, built from its root session.
///
/// Delegated agents never get their own row; they are summarised on the row's
/// second line and listed in the status panel behind that summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectListRow {
    /// The session the row selects: the project's root, or the session itself
    /// when no known project snapshot covers it.
    pub(crate) session_id: AgentSessionId,
    /// Whether this project was branched out of another project on screen, so
    /// the row is listed under it and marked as a branch.
    pub(crate) sub_project: bool,
    pub(crate) name: String,
    /// The project's main source when known, otherwise `updated <when>`. Work
    /// in flight replaces it, because it is what the row is doing right now.
    pub(crate) detail: String,
    /// The one-line agent summary, omitted when the project has no agents. It
    /// opens the panel that lists them.
    pub(crate) summary: Option<String>,
    pub(crate) agents: Vec<ProjectAgentRow>,
    /// Whether the project or one of its agents has work in flight.
    pub(crate) active: bool,
    /// The project's own session pill. It colours the activity dots.
    pub(crate) status: SessionStatusPill,
    /// The pill shown beside the name, for attention states only.
    pub(crate) attention: Option<SessionStatusPill>,
    /// Work the client started for this project and the worker has not
    /// confirmed yet. It keeps the row animating and names the step on the
    /// second line, so the pane reports the wait instead of staying silent.
    pub(crate) pending: Option<ProjectPendingWork>,
}

/// The step a project row reports while the client waits for the worker to
/// finish work the client started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectPendingWorkKind {
    /// The project exists, but its source is still being cloned or attached.
    SettingUp,
    /// The archive request is in flight.
    Archiving,
}

/// One project's work in flight: the pill beside its name and the second line
/// that names the step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectPendingWork {
    pub(crate) kind: ProjectPendingWorkKind,
    /// The row's second line while the work runs.
    pub(crate) detail: String,
}

impl ProjectPendingWork {
    /// The pill shown beside the project name while the work runs.
    pub(crate) fn pill(&self) -> SessionStatusPill {
        let label = match self.kind {
            ProjectPendingWorkKind::SettingUp => "Setting up",
            ProjectPendingWorkKind::Archiving => "Archiving",
        };
        // Calm blue: the row is working, nothing is waiting on the user.
        SessionStatusPill::new(label, ColorRole::Accent, ColorRole::Active)
    }
}

/// The projects owned by one worker, in list order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectListSection {
    pub(crate) node_id: String,
    pub(crate) rows: Vec<ProjectListRow>,
}

/// The left pane's derived content: one row per project, grouped by worker,
/// plus the row that owns the active session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectListModel {
    pub(crate) sections: Vec<ProjectListSection>,
    /// The project row that owns the active session.
    pub(crate) selected: Option<AgentSessionId>,
}

/// Everything the left pane derives its rows from.
///
/// Passed in one struct so the ordering and summary rules stay a pure
/// function that tests can drive without rendering.
pub(crate) struct ProjectListInput<'a> {
    pub(crate) sessions: &'a [AgentSessionSnapshot],
    pub(crate) owners: &'a BTreeMap<AgentSessionId, String>,
    pub(crate) node_order: &'a [String],
    pub(crate) default_node_id: &'a str,
    pub(crate) projects: &'a [&'a loom_core::ProjectSnapshot],
    pub(crate) active_session_id: AgentSessionId,
    /// The main source of each project, shown as the row's second line.
    pub(crate) source_labels: &'a BTreeMap<AgentSessionId, String>,
    /// Work the client started on a project and the worker has not confirmed
    /// yet. It wins over the source label, because the row is doing it now.
    pub(crate) pending: &'a BTreeMap<AgentSessionId, ProjectPendingWork>,
    /// The lowercased filter text. It matches project names only.
    pub(crate) filter: &'a str,
    pub(crate) now_millis: u64,
}

/// Derive the left pane's project rows.
///
/// A row is built from a project's root session; its delegated agents are
/// summarised on the row instead of being listed. Sessions no known project
/// snapshot covers keep a row of their own, so nothing disappears from the
/// pane. Rows are listed newest-created first, with the incoming list position
/// breaking ties, in the worker order `group_sessions_by_worker` reports.
pub(crate) fn project_list_model(input: ProjectListInput<'_>) -> ProjectListModel {
    let sessions_by_id = input
        .sessions
        .iter()
        .map(|session| (session.id, session))
        .collect::<BTreeMap<_, _>>();
    let positions = input
        .sessions
        .iter()
        .enumerate()
        .map(|(position, session)| (session.id, position))
        .collect::<BTreeMap<_, _>>();
    let active_sessions = input
        .sessions
        .iter()
        .filter(|session| session_is_active(session.state))
        .map(|session| session.id)
        .collect::<BTreeSet<_>>();
    // The project each session belongs to. A project covers its root and every
    // agent record whose session is loaded, so an agent is never listed twice.
    let mut project_roots = BTreeMap::<AgentSessionId, AgentSessionId>::new();
    for project in input.projects {
        if !sessions_by_id.contains_key(&project.root_session_id) {
            continue;
        }
        project_roots.insert(project.root_session_id, project.root_session_id);
        for agent in &project.agents {
            if sessions_by_id.contains_key(&agent.session_id) {
                project_roots.insert(agent.session_id, project.root_session_id);
            }
        }
    }

    let mut sections = Vec::new();
    // The project each project root was branched out of, when that parent is a
    // project the client knows. A sub project is a project of its own, so this
    // only decides where its row is listed.
    let sub_project_parents = sub_project_parents(input.projects, &sessions_by_id);
    for (node_id, group) in group_sessions_by_worker(
        input.sessions,
        input.owners,
        input.node_order,
        input.default_node_id,
    ) {
        let mut rows = Vec::new();
        for session in &group {
            let root = project_roots.get(&session.id).copied();
            // An agent is summarised on its project's row, not listed.
            let (session_id, agents) = match root {
                Some(root) if root != session.id => continue,
                Some(root) => {
                    let agents = input
                        .projects
                        .iter()
                        .find(|project| project.root_session_id == root)
                        .map(|project| {
                            project
                                .agents
                                .iter()
                                .filter(|agent| agent.session_id != root)
                                .filter_map(|agent| {
                                    let session = sessions_by_id.get(&agent.session_id)?;
                                    Some(ProjectAgentRow {
                                        session_id: agent.session_id,
                                        name: session.name.clone(),
                                        // The snapshot's per-agent state is
                                        // authoritative for its agents.
                                        state: agent.state,
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    (root, agents)
                }
                None => (session.id, Vec::new()),
            };
            let Some(source) = sessions_by_id.get(&session_id) else {
                continue;
            };
            if !input.filter.is_empty() && !source.name.to_lowercase().contains(input.filter) {
                continue;
            }
            rows.push(project_list_row(
                source,
                agents,
                &active_sessions,
                input.source_labels,
                input.pending.get(&session_id),
                input.now_millis,
            ));
        }
        rows.sort_by_key(|row| {
            (
                std::cmp::Reverse(
                    sessions_by_id
                        .get(&row.session_id)
                        .map(|session| session.created_at.as_unix_millis())
                        .unwrap_or(0),
                ),
                positions
                    .get(&row.session_id)
                    .copied()
                    .unwrap_or(usize::MAX),
            )
        });
        let rows = nest_sub_projects(rows, &sub_project_parents);
        sections.push(ProjectListSection { node_id, rows });
    }

    // Highlight the project that owns the active session, so selecting a sub
    // agent keeps its project row highlighted.
    let selected = sessions_by_id
        .contains_key(&input.active_session_id)
        .then(|| {
            project_roots
                .get(&input.active_session_id)
                .copied()
                .unwrap_or(input.active_session_id)
        })
        .filter(|selected| {
            sections
                .iter()
                .any(|section| section.rows.iter().any(|row| row.session_id == *selected))
        });
    ProjectListModel { sections, selected }
}

/// Build one project row from its root session and the agents it holds.
fn project_list_row(
    session: &AgentSessionSnapshot,
    agents: Vec<ProjectAgentRow>,
    active_sessions: &BTreeSet<AgentSessionId>,
    source_labels: &BTreeMap<AgentSessionId, String>,
    pending: Option<&ProjectPendingWork>,
    now_millis: u64,
) -> ProjectListRow {
    // A project shows activity for its delegated agents too, so a sub agent
    // that is working keeps its project's row alive. Session state is
    // authoritative; persisted task records can lag behind and would keep a
    // finished project animating. Work the client just started counts as well:
    // a clone or an archive in flight is activity, even while the session it
    // belongs to is idle.
    let active = pending.is_some()
        || active_sessions.contains(&session.id)
        || agents
            .iter()
            .any(|agent| active_sessions.contains(&agent.session_id));
    ProjectListRow {
        session_id: session.id,
        sub_project: false,
        name: session.name.clone(),
        detail: pending
            .map(|pending| pending.detail.clone())
            .or_else(|| source_labels.get(&session.id).cloned())
            .unwrap_or_else(|| {
                format!(
                    "updated {}",
                    relative_time(session.updated_at.as_unix_millis(), now_millis)
                )
            }),
        summary: (!agents.is_empty()).then(|| agent_summary_line(&agents)),
        agents,
        active,
        // The dots take the colour of what the row is doing: work the client
        // started reads like work in flight instead of like an idle project.
        status: pending
            .map(ProjectPendingWork::pill)
            .unwrap_or_else(|| session_status_pill(session.state, None)),
        attention: pending
            .map(ProjectPendingWork::pill)
            .or_else(|| project_attention_pill(session.state)),
        pending: pending.cloned(),
    }
}

fn agent_group_label(count: usize) -> String {
    if count == 1 {
        "1 agent".to_owned()
    } else {
        format!("{count} agents")
    }
}

/// A one-line summary of a project's delegated agents: the total, then how many
/// are active and how many are complete.
fn agent_summary_line(agents: &[ProjectAgentRow]) -> String {
    let running = agents
        .iter()
        .filter(|agent| session_is_active(agent.state))
        .count();
    let done = agents
        .iter()
        .filter(|agent| agent.state == AgentSessionState::Completed)
        .count();
    let mut parts = vec![agent_group_label(agents.len())];
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
    }
    parts.join(" · ")
}

/// The project each listed project was branched out of.
///
/// A branch is only nested when its parent is a project the client lists: a row
/// whose parent is not on screen is listed as a project of its own instead of
/// disappearing under a row that is not there.
fn sub_project_parents(
    projects: &[&loom_core::ProjectSnapshot],
    sessions_by_id: &BTreeMap<AgentSessionId, &AgentSessionSnapshot>,
) -> BTreeMap<AgentSessionId, AgentSessionId> {
    let mut parents = BTreeMap::new();
    for project in projects {
        let Some(parent_project_id) = project.parent_project_id else {
            continue;
        };
        let parent_session_id = AgentSessionId::from_uuid(*parent_project_id.as_uuid());
        if parent_session_id == project.root_session_id
            || !sessions_by_id.contains_key(&parent_session_id)
        {
            continue;
        }
        parents.insert(project.root_session_id, parent_session_id);
    }
    parents
}

/// Lists each project directly beneath the project it was branched out of.
///
/// The incoming order is kept as far as nesting allows: a parent is followed by
/// its own branches, which keep their order among themselves, and every other
/// row keeps its place. A row whose parent is missing, or whose chain would
/// loop, is listed as a project rather than being dropped.
///
/// A project lists its branches from its own step. Collecting the branches that
/// are not ready yet and appending them after the scan put every branch after
/// the last project of the list, so a branch could sit under a project it was
/// not branched out of.
fn nest_sub_projects(
    rows: Vec<ProjectListRow>,
    parents: &BTreeMap<AgentSessionId, AgentSessionId>,
) -> Vec<ProjectListRow> {
    /// Lists one row, then the branches it owns, which keep their order.
    fn nest(
        index: usize,
        rows: &mut [Option<ProjectListRow>],
        branches: &BTreeMap<AgentSessionId, Vec<usize>>,
        listed: &mut [bool],
        ordered: &mut Vec<ProjectListRow>,
        is_branch: bool,
    ) {
        if listed[index] {
            return;
        }
        listed[index] = true;
        let Some(mut row) = rows[index].take() else {
            return;
        };
        // A branch is only indented when the project it was branched out of is
        // listed directly above it.
        row.sub_project = is_branch;
        let root = row.session_id;
        ordered.push(row);
        for branch in branches.get(&root).into_iter().flatten() {
            nest(*branch, rows, branches, listed, ordered, true);
        }
    }

    let positions = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (row.session_id, index))
        .collect::<BTreeMap<_, _>>();
    // The branches of each listed project, in the incoming order, so a project
    // lists its own branches as soon as it is listed itself.
    let mut branches = BTreeMap::<AgentSessionId, Vec<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        if let Some(parent) = parents
            .get(&row.session_id)
            .filter(|parent| positions.contains_key(*parent))
        {
            branches.entry(*parent).or_default().push(index);
        }
    }
    let mut slots = rows.into_iter().map(Some).collect::<Vec<_>>();
    let mut listed = vec![false; slots.len()];
    let mut ordered = Vec::with_capacity(slots.len());
    for index in 0..slots.len() {
        // A branch waits for the project it was branched out of, which lists it.
        let waiting = slots[index]
            .as_ref()
            .and_then(|row| parents.get(&row.session_id))
            .and_then(|parent| positions.get(parent))
            .is_some_and(|parent| !listed[*parent]);
        if waiting {
            continue;
        }
        nest(
            index,
            &mut slots,
            &branches,
            &mut listed,
            &mut ordered,
            false,
        );
    }
    // A chain that loops is reached from no listed project: list the rows that
    // are left as projects of their own instead of dropping them.
    for index in 0..slots.len() {
        nest(
            index,
            &mut slots,
            &branches,
            &mut listed,
            &mut ordered,
            false,
        );
    }
    ordered
}

/// A compact status label with theme-resolved foreground and background colors
/// for a project row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SessionStatusPill {
    label: &'static str,
    foreground: ColorRole,
    background: ColorRole,
}

impl SessionStatusPill {
    const fn new(label: &'static str, foreground: ColorRole, background: ColorRole) -> Self {
        Self {
            label,
            foreground,
            background,
        }
    }
}

/// The status pill shown beside a project's name: only the states that ask
/// something of the user or report a problem earn one, so a healthy project
/// row stays quiet.
fn project_attention_pill(state: AgentSessionState) -> Option<SessionStatusPill> {
    match state {
        AgentSessionState::AwaitingApproval
        | AgentSessionState::NeedsInput
        | AgentSessionState::Failed
        | AgentSessionState::Paused => Some(session_status_pill(state, None)),
        _ => None,
    }
}

/// Map a session state, or a delegated task's lifecycle state when it has one,
/// to a row pill. The task status wins because it is the more specific record.
fn session_status_pill(
    state: AgentSessionState,
    task: Option<loom_core::DelegatedTaskStatus>,
) -> SessionStatusPill {
    use loom_core::DelegatedTaskStatus as Task;
    if let Some(task) = task {
        return match task {
            Task::Queued => {
                SessionStatusPill::new("Queued", ColorRole::MutedForeground, ColorRole::Control)
            }
            Task::Running => {
                SessionStatusPill::new("Running", ColorRole::Accent, ColorRole::Active)
            }
            Task::Blocked => {
                SessionStatusPill::new("Blocked", ColorRole::Warning, ColorRole::WarningSurface)
            }
            Task::Completed => {
                SessionStatusPill::new("Done", ColorRole::Success, ColorRole::SuccessSurface)
            }
            Task::Failed => {
                SessionStatusPill::new("Failed", ColorRole::Danger, ColorRole::DangerSurface)
            }
            Task::Cancelled => {
                SessionStatusPill::new("Cancelled", ColorRole::MutedForeground, ColorRole::Control)
            }
        };
    }
    match state {
        AgentSessionState::Idle | AgentSessionState::Archived => {
            SessionStatusPill::new("Ready", ColorRole::MutedForeground, ColorRole::Control)
        }
        AgentSessionState::Queued => {
            SessionStatusPill::new("Queued", ColorRole::MutedForeground, ColorRole::Control)
        }
        AgentSessionState::Planning => {
            SessionStatusPill::new("Planning", ColorRole::Accent, ColorRole::Active)
        }
        AgentSessionState::Executing => {
            SessionStatusPill::new("Working", ColorRole::Accent, ColorRole::Active)
        }
        AgentSessionState::Evaluating => {
            SessionStatusPill::new("Reviewing", ColorRole::Accent, ColorRole::Active)
        }
        AgentSessionState::AwaitingApproval => {
            SessionStatusPill::new("Approval", ColorRole::Warning, ColorRole::WarningSurface)
        }
        AgentSessionState::NeedsInput => {
            SessionStatusPill::new("Input", ColorRole::Warning, ColorRole::WarningSurface)
        }
        AgentSessionState::Paused => {
            SessionStatusPill::new("Paused", ColorRole::MutedForeground, ColorRole::Control)
        }
        AgentSessionState::Completed => {
            SessionStatusPill::new("Done", ColorRole::Success, ColorRole::SuccessSurface)
        }
        AgentSessionState::Failed => {
            SessionStatusPill::new("Failed", ColorRole::Danger, ColorRole::DangerSurface)
        }
        AgentSessionState::Cancelled => {
            SessionStatusPill::new("Cancelled", ColorRole::MutedForeground, ColorRole::Control)
        }
    }
}

/// A typing-dots task activity light for a project sidebar row: three dots that
/// bounce in sequence. It is only rendered while work is in flight.
fn task_activity_indicator(index: usize, status: SessionStatusPill) -> gpui_kit::AnyElement {
    let color = theme::color(status.foreground);
    let dot = |dot_index: usize, offset: f32| {
        div()
            .relative()
            .w(px(4.))
            .h(px(4.))
            .rounded_full()
            .bg(color)
            .with_animation(
                ("sidebar-task-activity", index * 3 + dot_index),
                Animation::new(Duration::from_millis(1_200))
                    .repeat_synced()
                    .with_max_fps(24.),
                move |element, progress| {
                    let phase = (progress - offset).rem_euclid(1.0);
                    let bump = if phase < 0.6 {
                        (std::f32::consts::PI * phase / 0.6).sin()
                    } else {
                        0.0
                    };
                    element.opacity(0.3 + 0.7 * bump).top(px(-2.5 * bump))
                },
            )
    };
    div()
        .id(("project-activity", index))
        .test_support()
        .h(px(12.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(dot(0, 0.0))
        .child(dot(1, 0.15))
        .child(dot(2, 0.3))
        .into_any_element()
}

/// The single card the browser client shows while it has no workspace: its
/// startup progress from the first connect until the landing project is on
/// screen, and its reconnect state once the worker is lost.
///
/// The card is deliberately not a stand-in for the workspace. A sidebar and an
/// empty pane would read as a half-loaded client, and the same reconnecting
/// sentence in several places reads as noise. The heading says what the client
/// is doing, one line says what it means for the user's work, and one progress
/// line carries the attempt count. Compiled on native test builds so the copy
/// and the card are covered without a browser.
#[cfg(any(target_family = "wasm", test))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DisconnectedScreen {
    pub(crate) heading: &'static str,
    pub(crate) detail: String,
    /// The raw transport close reason, kept behind the screen's details
    /// affordance. The heading copy never interpolates it.
    pub(crate) details: Option<String>,
    /// The one progress line shown while an automatic reconnect runs.
    pub(crate) progress: Option<String>,
    /// Whether the card's primary control retries the worker connection,
    /// rather than offering Settings on a page that never had a worker.
    pub(crate) reconnect: bool,
}

#[cfg(any(target_family = "wasm", test))]
impl DisconnectedScreen {
    /// Fills in the progress line from the view's reconnecting state.
    pub(crate) fn with_progress(mut self, progress: Option<String>) -> Self {
        self.progress = progress;
        self
    }
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) fn disconnected_screen(connection_lost: Option<&str>) -> DisconnectedScreen {
    match connection_lost {
        // The reason is a transport string, so it is not part of the copy: the
        // user reads what happened and what it means, and the raw reason stays
        // behind the details affordance.
        Some(reason) => DisconnectedScreen {
            heading: "Reconnecting to your worker",
            detail: "Loom lost the connection and is trying again. Your projects and sessions \
                     are unchanged."
                .to_owned(),
            details: Some(reason.to_owned()),
            progress: None,
            reconnect: true,
        },
        None => DisconnectedScreen {
            heading: "No worker connected",
            detail: "Connect a worker in Settings to open your projects.".to_owned(),
            details: None,
            progress: None,
            reconnect: false,
        },
    }
}

/// Copy for the browser's startup screen, shown from the first connect until
/// the landing project is on screen.
///
/// A bootstrap in flight is progress, not a failure, so this screen has no
/// settings prompt, no reconnect action, and no details: those stay for a
/// client that never connected or lost its worker.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn startup_screen(connected: bool) -> DisconnectedScreen {
    DisconnectedScreen {
        heading: if connected {
            "Opening your most recent project"
        } else {
            "Connecting to your worker"
        },
        detail: if connected {
            "Loading the conversation and its project.".to_owned()
        } else {
            "Loading your projects and the most recent project to open.".to_owned()
        },
        details: None,
        progress: None,
        reconnect: false,
    }
}

/// The covering surface the browser client's first view starts with: none.
///
/// A page that has a worker URL bootstraps at once and shows only the startup
/// screen, so it must not start with the settings dialog covering that screen.
/// A page without one is onboarded by that screen's own Settings action, so it
/// starts without a dialog too. Neither first frame has a covering surface, so
/// the saved settings decide nothing here.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn browser_startup_covering_surface() -> Option<CoveringSurface> {
    None
}

/// Whether the startup screen paints the settings dialog over itself.
///
/// A bootstrap in flight owns the whole screen: it shows only its own progress,
/// and a settings dialog the view still holds would cover that progress. Once
/// the bootstrap ends the screen is the disconnected screen, which keeps its
/// settings affordances, including the surface the view still holds.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn startup_screen_shows_settings(settings_open: bool, browser_starting: bool) -> bool {
    settings_open && !browser_starting
}

/// What the browser client should do once the page becomes visible again.
///
/// Kept as a pure decision so the table below can be tested on native builds,
/// where no browser window exists to report a visibility change.
#[cfg(any(target_family = "wasm", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BrowserResumption {
    /// Do nothing. Either the page is a demo that never talks to a worker, or
    /// it never connected and has no saved worker settings to reconnect with,
    /// so becoming visible changes nothing. This arm never opens the settings
    /// dialog, because a page becoming visible is not a user request.
    Ignore,
    /// Bootstrap the worker connection again. The view recorded a lost
    /// connection, or it never connected but saved worker settings are
    /// available to connect with.
    Reconnect,
    /// Confirm the connection the view still believes is open. A hidden page
    /// can leave a socket that never reports its close, so the socket has to
    /// answer a probe before the view trusts it again.
    Verify,
}

/// Chooses a [`BrowserResumption`] for a page that just became visible.
///
/// A demo is ignored because it has no worker to reach. A connection the view
/// still believes is open is only verified, never re-bootstrapped, so
/// returning to a tab cannot tear down a working connection. Otherwise the
/// view reconnects when it recorded a loss or has saved worker settings to
/// reconnect with, and leaves a page without a worker alone.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn browser_resumption(
    demo: bool,
    connected: bool,
    connection_lost: bool,
    configured: bool,
) -> BrowserResumption {
    if demo {
        BrowserResumption::Ignore
    } else if connected {
        BrowserResumption::Verify
    } else if connection_lost || configured {
        BrowserResumption::Reconnect
    } else {
        BrowserResumption::Ignore
    }
}

/// The Providers pane's add form: the fields of an OpenAI-compatible provider
/// and the status of the last attempt.
///
/// The inputs are created by the renderer, which is the only place with a
/// window, and kept here so what a person typed survives a redraw. The form is
/// only shown while the Providers pane is, so leaving the pane drops it.
#[derive(Default)]
pub(crate) struct ProviderAddForm {
    pub(crate) id: Option<Entity<InputState>>,
    pub(crate) endpoint: Option<Entity<InputState>>,
    pub(crate) models: Option<Entity<InputState>>,
    pub(crate) status: Option<String>,
}

/// A small uppercase section heading inside a settings pane.
fn settings_section_heading(label: &str) -> impl IntoElement {
    div()
        .id(format!(
            "settings-section-heading-{}",
            label.to_ascii_lowercase().replace(' ', "-")
        ))
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(label.to_owned())
        .text_xs()
        .text_color(theme::accent())
        .child(label.to_owned())
}

/// A small rounded status chip used by provider and connection rows.
fn settings_status_pill(label: impl Into<String>, positive: bool) -> impl IntoElement {
    let (foreground, background) = if positive {
        (theme::success(), theme::success_surface())
    } else {
        (theme::warning(), theme::warning_surface())
    };
    let label = label.into();
    div()
        .flex()
        .items_center()
        .gap_1()
        .rounded_full()
        .px_2()
        .py_1()
        .bg(background)
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(foreground))
        .child(div().text_xs().text_color(foreground).child(label))
}

/// The rounded surface that groups related settings rows.
fn settings_card() -> gpui_kit::Div {
    div()
        .w_full()
        .rounded_lg()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::active())
        .overflow_hidden()
}

/// The approval policy a session's settings row sends.
///
/// One request replaces every kind decision, so the destructive dimension is
/// always set explicitly: toggling either control must not silently reset the
/// other one's choice.
fn session_approval_policy(
    auto_approve_actions: bool,
    ask_before_destructive_actions: bool,
) -> loom_core::ApprovalPolicy {
    let mut policy = if auto_approve_actions {
        loom_core::ApprovalPolicy::auto_approve()
    } else {
        loom_core::ApprovalPolicy::default()
    };
    policy.destructive = if ask_before_destructive_actions {
        loom_core::PolicyDecision::RequireApproval
    } else {
        loom_core::PolicyDecision::Allow
    };
    policy
}

/// Whether a stored destructive decision prompts the user.
///
/// The setting only distinguishes prompting from running automatically, so a
/// decision that denies destructive actions reads as prompting: the user still
/// has to change the policy before one can run.
fn destructive_actions_require_approval(decision: loom_core::PolicyDecision) -> bool {
    decision != loom_core::PolicyDecision::Allow
}

/// A read-only value shown on the right of an About row, with a stable
/// test-support id so render tests can find it.
fn about_value(id: &'static str, text: String, color: Rgba) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .text_sm()
        .text_color(color)
        .child(text)
}

/// A `- value +` control used by numeric settings rows.
fn settings_stepper(
    value_id: &'static str,
    decrease: impl IntoElement,
    value: String,
    increase: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(decrease)
        .child(
            div()
                .id(value_id)
                .test_support()
                .role(Role::Label)
                .aria_value(value.clone())
                .w(px(52.))
                .text_center()
                .text_sm()
                .child(value),
        )
        .child(increase)
}

/// The pill container shared by the settings choice rows, so the theme and
/// agent output rows read as one kind of control.
fn settings_choice_container(children: Vec<gpui_kit::AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .p_1()
        .rounded_md()
        .bg(theme::control())
        .children(children)
}

/// One choice chip of a settings row. The id carries test support so render
/// tests can click a specific choice.
fn settings_choice_chip(
    id: (&'static str, usize),
    label: &str,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .px_3()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .bg(if selected {
            theme::active()
        } else {
            theme::control()
        })
        .text_xs()
        .text_color(if selected {
            theme::foreground()
        } else {
            theme::muted()
        })
        .child(label.to_owned())
        .on_click(on_click)
}

fn project_snapshot_has_unloaded_agent_sessions(
    project: &loom_core::ProjectSnapshot,
    sessions: &[AgentSessionSnapshot],
) -> bool {
    project.agents.iter().any(|agent| {
        !sessions
            .iter()
            .any(|session| session.id == agent.session_id)
    })
}

/// Session ids not covered by any known project snapshot, in list order.
///
/// A project snapshot covers its root and every delegated agent, so fetching
/// the project for the first uncovered session also covers its siblings.
fn uncovered_session_ids(
    sessions: &[AgentSessionSnapshot],
    projects: &[loom_core::ProjectSnapshot],
) -> Vec<AgentSessionId> {
    let covered = projects
        .iter()
        .flat_map(|project| project.agents.iter().map(|agent| agent.session_id))
        .collect::<BTreeSet<_>>();
    sessions
        .iter()
        .filter(|session| !covered.contains(&session.id))
        .map(|session| session.id)
        .collect()
}

/// The session the client opens on startup: the project that was worked on
/// most recently.
///
/// `sessions` is ordered newest activity first, as the worker lists them, and
/// `projects` holds the snapshots that cover them. A delegated sub-agent never
/// becomes the landing session: its update is its project's activity, so the
/// project's root session opens instead. A session no snapshot covers (a
/// standalone session, or one whose snapshot could not be read) lands as
/// itself.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn landing_session(
    sessions: &[AgentSessionSnapshot],
    projects: &[loom_core::ProjectSnapshot],
) -> Option<AgentSessionSnapshot> {
    let most_recent = sessions.first()?;
    let root_session_id = projects
        .iter()
        .find(|project| {
            project
                .agents
                .iter()
                .any(|agent| agent.session_id == most_recent.id)
        })
        .map_or(most_recent.id, |project| project.root_session_id);
    Some(
        sessions
            .iter()
            .find(|session| session.id == root_session_id)
            .unwrap_or(most_recent)
            .clone(),
    )
}

/// The session a `?session=` or `loom://session/<id>` link names.
///
/// `requested` is the link's value as written, not a parsed id: a page can name
/// something that is not a session id at all, and an archived session is not in
/// `sessions` either, so both read the same here. The first value is the session
/// to open; when it is absent the caller opens its usual landing session and
/// shows the notice it comes back with instead of an empty workspace.
pub(crate) fn linked_session(
    sessions: &[AgentSessionSnapshot],
    requested: Option<&str>,
) -> (Option<AgentSessionSnapshot>, Option<String>) {
    let Some(requested) = requested else {
        return (None, None);
    };
    let found = requested
        .trim()
        .parse::<AgentSessionId>()
        .ok()
        .and_then(|id| sessions.iter().find(|session| session.id == id).cloned());
    match found {
        Some(session) => (Some(session), None),
        None => (
            None,
            Some(format!(
                "The linked session '{requested}' is not available in this workspace; it may be \
                 archived, deleted, or on another worker. The client opened the workspace's usual \
                 session instead."
            )),
        ),
    }
}

fn project_child_control_actions(
    state: AgentSessionState,
    status: loom_core::DelegatedTaskStatus,
) -> Vec<ProjectChildControlAction> {
    use loom_core::DelegatedTaskStatus as TaskStatus;
    match status {
        TaskStatus::Queued => vec![
            ProjectChildControlAction::Continue,
            ProjectChildControlAction::Cancel,
        ],
        TaskStatus::Running => match state {
            AgentSessionState::Planning
            | AgentSessionState::Executing
            | AgentSessionState::AwaitingApproval
            | AgentSessionState::Evaluating => vec![
                ProjectChildControlAction::Pause,
                ProjectChildControlAction::Interrupt,
                ProjectChildControlAction::Cancel,
            ],
            AgentSessionState::Paused => vec![
                ProjectChildControlAction::Continue,
                ProjectChildControlAction::Cancel,
            ],
            AgentSessionState::Failed => vec![
                ProjectChildControlAction::RetryFailedStep,
                ProjectChildControlAction::Cancel,
            ],
            _ => vec![ProjectChildControlAction::Cancel],
        },
        TaskStatus::Blocked => {
            if state == AgentSessionState::Paused {
                vec![
                    ProjectChildControlAction::Continue,
                    ProjectChildControlAction::Cancel,
                ]
            } else {
                vec![ProjectChildControlAction::Cancel]
            }
        }
        TaskStatus::Failed => vec![
            ProjectChildControlAction::RetryFailedStep,
            ProjectChildControlAction::Cancel,
        ],
        TaskStatus::Completed => vec![ProjectChildControlAction::Abandon],
        TaskStatus::Cancelled => Vec::new(),
    }
}

fn project_child_control_label(action: ProjectChildControlAction) -> &'static str {
    match action {
        ProjectChildControlAction::Continue => "Resume child",
        ProjectChildControlAction::RetryFailedStep => "Retry failed step",
        ProjectChildControlAction::Pause => "Pause child",
        ProjectChildControlAction::Interrupt => "Interrupt child",
        ProjectChildControlAction::Cancel => "Cancel child and descendants",
        ProjectChildControlAction::Abandon => "Abandon completed result",
        ProjectChildControlAction::MarkLanded => "Mark reviewed result landed",
        ProjectChildControlAction::Rebase => "Rebase child onto a newer base",
    }
}

fn source_dialog_initial_state(
    purpose: SessionSourceDialogPurpose,
    local_directory_available: bool,
) -> SessionSourceChoice {
    match purpose {
        SessionSourceDialogPurpose::StartSession => SessionSourceChoice::Empty,
        SessionSourceDialogPurpose::AddToSession if local_directory_available => {
            SessionSourceChoice::LocalDirectory
        }
        SessionSourceDialogPurpose::AddToSession => SessionSourceChoice::GitHub,
    }
}

fn source_choice_is_allowed(
    purpose: SessionSourceDialogPurpose,
    local_directory_available: bool,
    choice: SessionSourceChoice,
) -> bool {
    match choice {
        SessionSourceChoice::Empty => purpose == SessionSourceDialogPurpose::StartSession,
        SessionSourceChoice::LocalDirectory => local_directory_available,
        SessionSourceChoice::GitHub => true,
    }
}

/// Local folders can only be attached by the worker that runs on this machine,
/// so the choice is offered only when the dialog targets the local node.
fn local_source_available(configured: bool, target_node_id: &str, default_node_id: &str) -> bool {
    configured && target_node_id == default_node_id
}

pub(crate) struct GitHubSource {
    pub full_name: String,
    pub clone_url: String,
    /// Reuse the worker node's cached clone instead of cloning again.
    pub reuse_local: bool,
}

pub(crate) enum SessionCreationSource {
    LocalDirectory(String),
    GitHub(GitHubSource),
}

fn session_name_for_source(source: &SessionCreationSource) -> String {
    let name = match source {
        SessionCreationSource::LocalDirectory(path) => Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        SessionCreationSource::GitHub(source) => {
            source.full_name.rsplit('/').next().map(str::to_owned)
        }
    };
    name.filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "New session".to_owned())
}

fn session_name_for_path(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
}

/// Resolves the directory to attach for the local-folder source. An explicit
/// entry wins; otherwise the native worker's current directory is used. The
/// result must be an absolute path.
fn resolve_local_source_path(entered: &str, current: Option<&Path>) -> Option<String> {
    let entered = entered.trim();
    let candidate = if entered.is_empty() {
        current.map(|path| path.display().to_string())
    } else {
        Some(entered.to_owned())
    };
    candidate.filter(|path| PathBuf::from(path).is_absolute())
}

struct SessionSourceDialog {
    purpose: SessionSourceDialogPurpose,
    /// The worker node the dialog creates the project on, chosen with the
    /// "Run on" picker. Resolved when the dialog opens and updated by
    /// `choose_source_node`.
    target_node_id: String,
    choice: SessionSourceChoice,
    local_directory_available: bool,
    filter_subscription: Option<Subscription>,
    repositories: Vec<GitHubRepository>,
    selected_repository: Option<String>,
    repositories_loading: bool,
    error: Option<String>,
}

/// What the virtual transcript list keys its measurements on: the row count and
/// the last row's content, plus the presentation settings that change a row's
/// height without changing its text.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TimelineRevision {
    item_count: usize,
    last_item_len: usize,
    output_detail: OutputDetail,
    show_reasoning: bool,
}

pub(crate) struct TimelineView {
    parent: Entity<LoomView>,
    scroller: Entity<TimelineScrollerState>,
    parent_subscription: Option<Subscription>,
    scroller_subscription: Option<Subscription>,
    session_id: Option<AgentSessionId>,
    timeline_revision: TimelineRevision,
}

impl LoomView {
    /// A view with no worker content, used by the first-run setup screen and by
    /// tests that drive the view without a live backend.
    #[cfg(not(target_family = "wasm"))]
    fn new_unconnected(
        connection: ClientConnection,
        backend: BackendWorker,
        workspace_id: WorkspaceId,
        node_id: String,
        model: ModelId,
        local_sources: bool,
        focus_handle: FocusHandle,
    ) -> Self {
        let active_session = empty_session_snapshot(workspace_id);
        let node_backends = if node_id.is_empty() {
            BTreeMap::new()
        } else {
            BTreeMap::from([(node_id.clone(), backend.clone())])
        };
        Self {
            backend,
            connection,
            setup: None,
            startup: None,
            #[cfg(all(test, not(target_family = "wasm")))]
            owned_backend: None,
            server_protocol_version: None,
            backend_endpoint: None,
            #[cfg(not(target_family = "wasm"))]
            remote_options: RemoteConnectionOptions::default(),
            browser_client: false,
            default_backend_node_id: node_id.clone(),
            node_backends,
            node_names: BTreeMap::new(),
            session_node_ids: BTreeMap::new(),
            workspace_id,
            workspaces: Vec::new(),
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: local_sources,
            local_current_directory: None,
            sessions: Vec::new(),
            project_snapshot: None,
            project_tree_snapshots: Vec::new(),
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: true,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources: BTreeMap::new(),
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session: active_session.clone(),
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            default_model: model.clone(),
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            session_composer_drafts: BTreeMap::new(),
            sync_composer_draft_on_render: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: offline::OfflineQueue::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model: model.clone(),
            models: vec![model.clone()],
            default_models: vec![model.clone()],
            node_model_catalogs: if node_id.is_empty() {
                BTreeMap::new()
            } else {
                BTreeMap::from([(node_id.clone(), vec![model.clone()])])
            },
            node_model_provider_names: BTreeMap::new(),
            model_catalog_node_id: (!node_id.is_empty()).then_some(node_id),
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            covering_surface: None,
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            provider_add_form: ProviderAddForm::default(),
            theme_choice: ThemeChoice::System,
            font_scale_percent: DEFAULT_FONT_SCALE_PERCENT,
            show_reasoning: false,
            output_detail: OutputDetail::default(),
            show_issue_references: true,
            show_pull_request_references: true,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: Vec::new(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            archived_sessions: ArchivedSessionsState::default(),
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            unsigned_nodes: BTreeSet::new(),
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available: false,
            github_login_node_id: None,
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: active_session.state,
            run_state: None,
            review: ReviewState::default(),
            session_repositories: Vec::new(),
            session_directories: Vec::new(),
            selected_repository_id: None,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            archive_confirm_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: false,
            login_enabled: false,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: 0,
            worker_nodes: Vec::new(),
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config: WorkspaceConfig::default(),
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            #[cfg(target_family = "wasm")]
            browser_failover_urls: Vec::new(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            phone_settings_scroll: gpui_kit::ScrollHandle::new(),
            #[cfg(target_family = "wasm")]
            browser_back_guard: None,
            #[cfg(target_family = "wasm")]
            browser_online_guard: None,
            #[cfg(target_family = "wasm")]
            browser_close_watcher_generation: 0,
            #[cfg(target_family = "wasm")]
            browser_reconnect_generation: 0,
            silent_reconnect_in_flight: false,
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        }
    }

    fn is_connected(&self) -> bool {
        // A recorded lost browser connection always means "not connected", on
        // any platform, and reading the field keeps it live on native builds
        // where the reconnect screen is compiled out.
        if self.browser_connection_lost.is_some() {
            return false;
        }
        #[cfg(target_family = "wasm")]
        {
            self.connected
        }
        #[cfg(not(target_family = "wasm"))]
        {
            !matches!(self.connection, ClientConnection::Disconnected)
        }
    }
}

struct LoomTooltip {
    text: String,
}

impl Render for LoomTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("loom-header-tooltip")
            .test_support()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(theme::control())
            .border_1()
            .border_color(theme::border_strong())
            .text_sm()
            .text_color(theme::foreground())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(self.text.split('\n').map(str::to_owned)),
            )
    }
}

impl Focusable for LoomView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.composer_focus_handle.clone()
    }
}

#[cfg(not(target_family = "wasm"))]
impl LoomView {
    /// A view that shows the first-run worker setup instead of a workspace.
    pub(crate) fn new_setup(
        options: &UiOptions,
        existing: Option<crate::worker_setup::InitialWorker>,
        startup_error: Option<String>,
        focus_handle: FocusHandle,
    ) -> Self {
        let connection = ClientConnection::Disconnected;
        let backend = BackendWorker::spawn(connection.clone());
        let mut view = Self::new_unconnected(
            connection,
            backend,
            WorkspaceId::new(),
            String::new(),
            ModelId::new("default"),
            false,
            focus_handle,
        );
        view.setup = Some(crate::worker_setup::WorkerSetup::new(
            options.clone(),
            existing,
            startup_error,
        ));
        view
    }
}

#[cfg(test)]
impl LoomView {
    fn shutdown_owned_backend(&self) {
        if let Some(backend) = &self.owned_backend
            && let Err(error) = backend.shutdown()
        {
            log::warn!("could not drain the test backend: {error}");
        }
    }

    fn new_for_test(focus_handle: FocusHandle) -> Self {
        let connection = ClientConnection::InProcess(Box::new(
            crate::local_backend::OwnedBackend::new().connect(),
        ));
        let backend = BackendWorker::spawn(connection.clone());
        Self::new_unconnected(
            connection,
            backend,
            WorkspaceId::new(),
            "test-node".to_owned(),
            ModelId::new("deterministic/demo"),
            true,
            focus_handle,
        )
    }
}

mod archive;
pub(crate) mod client_update;
mod collaboration;
mod composer;
mod connectivity;
mod fleet;
mod helpers;
mod lifecycle;
mod mark;
mod migration;
mod notifications;
mod offline;
pub(crate) mod opening;
mod pairing;
mod project;
mod providers;
mod render;
use render::WORKER_CONNECT_SETTING_ID;
#[cfg(test)]
use render::settings_page_index;
mod review;
mod runs;
mod session_cache;
mod sessions;
mod source;
mod sub_project;
mod surfaces;
mod timeline;
mod timeline_scroller;
mod tool_detail;
mod transcript_cache;
mod transcript_store;
mod worker_settings;
mod workers;

#[cfg(test)]
mod tests;
