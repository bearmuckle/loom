use loom_core::{
    AgentSessionId, ApprovalPolicy, CheckpointId, ContextInspection, EvidenceLink, InteractionId,
    JevPolicy, LimitStatus, LoomError, PolicyEvaluation, RunAttemptId, RunId, StepId,
    ThinkingLevel, Timestamp, ToolCallId, UsageSnapshot,
};
use serde::{Deserialize, Serialize};

use crate::{AgentActivityRecord, ModelId, TokenUsage, ToolCall, ToolResult, UsageLimits};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunState {
    Planning,
    Executing,
    AwaitingApproval,
    Paused,
    NeedsInput,
    Evaluating,
    Completed,
    Failed,
    Cancelled,
}

/// Prefix of the summary a failed run records, followed by the reason the run
/// failed. The producer writes it and the client reads it, so both use this
/// constant instead of repeating the literal.
pub const AGENT_RUN_FAILURE_SUMMARY_PREFIX: &str = "Agent failed: ";

/// The reason a run records when a configured session limit stopped it. The
/// producer writes it and a reader of the durable run summary matches it, so a
/// budget stop is told apart from any other failure.
pub const AGENT_RUN_LIMIT_FAILURE_REASON: &str = "agent session limit reached";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentRunSnapshot {
    pub id: RunId,
    pub attempt_id: RunAttemptId,
    pub control_revision: u64,
    pub session_id: AgentSessionId,
    pub task: String,
    pub model: ModelId,
    /// Optional reasoning/thinking effort level requested for this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
    pub state: AgentRunState,
    pub started_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub summary: Option<String>,
    #[serde(default)]
    pub evidence: Vec<EvidenceLink>,
    /// The approval policy this run pinned when it was created, when known.
    ///
    /// A run resolves its policy once, at creation, and evaluates every step
    /// against that copy, so a session policy change never reaches a running
    /// run. This reports the copy the run evaluates against instead of leaving a
    /// client to infer it from a refusal. It is `None` for a snapshot written
    /// before the field existed, which stays loadable.
    #[serde(default)]
    pub approval_policy: Option<ApprovalPolicy>,
    /// The Jev switches this run pinned when it was created, or `None` when Jev
    /// is absent for it: no decider credential resolves on this worker, the
    /// master switch is off, or the snapshot was written before the field
    /// existed. A run resolves the switches once, like its approval policy, so a
    /// later session or project change applies from the next run.
    #[serde(default)]
    pub jev: Option<JevPolicy>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentRunAttemptRecord {
    pub run_id: RunId,
    pub session_id: AgentSessionId,
    pub id: RunAttemptId,
    pub number: u32,
    pub state: AgentRunState,
    pub checkpoint_id: Option<CheckpointId>,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentExecutionStateRecord {
    pub run_id: RunId,
    pub session_id: AgentSessionId,
    pub attempt_id: RunAttemptId,
    pub control_revision: u64,
    pub state: AgentRunState,
    pub step_id: Option<StepId>,
    pub step_index: u32,
    pub provider_cursor: u64,
    pub next_message_id: u64,
    pub active_message_id: Option<u64>,
    #[serde(default)]
    pub last_project_message_sequence: u64,
    /// Delivery cursor for user directions queued while the run was executing.
    #[serde(default)]
    pub last_queued_direction_sequence: u64,
    pub pending_tool_execution: Option<ToolCall>,
    #[serde(default)]
    pub pending_project_join: Option<ProjectJoinContinuation>,
    pub pending_approval: Option<ToolCall>,
    pub pending_input: Option<String>,
    pub last_failed_call: Option<ToolCall>,
}

/// Runtime continuation for a project join waiting on child agents.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectJoinContinuation {
    pub wait_id: String,
    pub call: ToolCall,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentToolCallRecord {
    pub run_id: RunId,
    pub session_id: AgentSessionId,
    pub call: ToolCall,
    pub created_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentToolAttemptState {
    Queued,
    Running,
    AwaitingApproval,
    AwaitingInput,
    Completed,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentToolAttemptRecord {
    pub run_id: RunId,
    pub session_id: AgentSessionId,
    /// An activity ID gives each execution of the logical call a stable identity.
    pub id: loom_core::ActivityId,
    pub call_id: ToolCallId,
    pub attempt_number: u32,
    pub state: AgentToolAttemptState,
    pub started_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub result: Option<ToolResult>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentPlan {
    pub steps: Vec<AgentPlanStep>,
    /// A naming hint for the proposal moment: a short name for the work being
    /// planned, so a project's title can be chosen from it.
    ///
    /// It is not persisted across restore, because it is not the plan's
    /// content: a restored plan carries `None` and the project keeps the title
    /// it already has.
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentPlanStep {
    pub id: String,
    pub description: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Rejected,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentInteractionKind {
    ToolApproval,
    UserInput,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentInteractionStatus {
    Pending,
    Approved,
    Rejected,
    Answered,
    Abandoned,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentInteractionRecord {
    pub id: InteractionId,
    pub run_id: RunId,
    pub session_id: AgentSessionId,
    pub attempt_id: RunAttemptId,
    pub control_revision: u64,
    pub kind: AgentInteractionKind,
    pub status: AgentInteractionStatus,
    pub tool_call_id: Option<ToolCallId>,
    pub prompt: String,
    pub decision: Option<ApprovalDecision>,
    pub created_at: Timestamp,
    pub resolved_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum AgentEvent {
    RunStarted {
        snapshot: AgentRunSnapshot,
    },
    /// The run continues with a different model (and optional thinking level)
    /// from its next turn. A switch asked for while a turn is in flight is
    /// applied at the turn boundary.
    ModelChanged {
        run_id: RunId,
        model: ModelId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<ThinkingLevel>,
    },
    PlanProposed {
        run_id: RunId,
        plan: AgentPlan,
    },
    StepStarted {
        run_id: RunId,
        step_id: StepId,
        index: u32,
    },
    StepCompleted {
        run_id: RunId,
        step_id: StepId,
        index: u32,
    },
    ContextInspected {
        run_id: RunId,
        inspection: ContextInspection,
    },
    ProviderError {
        run_id: RunId,
        error: LoomError,
    },
    ContextError {
        run_id: RunId,
        error: LoomError,
    },
    AssistantMessageDelta {
        run_id: RunId,
        message_id: u64,
        text: String,
    },
    /// Optional provider reasoning/thinking summary for the active message.
    /// Clients may render or ignore it; it is not part of the transcript.
    ReasoningDelta {
        run_id: RunId,
        message_id: u64,
        text: String,
    },
    UserMessage {
        run_id: RunId,
        attempt_id: RunAttemptId,
        control_revision: u64,
        interaction_id: Option<InteractionId>,
        text: String,
    },
    NeedsInput {
        run_id: RunId,
        attempt_id: RunAttemptId,
        control_revision: u64,
        interaction_id: InteractionId,
        prompt: String,
    },
    ToolCallRequested {
        run_id: RunId,
        call: ToolCall,
    },
    ToolApprovalRequired {
        run_id: RunId,
        attempt_id: RunAttemptId,
        control_revision: u64,
        interaction_id: InteractionId,
        call: ToolCall,
    },
    ToolPolicyEvaluated {
        run_id: RunId,
        call: ToolCall,
        evaluation: PolicyEvaluation,
    },
    ToolApprovalDecided {
        run_id: RunId,
        attempt_id: RunAttemptId,
        control_revision: u64,
        interaction_id: InteractionId,
        tool_call_id: ToolCallId,
        decision: ApprovalDecision,
    },
    ToolCallStarted {
        run_id: RunId,
        call: ToolCall,
    },
    ToolOutputChunk {
        run_id: RunId,
        tool_call_id: ToolCallId,
        chunk: String,
    },
    ToolCallCompleted {
        run_id: RunId,
        result: ToolResult,
    },
    ActivityRecorded {
        run_id: RunId,
        activity: AgentActivityRecord,
    },
    RunUsage {
        run_id: RunId,
        usage: TokenUsage,
    },
    RunUsageUpdated {
        run_id: RunId,
        usage: UsageSnapshot,
    },
    RunLimitReached {
        run_id: RunId,
        status: LimitStatus,
    },
    /// The provider reported the account's usage limits during the run.
    UsageLimitsReported {
        run_id: RunId,
        limits: UsageLimits,
    },
    RecoveryRequired {
        run_id: RunId,
        reason: String,
    },
    RunStateChanged {
        run_id: RunId,
        state: AgentRunState,
    },
    RunCompleted {
        snapshot: AgentRunSnapshot,
    },
}
