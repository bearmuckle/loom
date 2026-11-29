//! Pure, IO-free supervisor policy, read-only classifier, and decision engine.
//!
//! This crate deliberately has **no** IO, network, database, or server
//! dependencies. All execution happens in `loom-server`'s supervisor driver
//! through ordinary protocol requests.

pub mod classify;
pub mod engine;
pub mod family;
pub mod policy;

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
};
pub use family::model_family;
pub use policy::{
    AfkPolicy, CURRENT_POLICY_SCHEMA_VERSION, DEFAULT_AFK_DENY_AFTER_SECS,
    DEFAULT_CARRY_ON_MESSAGE, DEFAULT_HUNG_THRESHOLD_SECS, DEFAULT_MODEL_PREFERENCE_KIND,
    DEFAULT_USAGE_WARN_AT_PCT, HungWatchPolicy, MAX_CARRY_ON_MESSAGE_BYTES, MAX_COMMAND_NAME_BYTES,
    MAX_EXTRA_READ_ONLY_COMMANDS, MAX_EXTRA_READ_ONLY_TOOLS, MAX_MODEL_PREFERENCE_FALLBACKS,
    MAX_MODEL_PREFERENCE_KINDS, MAX_TOOL_NAME_BYTES, ModelPreference, QuestionStrategy,
    StoredSupervisorPolicy, SupervisorPolicy, SupervisorScope, ThinkingLevel, UsageGuardPolicy,
    decode_preference_model_id, format_preference_model_id, normalize_preference_model_id,
    validate_extra_read_only_command, validate_extra_read_only_tool,
};
