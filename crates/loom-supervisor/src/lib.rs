//! Pure, IO-free supervisor policy, read-only classifier, and decision engine.
//!
//! This crate deliberately has **no** IO, network, database, or server
//! dependencies. All execution happens in `loom-server`'s supervisor driver
//! through ordinary protocol requests.

pub mod classify;
pub mod engine;
pub mod family;
pub mod policy;
pub mod prompts;

pub use classify::{
    BUILTIN_READ_ONLY_TOOLS, FORBIDDEN_BLANKET_READ_ONLY_TOOLS, FORBIDDEN_EXTRA_COMMANDS,
    SupervisorAllowlistCatalog, is_forbidden_blanket_read_only_tool, is_forbidden_extra_command,
    is_read_only_tool_call, is_valid_extra_command_name, matches_forbidden_extra_command,
};
pub use engine::{
    Action, Observation, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorNoticeKind,
    SupervisorOverview, SupervisorProposalRecord, SupervisorProposalResolution,
    SupervisorProposalResolutionOutcome, SupervisorProposalStatus, decide, derive_decision_id,
    derive_proposal_id, derive_request_id, project_proposals, rule_based_simplest_answer,
    rules_floor_allows_approval,
};
pub use family::model_family;
pub use policy::{
    AfkPolicy, AfkPolicyOverrides, AfkPolicyProvenance, CURRENT_POLICY_SCHEMA_VERSION,
    DEFAULT_AFK_DENY_AFTER_SECS, DEFAULT_CARRY_ON_MESSAGE, DEFAULT_HUNG_THRESHOLD_SECS,
    DEFAULT_MODEL_PREFERENCE_KIND, DEFAULT_USAGE_WARN_AT_PCT,
    ENGINEERING_LEAD_DEFAULT_INSTRUCTIONS, ENGINEERING_LEAD_PRESET_ID,
    ENGINEERING_LEAD_PRESET_ID_STR, ENGINEERING_LEAD_PRESET_NAME, FieldProvenance, HungWatchPolicy,
    HungWatchPolicyOverrides, HungWatchPolicyProvenance, MAX_CARRY_ON_MESSAGE_BYTES,
    MAX_COMMAND_NAME_BYTES, MAX_EXTRA_READ_ONLY_COMMANDS, MAX_EXTRA_READ_ONLY_TOOLS,
    MAX_INSTRUCTIONS_BYTES, MAX_MODEL_PREFERENCE_FALLBACKS, MAX_MODEL_PREFERENCE_KINDS,
    MAX_PRESET_NAME_BYTES, MAX_TOOL_NAME_BYTES, ModelPreference, ModelPreferenceOverride,
    QuestionStrategy, StoredSupervisorPolicy, SupervisorPolicy, SupervisorPolicyDocument,
    SupervisorPolicyField, SupervisorPolicyOverrides, SupervisorPolicyProvenance, SupervisorPreset,
    SupervisorScope, ThinkingLevel, UsageGuardPolicy, UsageGuardPolicyOverrides,
    UsageGuardPolicyProvenance, compute_overrides_from_local, decode_preference_model_id,
    default_engineering_lead_preset, diff_effective_into_overrides, effective_policy,
    format_preference_model_id, normalize_preference_model_id, provenance,
    validate_extra_read_only_command, validate_extra_read_only_tool, validate_instructions,
    validate_preset_name,
};
pub use prompts::{
    SUPERVISOR_MODEL_PREFERENCE_KIND, SUPERVISOR_RULES_FLOOR_PROMPT, SupervisorPrompt,
    SupervisorPromptKind, build_supervisor_prompt, is_live_supervisor_model_id,
    resolve_supervisor_model, resolve_supervisor_model_candidates, simplest_uses_model_path,
};
