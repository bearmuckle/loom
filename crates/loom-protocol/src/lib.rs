use loom_core::{
    AgentMessageDraft, AgentMessageRecord, AgentSessionId, AgentSessionSnapshot, Capability,
    CapabilitySet, DelegatedTaskRecord, EventSequence, LoomError, ProjectAgentRecord, ProjectId,
    ProjectSnapshot, ProjectWorktreeCleanupDisposition, ProjectWorktreeRecord, ProtocolVersion,
    RepositoryId, RequestId, RunId, SessionLimits, ToolCallId, UsageSnapshot, WorkspaceId,
};
use loom_model::{
    ModelDescriptor, ModelId, ModelMessage, ProviderHealth, ProviderId, ProviderSummary,
    ProviderUsageSummary, ToolCall,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use loom_core::{
    AccessRequestDecision, AccessRequestId, CredentialId, DEFAULT_SUPERVISOR_BOT_DISPLAY_NAME,
    GitHubSignInStatus, MAX_ACCESS_REQUEST_NOTE_BYTES, ParticipantId, ParticipantIdentity,
    PresenceStatus, Principal, ProviderCredentialMetadata, RosterEntry, RunCredentialPin,
    SessionAccessRequest, SessionCredentialSelection, SessionGrant, SessionRole,
    SupervisorBotIdentity, SupervisorDecisionId, SupervisorPresetId, SupervisorProposalId,
    Timestamp,
};
pub use loom_core::{
    Author, CollaborationEntry, CollaborationEntryKind, MAX_COLLABORATION_TEXT_BYTES, Recipient,
    RunControlAction, RunRevision,
};
pub use loom_core::{
    CURRENT_PROTOCOL_VERSION, Checkpoint, CheckpointFile, ClonedRepository, ContextAssemblyOptions,
    ContextBudget, ContextFileKind, ContextFileReference, ContextInspection, ContextItem,
    ContextItemKind, ContextSummary, DEFAULT_RUN_ADMISSION_TIMEOUT_SECS,
    GITHUB_REPOSITORY_QUERY_MIN_CHARS, GitHubRepository, JevPolicy, JevSettings,
    MAX_PROJECT_AGENT_CONCURRENCY, MAX_RUN_ADMISSION_TIMEOUT_SECS, MIN_PROJECT_AGENT_CONCURRENCY,
    MIN_RUN_ADMISSION_TIMEOUT_SECS, ProjectJevPolicy, RevertResult, SessionDirectory,
    SessionFilesystemChange, SessionFilesystemFile, SessionFilesystemSnapshot, SessionJevPolicy,
    SessionRepository, TaskArtifact, TaskEvent, TaskEventRecord, TaskEvidenceLink, TaskKind,
    TaskSnapshot, TaskSpec, TaskStatus, TerminalEvent, TerminalEventRecord, TerminalSnapshot,
    TerminalStatus, TerminalStream, UndoResult, WorkerNodeConfig, WorkspaceChangeKind,
    WorkspaceConfig, WorkspaceControl, WorkspaceEdit, WorkspaceEditResult, WorkspaceEntry,
    WorkspaceEntryKind, WorkspaceRecord,
};
pub use loom_core::{
    GitBranch, GitDiff, GitDiffHunk, GitDiffLine, GitDiffLineKind, GitFileStatus,
    GitFileStatusKind, GitRepositoryStatus,
};
pub use loom_model::{
    AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus, AgentEvent,
    AgentExecutionStateRecord, AgentInteractionKind, AgentInteractionRecord,
    AgentInteractionStatus, AgentPlan, AgentPlanStep, AgentRunAttemptRecord, AgentRunSnapshot,
    AgentRunState, AgentToolAttemptRecord, AgentToolAttemptState, AgentToolCallRecord,
    ApprovalDecision, FileActivityOperation, MAX_AGENT_RUN_MESSAGE_CONTENT_RANGE_BYTES,
    MAX_AGENT_RUN_MESSAGE_PAGE_SIZE, MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES,
    MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE, ProjectJoinContinuation, ServerEvent, ServerEventEnvelope,
    ToolResult, ToolResultKind, WorkspaceEvent, WorkspaceEventEnvelope, WorkspaceFeedEvent,
    tool_result_kind,
};
pub use loom_supervisor::{
    Action as SupervisorAction, AfkPolicy, AfkPolicyOverrides, AfkPolicyProvenance,
    DEFAULT_MODEL_PREFERENCE_KIND, ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS,
    ENGINEERING_LEAD_PRESET_ID, ENGINEERING_LEAD_PRESET_ID_STR, ENGINEERING_LEAD_PRESET_NAME,
    FieldProvenance, HungWatchPolicy, HungWatchPolicyOverrides, HungWatchPolicyProvenance,
    MAX_INSTRUCTIONS_BYTES, MAX_MODEL_PREFERENCE_FALLBACKS, MAX_MODEL_PREFERENCE_KINDS,
    MAX_PRESET_NAME_BYTES, ModelPreference, ModelPreferenceOverride, QuestionStrategy,
    SUPERVISOR_MODEL_PREFERENCE_KIND, SUPERVISOR_RULES_FLOOR_PROMPT, StoredSupervisorPolicy,
    SupervisorAllowlistCatalog, SupervisorDecisionOutcome, SupervisorDecisionRecord,
    SupervisorNoticeKind, SupervisorOverview, SupervisorPolicy, SupervisorPolicyDocument,
    SupervisorPolicyField, SupervisorPolicyOverrides, SupervisorPolicyProvenance, SupervisorPreset,
    SupervisorPrompt, SupervisorPromptKind, SupervisorProposalRecord, SupervisorProposalResolution,
    SupervisorProposalResolutionOutcome, SupervisorProposalStatus, SupervisorScope, ThinkingLevel,
    UsageGuardPolicy, UsageGuardPolicyOverrides, UsageGuardPolicyProvenance,
    build_supervisor_prompt, compute_overrides_from_local, decode_preference_model_id,
    default_engineering_lead_preset, derive_proposal_id as derive_supervisor_proposal_id,
    diff_effective_into_overrides, effective_policy, format_preference_model_id,
    is_live_supervisor_model_id, matches_forbidden_extra_command, model_family,
    normalize_preference_model_id, provenance, resolve_supervisor_model,
    resolve_supervisor_model_candidates, rules_floor_allows_approval, simplest_uses_model_path,
    validate_instructions, validate_preset_name,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectChildControlAction {
    Continue,
    RetryFailedStep,
    Pause,
    Interrupt,
    Cancel,
    /// Closes a finished child task as failed without landing its result.
    ///
    /// A finished code child that left uncommitted work in its checkout blocks
    /// the manager's completion guard with no integration available; abandoning
    /// records the uncommitted paths, marks the task failed, and releases the
    /// guard while preserving the checkout.
    Abandon,
    /// Records that the manager landed a reviewed result itself.
    ///
    /// A manager that cherry-picks, replays, or squashes the reviewed change
    /// leaves Loom nothing to integrate, so the result has to be recorded as
    /// landed together with the revision and the evidence that carry it. The
    /// tool surface supplies both; a bare control request is refused.
    MarkLanded,
    /// Replays a finished code child's own commits onto a newer base.
    ///
    /// The named target comes from the request's `onto` field; a request that
    /// names none is refused. A rebase never reopens the child to new work: it
    /// moves the child's branch so the reviewed commit can be integrated from a
    /// parent that moved after the child finished.
    Rebase,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerNodeResources {
    pub cpu_count: usize,
    /// System-wide CPU utilization sampled between status requests.
    #[serde(default)]
    pub cpu_usage_percent: Option<u8>,
    /// Used system memory as a percentage of total memory.
    #[serde(default)]
    pub memory_usage_percent: Option<u8>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub disk_available_bytes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerNodeStatus {
    pub node_id: String,
    pub name: String,
    pub online: bool,
    pub capabilities: CapabilitySet,
    pub resources: WorkerNodeResources,
}

/// Active backend archive-retention policy, exposed read-only to clients.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArchiveRetentionPolicy {
    /// Retention window in milliseconds; `None` or zero means retention is disabled.
    #[serde(default)]
    pub retention_ms: Option<u64>,
    /// Whether an automatic sweep may discard dirty or locked worktrees.
    #[serde(default)]
    pub force_discard_worktrees: bool,
    /// Window in milliseconds after which an archived sub-agent session is
    /// deleted on its own; `None` or zero disables it. Absent in older payloads,
    /// which then get the 7 day default.
    #[serde(default = "default_sub_agent_retention_ms")]
    pub sub_agent_retention_ms: Option<u64>,
}

/// Default archive retention: 7 days.
pub const DEFAULT_ARCHIVE_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// Default archived sub-agent retention: 7 days.
pub const DEFAULT_SUB_AGENT_RETENTION_MS: u64 = DEFAULT_ARCHIVE_RETENTION_MS;

fn default_sub_agent_retention_ms() -> Option<u64> {
    Some(DEFAULT_SUB_AGENT_RETENTION_MS)
}

/// How long a request that transfers a source may wait for its answer.
///
/// Cloning a repository or copying a folder lasts as long as the transfer does,
/// not as long as the worker's own latency, which is what the ordinary request
/// deadline bounds. A request that transfers a source is therefore bounded by
/// this value instead, so a large repository or a slow link finishes instead of
/// being abandoned by whoever waits for it; see
/// [`ClientRequest::transfers_source`].
pub const SOURCE_TRANSFER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl Default for ArchiveRetentionPolicy {
    fn default() -> Self {
        Self {
            retention_ms: Some(DEFAULT_ARCHIVE_RETENTION_MS),
            force_discard_worktrees: false,
            sub_agent_retention_ms: Some(DEFAULT_SUB_AGENT_RETENTION_MS),
        }
    }
}

impl ArchiveRetentionPolicy {
    /// Policy used when general retention is turned off. The sub-agent window
    /// keeps its default.
    pub const fn disabled() -> Self {
        Self {
            retention_ms: None,
            force_discard_worktrees: false,
            sub_agent_retention_ms: Some(DEFAULT_SUB_AGENT_RETENTION_MS),
        }
    }

    /// Sub-agent retention window, or `None` when it is disabled.
    pub fn sub_agent_retention(&self) -> Option<std::time::Duration> {
        self.sub_agent_retention_ms
            .filter(|ms| *ms > 0)
            .map(std::time::Duration::from_millis)
    }

    /// Whether the policy keeps archived sessions alive for a retention window.
    pub fn is_enabled(&self) -> bool {
        self.retention_ms
            .is_some_and(|retention_ms| retention_ms > 0)
    }

    /// Retention window, or `None` when retention is disabled.
    pub fn retention(&self) -> Option<std::time::Duration> {
        self.retention_ms
            .filter(|retention_ms| *retention_ms > 0)
            .map(std::time::Duration::from_millis)
    }
}

#[cfg(test)]
mod archive_retention_policy_tests {
    use super::ArchiveRetentionPolicy;

    #[test]
    fn default_policy_retains_archived_sessions_for_seven_days() {
        let policy = ArchiveRetentionPolicy::default();
        assert!(policy.is_enabled());
        assert_eq!(
            policy.retention(),
            Some(std::time::Duration::from_secs(7 * 24 * 60 * 60))
        );
        assert_eq!(
            policy.sub_agent_retention(),
            Some(std::time::Duration::from_secs(7 * 24 * 60 * 60))
        );
    }

    #[test]
    fn disabled_policy_reports_no_retention_window() {
        let policy = ArchiveRetentionPolicy::disabled();
        assert!(!policy.is_enabled());
        assert_eq!(policy.retention(), None);
        assert_eq!(
            policy.sub_agent_retention(),
            Some(std::time::Duration::from_secs(7 * 24 * 60 * 60))
        );
    }

    #[test]
    fn old_payload_defaults_sub_agent_window_to_seven_days() {
        let policy: ArchiveRetentionPolicy = serde_json::from_str(r#"{"retention_ms":5}"#).unwrap();
        assert_eq!(policy.sub_agent_retention_ms, Some(604_800_000));
        let off: ArchiveRetentionPolicy =
            serde_json::from_str(r#"{"sub_agent_retention_ms":null}"#).unwrap();
        assert_eq!(off.sub_agent_retention_ms, None);
    }

    #[test]
    fn positive_retention_window_enables_the_policy() {
        let policy = ArchiveRetentionPolicy {
            retention_ms: Some(1_500),
            force_discard_worktrees: true,
            sub_agent_retention_ms: Some(0),
        };
        assert_eq!(policy.sub_agent_retention(), None);
        assert!(policy.is_enabled());
        assert_eq!(
            policy.retention(),
            Some(std::time::Duration::from_millis(1_500))
        );
    }

    #[test]
    fn zero_retention_window_is_disabled() {
        let policy = ArchiveRetentionPolicy {
            retention_ms: Some(0),
            force_discard_worktrees: true,
            sub_agent_retention_ms: None,
        };
        assert!(!policy.is_enabled());
        assert_eq!(policy.retention(), None);
    }
}

#[cfg(test)]
mod worker_node_resource_tests {
    use super::WorkerNodeResources;

    #[test]
    fn missing_percentage_fields_default_for_older_peers() {
        let resources: WorkerNodeResources = serde_json::from_str(
            r#"{"cpu_count":4,"memory_total_bytes":8192,"memory_available_bytes":4096,"disk_total_bytes":null,"disk_available_bytes":null}"#,
        )
        .unwrap();
        assert_eq!(resources.cpu_usage_percent, None);
        assert_eq!(resources.memory_usage_percent, None);
    }
}

/// Plan progress derived from a run's step events.
///
/// Plan steps advance with the agent's model steps, so a reconnecting client
/// can restore exactly the completed and active markers it showed live rather
/// than resetting the plan to "not started".
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentPlanProgress {
    /// Step indices reported complete, in ascending order.
    #[serde(default)]
    pub completed: Vec<u32>,
    /// The step currently executing, if a step is in flight.
    #[serde(default)]
    pub active: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentRunSnapshotProjection {
    pub run: AgentRunSnapshot,
    pub plan: Vec<AgentPlanStep>,
    /// Progress for `plan`, or an empty default for peers that predate it.
    #[serde(default)]
    pub plan_progress: AgentPlanProgress,
    pub messages: Vec<ModelMessage>,
    pub pending_approval: Option<ToolCall>,
    pub pending_input: Option<String>,
    pub usage: UsageSnapshot,
    #[serde(default)]
    pub activities: Vec<AgentActivityRecord>,
    /// Run-wide positions aligned with `messages`.
    #[serde(default)]
    pub message_timeline_ordinals: Vec<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentRunMessageHeader {
    pub ordinal: u64,
    pub timeline_ordinal: u64,
    pub role: loom_model::MessageRole,
    pub content_bytes: u64,
    pub name: Option<String>,
    pub tool_call_id: Option<loom_core::ToolCallId>,
    pub tool_calls: Vec<ToolCall>,
    /// Provider reasoning kept for display after a reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentRunTranscriptMessage {
    pub ordinal: u64,
    pub timeline_ordinal: u64,
    pub message: ModelMessage,
    pub content_truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentSessionSnapshotProjection {
    pub session: AgentSessionSnapshot,
    pub active_run: Option<AgentRunSnapshotProjection>,
    pub latest_sequence: EventSequence,
    #[serde(default)]
    pub approval_policy: loom_core::ApprovalPolicy,
    #[serde(default = "default_auto_approve_actions")]
    pub auto_approve_actions: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentSessionInitialState {
    pub projection: AgentSessionSnapshotProjection,
    pub cursor: EventSequence,
}

fn default_auto_approve_actions() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RequestEnvelope {
    pub protocol_version: ProtocolVersion,
    pub request_id: RequestId,
    pub request: ClientRequest,
}

impl RequestEnvelope {
    pub fn new(request: ClientRequest) -> Self {
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            request_id: RequestId::new(),
            request,
        }
    }

    pub fn with_version(protocol_version: ProtocolVersion, request: ClientRequest) -> Self {
        Self {
            protocol_version,
            request_id: RequestId::new(),
            request,
        }
    }

    pub fn with_request_id(request_id: RequestId, request: ClientRequest) -> Self {
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            request_id,
            request,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResponseEnvelope {
    pub protocol_version: ProtocolVersion,
    pub request_id: RequestId,
    pub result: std::result::Result<ServerResponse, LoomError>,
    /// `true` only when the worker answered a repeated request id from its
    /// idempotency cache instead of performing the operation again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
}

mod requests;
mod responses;

pub use requests::*;
pub use responses::*;

impl ClientRequest {
    pub const fn required_capability(&self) -> Option<Capability> {
        match self {
            Self::Control(ControlRequest::Negotiate { .. })
            | Self::Control(ControlRequest::DiscoverCapabilities) => None,
            Self::Control(ControlRequest::GetWorkerNodeStatus) => {
                Some(Capability::ReadWorkerNodeStatus)
            }
            Self::Control(ControlRequest::GetArchiveRetentionPolicy) => {
                Some(Capability::ReadWorkerNodeStatus)
            }
            Self::Control(ControlRequest::SetArchiveRetentionPolicy { .. }) => {
                Some(Capability::ConfigureArchiveRetention)
            }
            Self::Workspace(WorkspaceRequest::CreateWorkspace { .. })
            | Self::Workspace(WorkspaceRequest::RegisterWorkspace { .. })
            | Self::Workspace(WorkspaceRequest::RenameWorkspace { .. }) => {
                Some(Capability::ManageWorkspaces)
            }
            Self::Workspace(WorkspaceRequest::ListWorkspaces)
            | Self::Workspace(WorkspaceRequest::ListWorkspaceSessions { .. }) => {
                Some(Capability::ReadAgentSession)
            }
            Self::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace { .. }) => {
                Some(Capability::CreateAgentSession)
            }
            Self::Workspace(WorkspaceRequest::GetWorkspaceConfigForWorkspace { .. }) => {
                Some(Capability::ReadWorkspaceConfig)
            }
            Self::Workspace(WorkspaceRequest::SetWorkspaceConfigForWorkspace { .. }) => {
                Some(Capability::ManageWorkspaces)
            }
            Self::Repository(RepositoryRequest::AttachSessionRepository { .. })
            | Self::Repository(RepositoryRequest::DetachSessionRepository { .. }) => {
                Some(Capability::ManageSessionRepositories)
            }
            Self::Filesystem(FilesystemRequest::ImportSessionDirectory { .. })
            | Self::Filesystem(FilesystemRequest::AttachSessionDirectory { .. })
            | Self::Filesystem(FilesystemRequest::DetachSessionDirectory { .. }) => {
                Some(Capability::WriteSessionFilesystem)
            }
            Self::Repository(RepositoryRequest::SearchGitHubRepositories { .. })
            | Self::Repository(RepositoryRequest::ListClonedRepositories) => {
                Some(Capability::BrowseGitHubRepositories)
            }
            Self::Repository(RepositoryRequest::ListSessionRepositories { .. })
            | Self::Filesystem(FilesystemRequest::ListSessionDirectories { .. }) => {
                Some(Capability::ReadSessionFilesystem)
            }
            Self::Run(RunRequest::StartSessionAgentRun { .. })
            | Self::Run(RunRequest::StartSessionAgentRunWithOptions { .. }) => {
                Some(Capability::StartAgentRun)
            }
            Self::Filesystem(FilesystemRequest::GetSessionFilesystemSnapshot { .. })
            | Self::Filesystem(FilesystemRequest::GetSessionFilesystemChanges { .. })
            | Self::Filesystem(FilesystemRequest::ReadSessionFile { .. })
            | Self::Filesystem(FilesystemRequest::GetSessionContextFiles { .. }) => {
                Some(Capability::ReadSessionFilesystem)
            }
            Self::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit { .. }) => {
                Some(Capability::WriteSessionFilesystem)
            }
            Self::Filesystem(FilesystemRequest::TakeSessionFilesystemControl { .. }) => {
                Some(Capability::WriteSessionFilesystem)
            }
            Self::Filesystem(FilesystemRequest::CreateSessionCheckpoint { .. })
            | Self::Filesystem(FilesystemRequest::RevertSessionCheckpoint { .. })
            | Self::Filesystem(FilesystemRequest::UndoSessionEdit { .. }) => {
                Some(Capability::ManageCheckpoints)
            }
            Self::Repository(RepositoryRequest::GetSessionVcsStatus { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsBranches { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsConflicts { .. }) => {
                Some(Capability::ReadVcsStatus)
            }
            Self::Repository(RepositoryRequest::GetSessionVcsDiff { .. }) => {
                Some(Capability::ReadVcsDiff)
            }
            Self::Terminal(TerminalRequest::OpenSessionTerminal { .. }) => {
                Some(Capability::OpenSessionTerminal)
            }
            Self::Terminal(TerminalRequest::WriteSessionTerminalInput { .. })
            | Self::Terminal(TerminalRequest::ResizeSessionTerminal { .. })
            | Self::Terminal(TerminalRequest::CancelSessionTerminal { .. }) => {
                Some(Capability::ControlSessionTerminal)
            }
            Self::Terminal(TerminalRequest::GetSessionTerminalEvents { .. }) => {
                Some(Capability::ControlSessionTerminal)
            }
            Self::Task(TaskRequest::StartSessionTask { .. }) => Some(Capability::StartSessionTask),
            Self::Task(TaskRequest::ListSessionTasks { .. })
            | Self::Task(TaskRequest::GetSessionTask { .. })
            | Self::Task(TaskRequest::GetSessionTaskEvents { .. }) => {
                Some(Capability::ReadSessionTask)
            }
            Self::Task(TaskRequest::CancelSessionTask { .. }) => {
                Some(Capability::ControlSessionTask)
            }
            Self::Task(TaskRequest::GetSessionTaskEvidence { .. }) => {
                Some(Capability::ReadSessionTaskEvidence)
            }
            Self::Session(SessionRequest::SetSessionApprovalPolicy { .. }) => {
                Some(Capability::ConfigureApprovalPolicy)
            }
            Self::Session(SessionRequest::GetAgentSession { .. })
            | Self::Session(SessionRequest::GetAgentSessionSnapshot { .. })
            | Self::Session(SessionRequest::GetAgentSessionSnapshotMetadata { .. })
            | Self::Session(SessionRequest::GetAgentSessionInitialState { .. }) => {
                Some(Capability::ReadAgentSession)
            }
            Self::Project(ProjectRequest::GetProjectSnapshot { .. })
            | Self::Project(ProjectRequest::GetProjectSnapshotForSession { .. })
            | Self::Project(ProjectRequest::GetProjectChildModels { .. }) => {
                Some(Capability::ReadProject)
            }
            // The child model policy is project configuration, changed with the
            // capability that changes a session's name and goal.
            Self::Project(ProjectRequest::SetProjectChildModels { .. }) => {
                Some(Capability::ControlAgentSession)
            }
            // A sub project is an agent session of its own, so creating one
            // needs the capability that creates sessions.
            Self::Project(ProjectRequest::CreateSubProject { .. }) => {
                Some(Capability::CreateAgentSession)
            }
            Self::Project(ProjectRequest::SendProjectAgentMessage { .. }) => {
                Some(Capability::SendProjectAgentMessage)
            }
            Self::Project(ProjectRequest::ListProjectAgentMessages { .. }) => {
                Some(Capability::ReadProjectAgentMessages)
            }
            Self::Project(ProjectRequest::ControlProjectChild { .. }) => {
                Some(Capability::ControlProjectChild)
            }
            Self::Project(ProjectRequest::GetProjectChildReview { .. }) => {
                Some(Capability::ReadProjectChildReview)
            }
            Self::Project(ProjectRequest::IntegrateProjectChild { .. }) => {
                Some(Capability::IntegrateProjectChild)
            }
            Self::Project(ProjectRequest::CleanupProjectChildWorktree { .. }) => {
                Some(Capability::CleanupProjectChildWorktree)
            }
            Self::Session(SessionRequest::RenameAgentSession { .. })
            | Self::Session(SessionRequest::SetAgentSessionGoal { .. })
            | Self::Session(SessionRequest::SetAgentSessionTitleSource { .. })
            | Self::Session(SessionRequest::ArchiveAgentSession { .. })
            | Self::Session(SessionRequest::RestoreAgentSession { .. }) => {
                Some(Capability::ControlAgentSession)
            }
            Self::Session(SessionRequest::DeleteAgentSession { .. }) => {
                Some(Capability::DeleteAgentSession)
            }
            Self::Events(EventsRequest::GetSessionEvents { .. })
            | Self::Events(EventsRequest::GetRecentSessionEvents { .. })
            | Self::Events(EventsRequest::GetWorkspaceSessionEvents { .. }) => {
                Some(Capability::SubscribeSessionEvents)
            }
            Self::Run(RunRequest::GetAgentRun { .. })
            | Self::Run(RunRequest::GetAgentRunSnapshot { .. }) => Some(Capability::ReadAgentRun),
            Self::Run(RunRequest::GetAgentRunMessagePage { .. })
            | Self::Run(RunRequest::GetAgentRunTranscriptPage { .. })
            | Self::Run(RunRequest::GetAgentRunMessageContentRange { .. }) => {
                Some(Capability::ReadAgentRunMessages)
            }
            Self::Run(RunRequest::GetRunCheckpoint { .. }) => Some(Capability::ReadAgentRun),
            Self::Run(RunRequest::ApproveAgentAction { .. })
            | Self::Run(RunRequest::RejectAgentAction { .. }) => {
                Some(Capability::ApproveAgentAction)
            }
            Self::Run(RunRequest::InterruptAgentRun { .. })
            | Self::Run(RunRequest::RetryAgentStep { .. }) => Some(Capability::ControlAgentRun),
            Self::Run(RunRequest::SendAgentMessage { .. })
            | Self::Run(RunRequest::SetAgentRunModel { .. }) => Some(Capability::ControlAgentRun),
            Self::Run(RunRequest::PauseAgentRun { .. }) => Some(Capability::PauseAgentRun),
            Self::Run(RunRequest::ResumeAgentRun { .. }) => Some(Capability::ResumeAgentRun),
            Self::Run(RunRequest::RetryAgentFromCheckpoint { .. }) => {
                Some(Capability::RetryFromCheckpoint)
            }
            Self::Session(SessionRequest::ForkAgentSession { .. }) => {
                Some(Capability::ForkAgentSession)
            }
            Self::Provider(ProviderRequest::ListModels) => None,
            Self::Provider(ProviderRequest::ListProviders) => Some(Capability::ListProviders),
            Self::Provider(ProviderRequest::ConfigureGitHubCopilot { .. })
            | Self::Provider(ProviderRequest::ConfigureApiKeyProvider { .. })
            | Self::Provider(ProviderRequest::RemoveApiKeyProvider { .. })
            | Self::Provider(ProviderRequest::ConfigureOpenAiCompatibleProvider { .. })
            | Self::Provider(ProviderRequest::RemoveProvider { .. })
            | Self::Provider(ProviderRequest::StartGitHubCopilotLogin)
            | Self::Provider(ProviderRequest::GetGitHubCopilotLoginStatus { .. })
            | Self::Provider(ProviderRequest::ConfigureGitHubRepository { .. })
            | Self::Provider(ProviderRequest::StartGitHubRepositoryLogin)
            | Self::Provider(ProviderRequest::GetGitHubRepositoryLoginStatus { .. })
            | Self::Provider(ProviderRequest::ConfigureGitHubWriteAccess { .. }) => {
                Some(Capability::ConfigureProviders)
            }
            Self::Provider(ProviderRequest::GetGitHubWriteAccess) => {
                Some(Capability::ListProviders)
            }
            Self::Provider(ProviderRequest::GetGitHubRepositoryAccess) => {
                Some(Capability::ListProviders)
            }
            Self::Provider(ProviderRequest::DiscoverProviderModels { .. }) => {
                Some(Capability::ListProviders)
            }
            Self::Provider(ProviderRequest::GetProviderHealth { .. }) => {
                Some(Capability::ReadProviderHealth)
            }
            Self::Usage(UsageRequest::GetRunUsage { .. }) => Some(Capability::ReadUsage),
            Self::Usage(UsageRequest::GetSessionUsage { .. }) => Some(Capability::ReadUsage),
            Self::Context(ContextRequest::InspectAgentContext { .. }) => {
                Some(Capability::InspectContext)
            }
            Self::Run(RunRequest::AttachRunEvidence { .. }) => Some(Capability::ControlAgentRun),
            Self::Access(AccessRequest::GetCurrentParticipant) => None,
            Self::Access(AccessRequest::ListParticipants)
            | Self::Access(AccessRequest::GrantSessionAccess { .. })
            | Self::Access(AccessRequest::SetSessionRole { .. })
            | Self::Access(AccessRequest::RevokeSessionAccess { .. }) => {
                Some(Capability::ManageSessionAccess)
            }
            Self::Access(AccessRequest::GetSessionRoster { .. }) => {
                Some(Capability::ReadSessionRoster)
            }
            Self::Collaboration(CollaborationRequest::SendPeerMessage { .. }) => {
                Some(Capability::SendPeerMessage)
            }
            Self::Collaboration(CollaborationRequest::DirectAgent { .. })
            | Self::Collaboration(CollaborationRequest::AnswerAgentQuestion { .. }) => {
                Some(Capability::ControlAgentRun)
            }
            Self::Collaboration(CollaborationRequest::ControlRun { action, .. }) => {
                Some(match action {
                    RunControlAction::Approve { .. } | RunControlAction::Reject { .. } => {
                        Capability::ApproveAgentAction
                    }
                    RunControlAction::Pause => Capability::PauseAgentRun,
                    RunControlAction::Resume => Capability::ResumeAgentRun,
                    RunControlAction::Interrupt | RunControlAction::Retry => {
                        Capability::ControlAgentRun
                    }
                    RunControlAction::RetryFromCheckpoint { .. } => Capability::RetryFromCheckpoint,
                })
            }
            Self::Collaboration(CollaborationRequest::GetRunRevision { .. }) => {
                Some(Capability::ReadAgentRun)
            }
            Self::Collaboration(CollaborationRequest::ListSessionCollaboration { .. }) => {
                Some(Capability::ReadAgentSession)
            }
            Self::Access(AccessRequest::ListProviderCredentials)
            | Self::Access(AccessRequest::GetSessionCredential { .. })
            | Self::Access(AccessRequest::GetRunCredential { .. })
            | Self::Access(AccessRequest::RevokeProviderCredential { .. }) => {
                Some(Capability::ListProviders)
            }
            Self::Access(AccessRequest::SelectSessionCredential { .. }) => {
                Some(Capability::ControlAgentSession)
            }
            Self::Access(AccessRequest::RequestSessionAccess { .. })
            | Self::Access(AccessRequest::WithdrawSessionAccessRequest { .. }) => {
                Some(Capability::RequestSessionAccess)
            }
            Self::Access(AccessRequest::ListSessionAccessRequests { .. })
            | Self::Access(AccessRequest::ApproveSessionAccessRequest { .. })
            | Self::Access(AccessRequest::DenySessionAccessRequest { .. }) => {
                Some(Capability::ManageSessionAccess)
            }
            Self::Access(AccessRequest::StartGitHubSignIn)
            | Self::Access(AccessRequest::ResumeGitHubIdentity { .. }) => {
                Some(Capability::GitHubSignIn)
            }
            Self::Access(AccessRequest::GetGitHubSignInStatus { .. })
            | Self::Access(AccessRequest::SignOutGitHub) => None,
            Self::Supervisor(
                SupervisorRequest::GetPolicy { .. }
                | SupervisorRequest::ListDecisions { .. }
                | SupervisorRequest::RecordDecision { .. }
                | SupervisorRequest::ListPresets
                | SupervisorRequest::GetPreset { .. },
            ) => Some(Capability::ReadSupervisorDecisions),
            Self::Supervisor(
                SupervisorRequest::SetPolicy { .. }
                | SupervisorRequest::AllowExtraTool { .. }
                | SupervisorRequest::RemoveExtraTool { .. }
                | SupervisorRequest::AllowExtraCommand { .. }
                | SupervisorRequest::RemoveExtraCommand { .. }
                | SupervisorRequest::SetModelPreference { .. }
                | SupervisorRequest::UnsetModelPreference { .. }
                | SupervisorRequest::ResolveProposal { .. }
                | SupervisorRequest::SavePreset { .. }
                | SupervisorRequest::DeletePreset { .. }
                | SupervisorRequest::ApplyPreset { .. }
                | SupervisorRequest::DetachPreset { .. }
                | SupervisorRequest::SetOverride { .. }
                | SupervisorRequest::ClearOverride { .. }
                | SupervisorRequest::Chat { .. },
            ) => Some(Capability::ConfigureSupervisor),
        }
    }

    /// The least session role a person needs for this request, when the
    /// request reads or acts on one session (or a run, project, or child of
    /// it).
    ///
    /// `None` means the request is not scoped to a session: it is governed by
    /// the connection's token scope alone, and listings it returns are
    /// filtered to the sessions the person may read. An operator connection
    /// that is not bound to a person is not subject to roles.
    pub const fn required_session_role(&self) -> Option<SessionRole> {
        use SessionRole::{Observer, Owner, Participant};
        match self {
            Self::Control(_)
            | Self::Provider(_)
            | Self::Workspace(_)
            | Self::Repository(RepositoryRequest::SearchGitHubRepositories {
                session_id: None,
                ..
            })
            | Self::Repository(RepositoryRequest::ListClonedRepositories)
            | Self::Access(AccessRequest::GetCurrentParticipant)
            | Self::Access(AccessRequest::ResumeGitHubIdentity { .. })
            | Self::Access(AccessRequest::ListParticipants)
            | Self::Access(AccessRequest::ListProviderCredentials)
            | Self::Access(AccessRequest::RevokeProviderCredential { .. })
            // Asking for access needs only a bound identity; withdrawing is
            // limited to the requester by the backend.
            | Self::Access(AccessRequest::RequestSessionAccess { .. })
            | Self::Access(AccessRequest::WithdrawSessionAccessRequest { .. }) => None,
            // Signing in, polling a sign-in, and signing out need no grant: a
            // pre-login connection has no identity to hold one yet.
            Self::Access(AccessRequest::StartGitHubSignIn)
            | Self::Access(AccessRequest::GetGitHubSignInStatus { .. })
            | Self::Access(AccessRequest::SignOutGitHub) => None,
            Self::Events(EventsRequest::GetSessionEvents { session_id, .. }) => {
                if session_id.is_some() {
                    Some(Observer)
                } else {
                    None
                }
            }
            // A workspace's lifecycle feed is scoped to the workspace, not to a
            // session, so it needs no session grant of its own; the sessions it
            // reports are filtered to the ones this person may read.
            Self::Events(EventsRequest::GetWorkspaceSessionEvents { .. }) => None,
            Self::Events(EventsRequest::GetRecentSessionEvents { .. })
            | Self::Session(SessionRequest::GetAgentSession { .. })
            | Self::Session(SessionRequest::GetAgentSessionSnapshot { .. })
            | Self::Session(SessionRequest::GetAgentSessionSnapshotMetadata { .. })
            | Self::Session(SessionRequest::GetAgentSessionInitialState { .. })
            | Self::Run(RunRequest::GetAgentRun { .. })
            | Self::Run(RunRequest::GetAgentRunMessagePage { .. })
            | Self::Run(RunRequest::GetAgentRunTranscriptPage { .. })
            | Self::Run(RunRequest::GetAgentRunMessageContentRange { .. })
            | Self::Run(RunRequest::GetAgentRunSnapshot { .. })
            | Self::Run(RunRequest::GetRunCheckpoint { .. })
            | Self::Usage(_)
            | Self::Context(_)
            | Self::Repository(RepositoryRequest::ListSessionRepositories { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsStatus { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsDiff { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsBranches { .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsConflicts { .. })
            | Self::Filesystem(FilesystemRequest::ListSessionDirectories { .. })
            | Self::Filesystem(FilesystemRequest::GetSessionFilesystemSnapshot { .. })
            | Self::Filesystem(FilesystemRequest::GetSessionFilesystemChanges { .. })
            | Self::Filesystem(FilesystemRequest::ReadSessionFile { .. })
            | Self::Filesystem(FilesystemRequest::GetSessionContextFiles { .. })
            | Self::Terminal(TerminalRequest::GetSessionTerminalEvents { .. })
            | Self::Task(TaskRequest::ListSessionTasks { .. })
            | Self::Task(TaskRequest::GetSessionTask { .. })
            | Self::Task(TaskRequest::GetSessionTaskEvents { .. })
            | Self::Task(TaskRequest::GetSessionTaskEvidence { .. })
            | Self::Project(ProjectRequest::GetProjectSnapshot { .. })
            | Self::Project(ProjectRequest::GetProjectSnapshotForSession { .. })
            | Self::Project(ProjectRequest::GetProjectChildModels { .. })
            | Self::Project(ProjectRequest::ListProjectAgentMessages { .. })
            | Self::Project(ProjectRequest::GetProjectChildReview { .. })
            | Self::Collaboration(CollaborationRequest::GetRunRevision { .. })
            | Self::Collaboration(CollaborationRequest::ListSessionCollaboration { .. })
            | Self::Access(AccessRequest::GetSessionCredential { .. })
            | Self::Access(AccessRequest::GetRunCredential { .. })
            | Self::Access(AccessRequest::GetSessionRoster { .. }) => Some(Observer),
            Self::Run(RunRequest::StartSessionAgentRun { .. })
            | Self::Run(RunRequest::StartSessionAgentRunWithOptions { .. })
            | Self::Run(RunRequest::ApproveAgentAction { .. })
            | Self::Run(RunRequest::RejectAgentAction { .. })
            | Self::Run(RunRequest::SendAgentMessage { .. })
            | Self::Run(RunRequest::SetAgentRunModel { .. })
            | Self::Run(RunRequest::InterruptAgentRun { .. })
            | Self::Run(RunRequest::RetryAgentStep { .. })
            | Self::Run(RunRequest::PauseAgentRun { .. })
            | Self::Run(RunRequest::ResumeAgentRun { .. })
            | Self::Run(RunRequest::RetryAgentFromCheckpoint { .. })
            | Self::Run(RunRequest::AttachRunEvidence { .. })
            | Self::Session(SessionRequest::ForkAgentSession { .. })
            | Self::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit { .. })
            | Self::Filesystem(FilesystemRequest::TakeSessionFilesystemControl { .. })
            | Self::Filesystem(FilesystemRequest::CreateSessionCheckpoint { .. })
            | Self::Filesystem(FilesystemRequest::RevertSessionCheckpoint { .. })
            | Self::Filesystem(FilesystemRequest::UndoSessionEdit { .. })
            | Self::Terminal(TerminalRequest::OpenSessionTerminal { .. })
            | Self::Terminal(TerminalRequest::WriteSessionTerminalInput { .. })
            | Self::Terminal(TerminalRequest::ResizeSessionTerminal { .. })
            | Self::Terminal(TerminalRequest::CancelSessionTerminal { .. })
            | Self::Task(TaskRequest::StartSessionTask { .. })
            | Self::Task(TaskRequest::CancelSessionTask { .. })
            | Self::Project(ProjectRequest::SendProjectAgentMessage { .. })
            | Self::Project(ProjectRequest::ControlProjectChild { .. })
            | Self::Project(ProjectRequest::IntegrateProjectChild { .. })
            | Self::Project(ProjectRequest::CleanupProjectChildWorktree { .. })
            | Self::Collaboration(CollaborationRequest::SendPeerMessage { .. })
            | Self::Collaboration(CollaborationRequest::DirectAgent { .. })
            | Self::Collaboration(CollaborationRequest::AnswerAgentQuestion { .. })
            | Self::Collaboration(CollaborationRequest::ControlRun { .. }) => Some(Participant),
            Self::Session(SessionRequest::RenameAgentSession { .. })
            | Self::Session(SessionRequest::SetAgentSessionGoal { .. })
            | Self::Session(SessionRequest::SetAgentSessionTitleSource { .. })
            | Self::Session(SessionRequest::ArchiveAgentSession { .. })
            | Self::Session(SessionRequest::RestoreAgentSession { .. })
            | Self::Session(SessionRequest::DeleteAgentSession { .. })
            | Self::Session(SessionRequest::SetSessionApprovalPolicy { .. })
            | Self::Repository(RepositoryRequest::AttachSessionRepository { .. })
            | Self::Repository(RepositoryRequest::DetachSessionRepository { .. })
            | Self::Filesystem(FilesystemRequest::ImportSessionDirectory { .. })
            | Self::Filesystem(FilesystemRequest::AttachSessionDirectory { .. })
            | Self::Filesystem(FilesystemRequest::DetachSessionDirectory { .. })
            | Self::Access(AccessRequest::GrantSessionAccess { .. })
            | Self::Access(AccessRequest::SetSessionRole { .. })
            | Self::Access(AccessRequest::SelectSessionCredential { .. })
            | Self::Repository(RepositoryRequest::SearchGitHubRepositories {
                session_id: Some(_),
                ..
            })
            | Self::Access(AccessRequest::ListSessionAccessRequests { .. })
            | Self::Access(AccessRequest::ApproveSessionAccessRequest { .. })
            | Self::Access(AccessRequest::DenySessionAccessRequest { .. })
            | Self::Access(AccessRequest::RevokeSessionAccess { .. }) => Some(Owner),
            // Creating a sub project adds a project next to the one it is
            // branched out of, so it needs the role that may change that
            // project.
            Self::Project(ProjectRequest::CreateSubProject { .. }) => Some(Owner),
            // Choosing the models a project's children run on changes what the
            // project spends, so it needs the role that may change the project.
            Self::Project(ProjectRequest::SetProjectChildModels { .. }) => Some(Owner),
            Self::Supervisor(
                SupervisorRequest::SetPolicy {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::AllowExtraTool {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::RemoveExtraTool {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::AllowExtraCommand {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::RemoveExtraCommand {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::SetModelPreference {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::UnsetModelPreference {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::ApplyPreset {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::DetachPreset {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::SetOverride {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::ClearOverride {
                    scope: SupervisorScope::Project(_),
                    ..
                }
                | SupervisorRequest::Chat {
                    scope: SupervisorScope::Project(_),
                    ..
                },
            ) => Some(Owner),
            Self::Supervisor(
                SupervisorRequest::GetPolicy {
                    scope: SupervisorScope::Project(_),
                }
                | SupervisorRequest::ListDecisions {
                    scope: Some(SupervisorScope::Project(_)),
                    ..
                },
            ) => Some(Observer),
            Self::Supervisor(
                SupervisorRequest::GetPolicy {
                    scope: SupervisorScope::Workspace(_),
                }
                | SupervisorRequest::SetPolicy {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::AllowExtraTool {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::RemoveExtraTool {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::AllowExtraCommand {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::RemoveExtraCommand {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::SetModelPreference {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::UnsetModelPreference {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::ApplyPreset {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::DetachPreset {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::SetOverride {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::ClearOverride {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::Chat {
                    scope: SupervisorScope::Workspace(_),
                    ..
                }
                | SupervisorRequest::ListDecisions {
                    scope: None | Some(SupervisorScope::Workspace(_)),
                    ..
                }
                | SupervisorRequest::ListPresets
                | SupervisorRequest::GetPreset { .. }
                | SupervisorRequest::SavePreset { .. }
                | SupervisorRequest::DeletePreset { .. }
                | SupervisorRequest::ResolveProposal { .. }
                | SupervisorRequest::RecordDecision { .. },
            ) => None,
        }
    }

    /// What a session-scoped request reads or acts on, so a backend can find
    /// the session whose role governs it. `None` when
    /// [`Self::required_session_role`] is `None`.
    pub const fn access_target(&self) -> Option<AccessTarget> {
        use AccessTarget::{Project, Run, Session};
        match self {
            Self::Events(EventsRequest::GetSessionEvents {
                session_id: Some(session_id),
                ..
            })
            | Self::Events(EventsRequest::GetRecentSessionEvents { session_id, .. })
            | Self::Session(SessionRequest::GetAgentSession { session_id })
            | Self::Session(SessionRequest::GetAgentSessionSnapshot { session_id, .. })
            | Self::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
                session_id, ..
            })
            | Self::Session(SessionRequest::GetAgentSessionInitialState { session_id, .. })
            | Self::Session(SessionRequest::RenameAgentSession { session_id, .. })
            | Self::Session(SessionRequest::SetAgentSessionGoal { session_id, .. })
            | Self::Session(SessionRequest::SetAgentSessionTitleSource { session_id, .. })
            | Self::Session(SessionRequest::ArchiveAgentSession { session_id })
            | Self::Session(SessionRequest::RestoreAgentSession { session_id })
            | Self::Session(SessionRequest::DeleteAgentSession { session_id, .. })
            | Self::Session(SessionRequest::ForkAgentSession { session_id, .. })
            | Self::Session(SessionRequest::SetSessionApprovalPolicy { session_id, .. })
            | Self::Usage(UsageRequest::GetSessionUsage { session_id })
            | Self::Repository(RepositoryRequest::AttachSessionRepository { session_id, .. })
            | Self::Repository(RepositoryRequest::ListSessionRepositories { session_id })
            | Self::Repository(RepositoryRequest::DetachSessionRepository { session_id, .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsStatus { session_id, .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsDiff { session_id, .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsBranches { session_id, .. })
            | Self::Repository(RepositoryRequest::GetSessionVcsConflicts { session_id, .. })
            | Self::Filesystem(FilesystemRequest::ImportSessionDirectory { session_id, .. })
            | Self::Filesystem(FilesystemRequest::AttachSessionDirectory { session_id, .. })
            | Self::Filesystem(FilesystemRequest::ListSessionDirectories { session_id })
            | Self::Filesystem(FilesystemRequest::DetachSessionDirectory { session_id, .. })
            | Self::Filesystem(FilesystemRequest::GetSessionFilesystemSnapshot { session_id })
            | Self::Filesystem(FilesystemRequest::GetSessionFilesystemChanges {
                session_id, ..
            })
            | Self::Filesystem(FilesystemRequest::ReadSessionFile { session_id, .. })
            | Self::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit {
                session_id, ..
            })
            | Self::Filesystem(FilesystemRequest::TakeSessionFilesystemControl {
                session_id,
                ..
            })
            | Self::Filesystem(FilesystemRequest::CreateSessionCheckpoint { session_id, .. })
            | Self::Filesystem(FilesystemRequest::RevertSessionCheckpoint { session_id, .. })
            | Self::Filesystem(FilesystemRequest::UndoSessionEdit { session_id })
            | Self::Filesystem(FilesystemRequest::GetSessionContextFiles { session_id })
            | Self::Terminal(TerminalRequest::OpenSessionTerminal { session_id, .. })
            | Self::Terminal(TerminalRequest::WriteSessionTerminalInput { session_id, .. })
            | Self::Terminal(TerminalRequest::ResizeSessionTerminal { session_id, .. })
            | Self::Terminal(TerminalRequest::GetSessionTerminalEvents { session_id, .. })
            | Self::Terminal(TerminalRequest::CancelSessionTerminal { session_id, .. })
            | Self::Task(TaskRequest::StartSessionTask { session_id, .. })
            | Self::Task(TaskRequest::ListSessionTasks { session_id })
            | Self::Task(TaskRequest::GetSessionTask { session_id, .. })
            | Self::Task(TaskRequest::GetSessionTaskEvents { session_id, .. })
            | Self::Task(TaskRequest::CancelSessionTask { session_id, .. })
            | Self::Task(TaskRequest::GetSessionTaskEvidence { session_id, .. })
            | Self::Run(RunRequest::StartSessionAgentRun { session_id, .. })
            | Self::Run(RunRequest::StartSessionAgentRunWithOptions { session_id, .. })
            | Self::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
            | Self::Project(ProjectRequest::GetProjectChildModels { session_id })
            | Self::Project(ProjectRequest::SetProjectChildModels { session_id, .. })
            | Self::Project(ProjectRequest::ListProjectAgentMessages { session_id, .. })
            | Self::Project(ProjectRequest::ControlProjectChild {
                manager_session_id: session_id,
                ..
            })
            | Self::Project(ProjectRequest::GetProjectChildReview {
                manager_session_id: session_id,
                ..
            })
            | Self::Project(ProjectRequest::IntegrateProjectChild {
                manager_session_id: session_id,
                ..
            })
            | Self::Project(ProjectRequest::CleanupProjectChildWorktree {
                manager_session_id: session_id,
                ..
            })
            | Self::Access(AccessRequest::GetSessionRoster { session_id })
            | Self::Access(AccessRequest::GrantSessionAccess { session_id, .. })
            | Self::Access(AccessRequest::SetSessionRole { session_id, .. })
            | Self::Access(AccessRequest::SelectSessionCredential { session_id, .. })
            | Self::Access(AccessRequest::GetSessionCredential { session_id })
            | Self::Repository(RepositoryRequest::SearchGitHubRepositories {
                session_id: Some(session_id),
                ..
            })
            | Self::Access(AccessRequest::RevokeSessionAccess { session_id, .. })
            | Self::Access(AccessRequest::ListSessionAccessRequests { session_id })
            | Self::Access(AccessRequest::ApproveSessionAccessRequest { session_id, .. })
            | Self::Access(AccessRequest::DenySessionAccessRequest { session_id, .. })
            | Self::Collaboration(CollaborationRequest::SendPeerMessage { session_id, .. })
            | Self::Collaboration(CollaborationRequest::ListSessionCollaboration {
                session_id,
                ..
            }) => Some(Session(*session_id)),
            // Creating a sub project acts on the project it branches out of.
            Self::Project(ProjectRequest::CreateSubProject {
                parent_session_id, ..
            }) => Some(Session(*parent_session_id)),
            Self::Access(AccessRequest::GetRunCredential { run_id })
            | Self::Run(RunRequest::GetAgentRun { run_id })
            | Self::Run(RunRequest::SetAgentRunModel { run_id, .. })
            | Self::Run(RunRequest::GetAgentRunMessagePage { run_id, .. })
            | Self::Run(RunRequest::GetAgentRunTranscriptPage { run_id, .. })
            | Self::Run(RunRequest::GetAgentRunMessageContentRange { run_id, .. })
            | Self::Run(RunRequest::GetAgentRunSnapshot { run_id, .. })
            | Self::Run(RunRequest::GetRunCheckpoint { run_id })
            | Self::Run(RunRequest::ApproveAgentAction { run_id, .. })
            | Self::Run(RunRequest::RejectAgentAction { run_id, .. })
            | Self::Run(RunRequest::SendAgentMessage { run_id, .. })
            | Self::Run(RunRequest::InterruptAgentRun { run_id })
            | Self::Run(RunRequest::RetryAgentStep { run_id })
            | Self::Run(RunRequest::PauseAgentRun { run_id })
            | Self::Run(RunRequest::ResumeAgentRun { run_id })
            | Self::Run(RunRequest::RetryAgentFromCheckpoint { run_id, .. })
            | Self::Run(RunRequest::AttachRunEvidence { run_id, .. })
            | Self::Usage(UsageRequest::GetRunUsage { run_id })
            | Self::Collaboration(CollaborationRequest::DirectAgent { run_id, .. })
            | Self::Collaboration(CollaborationRequest::AnswerAgentQuestion { run_id, .. })
            | Self::Collaboration(CollaborationRequest::ControlRun { run_id, .. })
            | Self::Collaboration(CollaborationRequest::GetRunRevision { run_id })
            | Self::Context(ContextRequest::InspectAgentContext { run_id }) => Some(Run(*run_id)),
            Self::Project(ProjectRequest::GetProjectSnapshot { project_id }) => {
                Some(Project(*project_id))
            }
            Self::Project(ProjectRequest::SendProjectAgentMessage { message }) => {
                Some(Project(message.project_id))
            }
            Self::Supervisor(
                SupervisorRequest::GetPolicy {
                    scope: SupervisorScope::Project(project_id),
                }
                | SupervisorRequest::SetPolicy {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::AllowExtraTool {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::RemoveExtraTool {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::AllowExtraCommand {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::RemoveExtraCommand {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::SetModelPreference {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::UnsetModelPreference {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::ApplyPreset {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::DetachPreset {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::SetOverride {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::ClearOverride {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::Chat {
                    scope: SupervisorScope::Project(project_id),
                    ..
                }
                | SupervisorRequest::ListDecisions {
                    scope: Some(SupervisorScope::Project(project_id)),
                    ..
                },
            ) => Some(Project(*project_id)),
            _ => None,
        }
    }

    pub const fn is_retryable_mutation(&self) -> bool {
        matches!(
            self,
            Self::Workspace(WorkspaceRequest::CreateWorkspace { .. })
                | Self::Workspace(WorkspaceRequest::RegisterWorkspace { .. })
                | Self::Workspace(WorkspaceRequest::RenameWorkspace { .. })
                | Self::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace { .. })
                | Self::Project(ProjectRequest::CreateSubProject { .. })
                | Self::Project(ProjectRequest::SetProjectChildModels { .. })
                | Self::Project(ProjectRequest::ControlProjectChild { .. })
                | Self::Project(ProjectRequest::IntegrateProjectChild { .. })
                | Self::Project(ProjectRequest::CleanupProjectChildWorktree { .. })
                | Self::Workspace(WorkspaceRequest::SetWorkspaceConfigForWorkspace { .. })
                | Self::Repository(RepositoryRequest::AttachSessionRepository { .. })
                | Self::Repository(RepositoryRequest::DetachSessionRepository { .. })
                | Self::Filesystem(FilesystemRequest::AttachSessionDirectory { .. })
                | Self::Filesystem(FilesystemRequest::DetachSessionDirectory { .. })
                | Self::Run(RunRequest::StartSessionAgentRun { .. })
                | Self::Run(RunRequest::StartSessionAgentRunWithOptions { .. })
                | Self::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit { .. })
                | Self::Filesystem(FilesystemRequest::TakeSessionFilesystemControl { .. })
                | Self::Filesystem(FilesystemRequest::CreateSessionCheckpoint { .. })
                | Self::Filesystem(FilesystemRequest::RevertSessionCheckpoint { .. })
                | Self::Filesystem(FilesystemRequest::UndoSessionEdit { .. })
                | Self::Terminal(TerminalRequest::OpenSessionTerminal { .. })
                | Self::Terminal(TerminalRequest::WriteSessionTerminalInput { .. })
                | Self::Terminal(TerminalRequest::ResizeSessionTerminal { .. })
                | Self::Terminal(TerminalRequest::CancelSessionTerminal { .. })
                | Self::Task(TaskRequest::StartSessionTask { .. })
                | Self::Task(TaskRequest::CancelSessionTask { .. })
                | Self::Session(SessionRequest::SetSessionApprovalPolicy { .. })
                | Self::Session(SessionRequest::RenameAgentSession { .. })
                | Self::Session(SessionRequest::SetAgentSessionGoal { .. })
                | Self::Session(SessionRequest::SetAgentSessionTitleSource { .. })
                | Self::Session(SessionRequest::ArchiveAgentSession { .. })
                | Self::Session(SessionRequest::RestoreAgentSession { .. })
                | Self::Session(SessionRequest::DeleteAgentSession { .. })
                | Self::Control(ControlRequest::SetArchiveRetentionPolicy { .. })
                | Self::Run(RunRequest::ApproveAgentAction { .. })
                | Self::Run(RunRequest::RejectAgentAction { .. })
                | Self::Run(RunRequest::SendAgentMessage { .. })
                | Self::Run(RunRequest::SetAgentRunModel { .. })
                | Self::Project(ProjectRequest::SendProjectAgentMessage { .. })
                | Self::Run(RunRequest::InterruptAgentRun { .. })
                | Self::Run(RunRequest::RetryAgentStep { .. })
                | Self::Run(RunRequest::PauseAgentRun { .. })
                | Self::Run(RunRequest::ResumeAgentRun { .. })
                | Self::Run(RunRequest::RetryAgentFromCheckpoint { .. })
                | Self::Session(SessionRequest::ForkAgentSession { .. })
                | Self::Provider(ProviderRequest::ConfigureGitHubWriteAccess { .. })
                | Self::Run(RunRequest::AttachRunEvidence { .. })
                | Self::Access(AccessRequest::GrantSessionAccess { .. })
                | Self::Access(AccessRequest::SetSessionRole { .. })
                | Self::Access(AccessRequest::RevokeSessionAccess { .. })
                | Self::Collaboration(CollaborationRequest::SendPeerMessage { .. })
                | Self::Collaboration(CollaborationRequest::DirectAgent { .. })
                | Self::Collaboration(CollaborationRequest::AnswerAgentQuestion { .. })
                | Self::Collaboration(CollaborationRequest::ControlRun { .. })
                | Self::Access(AccessRequest::SelectSessionCredential { .. })
                | Self::Access(AccessRequest::RevokeProviderCredential { .. })
                | Self::Access(AccessRequest::RequestSessionAccess { .. })
                | Self::Access(AccessRequest::ApproveSessionAccessRequest { .. })
                | Self::Access(AccessRequest::DenySessionAccessRequest { .. })
                | Self::Access(AccessRequest::WithdrawSessionAccessRequest { .. })
                | Self::Supervisor(SupervisorRequest::SetPolicy { .. })
                | Self::Supervisor(SupervisorRequest::AllowExtraTool { .. })
                | Self::Supervisor(SupervisorRequest::RemoveExtraTool { .. })
                | Self::Supervisor(SupervisorRequest::AllowExtraCommand { .. })
                | Self::Supervisor(SupervisorRequest::RemoveExtraCommand { .. })
                | Self::Supervisor(SupervisorRequest::SetModelPreference { .. })
                | Self::Supervisor(SupervisorRequest::UnsetModelPreference { .. })
                | Self::Supervisor(SupervisorRequest::ResolveProposal { .. })
                | Self::Supervisor(SupervisorRequest::RecordDecision { .. })
                | Self::Supervisor(SupervisorRequest::SavePreset { .. })
                | Self::Supervisor(SupervisorRequest::DeletePreset { .. })
                | Self::Supervisor(SupervisorRequest::ApplyPreset { .. })
                | Self::Supervisor(SupervisorRequest::DetachPreset { .. })
                | Self::Supervisor(SupervisorRequest::SetOverride { .. })
                | Self::Supervisor(SupervisorRequest::ClearOverride { .. })
        )
    }

    /// Whether this request transfers a source into a session.
    ///
    /// These are the requests that clone a repository or copy a folder, so
    /// their duration is the transfer's: see [`SOURCE_TRANSFER_TIMEOUT`].
    pub const fn transfers_source(&self) -> bool {
        matches!(
            self,
            Self::Repository(RepositoryRequest::AttachSessionRepository { .. })
                | Self::Filesystem(FilesystemRequest::ImportSessionDirectory { .. })
                | Self::Filesystem(FilesystemRequest::AttachSessionDirectory { .. })
        )
    }
}

#[cfg(test)]
mod source_transfer_request_tests {
    use super::*;

    /// The requests that bring a repository or folder into a session are the
    /// ones whose duration is the transfer's, so they are the ones a waiter
    /// bounds by [`SOURCE_TRANSFER_TIMEOUT`] instead of the request default.
    #[test]
    fn cloning_or_copying_a_source_is_classified_as_a_transfer() {
        let session_id = AgentSessionId::new();
        for request in [
            ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
                session_id,
                source: "https://github.com/owner/name.git".to_owned(),
                path: "repositories/name".to_owned(),
                revision: None,
                reuse_local: false,
            }),
            ClientRequest::Filesystem(FilesystemRequest::ImportSessionDirectory {
                session_id,
                source: "/tmp/source".to_owned(),
                path: "sources/source".to_owned(),
            }),
            ClientRequest::Filesystem(FilesystemRequest::AttachSessionDirectory {
                session_id,
                source: "/tmp/source".to_owned(),
                path: "sources/source".to_owned(),
            }),
        ] {
            assert!(request.transfers_source(), "{request:?}");
        }

        for request in [
            ClientRequest::Repository(RepositoryRequest::ListSessionRepositories { session_id }),
            ClientRequest::Filesystem(FilesystemRequest::ListSessionDirectories { session_id }),
            ClientRequest::Repository(RepositoryRequest::DetachSessionRepository {
                session_id,
                repository_id: RepositoryId::new(),
            }),
        ] {
            assert!(!request.transfers_source(), "{request:?}");
        }

        // The deadline is long enough to cover a large checkout on a slow link,
        // which is the case the ordinary request deadline abandoned.
        assert_eq!(
            SOURCE_TRANSFER_TIMEOUT,
            std::time::Duration::from_secs(30 * 60)
        );
    }

    #[test]
    fn supervisor_requests_map_capabilities_roles_and_round_trip() {
        let workspace_scope = SupervisorScope::Workspace(WorkspaceId::new());
        let project_id = ProjectId::new();
        let project_scope = SupervisorScope::Project(project_id);
        let proposal_id = SupervisorProposalId::new();

        let get_ws = ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
            scope: workspace_scope,
        });
        assert_eq!(
            get_ws.required_capability(),
            Some(Capability::ReadSupervisorDecisions)
        );
        assert_eq!(get_ws.required_session_role(), None);
        assert!(!get_ws.is_retryable_mutation());

        let set_ws = ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: workspace_scope,
            expected_version: 0,
            policy: SupervisorPolicy::default(),
        });
        assert_eq!(
            set_ws.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert_eq!(set_ws.required_session_role(), None);
        assert!(set_ws.is_retryable_mutation());

        let get_proj = ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
            scope: project_scope,
        });
        assert_eq!(
            get_proj.required_session_role(),
            Some(SessionRole::Observer)
        );
        assert_eq!(
            get_proj.access_target(),
            Some(AccessTarget::Project(project_id))
        );

        let set_proj = ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: project_scope,
            expected_version: 1,
            policy: SupervisorPolicy::default(),
        });
        assert_eq!(set_proj.required_session_role(), Some(SessionRole::Owner));
        assert_eq!(
            set_proj.access_target(),
            Some(AccessTarget::Project(project_id))
        );

        let list_proj = ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
            scope: Some(project_scope),
            since: None,
            limit: Some(10),
        });
        assert_eq!(
            list_proj.required_session_role(),
            Some(SessionRole::Observer)
        );
        assert_eq!(
            list_proj.access_target(),
            Some(AccessTarget::Project(project_id))
        );

        let list = ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
            scope: Some(workspace_scope),
            since: Some(Timestamp::from_unix_millis(1234)),
            limit: Some(50),
        });
        assert_eq!(
            list.required_capability(),
            Some(Capability::ReadSupervisorDecisions)
        );
        assert!(!list.is_retryable_mutation());

        let resolve = ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: true,
        });
        assert_eq!(
            resolve.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert!(resolve.is_retryable_mutation());

        let allow_tool_ws = ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: workspace_scope,
            expected_version: 0,
            tool: "custom_inspector".to_owned(),
        });
        let remove_tool_ws = ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
            scope: workspace_scope,
            expected_version: 1,
            tool: "custom_inspector".to_owned(),
        });
        let allow_cmd_proj = ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: project_scope,
            expected_version: 2,
            command: "jq".to_owned(),
        });
        let remove_cmd_proj = ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
            scope: project_scope,
            expected_version: 3,
            command: "jq".to_owned(),
        });
        let set_model_ws = ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: workspace_scope,
            expected_version: 4,
            kind: "review".to_owned(),
            model: "anthropic/claude-sonnet-4".to_owned(),
            thinking: Some(ThinkingLevel::High),
            fallbacks: vec!["openai/gpt-5".to_owned()],
        });
        let unset_model_ws = ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            scope: workspace_scope,
            expected_version: 5,
            kind: "review".to_owned(),
        });
        let set_model_proj = ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: project_scope,
            expected_version: 0,
            kind: "cheap".to_owned(),
            model: "deepseek/deepseek-chat".to_owned(),
            thinking: None,
            fallbacks: Vec::new(),
        });
        let unset_model_proj = ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            scope: project_scope,
            expected_version: 1,
            kind: "cheap".to_owned(),
        });
        for req in [
            &allow_tool_ws,
            &remove_tool_ws,
            &set_model_ws,
            &unset_model_ws,
        ] {
            assert_eq!(
                req.required_capability(),
                Some(Capability::ConfigureSupervisor)
            );
            assert_eq!(req.required_session_role(), None);
            assert_eq!(req.access_target(), None);
            assert!(req.is_retryable_mutation());
        }
        for req in [
            &allow_cmd_proj,
            &remove_cmd_proj,
            &set_model_proj,
            &unset_model_proj,
        ] {
            assert_eq!(
                req.required_capability(),
                Some(Capability::ConfigureSupervisor)
            );
            assert_eq!(req.required_session_role(), Some(SessionRole::Owner));
            assert_eq!(req.access_target(), Some(AccessTarget::Project(project_id)));
            assert!(req.is_retryable_mutation());
        }

        let list_presets = ClientRequest::Supervisor(SupervisorRequest::ListPresets);
        let get_preset = ClientRequest::Supervisor(SupervisorRequest::GetPreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        });
        let save_preset = ClientRequest::Supervisor(SupervisorRequest::SavePreset {
            preset_id: None,
            expected_version: 0,
            name: "Custom preset".to_owned(),
            bundle: Box::new(SupervisorPolicy::default()),
        });
        let delete_preset = ClientRequest::Supervisor(SupervisorRequest::DeletePreset {
            preset_id: SupervisorPresetId::new(),
        });
        let apply_ws = ClientRequest::Supervisor(SupervisorRequest::ApplyPreset {
            scope: workspace_scope,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
            expected_version: 0,
        });
        let detach_proj = ClientRequest::Supervisor(SupervisorRequest::DetachPreset {
            scope: project_scope,
            expected_version: 1,
        });
        let set_override_ws = ClientRequest::Supervisor(SupervisorRequest::SetOverride {
            scope: workspace_scope,
            expected_version: 1,
            overrides: Box::new(SupervisorPolicyOverrides {
                instructions: Some("Custom override".to_owned()),
                ..Default::default()
            }),
        });
        let clear_override_proj = ClientRequest::Supervisor(SupervisorRequest::ClearOverride {
            scope: project_scope,
            expected_version: 2,
            field: SupervisorPolicyField::Instructions,
        });
        let chat_ws = ClientRequest::Supervisor(SupervisorRequest::Chat {
            scope: workspace_scope,
            message: "status?".to_owned(),
        });
        let chat_proj = ClientRequest::Supervisor(SupervisorRequest::Chat {
            scope: project_scope,
            message: "status?".to_owned(),
        });

        assert_eq!(
            list_presets.required_capability(),
            Some(Capability::ReadSupervisorDecisions)
        );
        assert!(!list_presets.is_retryable_mutation());
        assert_eq!(
            get_preset.required_capability(),
            Some(Capability::ReadSupervisorDecisions)
        );
        assert!(!get_preset.is_retryable_mutation());
        assert_eq!(
            save_preset.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert!(save_preset.is_retryable_mutation());
        assert_eq!(save_preset.required_session_role(), None);
        assert_eq!(
            delete_preset.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert!(delete_preset.is_retryable_mutation());
        assert_eq!(
            apply_ws.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert!(apply_ws.is_retryable_mutation());
        assert_eq!(apply_ws.required_session_role(), None);
        assert_eq!(
            detach_proj.required_session_role(),
            Some(SessionRole::Owner)
        );
        assert_eq!(
            detach_proj.access_target(),
            Some(AccessTarget::Project(project_id))
        );
        assert_eq!(
            set_override_ws.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert_eq!(
            clear_override_proj.required_session_role(),
            Some(SessionRole::Owner)
        );
        assert_eq!(
            chat_ws.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert_eq!(
            chat_proj.required_capability(),
            Some(Capability::ConfigureSupervisor)
        );
        assert!(!chat_ws.is_retryable_mutation());
        assert_eq!(chat_ws.required_session_role(), None);
        assert_eq!(chat_proj.required_session_role(), Some(SessionRole::Owner));

        for request in [
            get_ws,
            set_ws,
            get_proj,
            set_proj,
            list,
            resolve,
            allow_tool_ws,
            remove_tool_ws,
            allow_cmd_proj,
            remove_cmd_proj,
            set_model_ws,
            unset_model_ws,
            set_model_proj,
            unset_model_proj,
            list_presets,
            get_preset,
            save_preset,
            delete_preset,
            apply_ws,
            detach_proj,
            set_override_ws,
            clear_override_proj,
            chat_ws,
            chat_proj,
        ] {
            let envelope = RequestEnvelope::new(request.clone());
            let encoded = encode_request(&envelope).unwrap();
            let decoded = decode_request(&encoded).unwrap();
            assert_eq!(decoded.request, request);
        }

        // Policy response round-trips with catalog populated.
        let catalog = SupervisorAllowlistCatalog::current();
        let response = ServerResponse::Supervisor(SupervisorResponse::Policy {
            scope: workspace_scope,
            version: 2,
            stored: true,
            policy: SupervisorPolicy::default(),
            updated_at: Some(Timestamp::from_unix_millis(9_999)),
            catalog: Box::new(catalog.clone()),
            meta: Box::new(SupervisorPolicyMeta {
                applied_preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
                applied_preset_name: Some(ENGINEERING_LEAD_PRESET_NAME.to_owned()),
                applied_preset_version: Some(1),
                overrides: SupervisorPolicyOverrides {
                    afk: AfkPolicyOverrides {
                        enabled: Some(true),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                provenance: SupervisorPolicyProvenance {
                    afk: AfkPolicyProvenance {
                        enabled: FieldProvenance::Override,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            }),
        });
        let resp_envelope = ResponseEnvelope::success(RequestId::new(), response.clone());
        let encoded_resp = encode_response(&resp_envelope).unwrap();
        let decoded_resp = decode_response(&encoded_resp).unwrap();
        assert_eq!(decoded_resp.result.unwrap(), response);

        // Older Policy payload without preset/override/provenance fields still decodes cleanly.
        let legacy_resp_json = serde_json::json!({
            "protocol_version": CURRENT_PROTOCOL_VERSION,
            "request_id": RequestId::new(),
            "result": {
                "Ok": {
                    "type": "supervisor",
                    "data": {
                        "type": "policy",
                        "data": {
                            "scope": workspace_scope,
                            "version": 1,
                            "stored": true,
                            "policy": SupervisorPolicy::default(),
                            "updated_at": 5000,
                            "catalog": catalog,
                        }
                    }
                }
            }
        });
        let decoded_legacy: ResponseEnvelope = serde_json::from_value(legacy_resp_json).unwrap();
        match decoded_legacy.result.unwrap() {
            ServerResponse::Supervisor(SupervisorResponse::Policy { meta, .. }) => {
                assert_eq!(meta.applied_preset_id, None);
                assert!(meta.overrides.is_empty());
            }
            other => panic!("expected Policy response, got {other:?}"),
        }
    }
}

impl ResponseEnvelope {
    pub fn success(request_id: RequestId, response: ServerResponse) -> Self {
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            request_id,
            result: Ok(response),
            replayed: false,
        }
    }

    pub fn failure(request_id: RequestId, error: LoomError) -> Self {
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            request_id,
            result: Err(error),
            replayed: false,
        }
    }

    /// Marks an idempotent replay: the answer is served from the idempotency
    /// cache rather than by running the operation again. The flag is set on the
    /// copy handed to the caller and is never stored back into the cache.
    pub fn into_replay(mut self) -> Self {
        self.replayed = true;
        self
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GitHubCopilotLoginStatus {
    Pending,
    Configured,
    Failed { message: String },
}

/// The entity a session-scoped request names; see
/// [`ClientRequest::access_target`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessTarget {
    Session(AgentSessionId),
    Run(RunId),
    /// A project is named by its root session.
    Project(ProjectId),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NegotiationResult {
    pub protocol_version: ProtocolVersion,
    pub capabilities: CapabilitySet,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientFrame {
    Request(Box<RequestEnvelope>),
    Cancel { request_id: RequestId },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerFrame {
    Response(Box<ResponseEnvelope>),
    Event(ServerEventEnvelope),
}

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn encode_request(request: &RequestEnvelope) -> Result<Vec<u8>, CodecError> {
    Ok(serde_json::to_vec(request)?)
}

pub fn decode_request(bytes: &[u8]) -> Result<RequestEnvelope, CodecError> {
    Ok(serde_json::from_slice(bytes)?)
}

pub fn encode_response(response: &ResponseEnvelope) -> Result<Vec<u8>, CodecError> {
    Ok(serde_json::to_vec(response)?)
}

pub fn decode_response(bytes: &[u8]) -> Result<ResponseEnvelope, CodecError> {
    Ok(serde_json::from_slice(bytes)?)
}

pub fn encode_event(event: &ServerEventEnvelope) -> Result<Vec<u8>, CodecError> {
    Ok(serde_json::to_vec(event)?)
}

pub fn decode_event(bytes: &[u8]) -> Result<ServerEventEnvelope, CodecError> {
    Ok(serde_json::from_slice(bytes)?)
}

pub fn encode_client_frame(frame: &ClientFrame) -> Result<Vec<u8>, CodecError> {
    Ok(serde_json::to_vec(frame)?)
}

pub fn decode_client_frame(bytes: &[u8]) -> Result<ClientFrame, CodecError> {
    Ok(serde_json::from_slice(bytes)?)
}

pub fn encode_server_frame(frame: &ServerFrame) -> Result<Vec<u8>, CodecError> {
    Ok(serde_json::to_vec(frame)?)
}

pub fn decode_server_frame(bytes: &[u8]) -> Result<ServerFrame, CodecError> {
    Ok(serde_json::from_slice(bytes)?)
}

pub fn unsupported_version_error(requested: ProtocolVersion) -> LoomError {
    LoomError::unsupported_protocol(format!(
        "protocol version {}.{} is not compatible with {}.{}",
        requested.major,
        requested.minor,
        CURRENT_PROTOCOL_VERSION.major,
        CURRENT_PROTOCOL_VERSION.minor
    ))
}

#[cfg(test)]
mod run_message_protocol_tests {
    use super::*;

    #[test]
    fn access_requests_carry_roles_targets_and_round_trip() {
        let session_id = AgentSessionId::new();
        let participant_id = ParticipantId::new();
        let manage = ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id,
            participant_id,
            role: SessionRole::Participant,
        });
        assert_eq!(
            manage.required_capability(),
            Some(Capability::ManageSessionAccess)
        );
        assert_eq!(manage.required_session_role(), Some(SessionRole::Owner));
        assert_eq!(
            manage.access_target(),
            Some(AccessTarget::Session(session_id))
        );
        assert!(manage.is_retryable_mutation());
        let encoded = serde_json::to_value(&manage).unwrap();
        assert_eq!(encoded["type"], "access");
        assert_eq!(encoded["data"]["type"], "set_session_role");
        assert_eq!(encoded["data"]["data"]["role"], "participant");
        assert_eq!(
            serde_json::from_value::<ClientRequest>(encoded).unwrap(),
            manage
        );

        let roster = ClientRequest::Access(AccessRequest::GetSessionRoster { session_id });
        assert_eq!(
            roster.required_capability(),
            Some(Capability::ReadSessionRoster)
        );
        assert_eq!(roster.required_session_role(), Some(SessionRole::Observer));
        let whoami = ClientRequest::Access(AccessRequest::GetCurrentParticipant);
        assert_eq!(whoami.required_capability(), None);
        assert_eq!(whoami.required_session_role(), None);
        assert_eq!(whoami.access_target(), None);

        let run_id = RunId::new();
        for (request, role) in [
            (
                ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
                SessionRole::Observer,
            ),
            (
                ClientRequest::Run(RunRequest::PauseAgentRun { run_id }),
                SessionRole::Participant,
            ),
            (
                ClientRequest::Run(RunRequest::InterruptAgentRun { run_id }),
                SessionRole::Participant,
            ),
        ] {
            assert_eq!(request.required_session_role(), Some(role));
            assert_eq!(request.access_target(), Some(AccessTarget::Run(run_id)));
        }
        let attach = ClientRequest::Repository(RepositoryRequest::DetachSessionRepository {
            session_id,
            repository_id: RepositoryId::new(),
        });
        assert_eq!(attach.required_session_role(), Some(SessionRole::Owner));

        let response = ServerResponse::Access(AccessResponse::SessionRoster {
            session_id,
            entries: vec![RosterEntry {
                participant: ParticipantIdentity {
                    id: participant_id,
                    display_name: "Sam".to_owned(),
                },
                role: SessionRole::Observer,
                presence: PresenceStatus::Away,
                connections: 1,
                last_active_at: None,
            }],
        });
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["data"]["data"]["entries"][0]["presence"], "away");
        assert_eq!(
            serde_json::from_value::<ServerResponse>(encoded).unwrap(),
            response
        );
    }

    #[test]
    fn github_sign_in_requests_need_no_session_and_round_trip() {
        let start = ClientRequest::Access(AccessRequest::StartGitHubSignIn);
        assert_eq!(start.required_capability(), Some(Capability::GitHubSignIn));
        assert_eq!(start.required_session_role(), None);
        assert_eq!(start.access_target(), None);

        let status = ClientRequest::Access(AccessRequest::GetGitHubSignInStatus {
            login_id: "login-1".to_owned(),
        });
        assert_eq!(status.required_capability(), None);
        assert_eq!(status.required_session_role(), None);
        assert_eq!(status.access_target(), None);

        let sign_out = ClientRequest::Access(AccessRequest::SignOutGitHub);
        assert_eq!(sign_out.required_capability(), None);
        assert_eq!(sign_out.required_session_role(), None);

        let participant = ParticipantIdentity {
            id: loom_core::github_participant_id(141030),
            display_name: "bjornharrtell".to_owned(),
        };
        let responses = [
            ServerResponse::Access(AccessResponse::GitHubSignInStarted {
                login_id: "login-1".to_owned(),
                user_code: "ABCD-1234".to_owned(),
                verification_uri: "https://github.com/login/device".to_owned(),
                expires_in: 900,
                interval: 5,
            }),
            ServerResponse::Access(AccessResponse::GitHubSignInStatus {
                status: GitHubSignInStatus::Pending,
                resume_token: None,
            }),
            ServerResponse::Access(AccessResponse::GitHubSignInStatus {
                status: GitHubSignInStatus::SignedIn {
                    participant: participant.clone(),
                },
                resume_token: Some("person-credential".to_owned()),
            }),
            ServerResponse::Access(AccessResponse::GitHubSignInStatus {
                status: GitHubSignInStatus::Failed {
                    message: "expired".to_owned(),
                },
                resume_token: None,
            }),
            ServerResponse::Access(AccessResponse::SignedOutGitHub),
        ];
        for request in [start, status, sign_out] {
            let encoded = serde_json::to_value(&request).unwrap();
            assert_eq!(
                serde_json::from_value::<ClientRequest>(encoded).unwrap(),
                request
            );
        }
        for response in responses {
            let encoded = serde_json::to_value(&response).unwrap();
            assert_eq!(
                serde_json::from_value::<ServerResponse>(encoded).unwrap(),
                response
            );
        }
        // The credential is optional: a response without it leaves the field
        // out of the JSON, and one that has no field at all, as an older
        // worker sends, decodes as no credential.
        let without_credential = ServerResponse::Access(AccessResponse::GitHubSignInStatus {
            status: GitHubSignInStatus::SignedIn { participant },
            resume_token: None,
        });
        let encoded = serde_json::to_value(&without_credential).unwrap();
        assert!(encoded["data"]["data"].get("resume_token").is_none());
        let ServerResponse::Access(AccessResponse::GitHubSignInStatus { resume_token, .. }) =
            serde_json::from_value(encoded).unwrap()
        else {
            panic!("a sign-in status decodes as a sign-in status");
        };
        assert_eq!(resume_token, None);
        assert_eq!(
            serde_json::to_value(ClientRequest::Access(AccessRequest::SignOutGitHub)).unwrap(),
            serde_json::json!({"type": "access", "data": {"type": "sign_out_git_hub"}})
        );
    }

    #[test]
    fn collaboration_requests_need_participants_and_round_trip() {
        let session_id = AgentSessionId::new();
        let run_id = RunId::new();
        let expected = RunRevision {
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 3,
            action_sequence: 1,
        };
        let peer = ClientRequest::Collaboration(CollaborationRequest::SendPeerMessage {
            session_id,
            text: "lunch?".to_owned(),
        });
        assert_eq!(
            peer.required_capability(),
            Some(Capability::SendPeerMessage)
        );
        assert_eq!(peer.required_session_role(), Some(SessionRole::Participant));
        assert_eq!(
            peer.access_target(),
            Some(AccessTarget::Session(session_id))
        );
        assert!(peer.is_retryable_mutation());
        for (request, capability) in [
            (
                ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
                    run_id,
                    expected,
                    text: "go".to_owned(),
                }),
                Capability::ControlAgentRun,
            ),
            (
                ClientRequest::Collaboration(CollaborationRequest::AnswerAgentQuestion {
                    run_id,
                    expected,
                    text: "yes".to_owned(),
                }),
                Capability::ControlAgentRun,
            ),
            (
                ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                    run_id,
                    expected,
                    action: RunControlAction::Pause,
                }),
                Capability::PauseAgentRun,
            ),
            (
                ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                    run_id,
                    expected,
                    action: RunControlAction::Approve {
                        tool_call_id: ToolCallId::new(),
                    },
                }),
                Capability::ApproveAgentAction,
            ),
        ] {
            assert_eq!(request.required_capability(), Some(capability));
            assert_eq!(
                request.required_session_role(),
                Some(SessionRole::Participant)
            );
            assert_eq!(request.access_target(), Some(AccessTarget::Run(run_id)));
            let encoded = serde_json::to_value(&request).unwrap();
            assert_eq!(encoded["type"], "collaboration");
            assert_eq!(
                serde_json::from_value::<ClientRequest>(encoded).unwrap(),
                request
            );
        }
        let revision =
            ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id });
        assert_eq!(
            revision.required_session_role(),
            Some(SessionRole::Observer)
        );
        assert!(!revision.is_retryable_mutation());
    }

    #[test]
    fn workspace_lifecycle_feed_request_round_trips() {
        // The tree follows a workspace's session catalog through this request,
        // so its shape and the capability it needs are part of the contract.
        let workspace_id = WorkspaceId::new();
        let request = ClientRequest::Events(EventsRequest::GetWorkspaceSessionEvents {
            workspace_id,
            after_sequence: Some(EventSequence::new(7)),
            stream_epoch: Some("node".to_owned()),
        });
        assert_eq!(
            request.required_capability(),
            Some(Capability::SubscribeSessionEvents)
        );
        // It is scoped to a workspace, not to a session, so it needs no session
        // grant of its own.
        assert_eq!(request.required_session_role(), None);
        assert_eq!(request.access_target(), None);
        let encoded = encode_request(&RequestEnvelope::new(request.clone())).unwrap();
        assert_eq!(decode_request(&encoded).unwrap().request, request);

        let session_id = AgentSessionId::new();
        let response = ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
            workspace_id,
            events: vec![ServerEventEnvelope {
                protocol_version: CURRENT_PROTOCOL_VERSION,
                sequence: EventSequence::new(8),
                session_id,
                event: ServerEvent::AgentSessionArchived { session_id },
            }],
            sessions: None,
            latest_sequence: EventSequence::new(9),
            next_after_sequence: None,
            stream_epoch: Some("node".to_owned()),
        });
        let envelope = ResponseEnvelope::success(RequestId::new(), response.clone());
        let encoded = encode_response(&envelope).unwrap();
        assert_eq!(decode_response(&encoded).unwrap().result, Ok(response));
    }

    #[test]
    fn project_snapshot_request_uses_project_capability_and_round_trips() {
        assert_eq!(CURRENT_PROTOCOL_VERSION, ProtocolVersion::new(11, 21));
        let project_id = ProjectId::new();
        let request = ClientRequest::Project(ProjectRequest::GetProjectSnapshot { project_id });
        assert_eq!(request.required_capability(), Some(Capability::ReadProject));
        let encoded = encode_request(&RequestEnvelope::new(request)).unwrap();
        assert_eq!(
            decode_request(&encoded).unwrap().protocol_version,
            CURRENT_PROTOCOL_VERSION
        );
        assert_eq!(
            decode_request(&encoded).unwrap().request,
            ClientRequest::Project(ProjectRequest::GetProjectSnapshot { project_id })
        );

        let child_session_id = AgentSessionId::new();
        let session_request =
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession {
                session_id: child_session_id,
            });
        assert_eq!(
            session_request.required_capability(),
            Some(Capability::ReadProject)
        );
        assert_eq!(
            decode_request(
                &encode_request(&RequestEnvelope::new(session_request.clone())).unwrap()
            )
            .unwrap()
            .request,
            session_request
        );

        let root_session_id = AgentSessionId::new();
        let snapshot = ProjectSnapshot {
            project_id,
            root_session_id,
            parent_project_id: None,
            agents: vec![ProjectAgentRecord {
                session_id: root_session_id,
                project_id,
                parent_session_id: None,
                depth: 1,
                state: loom_core::AgentSessionState::Idle,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: loom_core::Timestamp::from_unix_millis(1),
            }],
            tasks: vec![],
            worktrees: vec![],
        };
        let response = ServerResponse::Project(ProjectResponse::ProjectSnapshot(snapshot));
        let encoded = encode_response(&ResponseEnvelope::success(
            RequestId::new(),
            response.clone(),
        ))
        .unwrap();
        assert_eq!(decode_response(&encoded).unwrap().result.unwrap(), response);
    }

    #[test]
    fn create_sub_project_requires_session_creation_and_the_parent_owner_role() {
        let parent_session_id = AgentSessionId::new();
        let request = ClientRequest::Project(ProjectRequest::CreateSubProject {
            parent_session_id,
            name: "Branch out".into(),
        });
        // A sub project is a session of its own, so creating one draws on the
        // capability that creates sessions.
        assert_eq!(
            request.required_capability(),
            Some(Capability::CreateAgentSession)
        );
        // It changes the project it branches out of, so it needs the role that
        // may change that project.
        assert_eq!(request.required_session_role(), Some(SessionRole::Owner));
        assert_eq!(
            request.access_target(),
            Some(AccessTarget::Session(parent_session_id))
        );
        assert!(request.is_retryable_mutation());
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(request.clone())).unwrap())
                .unwrap()
                .request,
            request
        );

        let sub_project_id = ProjectId::new();
        let response = ServerResponse::Project(ProjectResponse::SubProjectCreated {
            project_id: sub_project_id,
            session: Box::new(loom_core::AgentSessionSnapshot {
                id: AgentSessionId::from_uuid(*sub_project_id.as_uuid()),
                workspace_id: loom_core::WorkspaceId::new(),
                name: "Branch out".into(),
                goal: None,
                state: loom_core::AgentSessionState::Idle,
                created_at: loom_core::Timestamp::from_unix_millis(1),
                updated_at: loom_core::Timestamp::from_unix_millis(1),
                title_source: loom_core::SessionTitleSource::Auto,
                intended_model: None,
                intended_thinking: None,
            }),
        });
        let encoded = encode_response(&ResponseEnvelope::success(
            RequestId::new(),
            response.clone(),
        ))
        .unwrap();
        assert_eq!(decode_response(&encoded).unwrap().result.unwrap(), response);
    }

    #[test]
    fn child_model_requests_read_the_project_and_change_it_as_owner() {
        let session_id = AgentSessionId::new();
        let get = ClientRequest::Project(ProjectRequest::GetProjectChildModels { session_id });
        assert_eq!(get.required_capability(), Some(Capability::ReadProject));
        assert_eq!(get.required_session_role(), Some(SessionRole::Observer));
        assert_eq!(get.access_target(), Some(AccessTarget::Session(session_id)));
        assert!(!get.is_retryable_mutation());

        let policy = loom_core::ProjectChildModelPolicy {
            default_model_id: Some("deepseek/deepseek-flash".into()),
            by_kind: [("vision".to_owned(), "openai/gpt-6-luna".to_owned())]
                .into_iter()
                .collect(),
        };
        let set = ClientRequest::Project(ProjectRequest::SetProjectChildModels {
            session_id,
            policy: policy.clone(),
        });
        assert_eq!(
            set.required_capability(),
            Some(Capability::ControlAgentSession)
        );
        assert_eq!(set.required_session_role(), Some(SessionRole::Owner));
        assert_eq!(set.access_target(), Some(AccessTarget::Session(session_id)));
        assert!(set.is_retryable_mutation());
        for request in [get, set] {
            assert_eq!(
                decode_request(&encode_request(&RequestEnvelope::new(request.clone())).unwrap())
                    .unwrap()
                    .request,
                request
            );
        }
        let response = ServerResponse::Project(ProjectResponse::ProjectChildModels {
            project_id: ProjectId::new(),
            policy,
        });
        let encoded = encode_response(&ResponseEnvelope::success(
            RequestId::new(),
            response.clone(),
        ))
        .unwrap();
        assert_eq!(decode_response(&encoded).unwrap().result.unwrap(), response);
    }

    #[test]
    fn addressed_project_message_protocol_round_trip() {
        let parent = AgentSessionId::new();
        let project_id = ProjectId::new();
        let draft = AgentMessageDraft {
            project_id,
            task_id: Some(loom_core::TaskId::new()),
            sender_session_id: parent,
            target_session_id: AgentSessionId::new(),
            kind: loom_core::AgentMessageKind::Progress,
            body: "Status update".into(),
        };
        let send_request = ClientRequest::Project(ProjectRequest::SendProjectAgentMessage {
            message: draft.clone(),
        });
        assert_eq!(
            send_request.required_capability(),
            Some(Capability::SendProjectAgentMessage)
        );
        assert!(send_request.is_retryable_mutation());
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(send_request.clone())).unwrap())
                .unwrap()
                .request,
            send_request
        );

        let list_request = ClientRequest::Project(ProjectRequest::ListProjectAgentMessages {
            project_id,
            session_id: parent,
            after_project_sequence: Some(4),
            limit: 20,
        });
        assert_eq!(
            list_request.required_capability(),
            Some(Capability::ReadProjectAgentMessages)
        );
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(list_request.clone())).unwrap())
                .unwrap()
                .request,
            list_request
        );

        let control_request = ClientRequest::Project(ProjectRequest::ControlProjectChild {
            project_id,
            manager_session_id: parent,
            task_id: loom_core::TaskId::new(),
            action: ProjectChildControlAction::Pause,
            onto: None,
        });
        assert_eq!(
            control_request.required_capability(),
            Some(Capability::ControlProjectChild)
        );
        assert!(control_request.is_retryable_mutation());
        assert_eq!(
            decode_request(
                &encode_request(&RequestEnvelope::new(control_request.clone())).unwrap()
            )
            .unwrap()
            .request,
            control_request
        );

        // Abandoning a finished child is the same control request and shares its
        // capability and retryable-mutation classification.
        let abandon_request = ClientRequest::Project(ProjectRequest::ControlProjectChild {
            project_id,
            manager_session_id: parent,
            task_id: loom_core::TaskId::new(),
            action: ProjectChildControlAction::Abandon,
            onto: None,
        });
        assert_eq!(
            abandon_request.required_capability(),
            Some(Capability::ControlProjectChild)
        );
        assert!(abandon_request.is_retryable_mutation());
        assert_eq!(
            decode_request(
                &encode_request(&RequestEnvelope::new(abandon_request.clone())).unwrap()
            )
            .unwrap()
            .request,
            abandon_request
        );

        let rebase_task_id = loom_core::TaskId::new();
        let renew_request = ClientRequest::Project(ProjectRequest::ControlProjectChild {
            project_id,
            manager_session_id: parent,
            task_id: rebase_task_id,
            action: ProjectChildControlAction::Rebase,
            onto: Some("main".to_owned()),
        });
        assert_eq!(
            renew_request.required_capability(),
            Some(Capability::ControlProjectChild)
        );
        assert!(renew_request.is_retryable_mutation());
        let encoded = encode_request(&RequestEnvelope::new(renew_request.clone())).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(json["request"]["data"]["data"]["action"], "rebase");
        assert_eq!(json["request"]["data"]["data"]["onto"], "main");
        assert_eq!(decode_request(&encoded).unwrap().request, renew_request);

        // A peer that predates the action sends no `onto`, which reads as no
        // target instead of failing to decode.
        let mut without_onto = json.clone();
        without_onto["request"]["data"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("onto");
        let decoded: RequestEnvelope = serde_json::from_value(without_onto).unwrap();
        assert_eq!(
            decoded.request,
            ClientRequest::Project(ProjectRequest::ControlProjectChild {
                project_id,
                manager_session_id: parent,
                task_id: rebase_task_id,
                action: ProjectChildControlAction::Rebase,
                onto: None,
            })
        );

        let review_request = ClientRequest::Project(ProjectRequest::GetProjectChildReview {
            project_id,
            manager_session_id: parent,
            task_id: loom_core::TaskId::new(),
        });
        assert_eq!(
            review_request.required_capability(),
            Some(Capability::ReadProjectChildReview)
        );
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(review_request.clone())).unwrap())
                .unwrap()
                .request,
            review_request
        );

        let integrate_request = ClientRequest::Project(ProjectRequest::IntegrateProjectChild {
            project_id,
            manager_session_id: parent,
            task_id: loom_core::TaskId::new(),
            expected_parent_revision: "a1b2c3".into(),
        });
        assert_eq!(
            integrate_request.required_capability(),
            Some(Capability::IntegrateProjectChild)
        );
        assert!(integrate_request.is_retryable_mutation());
        assert_eq!(
            decode_request(
                &encode_request(&RequestEnvelope::new(integrate_request.clone())).unwrap()
            )
            .unwrap()
            .request,
            integrate_request
        );

        let cleanup_request = ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree {
            project_id,
            manager_session_id: parent,
            task_id: loom_core::TaskId::new(),
            disposition: ProjectWorktreeCleanupDisposition::Retain,
        });
        assert_eq!(
            cleanup_request.required_capability(),
            Some(Capability::CleanupProjectChildWorktree)
        );
        assert!(cleanup_request.is_retryable_mutation());
        assert_eq!(
            decode_request(
                &encode_request(&RequestEnvelope::new(cleanup_request.clone())).unwrap()
            )
            .unwrap()
            .request,
            cleanup_request
        );

        let message = AgentMessageRecord {
            message_id: loom_core::AgentMessageId::new(),
            project_id,
            task_id: draft.task_id,
            sender_session_id: draft.sender_session_id,
            target_session_id: draft.target_session_id,
            kind: draft.kind,
            project_sequence: 1,
            accepted_at: loom_core::Timestamp::from_unix_millis(10),
            body: draft.body,
        };
        let event = ServerEventEnvelope {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            sequence: EventSequence::new(1),
            session_id: parent,
            event: ServerEvent::ProjectAgentMessageAccepted {
                message: message.clone(),
            },
        };
        assert_eq!(decode_event(&encode_event(&event).unwrap()).unwrap(), event);
    }

    #[test]
    fn stream_epoch_fields_default_for_sequence_only_peers() {
        let request =
            RequestEnvelope::new(ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: ActivityDetail::Full,
                session_id: Some(AgentSessionId::new()),
                workspace_id: None,
                after_sequence: Some(EventSequence::new(12)),
                stream_epoch: None,
            }));
        let mut encoded = serde_json::to_value(&request).unwrap();
        encoded["request"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("stream_epoch");
        encoded["request"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("workspace_id");
        let decoded: RequestEnvelope = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.request, request.request);

        let response = ResponseEnvelope::success(
            RequestId::new(),
            ServerResponse::Events(EventsResponse::SessionEvents {
                events: Vec::new(),
                stream_epoch: None,
                next_after_sequence: None,
            }),
        );
        let mut encoded = serde_json::to_value(&response).unwrap();
        encoded["result"]["Ok"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("stream_epoch");
        // A peer that predates the bounded batch omits the continuation cursor,
        // which has to read as an unbounded batch rather than as a failure.
        encoded["result"]["Ok"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("next_after_sequence");
        let decoded: ResponseEnvelope = serde_json::from_value(encoded).unwrap();
        assert_eq!(
            decoded.result.unwrap(),
            ServerResponse::Events(EventsResponse::SessionEvents {
                events: Vec::new(),
                stream_epoch: None,
                next_after_sequence: None,
            })
        );
    }

    #[test]
    fn activity_detail_defaults_to_full_and_round_trips_every_level() {
        let session_id = AgentSessionId::new();
        let event_stream = |activity_detail| {
            ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail,
                session_id: Some(session_id),
                workspace_id: None,
                after_sequence: None,
                stream_epoch: None,
            })
        };

        // A request from a client that predates the field reads as `full`, so
        // the backend answers it exactly as it did before.
        let request = event_stream(ActivityDetail::Full);
        let mut encoded = serde_json::to_value(RequestEnvelope::new(request.clone())).unwrap();
        // The request is a tagged enum nested in the envelope, so its payload
        // sits two `data` levels down.
        encoded["request"]["data"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("activity_detail");
        let decoded = decode_request(encoded.to_string().as_bytes()).unwrap();
        assert_eq!(decoded.request, request);

        // Every level round-trips, and encodes as the name a client sends.
        for (detail, name) in [
            (ActivityDetail::Replies, "replies"),
            (ActivityDetail::Activity, "activity"),
            (ActivityDetail::Full, "full"),
        ] {
            let request = event_stream(detail);
            let encoded = encode_request(&RequestEnvelope::new(request.clone())).unwrap();
            let json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(json["request"]["data"]["data"]["activity_detail"], name);
            assert_eq!(decode_request(&encoded).unwrap().request, request);
        }
    }

    #[test]
    fn child_creation_is_not_a_client_protocol_request() {
        let raw_request = serde_json::json!({
            "protocol_version": CURRENT_PROTOCOL_VERSION,
            "request_id": RequestId::new(),
            "request": {
                "type": "create_project_child",
                "data": {}
            }
        });
        assert!(decode_request(raw_request.to_string().as_bytes()).is_err());
    }

    #[test]
    fn setting_a_session_title_source_round_trips_with_its_capability_and_role() {
        let session_id = AgentSessionId::new();
        let request = ClientRequest::Session(SessionRequest::SetAgentSessionTitleSource {
            session_id,
            source: loom_core::SessionTitleSource::Manual,
        });
        assert_eq!(
            request.required_capability(),
            Some(Capability::ControlAgentSession)
        );
        assert_eq!(
            request.required_session_role(),
            Some(loom_core::SessionRole::Owner)
        );
        assert_eq!(
            request.access_target(),
            Some(AccessTarget::Session(session_id))
        );
        assert!(request.is_retryable_mutation());
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(request.clone())).unwrap())
                .unwrap()
                .request,
            request
        );
    }

    #[test]
    fn secret_bearing_provider_requests_are_not_retryable_mutations() {
        // Requests that carry a raw credential must not enter the durable
        // idempotency journal, which persists the full request payload.
        let configure_copilot = ClientRequest::Provider(ProviderRequest::ConfigureGitHubCopilot {
            access_token: "gho_copilot_secret".to_owned(),
        });
        assert!(!configure_copilot.is_retryable_mutation());

        let configure_repository =
            ClientRequest::Provider(ProviderRequest::ConfigureGitHubRepository {
                access_token: "gho_repository_secret".to_owned(),
            });
        assert!(!configure_repository.is_retryable_mutation());

        let configure_api_key = ClientRequest::Provider(ProviderRequest::ConfigureApiKeyProvider {
            provider_id: ProviderId::new("openai"),
            api_key: "sk-secret".to_owned(),
        });
        assert!(!configure_api_key.is_retryable_mutation());

        // A non-secret toggle may remain a retryable mutation.
        let write_access =
            ClientRequest::Provider(ProviderRequest::ConfigureGitHubWriteAccess { enabled: true });
        assert!(write_access.is_retryable_mutation());
    }

    #[test]
    fn workspace_event_snapshot_round_trips() {
        let session_id = AgentSessionId::new();
        let workspace_id = WorkspaceId::new();
        let response = ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
            workspace_id,
            sessions: Vec::new(),
            events: vec![
                WorkspaceFeedEvent::Session(ServerEventEnvelope {
                    protocol_version: CURRENT_PROTOCOL_VERSION,
                    sequence: EventSequence::new(4),
                    session_id,
                    event: ServerEvent::AgentSessionArchived { session_id },
                }),
                WorkspaceFeedEvent::Workspace(WorkspaceEventEnvelope {
                    protocol_version: CURRENT_PROTOCOL_VERSION,
                    sequence: EventSequence::new(5),
                    workspace_id,
                    event: WorkspaceEvent::Renamed {
                        name: "new name".to_owned(),
                    },
                }),
            ],
            oldest_sequence: EventSequence::new(4),
            latest_sequence: EventSequence::new(9),
            stream_epoch: Some("epoch".to_owned()),
        });
        let encoded = serde_json::to_vec(&response).unwrap();
        assert_eq!(
            serde_json::from_slice::<ServerResponse>(&encoded).unwrap(),
            response
        );

        // The incremental feed carries the same additive continuation cursor as
        // a session batch, so a peer that predates it omits the field and has to
        // read it as an unbounded page rather than as a failure.
        let page = ServerResponse::Events(EventsResponse::WorkspaceEvents {
            workspace_id,
            events: vec![WorkspaceFeedEvent::Workspace(WorkspaceEventEnvelope {
                protocol_version: CURRENT_PROTOCOL_VERSION,
                sequence: EventSequence::new(5),
                workspace_id,
                event: WorkspaceEvent::Renamed {
                    name: "new name".to_owned(),
                },
            })],
            stream_epoch: Some("epoch".to_owned()),
            next_after_sequence: Some(EventSequence::new(5)),
        });
        let encoded = serde_json::to_vec(&page).unwrap();
        assert_eq!(
            serde_json::from_slice::<ServerResponse>(&encoded).unwrap(),
            page
        );
        let mut without_cursor = serde_json::to_value(&page).unwrap();
        // Two tagged layers: the `ServerResponse` and the `EventsResponse`
        // inside it, so the feed fields sit at the second `data`.
        let data = without_cursor["data"]["data"].as_object_mut().unwrap();
        data.remove("stream_epoch");
        data.remove("next_after_sequence");
        let decoded: ServerResponse = serde_json::from_value(without_cursor).unwrap();
        assert_eq!(
            decoded,
            ServerResponse::Events(EventsResponse::WorkspaceEvents {
                workspace_id,
                events: vec![WorkspaceFeedEvent::Workspace(WorkspaceEventEnvelope {
                    protocol_version: CURRENT_PROTOCOL_VERSION,
                    sequence: EventSequence::new(5),
                    workspace_id,
                    event: WorkspaceEvent::Renamed {
                        name: "new name".to_owned(),
                    },
                })],
                stream_epoch: None,
                next_after_sequence: None,
            })
        );
    }

    #[test]
    fn transcript_page_and_range_frames_round_trip_with_their_capability() {
        let session_id = AgentSessionId::new();
        let metadata_request =
            ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
                activity_detail: ActivityDetail::Full,
                session_id,
            });
        assert_eq!(
            metadata_request.required_capability(),
            Some(Capability::ReadAgentSession)
        );
        let encoded = encode_request(&RequestEnvelope::new(metadata_request)).unwrap();
        assert_eq!(
            decode_request(&encoded).unwrap().request,
            ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
                activity_detail: ActivityDetail::Full,
                session_id
            })
        );

        let run_id = RunId::new();
        let page_request = ClientRequest::Run(RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: Some(12),
            limit: 32,
        });
        assert_eq!(
            page_request.required_capability(),
            Some(Capability::ReadAgentRunMessages)
        );
        assert_eq!(
            ClientRequest::Run(RunRequest::GetAgentRunMessageContentRange {
                run_id,
                message_ordinal: 12,
                byte_offset: 0,
                length: 1,
            })
            .required_capability(),
            Some(Capability::ReadAgentRunMessages)
        );
        let encoded = encode_request(&RequestEnvelope::new(page_request)).unwrap();
        let decoded = decode_request(&encoded).unwrap();
        assert_eq!(
            decoded.request,
            ClientRequest::Run(RunRequest::GetAgentRunMessagePage {
                run_id,
                before_ordinal: Some(12),
                limit: 32
            })
        );
        let transcript_request = ClientRequest::Run(RunRequest::GetAgentRunTranscriptPage {
            activity_detail: ActivityDetail::Full,
            run_id,
            before_ordinal: Some(12),
            limit: 16,
        });
        assert_eq!(
            transcript_request.required_capability(),
            Some(Capability::ReadAgentRunMessages)
        );
        assert_eq!(
            decode_request(&encode_request(&RequestEnvelope::new(transcript_request)).unwrap())
                .unwrap()
                .request,
            ClientRequest::Run(RunRequest::GetAgentRunTranscriptPage {
                activity_detail: ActivityDetail::Full,
                run_id,
                before_ordinal: Some(12),
                limit: 16,
            })
        );

        let page_response = ResponseEnvelope::success(
            RequestId::new(),
            ServerResponse::Run(RunResponse::AgentRunMessagePage {
                run_id,
                messages: vec![AgentRunMessageHeader {
                    ordinal: 11,
                    timeline_ordinal: 17,
                    role: loom_model::MessageRole::Assistant,
                    content_bytes: 18,
                    name: None,
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    reasoning_content: Some("checked".to_owned()),
                }],
            }),
        );
        assert_eq!(
            decode_response(&encode_response(&page_response).unwrap()).unwrap(),
            page_response
        );

        let transcript_response = ResponseEnvelope::success(
            RequestId::new(),
            ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
                run_id,
                messages: vec![AgentRunTranscriptMessage {
                    ordinal: 11,
                    timeline_ordinal: 17,
                    message: ModelMessage::new(loom_model::MessageRole::Assistant, "answer"),
                    content_truncated: false,
                }],
                next_before: Some(11),
                has_older: true,
            }),
        );
        assert_eq!(
            decode_response(&encode_response(&transcript_response).unwrap()).unwrap(),
            transcript_response
        );

        let response = ResponseEnvelope::success(
            RequestId::new(),
            ServerResponse::Run(RunResponse::AgentRunMessageContentRange {
                run_id,
                message_ordinal: 12,
                byte_offset: 256,
                content: b"bounded transcript".to_vec(),
            }),
        );
        let decoded = decode_response(&encode_response(&response).unwrap()).unwrap();
        assert_eq!(decoded, response);
    }

    #[test]
    fn start_run_and_set_model_optional_model_and_thinking_serde_is_backward_compatible() {
        let session_id = AgentSessionId::new();
        let run_id = RunId::new();

        // 1. Legacy StartSessionAgentRun JSON with explicit model and no thinking field.
        let legacy_start = serde_json::json!({
            "type": "run",
            "data": {
                "type": "start_session_agent_run",
                "data": {
                    "session_id": session_id,
                    "task": "hello",
                    "model": "openai/gpt-5",
                    "system_instructions": null,
                    "repository_instructions": null
                }
            }
        });
        let parsed: ClientRequest = serde_json::from_value(legacy_start).unwrap();
        assert_eq!(
            parsed,
            ClientRequest::Run(RunRequest::StartSessionAgentRun {
                session_id,
                task: "hello".to_owned(),
                model: Some(ModelId::new("openai/gpt-5")),
                thinking: None,
                system_instructions: None,
                repository_instructions: None,
            })
        );

        // 2. New StartSessionAgentRun JSON omitting `model` and supplying `thinking`.
        let omit_model = serde_json::json!({
            "type": "run",
            "data": {
                "type": "start_session_agent_run",
                "data": {
                    "session_id": session_id,
                    "task": "use intended model",
                    "thinking": "high",
                    "system_instructions": null,
                    "repository_instructions": null
                }
            }
        });
        let parsed_omit: ClientRequest = serde_json::from_value(omit_model).unwrap();
        assert_eq!(
            parsed_omit,
            ClientRequest::Run(RunRequest::StartSessionAgentRun {
                session_id,
                task: "use intended model".to_owned(),
                model: None,
                thinking: Some(ThinkingLevel::High),
                system_instructions: None,
                repository_instructions: None,
            })
        );
        let serialized_omit = serde_json::to_value(&parsed_omit).unwrap();
        assert!(serialized_omit["data"]["data"].get("model").is_none());
        assert_eq!(serialized_omit["data"]["data"]["thinking"], "high");

        // 3. StartSessionAgentRunWithOptions round-trips optional model + thinking.
        let with_opts = ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions {
            session_id,
            task: "bounded".to_owned(),
            model: None,
            thinking: Some(ThinkingLevel::Medium),
            system_instructions: None,
            repository_instructions: None,
            limits: SessionLimits::default(),
            context: ContextAssemblyOptions::default(),
        });
        let round_trip: ClientRequest =
            serde_json::from_value(serde_json::to_value(&with_opts).unwrap()).unwrap();
        assert_eq!(round_trip, with_opts);

        // 4. Legacy SetAgentRunModel JSON without thinking still deserializes,
        //    and new SetAgentRunModel with thinking round-trips.
        let legacy_switch = serde_json::json!({
            "type": "run",
            "data": {
                "type": "set_agent_run_model",
                "data": {
                    "run_id": run_id,
                    "model": "openai/gpt-5"
                }
            }
        });
        let parsed_switch: ClientRequest = serde_json::from_value(legacy_switch).unwrap();
        assert_eq!(
            parsed_switch,
            ClientRequest::Run(RunRequest::SetAgentRunModel {
                run_id,
                model: ModelId::new("openai/gpt-5"),
                thinking: None,
            })
        );
        let switch_with_thinking = ClientRequest::Run(RunRequest::SetAgentRunModel {
            run_id,
            model: ModelId::new("openai/gpt-5"),
            thinking: Some(ThinkingLevel::Max),
        });
        let switch_json = serde_json::to_value(&switch_with_thinking).unwrap();
        assert_eq!(switch_json["data"]["data"]["thinking"], "max");
        let parsed_switch_thinking: ClientRequest = serde_json::from_value(switch_json).unwrap();
        assert_eq!(parsed_switch_thinking, switch_with_thinking);

        // 5. Legacy AgentSessionSnapshot without intended_model / intended_thinking
        //    deserializes cleanly with both fields None.
        let legacy_session = serde_json::json!({
            "id": session_id,
            "workspace_id": WorkspaceId::new(),
            "name": "legacy",
            "state": "idle",
            "created_at": 1,
            "updated_at": 1
        });
        let session_snap: AgentSessionSnapshot = serde_json::from_value(legacy_session).unwrap();
        assert_eq!(session_snap.intended_model, None);
        assert_eq!(session_snap.intended_thinking, None);
    }
}
