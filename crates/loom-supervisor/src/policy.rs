//! Versioned supervisor policies scoped per workspace or project.
//!
//! Policies are strictly scoped to a workspace or project (never per session,
//! and never loaded from a repository file in slice 1). All active behaviours
//! start disabled except advisory hung-command watch and usage warnings; when
//! no policy row is stored for a scope, the supervisor driver stays dormant
//! and sends zero requests.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use loom_core::{
    CURRENT_MODEL_ALIAS, LoomError, MAX_CHILD_MODEL_ID_BYTES, MAX_CHILD_MODEL_KINDS, ProjectId,
    Result, SupervisorPresetId, Timestamp, WorkspaceId, normalize_child_model_kind,
};
use serde::{Deserialize, Serialize};

/// Current schema version of [`SupervisorPolicy`].
pub const CURRENT_POLICY_SCHEMA_VERSION: u32 = 1;

/// Maximum UTF-8 bytes allowed for supervisor behavior `instructions`.
pub const MAX_INSTRUCTIONS_BYTES: usize = 16 * 1024;

/// Maximum UTF-8 bytes allowed for a global [`SupervisorPreset`] name.
pub const MAX_PRESET_NAME_BYTES: usize = 128;

/// Canonical UUID string of the built-in editable "Engineering lead" preset.
pub const ENGINEERING_LEAD_PRESET_ID_STR: &str = "01900000-0000-4000-8000-000000000001";

/// Stable well-known ID of the built-in editable "Engineering lead" preset.
pub const ENGINEERING_LEAD_PRESET_ID: SupervisorPresetId =
    SupervisorPresetId::from_uuid(uuid::Uuid::from_bytes([
        0x01, 0x90, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01,
    ]));

/// Display name of the seeded built-in preset.
pub const ENGINEERING_LEAD_PRESET_NAME: &str = "Engineering lead";

/// Default editable behavior instructions for the built-in "Engineering lead" preset.
pub const ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS: &str = "Act as an engineering lead overseeing active work:\n\
- Break work into focused slices and track dependencies across sub-projects and runs.\n\
- Watch for CI failures, stalls, or hung tool calls and report status clearly in bot mode.\n\
- Never merge branches or archive sessions without explicit user confirmation; propose reviews and archives rather than executing them.\n\
- Never claim you can bypass allowlists or approve tool calls outside the effective policy rules floor.\n\
- When answering an AFK design question, recommend one concrete, reversible option with a short rationale.";

/// Maximum number of distinct free-text task kinds a supervisor policy may
/// configure in `model_preferences` (consistent with [`MAX_CHILD_MODEL_KINDS`]).
pub const MAX_MODEL_PREFERENCE_KINDS: usize = MAX_CHILD_MODEL_KINDS;

/// Maximum number of ordered fallback models allowed per model-preference entry.
pub const MAX_MODEL_PREFERENCE_FALLBACKS: usize = 8;

/// Special free-text kind key in `model_preferences` consulted when no specific
/// task kind is known or mapped.
pub const DEFAULT_MODEL_PREFERENCE_KIND: &str = "default";

/// Reserved prefix used by `loom_model::ModelId::for_provider`.
const MODEL_ID_V1_PREFIX: &str = "loom:model:v1:";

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

pub use loom_core::ThinkingLevel;

/// Configured model preference for one free-text task kind (e.g. `plan`,
/// `build`, `review`, `cheap`, or `default`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelPreference {
    /// Preferred provider-qualified model ID, normalized to the canonical
    /// `loom:model:v1:["<provider>","<model>"]` form used by `SetAgentRunModel`
    /// and the UI live catalog.
    pub model: String,
    /// Optional thinking level (`off`, `low`, `medium`, `high`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
    /// Ordered fallback provider-qualified model IDs tried if `model` is
    /// unavailable on the worker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<String>,
}

impl ModelPreference {
    /// Yields the preferred model followed by each configured fallback in order.
    pub fn candidate_models(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.model.as_str()).chain(self.fallbacks.iter().map(String::as_str))
    }

    /// Validates and normalizes `model` and `fallbacks` into canonical
    /// `loom:model:v1:` form, deduplicating fallbacks while preserving order.
    pub fn normalized(&self) -> Result<Self> {
        let model = normalize_preference_model_id(&self.model)?;
        if self.fallbacks.len() > MAX_MODEL_PREFERENCE_FALLBACKS {
            return Err(LoomError::invalid_request(format!(
                "model preference may specify at most {MAX_MODEL_PREFERENCE_FALLBACKS} fallbacks"
            )));
        }
        let mut seen = BTreeSet::new();
        seen.insert(model.clone());
        let mut fallbacks = Vec::with_capacity(self.fallbacks.len());
        for raw in &self.fallbacks {
            let normalized = normalize_preference_model_id(raw)?;
            if seen.insert(normalized.clone()) {
                fallbacks.push(normalized);
            }
        }
        Ok(Self {
            model,
            thinking: self.thinking,
            fallbacks,
        })
    }
}

/// Versioned supervisor policy for one [`SupervisorScope`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPolicy {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Optional supervisor behavior/instruction text fed into bot-mode chat,
    /// AFK question drafting, and engineering-lead prompts. Never widens the
    /// deterministic allowlist/approval rules floor.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    #[serde(default)]
    pub afk: AfkPolicy,
    #[serde(default)]
    pub hung_watch: HungWatchPolicy,
    #[serde(default)]
    pub usage_guard: UsageGuardPolicy,
    /// Free-text task kind (e.g. `plan`, `build`, `review`, `cheap`, or
    /// `default`) mapped to preferred model, optional thinking level, and
    /// ordered fallbacks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_preferences: BTreeMap<String, ModelPreference>,
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_POLICY_SCHEMA_VERSION,
            instructions: String::new(),
            afk: AfkPolicy::default(),
            hung_watch: HungWatchPolicy::default(),
            usage_guard: UsageGuardPolicy::default(),
            model_preferences: BTreeMap::new(),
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
        validate_instructions(&self.instructions)?;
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
        if self.model_preferences.len() > MAX_MODEL_PREFERENCE_KINDS {
            return Err(LoomError::invalid_request(format!(
                "model_preferences may contain at most {MAX_MODEL_PREFERENCE_KINDS} kinds"
            )));
        }
        for (kind, preference) in &self.model_preferences {
            normalize_child_model_kind(kind)?;
            preference.normalized()?;
        }
        Ok(())
    }

    /// Returns a normalized copy with trimmed strings, lower-cased and
    /// deduplicated model-preference kinds, canonical model IDs, and
    /// deduplicated tool and command names.
    pub fn normalized(&self) -> Result<Self> {
        self.validate()?;
        let mut normalized = self.clone();
        normalized.schema_version = CURRENT_POLICY_SCHEMA_VERSION;
        normalized.instructions = normalized.instructions.trim().to_owned();
        normalized.afk.carry_on_message = normalized.afk.carry_on_message.trim().to_owned();
        let mut seen_tools = BTreeSet::new();
        normalized.afk.extra_read_only_tools = normalized
            .afk
            .extra_read_only_tools
            .iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| seen_tools.insert(name.clone()))
            .collect();
        let mut seen_commands = BTreeSet::new();
        normalized.afk.extra_read_only_commands = normalized
            .afk
            .extra_read_only_commands
            .iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| seen_commands.insert(name.clone()))
            .collect();
        let mut normalized_prefs = BTreeMap::new();
        for (kind, preference) in &self.model_preferences {
            let key = normalize_child_model_kind(kind)?;
            let pref = preference.normalized()?;
            normalized_prefs.insert(key, pref);
        }
        if normalized_prefs.len() > MAX_MODEL_PREFERENCE_KINDS {
            return Err(LoomError::invalid_request(format!(
                "model_preferences may contain at most {MAX_MODEL_PREFERENCE_KINDS} kinds"
            )));
        }
        normalized.model_preferences = normalized_prefs;
        Ok(normalized)
    }

    /// Resolves the configured [`ModelPreference`] for `kind`, checking the
    /// normalized `kind` first and falling back to the `"default"` entry when
    /// `kind` is `None` or unmapped.
    pub fn resolve_model_preference(&self, kind: Option<&str>) -> Option<(&str, &ModelPreference)> {
        if let Some(normalized_kind) = kind.and_then(|raw| normalize_child_model_kind(raw).ok())
            && let Some((key, pref)) = self.model_preferences.get_key_value(&normalized_kind)
        {
            return Some((key.as_str(), pref));
        }
        self.model_preferences
            .get_key_value(DEFAULT_MODEL_PREFERENCE_KIND)
            .map(|(key, pref)| (key.as_str(), pref))
    }

    /// Sets or replaces the model preference for `kind` without disturbing any
    /// other kind or policy field.
    pub fn set_model_preference(&mut self, kind: &str, preference: ModelPreference) -> Result<()> {
        let normalized_kind = normalize_child_model_kind(kind)?;
        let normalized_pref = preference.normalized()?;
        let mut next = self.normalized()?;
        if !next.model_preferences.contains_key(&normalized_kind)
            && next.model_preferences.len() >= MAX_MODEL_PREFERENCE_KINDS
        {
            return Err(LoomError::invalid_request(format!(
                "model_preferences may contain at most {MAX_MODEL_PREFERENCE_KINDS} kinds"
            )));
        }
        next.model_preferences
            .insert(normalized_kind, normalized_pref);
        *self = next.normalized()?;
        Ok(())
    }

    /// Removes the model preference for `kind`. Unsetting an absent kind is
    /// idempotent success.
    pub fn unset_model_preference(&mut self, kind: &str) -> Result<()> {
        let normalized_kind = normalize_child_model_kind(kind)?;
        let mut next = self.normalized()?;
        next.model_preferences.remove(&normalized_kind);
        *self = next;
        Ok(())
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

/// Decodes either a `loom:model:v1:["<provider>","<model>"]` encoded ID or a
/// `provider/model` string into `(provider, model)`.
pub fn decode_preference_model_id(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if let Some(encoded) = trimmed.strip_prefix(MODEL_ID_V1_PREFIX) {
        let (provider, model): (String, String) = serde_json::from_str(encoded).ok()?;
        let provider = provider.trim();
        let model = model.trim();
        if provider.is_empty() || model.is_empty() {
            return None;
        }
        return Some((provider.to_owned(), model.to_owned()));
    }
    let (provider, model) = trimmed.split_once('/')?;
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some((provider.to_owned(), model.to_owned()))
}

/// Formats a canonical `loom:model:v1:...` (or `provider/model`) preference ID
/// as human-readable `provider/model` text for CLI and UI display.
pub fn format_preference_model_id(raw: &str) -> String {
    match decode_preference_model_id(raw) {
        Some((provider, model)) => format!("{provider}/{model}"),
        None => raw.trim().to_owned(),
    }
}

/// Validates and normalizes a stored model-preference ID into the canonical
/// `loom:model:v1:["<provider>","<model>"]` encoding compatible with
/// `ModelId::for_provider`, `SetAgentRunModel`, and the UI live catalog.
///
/// Accepts either `provider/model` or an already-encoded `loom:model:v1:` ID.
/// Rejects empty IDs, control characters, the `current` alias, malformed v1
/// encodings, and bare model names without a provider prefix.
pub fn normalize_preference_model_id(raw: &str) -> Result<String> {
    if raw.chars().any(char::is_control) {
        return Err(LoomError::invalid_request(
            "model preference ID must not contain control characters",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CHILD_MODEL_ID_BYTES {
        return Err(LoomError::invalid_request(format!(
            "model preference ID must contain 1 to {MAX_CHILD_MODEL_ID_BYTES} bytes"
        )));
    }
    if trimmed.eq_ignore_ascii_case(CURRENT_MODEL_ALIAS) {
        return Err(LoomError::invalid_request(
            "model preference ID 'current' is not allowed; specify a concrete '<provider>/<model>'",
        ));
    }
    let (provider, model) = if let Some(encoded) = trimmed.strip_prefix(MODEL_ID_V1_PREFIX) {
        let (provider, model): (String, String) = serde_json::from_str(encoded).map_err(|_| {
            LoomError::invalid_request(format!(
                "invalid encoded model preference ID '{trimmed}'; expected \
                 'loom:model:v1:[\"<provider>\",\"<model>\"]' or '<provider>/<model>'"
            ))
        })?;
        (provider, model)
    } else if let Some((provider, model)) = trimmed.split_once('/') {
        (provider.to_owned(), model.to_owned())
    } else {
        return Err(LoomError::invalid_request(format!(
            "model preference '{trimmed}' must be formatted as '<provider>/<model>' or \
             'loom:model:v1:[\"<provider>\",\"<model>\"]'"
        )));
    };
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty()
        || model.is_empty()
        || provider
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/')
        || model.chars().any(char::is_control)
    {
        return Err(LoomError::invalid_request(format!(
            "invalid model preference '{trimmed}'; both provider and model must be non-empty"
        )));
    }
    if model.eq_ignore_ascii_case(CURRENT_MODEL_ALIAS) {
        return Err(LoomError::invalid_request(
            "model preference ID 'current' is not allowed; specify a concrete '<provider>/<model>'",
        ));
    }
    let pair = serde_json::to_string(&(provider, model)).map_err(|error| {
        LoomError::invalid_request(format!("failed to encode model preference ID: {error}"))
    })?;
    let canonical = format!("{MODEL_ID_V1_PREFIX}{pair}");
    if canonical.len() > MAX_CHILD_MODEL_ID_BYTES {
        return Err(LoomError::invalid_request(format!(
            "encoded model preference ID exceeds {MAX_CHILD_MODEL_ID_BYTES} bytes"
        )));
    }
    Ok(canonical)
}

/// Validates supervisor behavior `instructions` and returns the trimmed slice.
pub fn validate_instructions(instructions: &str) -> Result<&str> {
    if instructions
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(LoomError::invalid_request(
            "supervisor instructions must not contain control characters",
        ));
    }
    let trimmed = instructions.trim();
    if trimmed.len() > MAX_INSTRUCTIONS_BYTES {
        return Err(LoomError::invalid_request(format!(
            "supervisor instructions may contain at most {MAX_INSTRUCTIONS_BYTES} bytes"
        )));
    }
    Ok(trimmed)
}

/// Validates a global preset display name and returns its trimmed slice.
pub fn validate_preset_name(name: &str) -> Result<&str> {
    if name.chars().any(char::is_control) {
        return Err(LoomError::invalid_request(
            "supervisor preset name must not contain control characters",
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PRESET_NAME_BYTES {
        return Err(LoomError::invalid_request(format!(
            "supervisor preset name must be 1 to {MAX_PRESET_NAME_BYTES} bytes"
        )));
    }
    Ok(trimmed)
}

/// Global supervisor preset bundle (behavior instructions + full policy settings).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPreset {
    pub id: SupervisorPresetId,
    pub name: String,
    #[serde(default)]
    pub builtin: bool,
    pub version: u64,
    pub bundle: SupervisorPolicy,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl SupervisorPreset {
    pub fn normalized(&self) -> Result<Self> {
        let name = validate_preset_name(&self.name)?.to_owned();
        let bundle = self.bundle.normalized()?;
        Ok(Self {
            id: self.id,
            name,
            builtin: self.builtin,
            version: self.version,
            bundle,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// Returns the seeded built-in "Engineering lead" preset with conservative
/// defaults (AFK off, hung watch and usage guard on, empty extra allowlists,
/// empty model preferences).
pub fn default_engineering_lead_preset(now: Timestamp) -> SupervisorPreset {
    let bundle = SupervisorPolicy {
        instructions: ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS.to_owned(),
        ..Default::default()
    };
    SupervisorPreset {
        id: ENGINEERING_LEAD_PRESET_ID,
        name: ENGINEERING_LEAD_PRESET_NAME.to_owned(),
        builtin: true,
        version: 1,
        bundle,
        created_at: now,
        updated_at: now,
    }
}

/// Override operation for one key in `model_preferences`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", content = "preference", rename_all = "snake_case")]
pub enum ModelPreferenceOverride {
    Set(ModelPreference),
    Remove,
}

/// Sparse field-level overrides for [`AfkPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AfkPolicyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_auto_approve: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_strategy: Option<QuestionStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_after_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_on_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_read_only_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_read_only_commands: Option<Vec<String>>,
}

impl AfkPolicyOverrides {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.read_only_auto_approve.is_none()
            && self.question_strategy.is_none()
            && self.deny_after_secs.is_none()
            && self.carry_on_message.is_none()
            && self.extra_read_only_tools.is_none()
            && self.extra_read_only_commands.is_none()
    }
}

/// Sparse field-level overrides for [`HungWatchPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct HungWatchPolicyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_secs: Option<u64>,
}

impl HungWatchPolicyOverrides {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.threshold_secs.is_none()
    }
}

/// Sparse field-level overrides for [`UsageGuardPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageGuardPolicyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_at_pct: Option<u8>,
}

impl UsageGuardPolicyOverrides {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.warn_at_pct.is_none()
    }
}

/// Field-level override descriptor for clearing or resetting a specific knob.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "field", content = "key", rename_all = "snake_case")]
pub enum SupervisorPolicyField {
    Instructions,
    AfkEnabled,
    AfkReadOnlyAutoApprove,
    AfkQuestionStrategy,
    AfkDenyAfterSecs,
    AfkCarryOnMessage,
    AfkExtraReadOnlyTools,
    AfkExtraReadOnlyCommands,
    HungWatchEnabled,
    HungWatchThresholdSecs,
    UsageGuardEnabled,
    UsageGuardWarnAtPct,
    ModelPreference(Option<String>),
}

impl fmt::Display for SupervisorPolicyField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Instructions => f.write_str("instructions"),
            Self::AfkEnabled => f.write_str("afk.enabled"),
            Self::AfkReadOnlyAutoApprove => f.write_str("afk.read_only_auto_approve"),
            Self::AfkQuestionStrategy => f.write_str("afk.question_strategy"),
            Self::AfkDenyAfterSecs => f.write_str("afk.deny_after_secs"),
            Self::AfkCarryOnMessage => f.write_str("afk.carry_on_message"),
            Self::AfkExtraReadOnlyTools => f.write_str("afk.extra_read_only_tools"),
            Self::AfkExtraReadOnlyCommands => f.write_str("afk.extra_read_only_commands"),
            Self::HungWatchEnabled => f.write_str("hung_watch.enabled"),
            Self::HungWatchThresholdSecs => f.write_str("hung_watch.threshold_secs"),
            Self::UsageGuardEnabled => f.write_str("usage_guard.enabled"),
            Self::UsageGuardWarnAtPct => f.write_str("usage_guard.warn_at_pct"),
            Self::ModelPreference(None) => f.write_str("model_preferences"),
            Self::ModelPreference(Some(kind)) => write!(f, "model_preferences.{kind}"),
        }
    }
}

impl FromStr for SupervisorPolicyField {
    type Err = LoomError;

    fn from_str(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        match trimmed {
            "instructions" => Ok(Self::Instructions),
            "afk.enabled" => Ok(Self::AfkEnabled),
            "afk.read_only_auto_approve" => Ok(Self::AfkReadOnlyAutoApprove),
            "afk.question_strategy" => Ok(Self::AfkQuestionStrategy),
            "afk.deny_after_secs" => Ok(Self::AfkDenyAfterSecs),
            "afk.carry_on_message" => Ok(Self::AfkCarryOnMessage),
            "afk.extra_read_only_tools" => Ok(Self::AfkExtraReadOnlyTools),
            "afk.extra_read_only_commands" => Ok(Self::AfkExtraReadOnlyCommands),
            "hung_watch.enabled" => Ok(Self::HungWatchEnabled),
            "hung_watch.threshold_secs" => Ok(Self::HungWatchThresholdSecs),
            "usage_guard.enabled" => Ok(Self::UsageGuardEnabled),
            "usage_guard.warn_at_pct" => Ok(Self::UsageGuardWarnAtPct),
            "model_preferences" => Ok(Self::ModelPreference(None)),
            other => {
                if let Some(kind) = other.strip_prefix("model_preferences.") {
                    let normalized = normalize_child_model_kind(kind)?;
                    Ok(Self::ModelPreference(Some(normalized)))
                } else {
                    Err(LoomError::invalid_request(format!(
                        "unknown supervisor policy field '{other}'"
                    )))
                }
            }
        }
    }
}

/// Sparse, field-level overrides layered over an applied [`SupervisorPreset`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPolicyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "AfkPolicyOverrides::is_empty")]
    pub afk: AfkPolicyOverrides,
    #[serde(default, skip_serializing_if = "HungWatchPolicyOverrides::is_empty")]
    pub hung_watch: HungWatchPolicyOverrides,
    #[serde(default, skip_serializing_if = "UsageGuardPolicyOverrides::is_empty")]
    pub usage_guard: UsageGuardPolicyOverrides,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_preferences: BTreeMap<String, ModelPreferenceOverride>,
}

impl SupervisorPolicyOverrides {
    pub fn is_empty(&self) -> bool {
        self.instructions.is_none()
            && self.afk.is_empty()
            && self.hung_watch.is_empty()
            && self.usage_guard.is_empty()
            && self.model_preferences.is_empty()
    }

    pub fn normalized(&self) -> Result<Self> {
        let mut out = self.clone();
        if let Some(ref instructions) = out.instructions {
            out.instructions = Some(validate_instructions(instructions)?.to_owned());
        }
        if let Some(ref carry_on) = out.afk.carry_on_message {
            let trimmed = carry_on.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_CARRY_ON_MESSAGE_BYTES {
                return Err(LoomError::invalid_request(format!(
                    "afk.carry_on_message must be 1 to {MAX_CARRY_ON_MESSAGE_BYTES} bytes"
                )));
            }
            out.afk.carry_on_message = Some(trimmed.to_owned());
        }
        if let Some(ref tools) = out.afk.extra_read_only_tools {
            if tools.len() > MAX_EXTRA_READ_ONLY_TOOLS {
                return Err(LoomError::invalid_request(format!(
                    "afk.extra_read_only_tools may contain at most {MAX_EXTRA_READ_ONLY_TOOLS} \
                     entries"
                )));
            }
            let mut seen = BTreeSet::new();
            let mut normalized_tools = Vec::with_capacity(tools.len());
            for tool in tools {
                let valid = validate_extra_read_only_tool(tool)?;
                if seen.insert(valid.to_owned()) {
                    normalized_tools.push(valid.to_owned());
                }
            }
            out.afk.extra_read_only_tools = Some(normalized_tools);
        }
        if let Some(ref commands) = out.afk.extra_read_only_commands {
            if commands.len() > MAX_EXTRA_READ_ONLY_COMMANDS {
                return Err(LoomError::invalid_request(format!(
                    "afk.extra_read_only_commands may contain at most \
                     {MAX_EXTRA_READ_ONLY_COMMANDS} entries"
                )));
            }
            let mut seen = BTreeSet::new();
            let mut normalized_cmds = Vec::with_capacity(commands.len());
            for cmd in commands {
                let valid = validate_extra_read_only_command(cmd)?;
                if seen.insert(valid.to_owned()) {
                    normalized_cmds.push(valid.to_owned());
                }
            }
            out.afk.extra_read_only_commands = Some(normalized_cmds);
        }
        if let Some(secs) = out.hung_watch.threshold_secs
            && secs == 0
        {
            return Err(LoomError::invalid_request(
                "hung_watch.threshold_secs must be at least 1",
            ));
        }
        if let Some(pct) = out.usage_guard.warn_at_pct
            && (pct == 0 || pct > 100)
        {
            return Err(LoomError::invalid_request(
                "usage_guard.warn_at_pct must be between 1 and 100",
            ));
        }
        let mut normalized_prefs = BTreeMap::new();
        for (kind, entry) in &self.model_preferences {
            let key = normalize_child_model_kind(kind)?;
            let normalized_entry = match entry {
                ModelPreferenceOverride::Set(pref) => {
                    ModelPreferenceOverride::Set(pref.normalized()?)
                }
                ModelPreferenceOverride::Remove => ModelPreferenceOverride::Remove,
            };
            normalized_prefs.insert(key, normalized_entry);
        }
        out.model_preferences = normalized_prefs;
        Ok(out)
    }

    pub fn merge_from(&mut self, patch: &Self) -> Result<()> {
        let patch = patch.normalized()?;
        if let Some(v) = patch.instructions {
            self.instructions = Some(v);
        }
        if let Some(v) = patch.afk.enabled {
            self.afk.enabled = Some(v);
        }
        if let Some(v) = patch.afk.read_only_auto_approve {
            self.afk.read_only_auto_approve = Some(v);
        }
        if let Some(v) = patch.afk.question_strategy {
            self.afk.question_strategy = Some(v);
        }
        if let Some(v) = patch.afk.deny_after_secs {
            self.afk.deny_after_secs = Some(v);
        }
        if let Some(v) = patch.afk.carry_on_message {
            self.afk.carry_on_message = Some(v);
        }
        if let Some(v) = patch.afk.extra_read_only_tools {
            self.afk.extra_read_only_tools = Some(v);
        }
        if let Some(v) = patch.afk.extra_read_only_commands {
            self.afk.extra_read_only_commands = Some(v);
        }
        if let Some(v) = patch.hung_watch.enabled {
            self.hung_watch.enabled = Some(v);
        }
        if let Some(v) = patch.hung_watch.threshold_secs {
            self.hung_watch.threshold_secs = Some(v);
        }
        if let Some(v) = patch.usage_guard.enabled {
            self.usage_guard.enabled = Some(v);
        }
        if let Some(v) = patch.usage_guard.warn_at_pct {
            self.usage_guard.warn_at_pct = Some(v);
        }
        for (kind, entry) in patch.model_preferences {
            self.model_preferences.insert(kind, entry);
        }
        *self = self.normalized()?;
        Ok(())
    }

    pub fn clear_field(&mut self, field: &SupervisorPolicyField) -> Result<()> {
        match field {
            SupervisorPolicyField::Instructions => self.instructions = None,
            SupervisorPolicyField::AfkEnabled => self.afk.enabled = None,
            SupervisorPolicyField::AfkReadOnlyAutoApprove => self.afk.read_only_auto_approve = None,
            SupervisorPolicyField::AfkQuestionStrategy => self.afk.question_strategy = None,
            SupervisorPolicyField::AfkDenyAfterSecs => self.afk.deny_after_secs = None,
            SupervisorPolicyField::AfkCarryOnMessage => self.afk.carry_on_message = None,
            SupervisorPolicyField::AfkExtraReadOnlyTools => self.afk.extra_read_only_tools = None,
            SupervisorPolicyField::AfkExtraReadOnlyCommands => {
                self.afk.extra_read_only_commands = None;
            }
            SupervisorPolicyField::HungWatchEnabled => self.hung_watch.enabled = None,
            SupervisorPolicyField::HungWatchThresholdSecs => self.hung_watch.threshold_secs = None,
            SupervisorPolicyField::UsageGuardEnabled => self.usage_guard.enabled = None,
            SupervisorPolicyField::UsageGuardWarnAtPct => self.usage_guard.warn_at_pct = None,
            SupervisorPolicyField::ModelPreference(None) => self.model_preferences.clear(),
            SupervisorPolicyField::ModelPreference(Some(kind)) => {
                let normalized = normalize_child_model_kind(kind)?;
                self.model_preferences.remove(&normalized);
            }
        }
        Ok(())
    }
}

/// Source of an effective policy field value.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldProvenance {
    Preset,
    Override,
    #[default]
    Local,
}

impl fmt::Display for FieldProvenance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preset => f.write_str("preset"),
            Self::Override => f.write_str("override"),
            Self::Local => f.write_str("local"),
        }
    }
}

/// Per-field provenance tags for [`AfkPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AfkPolicyProvenance {
    #[serde(default)]
    pub enabled: FieldProvenance,
    #[serde(default)]
    pub read_only_auto_approve: FieldProvenance,
    #[serde(default)]
    pub question_strategy: FieldProvenance,
    #[serde(default)]
    pub deny_after_secs: FieldProvenance,
    #[serde(default)]
    pub carry_on_message: FieldProvenance,
    #[serde(default)]
    pub extra_read_only_tools: FieldProvenance,
    #[serde(default)]
    pub extra_read_only_commands: FieldProvenance,
}

/// Per-field provenance tags for [`HungWatchPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct HungWatchPolicyProvenance {
    #[serde(default)]
    pub enabled: FieldProvenance,
    #[serde(default)]
    pub threshold_secs: FieldProvenance,
}

/// Per-field provenance tags for [`UsageGuardPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageGuardPolicyProvenance {
    #[serde(default)]
    pub enabled: FieldProvenance,
    #[serde(default)]
    pub warn_at_pct: FieldProvenance,
}

/// Per-field provenance tags for a resolved [`SupervisorPolicy`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPolicyProvenance {
    #[serde(default)]
    pub instructions: FieldProvenance,
    #[serde(default)]
    pub afk: AfkPolicyProvenance,
    #[serde(default)]
    pub hung_watch: HungWatchPolicyProvenance,
    #[serde(default)]
    pub usage_guard: UsageGuardPolicyProvenance,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_preferences: BTreeMap<String, FieldProvenance>,
}

/// Persisted supervisor policy document stored inside `supervisor_policies.policy_json`.
///
/// Backward compatible with existing v26 JSON payloads (missing `instructions`,
/// `applied_preset_id`, and `overrides` all deserialize to their defaults).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorPolicyDocument {
    #[serde(flatten)]
    pub policy: SupervisorPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_preset_id: Option<SupervisorPresetId>,
    #[serde(default, skip_serializing_if = "SupervisorPolicyOverrides::is_empty")]
    pub overrides: SupervisorPolicyOverrides,
}

impl SupervisorPolicyDocument {
    pub fn from_json_str(raw: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|error| {
            LoomError::malformed_payload(format!("invalid supervisor policy JSON: {error}"))
        })?;
        Self::from_json_value(value)
    }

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
        if version == 0 {
            object.insert(
                "schema_version".to_owned(),
                serde_json::Value::from(CURRENT_POLICY_SCHEMA_VERSION),
            );
        }
        let doc: Self = serde_json::from_value(value).map_err(|error| {
            LoomError::malformed_payload(format!("invalid supervisor policy payload: {error}"))
        })?;
        doc.normalized()
    }

    pub fn normalized(&self) -> Result<Self> {
        let policy = self.policy.normalized()?;
        let overrides = self.overrides.normalized()?;
        if self.applied_preset_id.is_none() && !overrides.is_empty() {
            return Err(LoomError::invalid_request(
                "policy overrides require an applied preset",
            ));
        }
        Ok(Self {
            policy,
            applied_preset_id: self.applied_preset_id,
            overrides,
        })
    }
}

/// Resolves the effective [`SupervisorPolicy`] by layering field-level
/// `overrides` on top of `preset_bundle` and validating the result.
pub fn effective_policy(
    preset_bundle: &SupervisorPolicy,
    overrides: &SupervisorPolicyOverrides,
) -> Result<SupervisorPolicy> {
    let mut effective = preset_bundle.normalized()?;
    let overrides = overrides.normalized()?;

    if let Some(instructions) = overrides.instructions {
        effective.instructions = instructions;
    }
    if let Some(v) = overrides.afk.enabled {
        effective.afk.enabled = v;
    }
    if let Some(v) = overrides.afk.read_only_auto_approve {
        effective.afk.read_only_auto_approve = v;
    }
    if let Some(v) = overrides.afk.question_strategy {
        effective.afk.question_strategy = v;
    }
    if let Some(v) = overrides.afk.deny_after_secs {
        effective.afk.deny_after_secs = v;
    }
    if let Some(v) = overrides.afk.carry_on_message {
        effective.afk.carry_on_message = v;
    }
    if let Some(v) = overrides.afk.extra_read_only_tools {
        effective.afk.extra_read_only_tools = v;
    }
    if let Some(v) = overrides.afk.extra_read_only_commands {
        effective.afk.extra_read_only_commands = v;
    }
    if let Some(v) = overrides.hung_watch.enabled {
        effective.hung_watch.enabled = v;
    }
    if let Some(v) = overrides.hung_watch.threshold_secs {
        effective.hung_watch.threshold_secs = v;
    }
    if let Some(v) = overrides.usage_guard.enabled {
        effective.usage_guard.enabled = v;
    }
    if let Some(v) = overrides.usage_guard.warn_at_pct {
        effective.usage_guard.warn_at_pct = v;
    }
    for (kind, entry) in overrides.model_preferences {
        match entry {
            ModelPreferenceOverride::Set(pref) => {
                effective.model_preferences.insert(kind, pref);
            }
            ModelPreferenceOverride::Remove => {
                effective.model_preferences.remove(&kind);
            }
        }
    }
    effective.normalized()
}

/// Computes per-field provenance tags (`Preset`, `Override`, or `Local`).
pub fn provenance(
    has_preset: bool,
    effective: &SupervisorPolicy,
    overrides: &SupervisorPolicyOverrides,
) -> SupervisorPolicyProvenance {
    if !has_preset {
        let model_preferences = effective
            .model_preferences
            .keys()
            .map(|kind| (kind.clone(), FieldProvenance::Local))
            .collect();
        return SupervisorPolicyProvenance {
            instructions: FieldProvenance::Local,
            afk: AfkPolicyProvenance::default(),
            hung_watch: HungWatchPolicyProvenance::default(),
            usage_guard: UsageGuardPolicyProvenance::default(),
            model_preferences,
        };
    }

    let tag = |is_overridden: bool| {
        if is_overridden {
            FieldProvenance::Override
        } else {
            FieldProvenance::Preset
        }
    };

    let mut model_preferences = BTreeMap::new();
    for kind in effective.model_preferences.keys() {
        model_preferences.insert(
            kind.clone(),
            tag(overrides.model_preferences.contains_key(kind)),
        );
    }
    for (kind, entry) in &overrides.model_preferences {
        if matches!(entry, ModelPreferenceOverride::Remove) {
            model_preferences.insert(kind.clone(), FieldProvenance::Override);
        }
    }

    SupervisorPolicyProvenance {
        instructions: tag(overrides.instructions.is_some()),
        afk: AfkPolicyProvenance {
            enabled: tag(overrides.afk.enabled.is_some()),
            read_only_auto_approve: tag(overrides.afk.read_only_auto_approve.is_some()),
            question_strategy: tag(overrides.afk.question_strategy.is_some()),
            deny_after_secs: tag(overrides.afk.deny_after_secs.is_some()),
            carry_on_message: tag(overrides.afk.carry_on_message.is_some()),
            extra_read_only_tools: tag(overrides.afk.extra_read_only_tools.is_some()),
            extra_read_only_commands: tag(overrides.afk.extra_read_only_commands.is_some()),
        },
        hung_watch: HungWatchPolicyProvenance {
            enabled: tag(overrides.hung_watch.enabled.is_some()),
            threshold_secs: tag(overrides.hung_watch.threshold_secs.is_some()),
        },
        usage_guard: UsageGuardPolicyProvenance {
            enabled: tag(overrides.usage_guard.enabled.is_some()),
            warn_at_pct: tag(overrides.usage_guard.warn_at_pct.is_some()),
        },
        model_preferences,
    }
}

/// Computes overrides preserving existing local settings that differ from
/// `preset_bundle` when applying a preset onto an existing local policy.
///
/// If the existing local policy has empty `instructions` (for instance, an older
/// policy written before behavior instructions existed) while the preset has
/// non-empty instructions, `instructions` is inherited from the preset instead
/// of overridden to `""`.
pub fn compute_overrides_from_local(
    preset_bundle: &SupervisorPolicy,
    local: &SupervisorPolicy,
) -> Result<SupervisorPolicyOverrides> {
    let preset = preset_bundle.normalized()?;
    let local = local.normalized()?;

    let instructions =
        if local.instructions != preset.instructions && !local.instructions.is_empty() {
            Some(local.instructions)
        } else {
            None
        };

    let mut model_preferences = BTreeMap::new();
    for (kind, pref) in &local.model_preferences {
        if preset.model_preferences.get(kind) != Some(pref) {
            model_preferences.insert(kind.clone(), ModelPreferenceOverride::Set(pref.clone()));
        }
    }
    for kind in preset.model_preferences.keys() {
        if !local.model_preferences.contains_key(kind) {
            model_preferences.insert(kind.clone(), ModelPreferenceOverride::Remove);
        }
    }

    SupervisorPolicyOverrides {
        instructions,
        afk: AfkPolicyOverrides {
            enabled: (local.afk.enabled != preset.afk.enabled).then_some(local.afk.enabled),
            read_only_auto_approve: (local.afk.read_only_auto_approve
                != preset.afk.read_only_auto_approve)
                .then_some(local.afk.read_only_auto_approve),
            question_strategy: (local.afk.question_strategy != preset.afk.question_strategy)
                .then_some(local.afk.question_strategy),
            deny_after_secs: (local.afk.deny_after_secs != preset.afk.deny_after_secs)
                .then_some(local.afk.deny_after_secs),
            carry_on_message: (local.afk.carry_on_message != preset.afk.carry_on_message)
                .then_some(local.afk.carry_on_message),
            extra_read_only_tools: (local.afk.extra_read_only_tools
                != preset.afk.extra_read_only_tools)
                .then_some(local.afk.extra_read_only_tools),
            extra_read_only_commands: (local.afk.extra_read_only_commands
                != preset.afk.extra_read_only_commands)
                .then_some(local.afk.extra_read_only_commands),
        },
        hung_watch: HungWatchPolicyOverrides {
            enabled: (local.hung_watch.enabled != preset.hung_watch.enabled)
                .then_some(local.hung_watch.enabled),
            threshold_secs: (local.hung_watch.threshold_secs != preset.hung_watch.threshold_secs)
                .then_some(local.hung_watch.threshold_secs),
        },
        usage_guard: UsageGuardPolicyOverrides {
            enabled: (local.usage_guard.enabled != preset.usage_guard.enabled)
                .then_some(local.usage_guard.enabled),
            warn_at_pct: (local.usage_guard.warn_at_pct != preset.usage_guard.warn_at_pct)
                .then_some(local.usage_guard.warn_at_pct),
        },
        model_preferences,
    }
    .normalized()
}

/// Converts a full-document `SetPolicy` edit on a preset-linked scope into
/// updated field-level overrides, preserving inherited preset links for
/// untouched fields while keeping existing pinned overrides intact.
pub fn diff_effective_into_overrides(
    preset_bundle: &SupervisorPolicy,
    current_effective: &SupervisorPolicy,
    existing_overrides: &SupervisorPolicyOverrides,
    next_effective: &SupervisorPolicy,
) -> Result<SupervisorPolicyOverrides> {
    let preset = preset_bundle.normalized()?;
    let current = current_effective.normalized()?;
    let next = next_effective.normalized()?;
    let mut out = existing_overrides.normalized()?;

    fn reconcile_field<T: PartialEq + Clone>(
        slot: &mut Option<T>,
        preset_val: &T,
        current_val: &T,
        next_val: &T,
    ) {
        if next_val != current_val {
            if next_val == preset_val {
                *slot = None;
            } else {
                *slot = Some(next_val.clone());
            }
        } else if next_val != preset_val {
            *slot = Some(next_val.clone());
        }
    }

    reconcile_field(
        &mut out.instructions,
        &preset.instructions,
        &current.instructions,
        &next.instructions,
    );
    reconcile_field(
        &mut out.afk.enabled,
        &preset.afk.enabled,
        &current.afk.enabled,
        &next.afk.enabled,
    );
    reconcile_field(
        &mut out.afk.read_only_auto_approve,
        &preset.afk.read_only_auto_approve,
        &current.afk.read_only_auto_approve,
        &next.afk.read_only_auto_approve,
    );
    reconcile_field(
        &mut out.afk.question_strategy,
        &preset.afk.question_strategy,
        &current.afk.question_strategy,
        &next.afk.question_strategy,
    );
    reconcile_field(
        &mut out.afk.deny_after_secs,
        &preset.afk.deny_after_secs,
        &current.afk.deny_after_secs,
        &next.afk.deny_after_secs,
    );
    reconcile_field(
        &mut out.afk.carry_on_message,
        &preset.afk.carry_on_message,
        &current.afk.carry_on_message,
        &next.afk.carry_on_message,
    );
    reconcile_field(
        &mut out.afk.extra_read_only_tools,
        &preset.afk.extra_read_only_tools,
        &current.afk.extra_read_only_tools,
        &next.afk.extra_read_only_tools,
    );
    reconcile_field(
        &mut out.afk.extra_read_only_commands,
        &preset.afk.extra_read_only_commands,
        &current.afk.extra_read_only_commands,
        &next.afk.extra_read_only_commands,
    );
    reconcile_field(
        &mut out.hung_watch.enabled,
        &preset.hung_watch.enabled,
        &current.hung_watch.enabled,
        &next.hung_watch.enabled,
    );
    reconcile_field(
        &mut out.hung_watch.threshold_secs,
        &preset.hung_watch.threshold_secs,
        &current.hung_watch.threshold_secs,
        &next.hung_watch.threshold_secs,
    );
    reconcile_field(
        &mut out.usage_guard.enabled,
        &preset.usage_guard.enabled,
        &current.usage_guard.enabled,
        &next.usage_guard.enabled,
    );
    reconcile_field(
        &mut out.usage_guard.warn_at_pct,
        &preset.usage_guard.warn_at_pct,
        &current.usage_guard.warn_at_pct,
        &next.usage_guard.warn_at_pct,
    );

    let all_kinds: BTreeSet<String> = preset
        .model_preferences
        .keys()
        .chain(current.model_preferences.keys())
        .chain(next.model_preferences.keys())
        .chain(out.model_preferences.keys())
        .cloned()
        .collect();
    for kind in all_kinds {
        let p = preset.model_preferences.get(&kind);
        let c = current.model_preferences.get(&kind);
        let n = next.model_preferences.get(&kind);
        if n != c {
            match (p, n) {
                (Some(pv), Some(nv)) if pv == nv => {
                    out.model_preferences.remove(&kind);
                }
                (None, None) => {
                    out.model_preferences.remove(&kind);
                }
                (_, Some(nv)) => {
                    out.model_preferences
                        .insert(kind, ModelPreferenceOverride::Set(nv.clone()));
                }
                (Some(_), None) => {
                    out.model_preferences
                        .insert(kind, ModelPreferenceOverride::Remove);
                }
            }
        }
    }

    out.normalized()
}

/// A persisted supervisor policy row paired with its optimistic concurrency version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredSupervisorPolicy {
    pub scope: SupervisorScope,
    pub version: u64,
    pub policy: SupervisorPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_preset_id: Option<SupervisorPresetId>,
    #[serde(default, skip_serializing_if = "SupervisorPolicyOverrides::is_empty")]
    pub overrides: SupervisorPolicyOverrides,
    pub updated_at: Timestamp,
}
