//! Pure, IO-free supervisor policy, read-only classifier, and decision engine.
//!
//! This crate deliberately has **no** IO, network, database, or server
//! dependencies. All execution happens in `loom-server`'s supervisor driver
//! through ordinary protocol requests.

pub mod classify;
pub mod engine;
pub mod policy;

pub use classify::{
    BUILTIN_READ_ONLY_TOOLS, is_forbidden_blanket_read_only_tool, is_read_only_tool_call,
};
pub use engine::{
    Action, Observation, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorNoticeKind,
    SupervisorOverview, SupervisorProposalRecord, SupervisorProposalResolution,
    SupervisorProposalStatus, decide, derive_decision_id, derive_proposal_id, derive_request_id,
    project_proposals, rule_based_simplest_answer,
};
pub use policy::{
    AfkPolicy, CURRENT_POLICY_SCHEMA_VERSION, DEFAULT_AFK_DENY_AFTER_SECS,
    DEFAULT_CARRY_ON_MESSAGE, DEFAULT_HUNG_THRESHOLD_SECS, DEFAULT_USAGE_WARN_AT_PCT,
    HungWatchPolicy, MAX_CARRY_ON_MESSAGE_BYTES, MAX_EXTRA_READ_ONLY_TOOLS, MAX_TOOL_NAME_BYTES,
    QuestionStrategy, StoredSupervisorPolicy, SupervisorPolicy, SupervisorScope, UsageGuardPolicy,
};
