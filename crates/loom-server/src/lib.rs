//! The Loom backend: the in-process backend that native clients and protocol
//! tests drive directly, plus the remote WebSocket server and the standalone
//! `loom-server` executable that serves it.
//!
//! `crates/loom-server/src/main.rs` is the operator-facing binary; the library
//! API used by the desktop client lives behind the re-exports below.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, Weak},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use loom_agent::{
    AgentEvent, AgentEventObserver, AgentRunSnapshot, AgentRunState, AgentRuntime,
    AgentRuntimeOptions, AgentRuntimeState, AgentTask, RunControl, RunProgress,
};
use loom_core::{
    ActivityId, AgentSessionId, AgentSessionSnapshot, AgentSessionState, ApprovalPolicy,
    Capability, CapabilitySet, DelegatedTaskSpec, ErrorCode, EventSequence, JevPolicy, LoomError,
    MAX_PROJECT_AGENT_DEPTH, ProjectAgentRecord, ProjectChildPauseReason, ProjectId,
    ProjectJevPolicy, ProjectSnapshot, ProjectWorktreeBaseRefresh,
    ProjectWorktreeCleanupDisposition, ProjectWorktreeIntegration,
    ProjectWorktreeIntegrationStrategy, ProjectWorktreeLandedBy, ProjectWorktreeRecord,
    ProjectWorktreeStatus, ProtocolVersion, ReadOnlyCommandPolicy, RepositoryId, RequestId, Result,
    RunAttemptId, SessionEventRecord, SessionJevPolicy, SessionTitleSource, TaskContextReference,
    Timestamp, UsageSnapshot, WorkspaceId, WorkspaceRecord, sanitize_title, title_from_goal,
    titles_diverge,
};
use loom_model::{
    ModelCapabilities, ModelDescriptor, ModelId, ModelMessage, ProviderId, ToolCall, ToolDefinition,
};
use loom_persistence::{
    DurableArchiveRetentionPolicy, DurableFeedSessionCursor, DurableFeedState,
    DurableFeedWorkspaceCursor, DurableFilesystemDelta, DurableFilesystemEdit,
    DurableFilesystemRecord, DurableIdempotencyRecord, DurableProviderState,
    DurableRunCheckpointWrite, DurableRunContextCheckpoint, DurableRunMessage,
    DurableRunMessageDelta, DurableRunRuntimeConfig, DurableRunSummary,
    DurableSessionProjectionRead, DurableSessionSettings, DurableStateWrite, FilePersistence,
    Persistence, ProjectCancellationCascadeRecord, StoredPersonToken,
};
use loom_process::{TaskSupervisor, TerminalManager};
use loom_protocol::{
    ActivityDetail, AgentActivityRecord, AgentExecutionStateRecord, AgentPlanProgress,
    AgentRunMessageHeader, AgentRunSnapshotProjection, AgentRunTranscriptMessage,
    AgentSessionInitialState, AgentSessionSnapshotProjection, CURRENT_PROTOCOL_VERSION,
    ClientRequest, ClonedRepository, ContextRequest, ContextResponse, ControlRequest,
    ControlResponse, EventsRequest, EventsResponse, FilesystemRequest, FilesystemResponse,
    GITHUB_REPOSITORY_QUERY_MIN_CHARS, GitHubCopilotLoginStatus, GitHubRepository,
    MAX_AGENT_RUN_ACTIVITY_PAGE_SIZE, MAX_AGENT_RUN_MESSAGE_CONTENT_RANGE_BYTES,
    MAX_AGENT_RUN_MESSAGE_PAGE_SIZE, MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES,
    MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE, NegotiationResult, ProjectChildControlAction,
    ProjectRequest, ProjectResponse, ProviderRequest, ProviderResponse, RepositoryRequest,
    RepositoryResponse, RequestEnvelope, ResponseEnvelope, RunRequest, RunResponse, ServerEvent,
    ServerEventEnvelope, ServerResponse, SessionDirectory, SessionFilesystemChange,
    SessionFilesystemFile, SessionFilesystemSnapshot, SessionRepository, SessionRequest,
    SessionResponse, TaskRequest, TaskResponse, TerminalRequest, TerminalResponse, UsageRequest,
    UsageResponse, WorkerNodeResources, WorkerNodeStatus, WorkspaceConfig, WorkspaceEvent,
    WorkspaceEventEnvelope, WorkspaceFeedEvent, WorkspaceRequest, WorkspaceResponse,
    unsupported_version_error,
};
use loom_providers::{
    CredentialRef, DeciderSource, FileCredentialStore, GITHUB_COPILOT_CREDENTIAL_REF,
    GitHubCopilotAuthenticator, ModelProvider, ProviderConfig, ProviderHealth, ProviderRegistry,
    UnavailableProvider, UsageLedger, deterministic_descriptor,
};
use loom_session::{SessionManager, WorkspaceManager};
use loom_sessionfs::Workspace;
use loom_tools::{ToolExecutor, ToolExtension, ToolResult};
use loom_vcs::{GitService, MirrorCreation};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sysinfo::System;

mod acp_mcp;
mod activity_detail;
mod auth;
mod backend;
mod build_cache;

use backend::{
    CachedMirrorRefresh, FleetService, MirrorFreshness, ProcessService, RepositoryService,
    RunService, SessionFilesystemService, SessionService, WorkspaceService,
};
pub use backend::{RemoteFleetJoin, join_remote_fleet};
mod connection;
mod deployment;
mod dispatch;
mod event_journal;
mod fail_stop;
mod fleet_crypto;
mod fs_copy;
mod github;
mod instance;
mod project_tools;
mod remote;
mod resource_monitor;
mod retention;
mod run_executor;
mod run_handle;
mod run_projection;
mod serve;
mod services;
pub mod update;
mod util;

use activity_detail::*;
use connection::project::child::pause::{ProjectChildParkEvidence, project_child_pause_reason};
use fs_copy::*;
use github::*;
use run_executor::RunExecutor;
use run_projection::*;
use util::*;

use services::access::AccessService;
pub use services::access::ConnectionPresence;
use services::admission::AdmissionService;
use services::collaboration::{CollaborationService, run_revision};
use services::credential::CredentialService;
#[cfg(test)]
use services::idempotency::{
    IDEMPOTENCY_RETENTION, LEGACY_IDEMPOTENCY_RETENTION, trim_idempotency_cache,
};
use services::idempotency::{IdempotencyRecord, IdempotencyStore};
use services::identity::IdentityService;
pub use services::identity::{GITHUB_USER_API_URL, GitHubSignInConfig};
use services::provider_credentials::{PinnedCredentialProvider, ProviderCredentialService};

const FEED_PRUNE_AFTER_NEW_SEQUENCES: u64 = 64;
const FEED_PRUNE_AFTER_NEW_BYTES: usize = 4 * 1024 * 1024;
const MAX_NONTERMINAL_PROJECT_TASKS: usize = 50;
/// Most sign-in credentials one person may hold at once.
///
/// A person signs in on every device they use, so the worker keeps the most
/// recent few and revokes the oldest beyond this: a client that never signs out
/// cannot grow the store without bound.
const MAX_PERSON_TOKENS: usize = 8;

#[derive(Clone, Debug, Deserialize)]
struct GitHubApiRepository {
    full_name: String,
    description: Option<String>,
    clone_url: String,
    private: bool,
    default_branch: String,
}

#[derive(Deserialize)]
struct GitHubApiUser {
    login: String,
    id: u64,
    name: Option<String>,
}

pub use auth::{
    AuthSession, AuthTokenStore, AuthorizationScope, IssuedToken, validate_display_name,
};
pub use deployment::{
    DEFAULT_DEPLOYMENT_ROLE, DEPLOYMENT_ROLE_ENV, DiagnosticsSettings, EGRESS_POLICY,
    ExecutionContext, ProcessAccount, ProcessContext, TlsState, diagnostics_lines, startup_summary,
};
pub use fail_stop::{ReopenBackoff, fail_stop_record_path, reopen_after_fail_stop};
pub use instance::{
    Instance, InstanceLayout, InstanceOptions, ResolvedToken, STATE_DB_FILE, TOKEN_FILE,
    TokenSource,
};
pub use remote::{
    DEFAULT_MAX_FRAME_BYTES, DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS,
    DEFAULT_MAX_IN_FLIGHT_REQUESTS, MAX_FRAME_BYTES_ENV, MAX_FRAME_BYTES_FLAG, RemoteServer,
    RemoteServerConfig, RunningRemoteServer, ServerTlsConfig, WEBSOCKET_TLS_SUPPORTED,
    WebSocketConnection, WebSocketTransport, parse_max_frame_bytes, resolve_max_frame_bytes,
};
pub use retention::{
    ARCHIVE_RETENTION_ENV, ARCHIVE_RETENTION_FLAG, ARCHIVE_RETENTION_FORCE_DISCARD_ENV,
    ARCHIVE_RETENTION_FORCE_DISCARD_FLAG, ARCHIVE_RETENTION_SUB_AGENT_ENV,
    ARCHIVE_RETENTION_SUB_AGENT_FLAG, ARCHIVE_RETENTION_SWEEP_INTERVAL, ArchiveRetentionSource,
    ArchiveRetentionSweepDriver, ArchiveSweepReport, ArchiveSweepSkip,
    apply_startup_archive_retention, parse_force_discard, parse_retention_window,
    resolve_archive_retention, resolve_archive_retention_with_sub_agent,
    run_archive_retention_sweeps, sweep_archive_retention_at_startup,
};
pub use serve::{
    ProviderRegistryChoice, ServingBackend, bind_exposure_warning, ensure_state_database,
    ensure_state_database_with, open_backend, open_backend_named, open_backend_named_with,
    report_github_sign_in, start_remote_server,
};
pub use util::{MAX_NODE_NAME_BYTES, NODE_NAME_ENV, NODE_NAME_FLAG, resolve_node_name};

const DEFAULT_EVENT_RETENTION: usize = 4096;
/// Most events one `SessionEvents` response carries, whatever its byte budget.
///
/// The batch is produced on the thread that answers the request, so a caller
/// resuming a long journal must not wait for every retained event at once and
/// the response must not grow with the whole backlog. The count bound applies to
/// every caller, including an in-process one, whose connection has no frame to
/// fit: such a caller still follows pages until the response names no
/// continuation cursor. The byte bound the same response honours is the frame
/// limit of the connection that sends it; see
/// [`InProcessConnection::with_max_response_bytes`].
const MAX_EVENT_BATCH_EVENTS: usize = 256;
const MAX_REVIEW_CHANGES: usize = 512;

const MAX_REVIEW_DIFF_BYTES: usize = 64 * 1024;
const MAX_REVIEW_FILE_BYTES: usize = 128 * 1024;
const MAX_RUN_MESSAGE_BYTES: usize = 32 * 1024;

/// Default byte budget of one review: the patch of one file in `diff` mode,
/// and the file and commit listings in `stat` mode.
const DEFAULT_REVIEW_MAX_BYTES: usize = 16 * 1024;

/// Most a caller may raise the per-file review budget to. The whole patch a
/// `diff` review returns is bounded by [`MAX_REVIEW_DIFF_BYTES`] regardless of
/// how many files it visits.
const MAX_REVIEW_REQUEST_BYTES: usize = MAX_REVIEW_DIFF_BYTES;

/// Most paths a review may limit its diff to.
const MAX_REVIEW_PATHS: usize = 128;

/// Most unified context lines a review may ask for.
const MAX_REVIEW_CONTEXT_LINES: u64 = 10;

/// Most lines one `read_child_file` call returns.
const MAX_CHILD_FILE_LINES: usize = 400;

/// Byte budget for the text one `read_child_file` call returns, so a range of
/// very long lines stays bounded too.
const MAX_CHILD_FILE_BYTES: usize = 32 * 1024;

/// Most characters one line of a `read_child_file` result carries.
const MAX_CHILD_FILE_LINE_CHARS: usize = 300;

/// Largest file `read_child_file` reads at all.
const MAX_CHILD_FILE_SIZE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct EventJournal {
    next_sequence: EventSequence,
    /// Retained session events, indexed by session so append, retention
    /// pruning and range reads only touch one session's window instead of the
    /// whole journal. Each deque is ordered by ascending global sequence,
    /// which keeps the head as that session's oldest and the tail as its
    /// latest retained sequence.
    events: BTreeMap<AgentSessionId, VecDeque<ServerEventEnvelope>>,
    /// Unpersisted session events, kept in one globally ordered vector because
    /// the durable feed requires strictly increasing sequences.
    #[serde(skip)]
    pending_events: Vec<ServerEventEnvelope>,
    #[serde(default)]
    workspace_events: Vec<WorkspaceEventEnvelope>,
    #[serde(skip)]
    pending_workspace_events: Vec<WorkspaceEventEnvelope>,
    /// Latest `SessionRosterChanged` per session. Presence is live state, so
    /// it is kept out of the retained window and the durable feed.
    #[serde(skip)]
    rosters: BTreeMap<AgentSessionId, ServerEventEnvelope>,
    #[serde(default = "default_event_retention")]
    retention_limit: usize,
    /// Wakes event subscriptions after an append.
    #[serde(skip)]
    changes: event_journal::ChangeSignal,
}

#[derive(Clone, Debug)]
struct PersistedBackendState {
    sessions: loom_session::SessionManagerState,
    workspace_records: loom_session::WorkspaceManagerState,
    journal: EventJournal,
    session_policies: BTreeMap<AgentSessionId, ApprovalPolicy>,
    auto_approve_actions: BTreeMap<AgentSessionId, bool>,
    provider_configs: Vec<ProviderConfig>,
    provider_health: BTreeMap<ProviderId, ProviderHealth>,
    provider_usage_limits: BTreeMap<ProviderId, loom_model::UsageLimits>,
    workspace_configs: BTreeMap<WorkspaceId, WorkspaceConfig>,
    provider_usage: UsageLedger,
    idempotency: BTreeMap<loom_core::RequestId, IdempotencyRecord>,
}

#[derive(Clone)]
struct PersistedRunSummary {
    snapshot: AgentRunSnapshot,
    usage: UsageSnapshot,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PersistedSessionFilesystem {
    filesystem: loom_sessionfs::WorkspaceStateSnapshot,
    #[serde(skip)]
    repositories: BTreeMap<RepositoryId, SessionRepository>,
    #[serde(skip)]
    directories: Vec<SessionDirectory>,
}

/// One agent run owned by the backend.
///
/// The runtime lock is held only while a step is executing. Reads and control
/// requests use the cached state and the control handle instead, so a running
/// model call never blocks another request.
struct RunHandle {
    run_id: loom_core::RunId,
    session_id: AgentSessionId,
    runtime: Mutex<AgentRuntime>,
    control: RunControl,
    state: Mutex<AgentRuntimeState>,
    message_fragments: Mutex<MessageFragmentState>,
    activity_deltas: Mutex<PendingActivityDeltas>,
    message_checkpoint: Mutex<MessageCheckpointCursor>,
    event_gate: Mutex<()>,
    fragment_wake: Condvar,
    running: Mutex<bool>,
    idle: Condvar,
    failure: Mutex<Option<LoomError>>,
    worker: Mutex<Option<run_executor::RunTask>>,
    /// A model switch accepted while a turn was in flight, applied by the run
    /// worker before its next turn.
    pending_model: Mutex<Option<PendingModelSwitch>>,
    /// A provider replacement accepted while a turn was in flight, applied by
    /// the run worker before its next request so a replaced API key reaches a
    /// registered run.
    pending_provider: Mutex<Option<Box<dyn ModelProvider>>>,
    /// The newest queued direction a person withdrew while a turn was in
    /// flight. The run worker drops everything up to it at its next boundary,
    /// before delivering, so a withdrawn direction never reaches the agent.
    discard_directions_through: AtomicU64,
    /// Unix timestamp (ms) when this handle was last accessed or mutated, used
    /// to evict settled idle runtimes back to lazy persistence.
    last_touched_ms: AtomicU64,
}

/// A resolved model switch waiting for the run to reach its next turn.
struct PendingModelSwitch {
    model: ModelId,
    provider: Box<dyn ModelProvider>,
    pin: loom_core::RunCredentialPin,
    input_cost_micros_per_1k: u64,
    output_cost_micros_per_1k: u64,
}

struct MessageCheckpointCursor {
    attempt_id: RunAttemptId,
    message_count: usize,
}

#[derive(Default)]
struct MessageFragmentState {
    active_message_ordinal: Option<u64>,
    positions: BTreeMap<u64, MessageFragmentPosition>,
    pending: BTreeMap<u64, PendingMessageFragments>,
    pending_bytes: usize,
    pending_since: Option<Instant>,
}

#[derive(Default)]
struct PendingActivityDeltas {
    by_id: BTreeMap<ActivityId, AgentActivityRecord>,
    appended_order: Vec<ActivityId>,
}

impl PendingActivityDeltas {
    fn ordered_values(&self) -> Vec<AgentActivityRecord> {
        let appended = self.appended_order.iter().copied().collect::<BTreeSet<_>>();
        self.by_id
            .iter()
            .filter(|(id, _)| !appended.contains(id))
            .map(|(_, activity)| activity.clone())
            .chain(
                self.appended_order
                    .iter()
                    .filter_map(|id| self.by_id.get(id).cloned()),
            )
            .collect()
    }
}

#[derive(Default)]
struct PendingMessageFragments {
    content: String,
    committed_bytes: usize,
}

#[derive(Clone, Copy)]
struct MessageFragmentPosition {
    ordinal: u64,
    fragment_ordinal: u64,
    byte_offset: u64,
}

/// Whether a control request pauses a run or ends it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RunStop {
    Interrupt,
    Pause,
}

/// How long a control request waits for a running step to honour it.
const CONTROL_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long shutdown waits for each run to settle before proceeding without
/// joining it. A cancelled command terminates immediately; only a step that
/// cannot observe cancellation (for example a blocked HTTP read) lingers.
const SHUTDOWN_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an operation that needs exclusive runtime access waits for a step
/// that is already finishing. A run that is genuinely busy is reported as a
/// retryable conflict instead.
const ENTRY_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
/// Batch streamed transcript writes until this amount is buffered or the
/// oldest pending bytes have waited this long.
const MESSAGE_FRAGMENT_BATCH_BYTES: usize = 32 * 1024;
const MESSAGE_FRAGMENT_BATCH_INTERVAL: Duration = Duration::from_millis(50);

struct StartRunInput {
    session_id: AgentSessionId,
    project_task_id: Option<loom_core::TaskId>,
    task: String,
    model: ModelId,
    system_instructions: Option<String>,
    repository_instructions: Option<String>,
    options: AgentRuntimeOptions,
}

pub struct InProcessBackend {
    node_id: String,
    node_name: String,
    session_service: SessionService,
    workspace_service: WorkspaceService,
    run_service: RunService,
    journal: Mutex<EventJournal>,
    last_feed_pruned_sequence: AtomicU64,
    feed_bytes_since_prune: AtomicUsize,
    session_filesystem_service: SessionFilesystemService,
    repository_service: RepositoryService,
    process_service: ProcessService,
    terminals: TerminalManager,
    resource_monitor: Mutex<ResourceMonitor>,
    supported_capabilities: CapabilitySet,
    providers: ProviderRegistry,
    credentials: CredentialService,
    /// Participant-owned provider credentials, session selections, and run
    /// pins. Secrets stay in the backend's private credential store.
    provider_credentials: Arc<ProviderCredentialService>,
    persistence: Option<Arc<dyn Persistence>>,
    run_executor: RunExecutor,
    session_root_base: PathBuf,
    /// Per-instance root for session build output. Present for a durable
    /// backend, absent for the in-memory one.
    build_cache_base: Option<PathBuf>,
    /// How much build output is kept, and for how long.
    build_cache_retention: crate::build_cache::BuildCacheRetention,
    /// Configured archive-retention policy; read through
    /// [`InProcessBackend::archive_retention`].
    archive_retention: Mutex<loom_protocol::ArchiveRetentionPolicy>,
    /// Whether the policy in effect is the one stored in durable state, either
    /// loaded when this backend opened or written by a later change; read
    /// through [`InProcessBackend::archive_retention_is_stored`].
    archive_retention_stored: AtomicBool,
    /// Whether a `run_command` call that provably only reads is classified as a
    /// read action instead of a command action; read through
    /// [`InProcessBackend::read_only_commands`].
    ///
    /// This is the operator opt-in from `--read-only-commands` or
    /// `LOOM_READ_ONLY_COMMANDS`, never a default: the shipped value keeps every
    /// command a command.
    read_only_commands: AtomicBool,
    idempotency_store: IdempotencyStore,
    admissions: AdmissionService,
    fleet: FleetService,
    /// Participant directory, session grants, and connection presence.
    access: Arc<AccessService>,
    /// GitHub sign-in policy and pending sign-ins for people.
    identity: IdentityService,
    /// The sign-in credentials a listener hands out and keeps durable, and the
    /// store that authenticates them. An in-process backend has no listener and
    /// issues none.
    person_tokens: Mutex<PersonTokenState>,
    /// Per-run ordering of people's directions and control actions.
    collaboration: CollaborationService,
    self_reference: Mutex<Weak<InProcessBackend>>,
    request_lifecycle: RwLock<u8>,
    /// Lock-free mirror of `request_lifecycle != 0` so in-flight run workers
    /// and internal schedulers observe shutdown without contending on the
    /// write lock `shutdown()` holds while joining them.
    shutting_down: AtomicBool,
    persistence_failed: AtomicBool,
    /// Serialises a full state save against run checkpoints. The save holds the
    /// write side from the snapshot it takes to the transaction it commits, and
    /// a run checkpoint holds the read side, so no checkpoint can commit a row
    /// inside a save's snapshot window: a save would otherwise write an older
    /// activity, transcript or tool-call set over the rows the checkpoint had
    /// just committed. Writers that must not interleave with a save (child
    /// creation, sign-in credentials) hold the read side too.
    state_persist_gate: RwLock<()>,
    /// Serializes session deletion with the retention sweep, so no caller ever
    /// observes a partially deleted session.
    archive_gate: Mutex<()>,
    /// Project moves in flight on this worker.
    project_transfers: backend::ProjectTransfers,
    /// Loopback HTTP MCP bridge exposing session-scoped project tools to ACP
    /// harnesses (such as `agy acp`).
    acp_mcp: acp_mcp::AcpMcpBridge,
    /// Notified whenever a run settles or shutdown begins so memory-headroom
    /// waiters wake immediately instead of sleeping a full poll interval.
    run_settled_signal: (Mutex<u64>, Condvar),
    #[cfg(test)]
    fail_next_state_save: AtomicBool,
    #[cfg(test)]
    project_cancellation_failpoint: AtomicUsize,
    /// A check a test substitutes for the rebase's documented check set, so the
    /// test does not invoke a real toolchain.
    #[cfg(test)]
    pub(crate) project_child_rebase_check:
        Mutex<Option<(String, Vec<String>, std::time::Duration)>>,
}

/// The sign-in credentials this worker hands out, and the store that
/// authenticates them.
#[derive(Default)]
struct PersonTokenState {
    /// The token store of the listener serving this backend, when one attached
    /// it.
    store: Option<Arc<AuthTokenStore>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateProjectTaskArguments {
    child_name: String,
    intent: String,
    #[serde(default)]
    model_id: Option<String>,
    /// The kind of work, which the project's child model policy may map to a
    /// model.
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    context_references: Vec<TaskContextReference>,
    #[serde(default)]
    dependencies: Vec<loom_core::TaskId>,
    #[serde(default)]
    permissions: loom_core::ProjectAgentPermissions,
    /// The files a code child's commit may touch, as an allowlist.
    #[serde(default)]
    paths: Option<Vec<String>>,
    /// The files a code child's commit may not touch, which is the inverse of
    /// `paths`.
    #[serde(default)]
    out_of_scope: Option<Vec<String>>,
    /// The revision a code child's checkout is created from: `current` (the
    /// parent's current revision, the default) or a commit of the parent
    /// repository.
    #[serde(default)]
    base: Option<String>,
    /// Whether the child is told to replay its own commits onto the parent's
    /// current revision before it reports.
    #[serde(default)]
    rebase_before_report: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendProjectAgentMessageArguments {
    #[serde(default)]
    target_session_id: Option<AgentSessionId>,
    /// Optional task context for this message; it does not select a recipient.
    #[serde(default)]
    task_id: Option<loom_core::TaskId>,
    kind: loom_core::AgentMessageKind,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListProjectChildrenArguments {
    /// Optional direct-child task selector. When given, only that child is
    /// listed and its stored result message is returned in full.
    #[serde(default)]
    task_id: Option<loom_core::TaskId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListProjectMessageRecipientsArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitForProjectChildrenArguments {
    task_ids: Vec<loom_core::TaskId>,
    /// What the wait collects: everything that stopped (`ready`, today's
    /// behaviour), or only the children that reached a terminal state.
    #[serde(default)]
    until: ProjectChildWaitUntil,
}

/// What one `wait_for_project_children` call collects.
///
/// The wait itself ends at the same moment either way, because a child that is
/// parked cannot finish without a person or a control action, so waiting past
/// it would park the manager indefinitely. What changes is what the result
/// lists: `terminal` returns only the children that produced their final
/// state and names the parked ones separately.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ProjectChildWaitUntil {
    /// Every child that stopped, terminal or parked.
    #[default]
    Ready,
    /// Only children that completed, failed, or were cancelled.
    Terminal,
}

/// What a manager reports when it lands a reviewed child result itself.
///
/// The revision is where the reviewed change now lives in the parent
/// repository and the evidence says how it got there; both are recorded, so a
/// landing Loom did not perform is traceable instead of implicit.
pub(crate) struct ProjectChildLanding {
    pub(crate) revision: String,
    pub(crate) evidence: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlProjectChildArguments {
    task_id: loom_core::TaskId,
    action: ProjectChildControlAction,
    /// The revision that carries the reviewed change, required by `mark_landed`.
    #[serde(default)]
    revision: Option<String>,
    /// The manager's note on how it landed the reviewed change.
    #[serde(default)]
    evidence: Option<String>,
    /// The revision a `rebase` action replays the child's own commits onto.
    #[serde(default)]
    onto: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewProjectChildArguments {
    task_id: loom_core::TaskId,
    /// How to render the reviewed checkout. A review that names no mode asks
    /// for the summary, which is small whatever the size of the change.
    #[serde(default)]
    mode: ProjectChildReviewMode,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    max_bytes: Option<u64>,
    #[serde(default)]
    context: Option<u64>,
}

/// How `review_project_child` renders a reviewed child checkout.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ProjectChildReviewMode {
    /// Paths, line counts, commit subjects and patch ids, without patch bodies.
    #[default]
    Stat,
    /// A bounded patch that names every truncation.
    Diff,
}

/// What one review of a child checkout asks for.
pub(crate) struct ProjectChildReviewRequest<'a> {
    pub(crate) mode: ProjectChildReviewMode,
    /// Paths a `diff` review is limited to; empty means every changed path.
    pub(crate) paths: &'a [String],
    /// Byte budget of one file's patch, and of a `stat` review's listings.
    pub(crate) max_bytes: usize,
    /// Unified context lines around each change in a `diff` review.
    pub(crate) context: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadProjectChildFileArguments {
    task_id: loom_core::TaskId,
    path: String,
    #[serde(default)]
    line_start: Option<u64>,
    #[serde(default)]
    line_end: Option<u64>,
}

/// What one review of a child checkout found.
///
/// A `stat` review fills `stat` and `commits` and leaves `diff` empty; a `diff`
/// review fills `diff` and leaves `stat` and `commits` empty. Either way the
/// worktree record and checkout status stay, so a caller keeps the context it
/// had before the review grew a mode.
pub(crate) struct ProjectChildReviewView {
    pub(crate) worktree: ProjectWorktreeRecord,
    pub(crate) status: loom_core::GitRepositoryStatus,
    pub(crate) stat: Vec<loom_core::GitRevisionFileStat>,
    pub(crate) commits: Vec<loom_vcs::GitCommitPatch>,
    pub(crate) diff: Option<loom_core::GitRevisionDiff>,
}

/// An exact line range of one file in a reviewed child checkout.
pub(crate) struct ProjectChildFileSlice {
    pub(crate) path: String,
    pub(crate) line_start: usize,
    pub(crate) line_end: usize,
    pub(crate) total_lines: usize,
    pub(crate) lines: Vec<String>,
    /// Whether the byte budget ended the range before its last requested line.
    pub(crate) truncated: bool,
}

/// Why a manager lands a child commit its declaration leaves out of scope.
///
/// The reason is stored on the worktree record together with the accepted
/// out-of-scope paths, so a deviation from the declared scope is traceable
/// instead of implicit.
pub(crate) struct ProjectChildScopeOverrideRequest {
    pub(crate) reason: String,
}

/// What one integration of a reviewed child is asked to land.
///
/// The strategy and the merge override are the manager's tool-level choices, so
/// a wire request that names neither integrates with the default fast-forward
/// and never overrides a repository rule.
pub(crate) struct ProjectChildIntegrationRequest {
    pub(crate) expected_parent_revision: String,
    pub(crate) scope_override: Option<ProjectChildScopeOverrideRequest>,
    pub(crate) strategy: loom_core::ProjectWorktreeIntegrationStrategy,
    pub(crate) allow_merge: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntegrateProjectChildArguments {
    task_id: loom_core::TaskId,
    expected_parent_revision: String,
    /// The strategy the integration uses; a fast-forward when omitted.
    #[serde(default)]
    strategy: loom_core::ProjectWorktreeIntegrationStrategy,
    /// Whether a merge may override a repository rule that forbids merge
    /// commits.
    #[serde(default)]
    allow_merge: bool,
    /// Whether a commit outside the declared file scope may land anyway.
    #[serde(default)]
    allow_out_of_scope: bool,
    /// Why a commit outside the declared file scope is landed; required with
    /// `allow_out_of_scope` and recorded with the override.
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct ProjectAgentToolGrants {
    delegation: bool,
    messaging: bool,
    branch_messaging: bool,
    inspection: bool,
    child_control: bool,
    worktree: bool,
    review: bool,
    integration: bool,
}

impl ProjectAgentToolGrants {
    fn any(self) -> bool {
        self.delegation
            || self.messaging
            || self.branch_messaging
            || self.inspection
            || self.child_control
            || self.worktree
            || self.review
            || self.integration
    }

    fn from_options(options: &loom_agent::AgentRuntimeOptions) -> Self {
        Self {
            delegation: options.project_delegation_enabled,
            messaging: options.project_messaging_enabled,
            branch_messaging: options.project_branch_messaging_enabled,
            inspection: options.project_inspection_enabled,
            child_control: options.project_child_control_enabled,
            worktree: options.project_worktree_enabled,
            review: options.project_review_enabled,
            integration: options.project_integration_enabled,
        }
    }

    fn apply_to_options(self, options: &mut loom_agent::AgentRuntimeOptions) {
        options.project_delegation_enabled = self.delegation;
        options.project_messaging_enabled = self.messaging;
        options.project_branch_messaging_enabled = self.branch_messaging;
        options.project_inspection_enabled = self.inspection;
        options.project_child_control_enabled = self.child_control;
        options.project_worktree_enabled = self.worktree;
        options.project_review_enabled = self.review;
        options.project_integration_enabled = self.integration;
    }
}

#[derive(Clone, Copy)]
enum ProjectAgentPermission {
    Delegation,
    BranchMessaging,
    ChildControl,
    Inspection,
    WorktreeCreation,
    Review,
    Integration,
}

impl ProjectAgentPermission {
    fn is_granted(self, permissions: loom_core::ProjectAgentPermissions) -> bool {
        match self {
            Self::Delegation => permissions.delegation,
            Self::BranchMessaging => permissions.branch_messaging,
            Self::ChildControl => permissions.child_control,
            Self::Inspection => permissions.inspection,
            Self::WorktreeCreation => permissions.worktree_creation,
            Self::Review => permissions.review,
            Self::Integration => permissions.integration,
        }
    }
}

struct ProjectAgentTools {
    backend: Weak<InProcessBackend>,
    session_id: AgentSessionId,
    project_id: ProjectId,
    model_id: ModelId,
    can_delegate: bool,
    can_delegate_code: bool,
    can_message: bool,
    can_branch_message: bool,
    can_inspect_children: bool,
    can_wait_children: bool,
    can_control_children: bool,
    can_review_children: bool,
    can_integrate_children: bool,
}

struct ResourceMonitor {
    /// `None` when the platform could not initialize `sysinfo`; the worker
    /// then reports no CPU or memory figures instead of failing to start.
    system: Option<System>,
    has_cpu_baseline: bool,
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        let system = System::new()
            .inspect_err(|error| log::warn!("resource monitoring is unavailable: {error}"))
            .ok();
        Self {
            system,
            has_cpu_baseline: false,
        }
    }
}

#[derive(Clone)]
pub struct InProcessConnection {
    backend: Arc<InProcessBackend>,
    negotiated_capabilities: Arc<Mutex<Option<CapabilitySet>>>,
    /// What the connection authenticated with, and the person it is bound to
    /// now.
    ///
    /// Identity is mutable because a GitHub sign-in binds a person to a
    /// connection that was accepted without a credential, and a sign-out
    /// releases that person again. Every clone of a connection shares it.
    identity: Arc<Mutex<ConnectionIdentity>>,
    /// Whether the connection was accepted without a credential because GitHub
    /// sign-in is enabled on this worker. Such a connection may only negotiate,
    /// discover capabilities, read worker status and the current participant,
    /// and sign in or out until a person signs in on it.
    pre_login: bool,
    /// Most bytes one response this connection sends may carry.
    ///
    /// The events batch is the one response that grows with journal size, so it
    /// is bounded to this many bytes. `None` means the connection has no frame
    /// transport to fit (an in-process caller), so the batch is bounded by event
    /// count alone. The remote listener sets it from
    /// [`RemoteServerConfig::max_frame_bytes`], because the server must not send
    /// a frame larger than the limit it advertises to its clients.
    max_response_bytes: Option<usize>,
}

/// The mutable identity of one connection.
#[derive(Default)]
struct ConnectionIdentity {
    /// The operator token the connection authenticated with, if any.
    auth: Option<AuthSession>,
    /// The person this connection is bound to, whether the token named them or
    /// a GitHub sign-in did.
    participant: Option<loom_core::ParticipantIdentity>,
    /// The live presence of that person. Dropping the last clone of the
    /// connection removes it from the roster.
    presence: Option<Arc<ConnectionPresence>>,
    /// The token id of the credential a GitHub sign-in on this connection
    /// issued. Only the id is kept, never the value: the client holds that.
    ///
    /// A sign-out revokes it, so the credential a pre-login connection's
    /// sign-in handed out stops working even though that connection carries
    /// no credential of its own.
    person_token: Option<String>,
}

impl InProcessConnection {
    pub fn disconnected(backend: Arc<InProcessBackend>) -> Self {
        Self {
            backend,
            negotiated_capabilities: Arc::new(Mutex::new(None)),
            identity: Arc::new(Mutex::new(ConnectionIdentity::default())),
            pre_login: false,
            max_response_bytes: None,
        }
    }

    /// The person this connection is bound to, if any.
    pub fn participant(&self) -> Option<loom_core::ParticipantIdentity> {
        self.identity_state().ok()?.participant.clone()
    }

    /// Presence handle of this connection, so a transport can refresh
    /// liveness and observe revocation.
    pub fn presence(&self) -> Option<Arc<ConnectionPresence>> {
        self.identity_state().ok()?.presence.clone()
    }

    /// Whether the connection is waiting for a person to sign in before it may
    /// do anything else.
    pub fn awaits_sign_in(&self) -> bool {
        self.pre_login && self.participant().is_none()
    }

    /// Bounds every response this connection sends to `max_response_bytes`.
    ///
    /// A frame transport applies its own configured frame limit, so a response
    /// this worker sends never exceeds the bound its clients check against.
    pub(crate) fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = Some(max_response_bytes);
        self
    }

    fn identity_state(&self) -> Result<MutexGuard<'_, ConnectionIdentity>> {
        self.identity.lock().map_err(|_| {
            LoomError::new(
                ErrorCode::Internal,
                "connection identity lock was poisoned",
                true,
            )
        })
    }

    /// The operator credential this connection authenticated with, if any.
    fn auth_session(&self) -> Option<AuthSession> {
        self.identity_state().ok()?.auth.clone()
    }

    /// Records the credential a sign-in on this connection issued, so signing
    /// out can revoke it.
    pub(crate) fn remember_person_token(&self, token_id: String) {
        if let Ok(mut state) = self.identity_state() {
            state.person_token = Some(token_id);
        }
    }

    /// Takes the credential this connection's sign-in issued, if any.
    fn take_person_token(&self) -> Option<String> {
        self.identity_state().ok()?.person_token.take()
    }

    fn authorized_capabilities(&self) -> CapabilitySet {
        self.auth_session()
            .and_then(|auth| auth.scope().capabilities.clone())
            .unwrap_or_else(|| self.backend.supported_capabilities.clone())
    }
}

#[cfg(test)]
mod tests;
