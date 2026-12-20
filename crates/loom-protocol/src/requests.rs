use super::*;

/// How much activity content a client asks a read to carry.
///
/// This is a request projection, not a permission: the backend answers the
/// same records at every level and only empties the content the level does
/// not render. `Replies` carries the agent's replies plus a blocking approval
/// or input prompt, with no reasoning and no tool content; `Activity` carries
/// replies and tool activity without provider reasoning, with tool arguments
/// and results bounded to a preview; `Reasoning` adds provider reasoning to
/// that; `Full` carries everything. The whole content of one call is read with
/// `GetAgentRunToolActivity`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityDetail {
    Replies,
    Activity,
    Reasoning,
    #[default]
    Full,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ControlRequest {
    Negotiate {
        client_version: ProtocolVersion,
        capabilities: CapabilitySet,
    },

    DiscoverCapabilities,

    GetWorkerNodeStatus {
        /// [`CapabilitySet::digest`] of the list the caller already holds for
        /// this worker. An answer whose list has that digest omits it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known_capabilities: Option<u64>,
    },

    GetArchiveRetentionPolicy,

    /// Replaces the archive-retention policy this worker applies. The policy is
    /// stored in durable state, so it survives a restart, and the sweep reads
    /// it at the start of every round.
    SetArchiveRetentionPolicy {
        policy: ArchiveRetentionPolicy,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WorkspaceRequest {
    CreateWorkspace {
        name: String,
    },

    RegisterWorkspace {
        workspace: WorkspaceRecord,
    },

    ListWorkspaces,

    RenameWorkspace {
        workspace_id: WorkspaceId,
        name: String,
    },

    ListWorkspaceSessions {
        workspace_id: WorkspaceId,
        include_archived: bool,
    },

    CreateAgentSessionInWorkspace {
        workspace_id: WorkspaceId,
        name: String,
    },

    GetWorkspaceConfigForWorkspace {
        workspace_id: WorkspaceId,
    },

    SetWorkspaceConfigForWorkspace {
        workspace_id: WorkspaceId,
        config: WorkspaceConfig,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RepositoryRequest {
    AttachSessionRepository {
        session_id: AgentSessionId,
        source: String,
        path: String,
        revision: Option<String>,
        /// Reuse the worker node's cached clone of `source` when one exists
        /// instead of cloning from the network again.
        #[serde(default)]
        reuse_local: bool,
    },

    ListSessionRepositories {
        session_id: AgentSessionId,
    },

    /// The first source of many sessions at once, so a list of sessions does
    /// not need two reads per row. A session the caller may not read is left
    /// out of the answer.
    ListSessionSources {
        session_ids: Vec<AgentSessionId>,
    },

    DetachSessionRepository {
        session_id: AgentSessionId,
        repository_id: RepositoryId,
    },

    /// Search repositories the authenticated GitHub account can access. The
    /// query must contain at least two characters; the worker fetches the
    /// account's owned, collaborator, and organization-member repositories and
    /// filters them locally.
    SearchGitHubRepositories {
        query: String,
        /// Session the search is for. A connection bound to a person must name
        /// a session it owns: only a session owner may browse with the
        /// worker's GitHub credential. Operator connections may omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<AgentSessionId>,
    },

    /// List repositories already cloned and cached on this worker node.
    ListClonedRepositories,

    GetSessionVcsStatus {
        session_id: AgentSessionId,
        repository_id: RepositoryId,
    },

    GetSessionVcsDiff {
        session_id: AgentSessionId,
        repository_id: RepositoryId,
        path: Option<String>,
        staged: bool,
    },

    GetSessionVcsBranches {
        session_id: AgentSessionId,
        repository_id: RepositoryId,
    },

    GetSessionVcsConflicts {
        session_id: AgentSessionId,
        repository_id: RepositoryId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FilesystemRequest {
    ImportSessionDirectory {
        session_id: AgentSessionId,
        source: String,
        path: String,
    },

    AttachSessionDirectory {
        session_id: AgentSessionId,
        source: String,
        path: String,
    },

    ListSessionDirectories {
        session_id: AgentSessionId,
    },

    DetachSessionDirectory {
        session_id: AgentSessionId,
        path: String,
    },

    GetSessionFilesystemSnapshot {
        session_id: AgentSessionId,
    },

    GetSessionFilesystemChanges {
        session_id: AgentSessionId,
        after_sequence: Option<EventSequence>,
    },

    ReadSessionFile {
        session_id: AgentSessionId,
        path: String,
    },

    ApplySessionFilesystemEdit {
        session_id: AgentSessionId,
        edit: WorkspaceEdit,
    },

    TakeSessionFilesystemControl {
        session_id: AgentSessionId,
        control: WorkspaceControl,
    },

    CreateSessionCheckpoint {
        session_id: AgentSessionId,
        label: String,
    },

    RevertSessionCheckpoint {
        session_id: AgentSessionId,
        checkpoint_id: loom_core::CheckpointId,
    },

    UndoSessionEdit {
        session_id: AgentSessionId,
    },

    GetSessionContextFiles {
        session_id: AgentSessionId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SessionRequest {
    SetSessionApprovalPolicy {
        session_id: AgentSessionId,
        policy: loom_core::ApprovalPolicy,
        auto_approve_actions: Option<bool>,
    },

    GetAgentSession {
        session_id: AgentSessionId,
    },

    GetAgentSessionSnapshot {
        session_id: AgentSessionId,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    /// Returns session/run metadata without materializing the run transcript.
    /// Clients can load conversation history through the bounded message-page API.
    GetAgentSessionSnapshotMetadata {
        session_id: AgentSessionId,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    GetAgentSessionInitialState {
        session_id: AgentSessionId,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    RenameAgentSession {
        session_id: AgentSessionId,
        name: String,
    },

    /// Sets the session's durable goal. The backend trims and validates the
    /// text before it changes any state. `None` clears the goal.
    SetAgentSessionGoal {
        session_id: AgentSessionId,
        goal: Option<String>,
    },

    /// Records who chose a session's current title, so a person can pin a
    /// project's name (or hand it back to automation) without renaming it.
    SetAgentSessionTitleSource {
        session_id: AgentSessionId,
        source: loom_core::SessionTitleSource,
    },

    ArchiveAgentSession {
        session_id: AgentSessionId,
    },

    /// Returns an archived session to `Idle` and keeps its transcript,
    /// checkpoints, files, and checkouts. A project root restores the
    /// descendants archived together with it.
    RestoreAgentSession {
        session_id: AgentSessionId,
    },

    /// Permanently removes an archived session and its stored history.
    DeleteAgentSession {
        session_id: AgentSessionId,
        force: bool,
    },

    ForkAgentSession {
        session_id: AgentSessionId,
        name: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EventsRequest {
    GetSessionEvents {
        session_id: Option<AgentSessionId>,
        /// Workspace-wide event stream scope. Mutually exclusive with `session_id`.
        #[serde(default)]
        workspace_id: Option<WorkspaceId>,
        /// Last global event sequence processed for the selected scope. Workspace event
        /// sequences can have gaps because unrelated workspaces share the global counter.
        after_sequence: Option<EventSequence>,
        /// Backend-instance identity paired with `after_sequence`.
        #[serde(default)]
        stream_epoch: Option<String>,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    GetRecentSessionEvents {
        session_id: AgentSessionId,
        limit: u32,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    /// A workspace's session lifecycle feed.
    ///
    /// A client that lists a workspace's sessions needs to know when another
    /// client creates, renames, re-states, or archives one of them. The
    /// workspace-scoped [`Self::GetSessionEvents`] answer would tell it, but it
    /// also carries every run's streamed transcript, which no session list
    /// renders. This request is the same subscription narrowed to the events
    /// that change the session catalog: session creation, forking, rename, goal,
    /// title source, state, archive, and restore, plus the project records a
    /// delegated child changes.
    ///
    /// The cursor is the workspace feed's own sequence, so a client follows this
    /// feed exactly like the unfiltered one and needs no second cursor.
    GetWorkspaceSessionEvents {
        workspace_id: WorkspaceId,
        /// Last workspace feed sequence processed for this scope.
        after_sequence: Option<EventSequence>,
        /// Backend-instance identity paired with `after_sequence`.
        #[serde(default)]
        stream_epoch: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RunRequest {
    StartSessionAgentRun {
        session_id: AgentSessionId,
        task: String,
        model: ModelId,
        system_instructions: Option<String>,
        repository_instructions: Option<String>,
    },

    StartSessionAgentRunWithOptions {
        session_id: AgentSessionId,
        task: String,
        model: ModelId,
        system_instructions: Option<String>,
        repository_instructions: Option<String>,
        limits: SessionLimits,
        context: ContextAssemblyOptions,
    },

    GetAgentRun {
        run_id: RunId,
    },

    /// Continues `run_id` with `model` from its next turn. A switch asked for
    /// while a turn is in flight applies at the turn boundary.
    SetAgentRunModel {
        run_id: RunId,
        model: ModelId,
    },

    GetAgentRunMessagePage {
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: u32,
    },

    GetAgentRunTranscriptPage {
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: u32,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    /// Activities of a run older than a timeline position, newest page first.
    /// Continues the page an initial state read starts.
    GetAgentRunActivityPage {
        run_id: RunId,
        before_timeline_ordinal: u64,
        limit: u32,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    /// The whole record of one tool call, which reduced detail levels bound.
    GetAgentRunToolActivity {
        run_id: RunId,
        tool_call_id: loom_core::ToolCallId,
    },

    GetAgentRunMessageContentRange {
        run_id: RunId,
        message_ordinal: u64,
        byte_offset: u64,
        length: u32,
    },

    GetAgentRunSnapshot {
        run_id: RunId,
        /// Content projection for this read; an omitted field means `full`.
        #[serde(default)]
        activity_detail: ActivityDetail,
    },

    GetRunCheckpoint {
        run_id: RunId,
    },

    ApproveAgentAction {
        run_id: RunId,
        attempt_id: loom_core::RunAttemptId,
        expected_control_revision: u64,
        tool_call_id: ToolCallId,
    },

    RejectAgentAction {
        run_id: RunId,
        attempt_id: loom_core::RunAttemptId,
        expected_control_revision: u64,
        tool_call_id: ToolCallId,
        reason: Option<String>,
    },

    SendAgentMessage {
        run_id: RunId,
        attempt_id: loom_core::RunAttemptId,
        expected_control_revision: u64,
        message: String,
    },

    InterruptAgentRun {
        run_id: RunId,
    },

    RetryAgentStep {
        run_id: RunId,
    },

    PauseAgentRun {
        run_id: RunId,
    },

    ResumeAgentRun {
        run_id: RunId,
    },

    RetryAgentFromCheckpoint {
        run_id: RunId,
        checkpoint_id: loom_core::CheckpointId,
    },

    AttachRunEvidence {
        run_id: RunId,
        evidence: Vec<loom_core::EvidenceLink>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ProviderRequest {
    ListModels,

    ListProviders,

    ConfigureGitHubCopilot {
        access_token: String,
    },

    ConfigureApiKeyProvider {
        provider_id: ProviderId,
        api_key: String,
    },

    RemoveApiKeyProvider {
        provider_id: ProviderId,
    },

    /// Registers an operator-supplied OpenAI-compatible provider, such as an
    /// OpenCode Go or OpenCode Zen gateway. The models keep the order they are
    /// given in, so the first one is the provider's default, and a provider of
    /// the same id is redefined in place rather than duplicated.
    ConfigureOpenAiCompatibleProvider {
        provider_id: ProviderId,
        endpoint: String,
        models: Vec<ModelId>,
    },

    /// Removes an operator-supplied OpenAI-compatible provider and the API key
    /// stored for it. A built-in provider is refused.
    RemoveProvider {
        provider_id: ProviderId,
    },

    StartGitHubCopilotLogin,

    GetGitHubCopilotLoginStatus {
        login_id: String,
    },

    ConfigureGitHubRepository {
        access_token: String,
    },

    StartGitHubRepositoryLogin,

    GetGitHubRepositoryLoginStatus {
        login_id: String,
    },

    GetGitHubRepositoryAccess,

    ConfigureGitHubWriteAccess {
        enabled: bool,
    },

    GetGitHubWriteAccess,

    DiscoverProviderModels {
        provider_id: ProviderId,
    },

    GetProviderHealth {
        provider_id: ProviderId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum UsageRequest {
    GetRunUsage { run_id: RunId },

    GetSessionUsage { session_id: AgentSessionId },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ContextRequest {
    InspectAgentContext { run_id: RunId },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum TerminalRequest {
    OpenSessionTerminal {
        session_id: AgentSessionId,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
    },

    WriteSessionTerminalInput {
        session_id: AgentSessionId,
        terminal_id: loom_core::TerminalId,
        input: String,
    },

    ResizeSessionTerminal {
        session_id: AgentSessionId,
        terminal_id: loom_core::TerminalId,
        rows: u16,
        columns: u16,
    },

    GetSessionTerminalEvents {
        session_id: AgentSessionId,
        terminal_id: loom_core::TerminalId,
        after_sequence: Option<EventSequence>,
    },

    CancelSessionTerminal {
        session_id: AgentSessionId,
        terminal_id: loom_core::TerminalId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum TaskRequest {
    StartSessionTask {
        session_id: AgentSessionId,
        spec: TaskSpec,
    },

    ListSessionTasks {
        session_id: AgentSessionId,
    },

    GetSessionTask {
        session_id: AgentSessionId,
        task_id: loom_core::TaskId,
    },

    GetSessionTaskEvents {
        session_id: AgentSessionId,
        task_id: loom_core::TaskId,
        after_sequence: Option<EventSequence>,
    },

    CancelSessionTask {
        session_id: AgentSessionId,
        task_id: loom_core::TaskId,
    },

    GetSessionTaskEvidence {
        session_id: AgentSessionId,
        task_id: loom_core::TaskId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ProjectRequest {
    GetProjectSnapshot {
        project_id: ProjectId,
    },

    GetProjectSnapshotForSession {
        session_id: AgentSessionId,
    },

    /// The project snapshots of many sessions at once, so a list of sessions
    /// does not need one read per row. A project's snapshot answers for every
    /// agent it carries, so it appears once however many were named, and a
    /// session the caller may not read is left out.
    GetProjectSnapshotsForSessions {
        session_ids: Vec<AgentSessionId>,
    },

    /// Reads what moving a project to another worker would leave behind
    /// (protocol 12.3): running work that refuses the move, and local Git state
    /// and mounted folders it does not carry. Changes nothing.
    PreflightProjectMigration {
        project_id: AgentSessionId,
    },

    /// Serves one chunk of a project's serialized stored state (protocol 12.3).
    ///
    /// The chunk at `offset` 0 runs the preflight, refuses a project with
    /// running work, refuses one with local state unless
    /// `acknowledge_local_state` is set, and takes the snapshot later chunks
    /// read. The answer carries the total size and digest. At most
    /// `max_bytes` (and never more than the worker's chunk limit) come back.
    ExportProject {
        project_id: AgentSessionId,
        acknowledge_local_state: bool,
        offset: u64,
        max_bytes: u32,
    },

    /// Delivers one chunk of an exported project to this worker (protocol
    /// 12.3). Chunks arrive in order under one client-chosen `upload_id`,
    /// starting at offset 0; the chunk that completes `total_bytes` imports the
    /// project under `workspace_id` and makes the caller its owner.
    ImportProject {
        upload_id: String,
        workspace_id: WorkspaceId,
        total_bytes: u64,
        digest: String,
        offset: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },

    /// Creates a project branched out of `parent_session_id`, which must be a
    /// project root in the caller's workspace.
    ///
    /// The new project is a project of its own: it gets a root session, its own
    /// agents, and its own checkouts. Only the link back to the project it was
    /// branched out of is recorded, so a client can group it under that
    /// project. A client inherits the parent's sources and model by attaching
    /// them to the new session; the worker does not copy them.
    CreateSubProject {
        parent_session_id: AgentSessionId,
        name: String,
    },

    /// Reads the child model policy of the project `session_id` belongs to:
    /// the models its delegated children run on unless the delegating agent
    /// names one.
    GetProjectChildModels {
        session_id: AgentSessionId,
    },

    /// Replaces the child model policy of the project whose root session is
    /// `session_id`. The backend normalizes the policy and refuses a model the
    /// worker has not configured before it changes any state; an empty policy
    /// makes every child reuse its parent's model again.
    SetProjectChildModels {
        session_id: AgentSessionId,
        policy: loom_core::ProjectChildModelPolicy,
    },

    SendProjectAgentMessage {
        message: AgentMessageDraft,
    },

    ListProjectAgentMessages {
        project_id: ProjectId,
        session_id: AgentSessionId,
        after_project_sequence: Option<u64>,
        limit: u32,
    },

    ControlProjectChild {
        project_id: ProjectId,
        manager_session_id: AgentSessionId,
        task_id: loom_core::TaskId,
        action: ProjectChildControlAction,
        /// The revision a `rebase` action replays the child's own commits onto:
        /// a full commit id, or `main` for the parent checkout's current head.
        /// Every other action carries none, and an older client omits it.
        #[serde(default)]
        onto: Option<String>,
    },

    GetProjectChildReview {
        project_id: ProjectId,
        manager_session_id: AgentSessionId,
        task_id: loom_core::TaskId,
    },

    IntegrateProjectChild {
        project_id: ProjectId,
        manager_session_id: AgentSessionId,
        task_id: loom_core::TaskId,
        expected_parent_revision: String,
    },

    CleanupProjectChildWorktree {
        project_id: ProjectId,
        manager_session_id: AgentSessionId,
        task_id: loom_core::TaskId,
        disposition: ProjectWorktreeCleanupDisposition,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientRequest {
    Control(ControlRequest),
    Workspace(WorkspaceRequest),
    Repository(RepositoryRequest),
    Filesystem(FilesystemRequest),
    Session(SessionRequest),
    Events(EventsRequest),
    Run(RunRequest),
    Provider(ProviderRequest),
    Usage(UsageRequest),
    Context(ContextRequest),
    Terminal(TerminalRequest),
    Task(TaskRequest),
    Project(ProjectRequest),
    Access(AccessRequest),
    Collaboration(CollaborationRequest),
    Fleet(FleetRequest),
}

/// Multi-user messages and run actions with server-side attribution.
///
/// The author of every request is the person (or operator) the connection
/// authenticated as; no request names it. Every request here needs the
/// participant role, except [`CollaborationRequest::GetRunRevision`], which
/// any reader may send.
///
/// Ordering and conflicts: run-scoped requests carry the [`RunRevision`] the
/// sender decided against. The server serializes them per run and accepts
/// one only when that revision is still current; otherwise it answers
/// [`RunActionOutcome::Conflict`] with the current revision and applies
/// nothing. See [`RunRevision`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum CollaborationRequest {
    /// Chat to the other people in the session. Stored in the session
    /// history, never added to model context, and never starts or continues
    /// a run.
    SendPeerMessage {
        session_id: AgentSessionId,
        text: String,
    },

    /// A follow-up direction to the agent of a run.
    DirectAgent {
        run_id: RunId,
        expected: RunRevision,
        text: String,
    },

    /// Drops the directions queued for a run that the agent has not read yet
    /// (protocol 12.4). A direction sent to a busy run waits for the agent's
    /// next safe step; this withdraws them all. It does not need the run's
    /// revision, because it changes nothing the run has acted on.
    DiscardQueuedDirections { run_id: RunId },

    /// An answer to the question the agent is waiting on.
    AnswerAgentQuestion {
        run_id: RunId,
        expected: RunRevision,
        text: String,
    },

    /// Approve, reject, pause, resume, interrupt, or retry a run.
    ControlRun {
        run_id: RunId,
        expected: RunRevision,
        action: RunControlAction,
    },

    /// The run's current revision, to decide an action against.
    GetRunRevision { run_id: RunId },

    /// The session's retained attributed history entries, oldest first, so a
    /// client can rebuild peer chat and attribution after a reload. Pages
    /// follow `next_after_sequence`. Any reader may send it.
    ListSessionCollaboration {
        session_id: AgentSessionId,
        after_sequence: Option<EventSequence>,
        limit: u32,
    },
}

/// The most entries one [`CollaborationRequest::ListSessionCollaboration`]
/// page returns.
pub const MAX_SESSION_COLLABORATION_PAGE_SIZE: u32 = 500;

/// Multi-user identity, session access, and presence.
///
/// The caller's identity always comes from the credential its connection
/// authenticated with; no request names the caller. A participant is named by
/// its stable [`ParticipantId`], never by a display name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AccessRequest {
    /// The identity bound to this connection.
    GetCurrentParticipant,

    /// Binds a connection back to a person it signed in as before. Only an
    /// unrestricted operator token may resume an identity: the client
    /// remembers the participant id locally, and the worker keeps the person
    /// in its directory. Protocol 11.9.
    ResumeGitHubIdentity { participant_id: ParticipantId },

    /// People the backend knows, so an owner can pick whom to grant access to.
    ListParticipants,

    /// One entry per person with access to the session: role and presence
    /// aggregated across that person's connections.
    GetSessionRoster { session_id: AgentSessionId },

    /// Grants a person access to a session. Owner only. A new grant always
    /// starts as [`SessionRole::Observer`]; promote it with
    /// [`AccessRequest::SetSessionRole`]. Granting an existing grantee is a
    /// no-op that keeps the current role.
    GrantSessionAccess {
        session_id: AgentSessionId,
        participant_id: ParticipantId,
    },

    /// Promotes or demotes an existing grant. Owner only. The last owner of a
    /// session cannot be demoted.
    SetSessionRole {
        session_id: AgentSessionId,
        participant_id: ParticipantId,
        role: SessionRole,
    },

    /// Removes a person's access. Owner only. Their in-flight requests and
    /// live event subscriptions for the session end; other people are not
    /// affected. The last owner of a session cannot be revoked.
    RevokeSessionAccess {
        session_id: AgentSessionId,
        participant_id: ParticipantId,
    },

    /// Provider credentials the caller may select: their own, plus the
    /// worker-wide default. Metadata only; secrets never leave the worker.
    ListProviderCredentials,

    /// Selects the provider credential later runs of the session use. Owner
    /// only, and only a credential the owner holds (or the worker default).
    /// A run that already started keeps the credential it pinned.
    SelectSessionCredential {
        session_id: AgentSessionId,
        credential_id: CredentialId,
    },

    /// The session's selected credential, so clients can show whose account
    /// a run will use before it starts.
    GetSessionCredential { session_id: AgentSessionId },

    /// The credential and model a run pinned when it started.
    GetRunCredential { run_id: RunId },

    /// Revokes one of the caller's own credentials, in every version. Runs
    /// pinned to it fail their next provider call with an authentication
    /// error instead of switching to another account.
    RevokeProviderCredential { credential_id: CredentialId },

    /// Asks the session's owners for access, or for a higher role. Needs only
    /// a connection bound to a person; no grant is required. A person has at
    /// most one pending request per session: asking again replaces the role
    /// and note of the pending one and keeps its id. Protocol 11.5.
    RequestSessionAccess {
        session_id: AgentSessionId,
        requested_role: SessionRole,
        /// Optional note for the owners, at most
        /// [`loom_core::MAX_ACCESS_REQUEST_NOTE_BYTES`] bytes.
        note: Option<String>,
    },

    /// Pending access requests of a session, oldest first. Owner only.
    ListSessionAccessRequests { session_id: AgentSessionId },

    /// Approves a pending request. Owner only. The requester is granted
    /// `role`, or the requested role when `role` is `None`.
    ApproveSessionAccessRequest {
        session_id: AgentSessionId,
        request_id: AccessRequestId,
        role: Option<SessionRole>,
    },

    /// Denies a pending request. Owner only. The requester's access is
    /// unchanged.
    DenySessionAccessRequest {
        session_id: AgentSessionId,
        request_id: AccessRequestId,
        reason: Option<String>,
    },

    /// Withdraws the caller's own pending request.
    WithdrawSessionAccessRequest {
        session_id: AgentSessionId,
        request_id: AccessRequestId,
    },

    /// Starts a GitHub device sign-in for this connection. Needs no grant and
    /// no identity: a connection accepted without a credential may call it
    /// while it is still pre-login. The worker requests only the `read:user`
    /// scope, reads the account once the person authorizes the device code,
    /// and binds this connection to the participant derived from the account's
    /// immutable numeric id. Protocol 11.6.
    StartGitHubSignIn,

    /// The state of a sign-in started on this connection, polled by the login
    /// id [`AccessResponse::GitHubSignInStarted`] returned. A person, or an
    /// operator connection, reads only a sign-in it started.
    GetGitHubSignInStatus { login_id: String },

    /// Ends the connection's GitHub sign-in: the person leaves the roster of
    /// every session they had access to, and a connection that was accepted
    /// without a credential returns to its pre-login state.
    SignOutGitHub,
}

/// Distributed Fleet Mesh control-plane requests (protocol 13.0).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FleetRequest {
    /// Reads the worker's current [`FleetState`] (with encrypted vault
    /// envelopes stripped for clients).
    GetFleetState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_clock: Option<u64>,
    },

    /// Merges a signed [`FleetState`] pushed by a peer worker or gossiped by a
    /// client, returning the merged client-safe state (or full state for
    /// authenticated worker peers).
    SyncFleetState { state: Box<FleetState> },

    /// Mints a short-lived, single-use enrollment code for joining a new
    /// worker into the fleet.
    CreateWorkerEnrollment {
        #[serde(default = "default_worker_enrollment_ttl_secs")]
        ttl_secs: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },

    /// Pre-auth request executed by a new worker to join this fleet using a
    /// single-use `loom_join_...` code.
    JoinFleet {
        enroll_code: String,
        worker_id: WorkerId,
        name: String,
        endpoints: Vec<WorkerEndpoint>,
        signing_pubkey: [u8; 32],
        encryption_pubkey: [u8; 32],
    },

    /// Permanently tombstones a worker, re-keying `FleetVault` without its
    /// encryption public key.
    RetireWorker { worker_id: WorkerId },

    /// Replaces fleet-wide default configuration inherited by all workers.
    UpdateFleetDefaults { defaults: Box<FleetDefaults> },

    /// Sets per-worker overrides overlaid on top of [`FleetDefaults`].
    SetWorkerOverrides {
        worker_id: WorkerId,
        overrides: Box<WorkerConfigOverrides>,
    },

    /// Mints a short-lived, single-use pairing code for onboarding a new
    /// client device (desktop, phone, browser, CLI).
    CreateDeviceEnrollment {
        #[serde(default = "default_device_enrollment_ttl_secs")]
        ttl_secs: u32,
        #[serde(default)]
        role: DeviceRole,
    },

    /// Pre-auth request executed by a client to exchange a single-use
    /// `loom_pair_...` code for a permanent per-device token and the fleet
    /// roster.
    RedeemDeviceEnrollment {
        enroll_code: String,
        device_name: String,
    },

    /// Lists all known devices (active and revoked) in the fleet.
    ListDevices,

    /// Permanently revokes one device across the entire fleet.
    RevokeDevice { device_id: DeviceId },

    /// Rotates the fleet signing key and re-signs all fleet entries.
    RotateFleetKeys,
}

const fn default_worker_enrollment_ttl_secs() -> u32 {
    900
}

const fn default_device_enrollment_ttl_secs() -> u32 {
    600
}
