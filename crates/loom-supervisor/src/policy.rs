//! Versioned supervisor policies scoped per workspace or project.
//!
//! Policies are strictly scoped to a workspace or project (never per session,
//! and never loaded from a repository file in slice 1). All active behaviours
//! start disabled except advisory hung-command watch and usage warnings; when
//! no policy row is stored for a scope, the supervisor driver stays dormant
//! and sends zero requests.

use std::{fmt, str::FromStr};

use loom_core::{LoomError, ProjectId, Result, Timestamp, WorkspaceId};
use serde::{Deserialize, Serialize};

/// Current schema version of [`SupervisorPolicy`].
pub const CURRENT_POLICY_SCHEMA_VERSION: u32 = 1;

/// Maximum UTF-8 bytes allowed for `carry_on_message`.
pub const MAX_CARRY_ON_MESSAGE_BYTES: usize = 2048;

/// Maximum number of extra read-only tool names a policy may allowlist.
pub const MAX_EXTRA_READ_ONLY_TOOLS: usize = 64;

/// Maximum UTF-8 bytes allowed per extra read-only tool name.
pub const MAX_TOOL_NAME_BYTES: usize = 128;

/// Maximum number of extra safe-shell command names a policy may allowlist.
pub const MAX_EXTRA_READ_ONLY_COMMANDS: usize = 64;

/// Maximum UTF-8 bytes allowed per extra safe-shell command name.
pub const MAX_COMMAND_NAME_BYTES: usize = 128;

/// Default delay (seconds) before AFK mode rejects a non-read-only approval.
pub const DEFAULT_AFK_DENY_AFTER_SECS: u64 = 300;

/// Default AFK "carry on" rejection reason.
pub const DEFAULT_CARRY_ON_MESSAGE: &str =
    "User is away; skip this change for now and carry on with read-only work or other tasks.";

/// Default threshold (seconds) before hung-command watch emits an advisory notice.
pub const DEFAULT_HUNG_THRESHOLD_SECS: u64 = 300;

/// Default provider usage percentage at which usage guard emits an advisory warning.
pub const DEFAULT_USAGE_WARN_AT_PCT: u8 = 80;

/// Scope a [`SupervisorPolicy`] applies to.
///
/// Slice 1 deliberately supports only workspace-level and project-level scopes
/// (no per-session scope, no repository config file).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum SupervisorScope {
    Workspace(WorkspaceId),
    Project(ProjectId),
}

impl SupervisorScope {
    pub const fn kind_str(self) -> &'static str {
        match self {
            Self::Workspace(_) => "workspace",
            Self::Project(_) => "project",
        }
    }

    pub const fn id_bytes(self) -> [u8; 16] {
        match self {
            Self::Workspace(id) => *id.as_uuid().as_bytes(),
            Self::Project(id) => *id.as_uuid().as_bytes(),
        }
    }

    pub fn from_parts(kind: &str, bytes: &[u8]) -> Result<Self> {
        let uuid = uuid::Uuid::from_slice(bytes)
            .map_err(|error| LoomError::malformed_payload(format!("invalid scope id: {error}")))?;
        match kind {
            "workspace" => Ok(Self::Workspace(WorkspaceId::from_uuid(uuid))),
            "project" => Ok(Self::Project(ProjectId::from_uuid(uuid))),
            other => Err(LoomError::invalid_request(format!(
                "unknown supervisor scope kind '{other}'"
            ))),
        }
    }
}

impl fmt::Display for SupervisorScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace(id) => write!(formatter, "workspace:{id}"),
            Self::Project(id) => write!(formatter, "project:{id}"),
        }
    }
}

impl FromStr for SupervisorScope {
    type Err = LoomError;

    fn from_str(value: &str) -> Result<Self> {
        let Some((kind, id)) = value.split_once(':') else {
            return Err(LoomError::invalid_request(format!(
                "supervisor scope '{value}' must be 'workspace:<uuid>' or 'project:<uuid>'"
            )));
        };
        match kind {
            "workspace" => WorkspaceId::from_str(id)
                .map(Self::Workspace)
                .map_err(|error| {
                    LoomError::invalid_request(format!("invalid workspace id '{id}': {error}"))
                }),
            "project" => ProjectId::from_str(id).map(Self::Project).map_err(|error| {
                LoomError::invalid_request(format!("invalid project id '{id}': {error}"))
            }),
            _ => Err(LoomError::invalid_request(format!(
                "supervisor scope '{value}' must start with 'workspace:' or 'project:'"
            ))),
        }
    }
}

/// How AFK mode handles a pending agent question.
///
/// Slice 1 is strictly rules-only (no model answers).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStrategy {
    /// Answer deterministically using simple built-in rules (no model call).
    Simplest,
    /// Leave the question pending for the user.
    #[default]
    Escalate,
}

const fn default_true() -> bool {
    true
}

const fn default_schema_version() -> u32 {
    CURRENT_POLICY_SCHEMA_VERSION
}

const fn default_deny_after_secs() -> u64 {
    DEFAULT_AFK_DENY_AFTER_SECS
}

fn default_carry_on_message() -> String {
    DEFAULT_CARRY_ON_MESSAGE.to_owned()
}

const fn default_hung_threshold_secs() -> u64 {
    DEFAULT_HUNG_THRESHOLD_SECS
}

const fn default_warn_at_pct() -> u8 {
    DEFAULT_USAGE_WARN_AT_PCT
}

/// Away / AFK supervision behaviour.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AfkPolicy {
    /// Off by default.
    #[serde(default)]
    pub enabled: bool,
    /// Auto-approve tool calls classified as read-only when AFK is enabled.
    #[serde(default = "default_true")]
    pub read_only_auto_approve: bool,
    /// How pending questions are handled while AFK (rules-only in slice 1).
    #[serde(default)]
    pub question_strategy: QuestionStrategy,
    /// Seconds to wait before rejecting a non-read-only approval while AFK.
    #[serde(default = "default_deny_after_secs")]
    pub deny_after_secs: u64,
    /// Message attached when AFK rejects a non-read-only approval after timeout.
    #[serde(default = "default_carry_on_message")]
    pub carry_on_message: String,
    /// Additional tool names explicitly allowlisted as read-only.
    ///
    /// Never includes `run_command` or shell binaries: `run_command` is always
    /// evaluated strictly through [`loom_core::ReadOnlyCommandPolicy`] and
    /// `extra_read_only_commands`.
    #[serde(default)]
    pub extra_read_only_tools: Vec<String>,
    /// Additional safe-shell program names explicitly allowlisted for
    /// `run_command` under conservative argument rules (help/version flags and
    /// safe operands only). Never widens built-in `ReadOnlyCommandPolicy`
    /// programs such as `git`, and rejects forbidden shells, interpreters,
    /// mutators, and network/write-capable binaries.
    #[serde(default)]
    pub extra_read_only_commands: Vec<String>,
}

impl Default for AfkPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            read_only_auto_approve: true,
            question_strategy: QuestionStrategy::Escalate,
            deny_after_secs: DEFAULT_AFK_DENY_AFTER_SECS,
            carry_on_message: DEFAULT_CARRY_ON_MESSAGE.to_owned(),
            extra_read_only_tools: Vec::new(),
            extra_read_only_commands: Vec::new(),
        }
    }
}

/// Advisory hung-command watch configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HungWatchPolicy {
    /// Enabled by default (advisory only).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Seconds a single tool call may run before a hung notice is emitted once.
    #[serde(default = "default_hung_threshold_secs")]
    pub threshold_secs: u64,
}

impl Default for HungWatchPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_secs: DEFAULT_HUNG_THRESHOLD_SECS,
        }
    }
}

/// Advisory provider usage-guard configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageGuardPolicy {
    /// Enabled by default (advisory only).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Warn once when a provider usage window reaches or exceeds this percentage (1..=100).
    #[serde(default = "default_warn_at_pct")]
    pub warn_at_pct: u8,
}

impl Default for UsageGuardPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            warn_at_pct: DEFAULT_USAGE_WARN_AT_PCT,
        }
    }
}

/// Versioned supervisor policy for one [`SupervisorScope`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPolicy {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub afk: AfkPolicy,
    #[serde(default)]
    pub hung_watch: HungWatchPolicy,
    #[serde(default)]
    pub usage_guard: UsageGuardPolicy,
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_POLICY_SCHEMA_VERSION,
            afk: AfkPolicy::default(),
            hung_watch: HungWatchPolicy::default(),
            usage_guard: UsageGuardPolicy::default(),
        }
    }
}

impl SupervisorPolicy {
    /// Parses a JSON payload, migrating older schema versions forward and
    /// ignoring unknown fields while rejecting unsupported future versions.
    pub fn from_json_str(raw: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|error| {
            LoomError::malformed_payload(format!("invalid supervisor policy JSON: {error}"))
        })?;
        Self::from_json_value(value)
    }

    /// Parses and migrates a [`serde_json::Value`] into the current schema.
    pub fn from_json_value(mut value: serde_json::Value) -> Result<Self> {
        let Some(object) = value.as_object_mut() else {
            return Err(LoomError::malformed_payload(
                "supervisor policy must be a JSON object",
            ));
        };
        let version = match object.get("schema_version") {
            None => 0,
            Some(version) => version.as_u64().ok_or_else(|| {
                LoomError::malformed_payload("supervisor policy schema_version must be an integer")
            })?,
        };
        if version > u64::from(CURRENT_POLICY_SCHEMA_VERSION) {
            return Err(LoomError::unsupported_protocol(format!(
                "supervisor policy schema_version {version} is newer than supported version \
                 {CURRENT_POLICY_SCHEMA_VERSION}"
            )));
        }
        // Migrate v0 (unversioned) payloads forward to v1.
        if version == 0 {
            object.insert(
                "schema_version".to_owned(),
                serde_json::Value::from(CURRENT_POLICY_SCHEMA_VERSION),
            );
        }
        let policy: Self = serde_json::from_value(value).map_err(|error| {
            LoomError::malformed_payload(format!("invalid supervisor policy payload: {error}"))
        })?;
        policy.validate()?;
        Ok(policy)
    }

    /// Validates all thresholds and allowlist entries before persisting or running.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version == 0 || self.schema_version > CURRENT_POLICY_SCHEMA_VERSION {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy schema_version must be between 1 and \
                 {CURRENT_POLICY_SCHEMA_VERSION}, got {}",
                self.schema_version
            )));
        }
        let carry_on = self.afk.carry_on_message.trim();
        if carry_on.is_empty() || carry_on.len() > MAX_CARRY_ON_MESSAGE_BYTES {
            return Err(LoomError::invalid_request(format!(
                "afk.carry_on_message must be 1 to {MAX_CARRY_ON_MESSAGE_BYTES} bytes"
            )));
        }
        if self.afk.extra_read_only_tools.len() > MAX_EXTRA_READ_ONLY_TOOLS {
            return Err(LoomError::invalid_request(format!(
                "afk.extra_read_only_tools may contain at most {MAX_EXTRA_READ_ONLY_TOOLS} entries"
            )));
        }
        for tool in &self.afk.extra_read_only_tools {
            validate_extra_read_only_tool(tool)?;
        }
        if self.afk.extra_read_only_commands.len() > MAX_EXTRA_READ_ONLY_COMMANDS {
            return Err(LoomError::invalid_request(format!(
                "afk.extra_read_only_commands may contain at most {MAX_EXTRA_READ_ONLY_COMMANDS} \
                 entries"
            )));
        }
        for command in &self.afk.extra_read_only_commands {
            validate_extra_read_only_command(command)?;
        }
        if self.hung_watch.threshold_secs == 0 {
            return Err(LoomError::invalid_request(
                "hung_watch.threshold_secs must be at least 1",
            ));
        }
        if self.usage_guard.warn_at_pct == 0 || self.usage_guard.warn_at_pct > 100 {
            return Err(LoomError::invalid_request(
                "usage_guard.warn_at_pct must be between 1 and 100",
            ));
        }
        Ok(())
    }

    /// Returns a normalized copy with trimmed strings and deduplicated tool and
    /// command names.
    pub fn normalized(&self) -> Result<Self> {
        self.validate()?;
        let mut normalized = self.clone();
        normalized.schema_version = CURRENT_POLICY_SCHEMA_VERSION;
        normalized.afk.carry_on_message = normalized.afk.carry_on_message.trim().to_owned();
        let mut seen_tools = std::collections::BTreeSet::new();
        normalized.afk.extra_read_only_tools = normalized
            .afk
            .extra_read_only_tools
            .iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| seen_tools.insert(name.clone()))
            .collect();
        let mut seen_commands = std::collections::BTreeSet::new();
        normalized.afk.extra_read_only_commands = normalized
            .afk
            .extra_read_only_commands
            .iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| seen_commands.insert(name.clone()))
            .collect();
        Ok(normalized)
    }

    /// Adds `tool` to `afk.extra_read_only_tools` after validation and
    /// normalization. Adding an existing entry is idempotent.
    pub fn allow_extra_read_only_tool(&mut self, tool: &str) -> Result<()> {
        let trimmed = validate_extra_read_only_tool(tool)?;
        let mut next = self.normalized()?;
        if !next
            .afk
            .extra_read_only_tools
            .iter()
            .any(|existing| existing == trimmed)
        {
            if next.afk.extra_read_only_tools.len() >= MAX_EXTRA_READ_ONLY_TOOLS {
                return Err(LoomError::invalid_request(format!(
                    "afk.extra_read_only_tools may contain at most {MAX_EXTRA_READ_ONLY_TOOLS} \
                     entries"
                )));
            }
            next.afk.extra_read_only_tools.push(trimmed.to_owned());
        }
        *self = next.normalized()?;
        Ok(())
    }

    /// Removes `tool` from `afk.extra_read_only_tools`. Removing an absent name
    /// is idempotent success.
    pub fn remove_extra_read_only_tool(&mut self, tool: &str) -> Result<()> {
        if tool.chars().any(char::is_control) {
            return Err(LoomError::invalid_request(format!(
                "invalid extra read-only tool name '{tool}'"
            )));
        }
        let trimmed = tool.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_TOOL_NAME_BYTES {
            return Err(LoomError::invalid_request(format!(
                "invalid extra read-only tool name '{tool}'"
            )));
        }
        let mut next = self.normalized()?;
        next.afk
            .extra_read_only_tools
            .retain(|existing| existing != trimmed);
        *self = next;
        Ok(())
    }

    /// Adds `command` to `afk.extra_read_only_commands` after validation and
    /// normalization. Adding an existing entry is idempotent.
    pub fn allow_extra_read_only_command(&mut self, command: &str) -> Result<()> {
        let trimmed = validate_extra_read_only_command(command)?;
        let mut next = self.normalized()?;
        if !next
            .afk
            .extra_read_only_commands
            .iter()
            .any(|existing| existing == trimmed)
        {
            if next.afk.extra_read_only_commands.len() >= MAX_EXTRA_READ_ONLY_COMMANDS {
                return Err(LoomError::invalid_request(format!(
                    "afk.extra_read_only_commands may contain at most \
                     {MAX_EXTRA_READ_ONLY_COMMANDS} entries"
                )));
            }
            next.afk.extra_read_only_commands.push(trimmed.to_owned());
        }
        *self = next.normalized()?;
        Ok(())
    }

    /// Removes `command` from `afk.extra_read_only_commands`. Removing an absent
    /// name is idempotent success.
    pub fn remove_extra_read_only_command(&mut self, command: &str) -> Result<()> {
        if command.chars().any(char::is_control) {
            return Err(LoomError::invalid_request(format!(
                "invalid extra read-only command name '{command}'"
            )));
        }
        let trimmed = command.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_COMMAND_NAME_BYTES {
            return Err(LoomError::invalid_request(format!(
                "invalid extra read-only command name '{command}'"
            )));
        }
        let mut next = self.normalized()?;
        next.afk
            .extra_read_only_commands
            .retain(|existing| existing != trimmed);
        *self = next;
        Ok(())
    }
}

/// Validates a single `afk.extra_read_only_tools` entry and returns its trimmed
/// name.
pub fn validate_extra_read_only_tool(tool: &str) -> Result<&str> {
    if tool.chars().any(char::is_control) {
        return Err(LoomError::invalid_request(format!(
            "invalid extra read-only tool name '{tool}'"
        )));
    }
    let trimmed = tool.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TOOL_NAME_BYTES {
        return Err(LoomError::invalid_request(format!(
            "invalid extra read-only tool name '{tool}'"
        )));
    }
    if crate::classify::is_forbidden_blanket_read_only_tool(trimmed) {
        return Err(LoomError::invalid_request(format!(
            "tool '{trimmed}' cannot be added to extra_read_only_tools; shell commands and \
             mutating tools are never blanket-allowlisted"
        )));
    }
    Ok(trimmed)
}

/// Validates a single `afk.extra_read_only_commands` entry and returns its
/// trimmed bare program name.
pub fn validate_extra_read_only_command(command: &str) -> Result<&str> {
    if command.chars().any(char::is_control) {
        return Err(LoomError::invalid_request(format!(
            "invalid extra read-only command name '{command}'; must be a bare program name \
             matching [A-Za-z0-9][A-Za-z0-9._+-]*"
        )));
    }
    let trimmed = command.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_COMMAND_NAME_BYTES
        || !crate::classify::is_valid_extra_command_name(trimmed)
    {
        return Err(LoomError::invalid_request(format!(
            "invalid extra read-only command name '{command}'; must be a bare program name \
             matching [A-Za-z0-9][A-Za-z0-9._+-]*"
        )));
    }
    if crate::classify::is_forbidden_extra_command(trimmed) {
        return Err(LoomError::invalid_request(format!(
            "command '{trimmed}' cannot be added to extra_read_only_commands; it is on the \
             forbidden list"
        )));
    }
    if loom_core::ReadOnlyCommandPolicy::is_builtin_program(trimmed) {
        return Err(LoomError::invalid_request(format!(
            "command '{trimmed}' cannot be added to extra_read_only_commands; it is already \
             evaluated by the built-in read-only command allowlist"
        )));
    }
    Ok(trimmed)
}

/// A persisted supervisor policy row paired with its optimistic concurrency version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredSupervisorPolicy {
    pub scope: SupervisorScope,
    pub version: u64,
    pub policy: SupervisorPolicy,
    pub updated_at: Timestamp,
}
