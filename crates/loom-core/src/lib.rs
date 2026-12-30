mod capability;
mod child_model;
mod collaboration;
mod command_env;
mod context;
mod credential;
mod deep_link;
mod duration;
mod error;
mod filesystem;
mod fleet;
mod id;
mod jev;
mod limits;
mod participant;
#[cfg(not(target_family = "wasm"))]
mod paths;
mod policy;
mod process;
mod project;
mod session;
mod time;
mod title;
mod vcs;
mod version;
mod workspace;

pub use capability::{Capability, CapabilitySet};
pub use child_model::{
    CURRENT_MODEL_ALIAS, ChildModelChoice, ChildModelSource, MAX_CHILD_MODEL_ID_BYTES,
    MAX_CHILD_MODEL_KIND_BYTES, MAX_CHILD_MODEL_KINDS, ProjectChildModelPolicy,
    normalize_child_model_id, normalize_child_model_kind,
};
pub use collaboration::{
    Author, CollaborationEntry, CollaborationEntryKind, MAX_COLLABORATION_TEXT_BYTES, Recipient,
    RunControlAction, RunRevision,
};
#[cfg(unix)]
pub use command_env::BASELINE_PATH_DIRECTORIES;
#[cfg(not(target_family = "wasm"))]
pub use command_env::{
    CHILD_TOOL_OOM_SCORE_ADJ, HARNESS_OOM_SCORE_ADJ, TOOL_MEMORY_MAX_ENV,
    apply_current_oom_score_adj, build_tool_command, parse_memory_limit_bytes,
    prefer_child_oom_kill, tool_memory_limit_bytes,
};
pub use command_env::{baseline_path, child_path};
pub use context::{
    ContextAssemblyOptions, ContextBudget, ContextInspection, ContextItem, ContextItemKind,
    ContextSummary,
};
pub use credential::{ProviderCredentialMetadata, RunCredentialPin, SessionCredentialSelection};
pub use deep_link::{SessionLink, session_parameter};
pub use duration::{parse_force_discard, parse_retention_window};
pub use error::{ErrorCode, LoomError, Result};
pub use filesystem::{
    ArchiveRetentionPolicy, Checkpoint, CheckpointFile, ClonedRepository, ContextFileKind,
    ContextFileReference, DEFAULT_ARCHIVE_RETENTION_MS, DEFAULT_RUN_ADMISSION_TIMEOUT_SECS,
    DEFAULT_SUB_AGENT_RETENTION_MS, GITHUB_REPOSITORY_QUERY_MIN_CHARS, GitHubRepository,
    MAX_PROJECT_AGENT_CONCURRENCY, MAX_RUN_ADMISSION_TIMEOUT_SECS, MIN_PROJECT_AGENT_CONCURRENCY,
    MIN_RUN_ADMISSION_TIMEOUT_SECS, RevertResult, SessionDirectory, SessionFilesystemChange,
    SessionFilesystemFile, SessionFilesystemSnapshot, SessionRepository, SessionSource, UndoResult,
    WorkspaceChangeKind, WorkspaceConfig, WorkspaceControl, WorkspaceEdit, WorkspaceEditResult,
    WorkspaceEntry, WorkspaceEntryKind,
};
pub use fleet::{
    DEVICE_ENROLL_PREFIX, DEVICE_TOKEN_PREFIX, DeviceRecord, DeviceRole,
    FLEET_STATE_SCHEMA_VERSION, FleetDefaults, FleetEnrollmentKind, FleetEnrollmentRecord, FleetId,
    FleetPairingLink, FleetState, SIGNING_DOMAIN_DEFAULTS, SIGNING_DOMAIN_DEVICE,
    SIGNING_DOMAIN_VAULT, SIGNING_DOMAIN_WORKER, SharedProviderConfig, SignedEntry,
    VaultSecretEnvelope, VaultSecretKind, VaultSecretSummary, WORKER_ENROLL_PREFIX,
    WorkerConfigOverrides, WorkerEndpoint, WorkerRecord, WrappedKey, canonical_signing_bytes,
};
pub use id::{
    AccessRequestId, ActivityId, AgentMessageId, AgentSessionId, CheckpointId, CredentialId,
    DeviceId, EventSequence, InteractionId, ParticipantId, ProjectId, ProjectManagerWaitId,
    RepositoryId, RequestId, RunAttemptId, RunId, SecretId, StepId, TaskId, TerminalId, ToolCallId,
    WorkerId, WorkspaceId,
};
pub use jev::{
    DEFAULT_MAX_DECIDE_CALLS_PER_RUN, JevPolicy, JevSettings, ProjectJevPolicy, SessionJevPolicy,
    effective_max_decide_calls,
};
pub use limits::{DeciderUsage, LimitKind, LimitStatus, SessionLimits, UsageSnapshot};
pub use participant::{
    AccessRequestDecision, GitHubSignInStatus, MAX_ACCESS_REQUEST_NOTE_BYTES,
    MAX_PARTICIPANT_DISPLAY_NAME_BYTES, ParticipantIdentity, PresenceStatus, RosterEntry,
    SessionAccessRequest, SessionGrant, SessionRole, github_participant_id,
};
#[cfg(not(target_family = "wasm"))]
pub use paths::{
    bind_key, config_dir, create_private_dir, instance_dir, state_dir, state_root, token_path,
};
pub use policy::{
    ActionKind, ApprovalPolicy, PolicyDecision, PolicyEvaluation, READ_ONLY_COMMANDS_ENV,
    ReadOnlyCommandPolicy,
};
pub use process::{
    TaskArtifact, TaskEvent, TaskEventRecord, TaskEvidenceLink, TaskKind, TaskSnapshot, TaskSpec,
    TaskStatus, TerminalEvent, TerminalEventRecord, TerminalSnapshot, TerminalStatus,
    TerminalStream,
};
pub use project::{
    AgentMessageDraft, AgentMessageKind, AgentMessageRecord, DelegatedTaskRecord,
    DelegatedTaskSpec, DelegatedTaskStatus, MAX_PROJECT_AGENT_DEPTH,
    MAX_PROJECT_CHILD_SCOPE_PATH_BYTES, MAX_PROJECT_CHILD_SCOPE_PATHS,
    MAX_PROJECT_CHILD_SCOPE_REASON_BYTES, ProjectAgentPermissions, ProjectAgentRecord,
    ProjectChildPauseReason, ProjectChildScope, ProjectChildScopeMode, ProjectDetachedSource,
    ProjectManagerWaitRecord, ProjectManagerWaitStatus, ProjectMigrationPreflight,
    ProjectMigrationReattachPlan, ProjectMigrationWarning, ProjectMigrationWarningKind,
    ProjectSnapshot, ProjectWorktreeBaseRefresh, ProjectWorktreeCleanupDisposition,
    ProjectWorktreeIntegration, ProjectWorktreeIntegrationStrategy, ProjectWorktreeLandedBy,
    ProjectWorktreeRebase, ProjectWorktreeRecord, ProjectWorktreeScopeOverride,
    ProjectWorktreeStatus, TaskContextReference, is_remote_repository_source,
    normalize_project_child_scope_path, plan_project_migration_reattachments,
};
pub use session::{
    ANTIGRAVITY_AUTH_GEMINI_API_KEY, ANTIGRAVITY_AUTH_OAUTH_PERSONAL, ANTIGRAVITY_HARNESS_ID,
    AcpCapabilities, AcpModelCatalogEntry, AcpSessionBackend, AgentSessionSnapshot,
    AgentSessionState, MAX_AGENT_SESSION_GOAL_BYTES, McpHttpServerConfig, SessionBackendDescriptor,
    SessionEvent, SessionEventRecord, SessionManagerState, normalize_session_goal,
};
pub use time::Timestamp;
pub use title::{
    MAX_SESSION_TITLE_CHARS, MAX_SESSION_TITLE_WORDS, SessionTitleSource, is_placeholder_title,
    sanitize_title, title_from_goal, titles_diverge,
};
pub use vcs::{
    GitBranch, GitDiff, GitDiffHunk, GitDiffLine, GitDiffLineKind, GitFileStatus,
    GitFileStatusKind, GitLocalState, GitRepositoryStatus, GitRevisionChangeKind, GitRevisionDiff,
    GitRevisionFileDiff, GitRevisionFileStat, GitUnpushedBranch,
};
pub use version::{CURRENT_PROTOCOL_VERSION, ProtocolVersion};
pub use workspace::{WorkspaceManagerState, WorkspaceRecord};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvidenceLink {
    pub label: String,
    pub uri: String,
}
