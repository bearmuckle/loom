use std::collections::BTreeMap;

use crate::{AgentSessionId, CheckpointId, EventSequence, JevSettings, RepositoryId, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceConfig {
    /// Monotonically increasing per-workspace version used to ignore stale
    /// config updates arriving after newer changes.
    #[serde(default)]
    pub revision: u64,
    /// CPU usage above which session-card node indicators begin pulsing.
    #[serde(default = "default_cpu_pulse_threshold_percent")]
    pub cpu_pulse_threshold_percent: u8,
    /// Maximum number of delegated project agents running at once in this
    /// workspace. Queued tasks start as an active child finishes.
    #[serde(default = "default_project_agent_concurrency")]
    pub project_agent_concurrency: u8,
    /// Archive a delegated agent automatically once its task completes and any
    /// code result is integrated. Enabled by default; a workspace can opt out
    /// to keep finished agents out of the archive.
    #[serde(default = "default_auto_archive_completed_agents")]
    pub auto_archive_completed_agents: bool,
    /// Seconds a fresh run may wait for a free concurrency slot before it is
    /// rejected. This is the backpressure bound that keeps an overloaded
    /// worker from queueing runs forever.
    #[serde(default = "default_run_admission_timeout_secs")]
    pub run_admission_timeout_secs: u32,
    /// Choose a project's title automatically from the work its root agent
    /// plans, or from its goal when it never proposes a plan. A manual rename
    /// pins the title and stops automation for that project. Enabled by
    /// default, so an upgraded workspace titles itself.
    #[serde(default = "default_auto_title_projects")]
    pub auto_title_projects: bool,
    /// Jev decision-model switches. Static defaults: whether the decider
    /// credential resolves is applied as a gate when a run resolves these
    /// switches, so the default never has to know about secrets.
    #[serde(default)]
    pub jev: JevSettings,
}

pub const MIN_PROJECT_AGENT_CONCURRENCY: u8 = 1;
pub const MAX_PROJECT_AGENT_CONCURRENCY: u8 = 16;

/// Default time a queued run may wait for a free concurrency slot. Generous
/// because a running agent routinely holds its slot for many minutes; a queued
/// run is not doing work, so the bound only exists to keep an overloaded worker
/// from accepting runs it cannot start.
pub const DEFAULT_RUN_ADMISSION_TIMEOUT_SECS: u32 = 1800;
pub const MIN_RUN_ADMISSION_TIMEOUT_SECS: u32 = 60;
pub const MAX_RUN_ADMISSION_TIMEOUT_SECS: u32 = 7200;

const fn default_project_agent_concurrency() -> u8 {
    4
}

/// Completed delegated agents are archived unless a workspace opts out.
const fn default_auto_archive_completed_agents() -> bool {
    true
}

const fn default_cpu_pulse_threshold_percent() -> u8 {
    5
}

const fn default_run_admission_timeout_secs() -> u32 {
    DEFAULT_RUN_ADMISSION_TIMEOUT_SECS
}

/// Automatic project titles are on unless a workspace turns them off.
const fn default_auto_title_projects() -> bool {
    true
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            revision: 0,
            cpu_pulse_threshold_percent: default_cpu_pulse_threshold_percent(),
            project_agent_concurrency: default_project_agent_concurrency(),
            auto_archive_completed_agents: default_auto_archive_completed_agents(),
            run_admission_timeout_secs: default_run_admission_timeout_secs(),
            auto_title_projects: default_auto_title_projects(),
            jev: JevSettings::default(),
        }
    }
}

/// Active backend archive-retention policy, exposed to clients and replicated
/// as part of [`crate::FleetDefaults`].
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionRepository {
    pub id: RepositoryId,
    pub source: String,
    pub path: String,
    pub revision: Option<String>,
    pub attached_at: Timestamp,
}

/// The first source of one session, as a list of sessions needs it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionSource {
    pub session_id: AgentSessionId,
    /// The first attached repository, else the first mounted folder; `None`
    /// when the session has neither.
    pub source: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionDirectory {
    pub source: String,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GitHubRepository {
    pub full_name: String,
    pub description: Option<String>,
    pub clone_url: String,
    pub private: bool,
    pub default_branch: String,
}

/// Minimum number of characters a GitHub repository search query must contain
/// before the worker fetches the account's repositories. Enforced by both the
/// client and the worker so a short or empty query never triggers an unfiltered
/// listing.
pub const GITHUB_REPOSITORY_QUERY_MIN_CHARS: usize = 2;

/// A GitHub repository that a worker node has already cloned and cached.
///
/// The node keeps a mirror of every repository it has cloned so a later session
/// can start from the existing checkout instead of downloading it again. This
/// is the display projection the source picker offers as "start from existing
/// clone".
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClonedRepository {
    pub full_name: String,
    pub clone_url: String,
    /// Branch checked out when the repository was cached, when known.
    pub branch: Option<String>,
    pub last_used_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceEntry {
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub size: u64,
    pub modified_at: Option<Timestamp>,
    pub revision: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionFilesystemSnapshot {
    pub session_id: AgentSessionId,
    pub root: String,
    pub captured_at: Timestamp,
    pub entries: Vec<WorkspaceEntry>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceChangeKind {
    Created,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionFilesystemChange {
    pub sequence: EventSequence,
    pub session_id: AgentSessionId,
    pub path: String,
    pub kind: WorkspaceChangeKind,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionFilesystemFile {
    pub session_id: AgentSessionId,
    pub path: String,
    pub content: String,
    pub revision: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceEdit {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
    pub expected_revision: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceEditResult {
    pub path: String,
    pub before_revision: String,
    pub after_revision: String,
    pub diff: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceControl {
    Agent,
    User,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Checkpoint {
    pub id: CheckpointId,
    pub session_id: AgentSessionId,
    pub label: String,
    pub created_at: Timestamp,
    pub files: BTreeMap<String, CheckpointFile>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CheckpointFile {
    pub existed: bool,
    pub content: String,
    pub revision: String,
    pub expected_revision: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RevertResult {
    pub checkpoint_id: CheckpointId,
    pub reverted_paths: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UndoResult {
    pub path: String,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextFileKind {
    RepositoryInstructions,
    ContextReference,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextFileReference {
    pub path: String,
    pub kind: ContextFileKind,
    pub content: String,
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_RUN_ADMISSION_TIMEOUT_SECS, WorkspaceConfig};
    use crate::JevSettings;

    #[test]
    fn older_workspace_config_defaults_project_agent_concurrency() {
        let config: WorkspaceConfig = serde_json::from_str(
            r#"{"revision":3,"worker_nodes":[],"cpu_pulse_threshold_percent":15}"#,
        )
        .unwrap();

        assert_eq!(config.revision, 3);
        assert_eq!(config.cpu_pulse_threshold_percent, 15);
        assert_eq!(config.project_agent_concurrency, 4);
        // Auto-archive is opt-out, so an older workspace config gets it too.
        assert!(config.auto_archive_completed_agents);
        assert_eq!(
            config.run_admission_timeout_secs,
            DEFAULT_RUN_ADMISSION_TIMEOUT_SECS
        );
        // A workspace that predates automatic titles gets them, so an upgraded
        // workspace titles new projects without an operator action.
        assert!(config.auto_title_projects);
    }

    #[test]
    fn a_workspace_config_saved_before_the_jev_switches_still_decodes() {
        let config: WorkspaceConfig =
            serde_json::from_str(r#"{"revision":1,"worker_nodes":[],"auto_title_projects":false}"#)
                .unwrap();

        assert!(!config.auto_title_projects);
        assert_eq!(config.jev, JevSettings::default());
    }

    #[test]
    fn a_partial_jev_object_keeps_the_defaults_it_does_not_name() {
        let config: WorkspaceConfig =
            serde_json::from_str(r#"{"jev":{"decide_tool":false}}"#).unwrap();

        assert!(config.jev.enabled);
        // Automatic model selection stays opt-in when a client omits it.
        assert!(!config.jev.auto_model);
        assert!(!config.jev.decide_tool);
        assert_eq!(config.jev.max_decide_calls_per_run, 0);

        let capped: WorkspaceConfig =
            serde_json::from_str(r#"{"jev":{"max_decide_calls_per_run":12}}"#).unwrap();
        assert_eq!(capped.jev.max_decide_calls_per_run, 12);
        assert!(capped.jev.decide_tool);
    }
}
