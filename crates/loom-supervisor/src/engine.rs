//! Pure decision engine, closed [`Action`] algebra, deterministic request-id
//! derivation, and journal decision/proposal projections.

use std::collections::BTreeMap;

use loom_core::{
    AgentSessionId, ProjectId, RequestId, RunId, SupervisorDecisionId, SupervisorProposalId,
    Timestamp, ToolCallId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    classify::is_read_only_tool_call,
    policy::{QuestionStrategy, SupervisorPolicy, SupervisorScope},
};

/// Advisory notice kinds emitted by [`Action::Notify`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorNoticeKind {
    HungToolCall,
    UsageWarning,
}

/// Closed set of actions the supervisor decision engine may return.
///
/// Compile-time safety invariant: there is deliberately **no** `Merge` or
/// `Archive` variant that executes without user confirmation. Archiving,
/// model selection, and multi-model review can only ever be *proposed*
/// (`ProposeArchive`, `ProposeModel`, `ProposeReview`) for a human to accept
/// or reject.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Action {
    Approve {
        run_id: RunId,
        tool_call_id: ToolCallId,
        reason: String,
    },
    Reject {
        run_id: RunId,
        tool_call_id: ToolCallId,
        reason: String,
    },
    Answer {
        run_id: RunId,
        text: String,
        reason: String,
    },
    Direct {
        run_id: RunId,
        text: String,
        reason: String,
    },
    Notify {
        kind: SupervisorNoticeKind,
        text: String,
        dedupe_key: String,
    },
    ProposeArchive {
        session_id: AgentSessionId,
        reason: String,
    },
    ProposeModel {
        session_id: AgentSessionId,
        kind: String,
        model_id: String,
        reason: String,
    },
    ProposeReview {
        session_id: AgentSessionId,
        reason: String,
    },
}

impl Action {
    /// Short, stable tag used in request-id derivation and CLI summaries.
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::Approve { .. } => "approve",
            Self::Reject { .. } => "reject",
            Self::Answer { .. } => "answer",
            Self::Direct { .. } => "direct",
            Self::Notify {
                kind: SupervisorNoticeKind::HungToolCall,
                ..
            } => "notify_hung_tool_call",
            Self::Notify {
                kind: SupervisorNoticeKind::UsageWarning,
                ..
            } => "notify_usage_warning",
            Self::ProposeArchive { .. } => "propose_archive",
            Self::ProposeModel { .. } => "propose_model",
            Self::ProposeReview { .. } => "propose_review",
        }
    }

    /// Returns `true` if this action creates a user-resolvable proposal rather
    /// than executing immediately.
    pub const fn is_proposal(&self) -> bool {
        matches!(
            self,
            Self::ProposeArchive { .. } | Self::ProposeModel { .. } | Self::ProposeReview { .. }
        )
    }

    /// Optional deduplication key carried by advisory notices.
    pub fn dedupe_key(&self) -> Option<&str> {
        match self {
            Self::Notify { dedupe_key, .. } => Some(dedupe_key.as_str()),
            _ => None,
        }
    }
}

/// Pure observation built from protocol responses and events.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Observation {
    PendingApproval {
        session_id: AgentSessionId,
        run_id: RunId,
        tool_call_id: ToolCallId,
        tool_name: String,
        arguments: serde_json::Value,
        requested_at: Timestamp,
    },
    PendingQuestion {
        session_id: AgentSessionId,
        run_id: RunId,
        prompt: String,
        asked_at: Timestamp,
    },
    RunningToolCall {
        session_id: AgentSessionId,
        run_id: RunId,
        tool_call_id: ToolCallId,
        tool_name: String,
        started_at: Timestamp,
    },
    UsageSnapshot {
        provider_id: String,
        window_name: String,
        window_label: String,
        used_pct: u8,
        resets_at_unix_secs: Option<u64>,
    },
}

/// Pure decision function: maps `(policy, observation, now)` to zero or more
/// [`Action`] values with zero IO and zero side effects.
pub fn decide(policy: &SupervisorPolicy, observation: &Observation, now: Timestamp) -> Vec<Action> {
    match observation {
        Observation::PendingApproval {
            run_id,
            tool_call_id,
            tool_name,
            arguments,
            requested_at,
            ..
        } => {
            if !policy.afk.enabled {
                return Vec::new();
            }
            if is_read_only_tool_call(tool_name, arguments, &policy.afk.extra_read_only_tools) {
                if policy.afk.read_only_auto_approve {
                    return vec![Action::Approve {
                        run_id: *run_id,
                        tool_call_id: *tool_call_id,
                        reason: format!("AFK auto-approved read-only tool call '{tool_name}'"),
                    }];
                }
                return Vec::new();
            }
            let elapsed_secs = elapsed_seconds(*requested_at, now);
            if elapsed_secs >= policy.afk.deny_after_secs {
                return vec![Action::Reject {
                    run_id: *run_id,
                    tool_call_id: *tool_call_id,
                    reason: policy.afk.carry_on_message.clone(),
                }];
            }
            Vec::new()
        }
        Observation::PendingQuestion { run_id, prompt, .. } => {
            if !policy.afk.enabled {
                return Vec::new();
            }
            match policy.afk.question_strategy {
                QuestionStrategy::Escalate => Vec::new(),
                QuestionStrategy::Simplest => vec![Action::Answer {
                    run_id: *run_id,
                    text: rule_based_simplest_answer(prompt),
                    reason: "AFK rules-only simplest answer".to_owned(),
                }],
            }
        }
        Observation::RunningToolCall {
            run_id,
            tool_call_id,
            tool_name,
            started_at,
            ..
        } => {
            if !policy.hung_watch.enabled {
                return Vec::new();
            }
            let elapsed_secs = elapsed_seconds(*started_at, now);
            if elapsed_secs >= policy.hung_watch.threshold_secs {
                return vec![Action::Notify {
                    kind: SupervisorNoticeKind::HungToolCall,
                    text: format!(
                        "Tool call '{tool_name}' ({tool_call_id}) in run {run_id} has been \
                         running for {elapsed_secs}s (threshold: {}s).",
                        policy.hung_watch.threshold_secs
                    ),
                    dedupe_key: format!("hung:{run_id}:{tool_call_id}"),
                }];
            }
            Vec::new()
        }
        Observation::UsageSnapshot {
            provider_id,
            window_name,
            window_label,
            used_pct,
            resets_at_unix_secs,
        } => {
            if !policy.usage_guard.enabled {
                return Vec::new();
            }
            if *used_pct >= policy.usage_guard.warn_at_pct {
                let reset_key = resets_at_unix_secs
                    .map(|ts| ts.to_string())
                    .unwrap_or_else(|| "none".to_owned());
                return vec![Action::Notify {
                    kind: SupervisorNoticeKind::UsageWarning,
                    text: format!(
                        "Provider '{provider_id}' {window_label} usage reached {used_pct}% \
                         (warning threshold: {}%).",
                        policy.usage_guard.warn_at_pct
                    ),
                    dedupe_key: format!(
                        "usage:{provider_id}:{window_name}:{}:{reset_key}",
                        policy.usage_guard.warn_at_pct
                    ),
                }];
            }
            Vec::new()
        }
    }
}

fn elapsed_seconds(started_at: Timestamp, now: Timestamp) -> u64 {
    now.as_unix_millis()
        .saturating_sub(started_at.as_unix_millis())
        / 1_000
}

/// Deterministic, rules-only answerer for AFK design questions (slice 1 never
/// calls an LLM).
///
/// Rules (in order):
/// 1. If the prompt explicitly lists numbered (`1. ...`) or lettered (`A) ...`)
///    options, pick the first option that mentions "simple", "minimal",
///    "default", or "keep", otherwise pick option 1.
/// 2. If the prompt is a yes/no confirmation asking whether to proceed with a
///    conservative / non-destructive default, pick the conservative option.
/// 3. Otherwise, instruct the agent to choose the simplest, minimal,
///    reversible option and note the trade-off for when the user returns.
pub fn rule_based_simplest_answer(prompt: &str) -> String {
    let options = extract_prompt_options(prompt);
    if !options.is_empty() {
        let preferred = options.iter().find(|option| {
            let lower = option.to_ascii_lowercase();
            lower.contains("simplest")
                || lower.contains("simple")
                || lower.contains("minimal")
                || lower.contains("default")
                || lower.contains("recommended")
        });
        let chosen = preferred.unwrap_or(&options[0]);
        return format!(
            "User is away (AFK rule): choose the simplest option — {chosen}. Log the trade-off \
             for review on return."
        );
    }
    let lower = prompt.to_ascii_lowercase();
    if lower.contains("(y/n)") || lower.contains("yes/no") || lower.contains("yes or no") {
        return "User is away (AFK rule): take the safer, minimal option without destructive \
                changes and note it for review on return."
            .to_owned();
    }
    "User is away (AFK rule): take the simplest, most minimal and reversible option, and note the \
     decision for review on return."
        .to_owned()
}

fn extract_prompt_options(prompt: &str) -> Vec<String> {
    let mut options = Vec::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("1.")
            .or_else(|| trimmed.strip_prefix("2."))
            .or_else(|| trimmed.strip_prefix("3."))
            .or_else(|| trimmed.strip_prefix("4."))
            .or_else(|| trimmed.strip_prefix("1)"))
            .or_else(|| trimmed.strip_prefix("2)"))
            .or_else(|| trimmed.strip_prefix("3)"))
            .or_else(|| trimmed.strip_prefix("4)"))
            .or_else(|| trimmed.strip_prefix("A)"))
            .or_else(|| trimmed.strip_prefix("B)"))
            .or_else(|| trimmed.strip_prefix("C)"))
            .or_else(|| trimmed.strip_prefix("a)"))
            .or_else(|| trimmed.strip_prefix("b)"))
            .or_else(|| trimmed.strip_prefix("c)"));
        if let Some(rest) = rest {
            let text = rest.trim();
            if !text.is_empty() {
                options.push(text.to_owned());
            }
        }
    }
    options
}

/// Derives a deterministic, restart-stable [`RequestId`] from
/// `(policy_version, run_id, tool_call_id, action_tag)`.
///
/// Shaped as an RFC 9562 version-4 UUID so `loom-server`'s idempotency cache
/// retains and replays it across restarts without wall-clock expiry skew.
pub fn derive_request_id(
    policy_version: u64,
    run_id: RunId,
    tool_call_id: Option<ToolCallId>,
    action_tag: &str,
) -> RequestId {
    let mut hasher = Sha256::new();
    hasher.update(b"loom-supervisor-request-v1:");
    hasher.update(policy_version.to_be_bytes());
    hasher.update(b":");
    hasher.update(run_id.as_uuid().as_bytes());
    hasher.update(b":");
    if let Some(tool_call_id) = tool_call_id {
        hasher.update(tool_call_id.as_uuid().as_bytes());
    } else {
        hasher.update(b"none");
    }
    hasher.update(b":");
    hasher.update(action_tag.as_bytes());
    RequestId::from_uuid(uuid_v4_from_digest(hasher.finalize()))
}

/// Derives a deterministic [`SupervisorDecisionId`] for idempotent journal
/// recording across restarts.
pub fn derive_decision_id(
    scope: SupervisorScope,
    policy_version: u64,
    key: &str,
) -> SupervisorDecisionId {
    let mut hasher = Sha256::new();
    hasher.update(b"loom-supervisor-decision-v1:");
    hasher.update(scope.kind_str().as_bytes());
    hasher.update(b":");
    hasher.update(scope.id_bytes());
    hasher.update(b":");
    hasher.update(policy_version.to_be_bytes());
    hasher.update(b":");
    hasher.update(key.as_bytes());
    SupervisorDecisionId::from_uuid(uuid_v4_from_digest(hasher.finalize()))
}

/// Derives a deterministic [`SupervisorProposalId`] from a proposal decision id.
pub fn derive_proposal_id(decision_id: SupervisorDecisionId) -> SupervisorProposalId {
    let mut hasher = Sha256::new();
    hasher.update(b"loom-supervisor-proposal-v1:");
    hasher.update(decision_id.as_uuid().as_bytes());
    SupervisorProposalId::from_uuid(uuid_v4_from_digest(hasher.finalize()))
}

fn uuid_v4_from_digest(digest: impl AsRef<[u8]>) -> uuid::Uuid {
    let digest = digest.as_ref();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes)
}

/// Outcome of executing or recording one supervisor decision.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorDecisionOutcome {
    /// Action was sent through the protocol and accepted.
    Applied,
    /// Action raced with a user (or stale revision) and received a Conflict;
    /// the supervisor backed off without retrying.
    Conflict,
    /// Advisory notice or user-resolvable proposal recorded in the journal.
    Recorded,
}

/// One typed supervisor decision persisted in the workspace event journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorDecisionRecord {
    pub id: SupervisorDecisionId,
    pub scope: SupervisorScope,
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<ToolCallId>,
    pub policy_version: u64,
    pub action: Action,
    pub outcome: SupervisorDecisionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    pub created_at: Timestamp,
}

/// Status of a user-resolvable supervisor proposal.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorProposalStatus {
    Pending,
    Accepted,
    Rejected,
}

/// A proposal derived from a [`SupervisorDecisionRecord`] whose [`Action`] is
/// `ProposeArchive`, `ProposeModel`, or `ProposeReview`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorProposalRecord {
    pub id: SupervisorProposalId,
    pub decision_id: SupervisorDecisionId,
    pub scope: SupervisorScope,
    pub workspace_id: WorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AgentSessionId>,
    pub action: Action,
    pub status: SupervisorProposalStatus,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
}

/// Resolution event payload stored in the journal when a user accepts or
/// rejects a proposal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorProposalResolution {
    pub proposal_id: SupervisorProposalId,
    pub accepted: bool,
    pub resolved_at: Timestamp,
}

/// Projects proposal records from journaled decisions and resolution events.
pub fn project_proposals(
    decisions: &[SupervisorDecisionRecord],
    resolutions: &[SupervisorProposalResolution],
) -> Vec<SupervisorProposalRecord> {
    let resolution_map: BTreeMap<SupervisorProposalId, &SupervisorProposalResolution> = resolutions
        .iter()
        .map(|resolution| (resolution.proposal_id, resolution))
        .collect();
    let mut proposals = Vec::new();
    for decision in decisions {
        if !decision.action.is_proposal() {
            continue;
        }
        let id = derive_proposal_id(decision.id);
        let (status, resolved_at) = match resolution_map.get(&id) {
            Some(resolution) if resolution.accepted => (
                SupervisorProposalStatus::Accepted,
                Some(resolution.resolved_at),
            ),
            Some(resolution) => (
                SupervisorProposalStatus::Rejected,
                Some(resolution.resolved_at),
            ),
            None => (SupervisorProposalStatus::Pending, None),
        };
        proposals.push(SupervisorProposalRecord {
            id,
            decision_id: decision.id,
            scope: decision.scope,
            workspace_id: decision.workspace_id,
            session_id: decision.session_id,
            action: decision.action.clone(),
            status,
            created_at: decision.created_at,
            resolved_at,
        });
    }
    proposals
}

/// On-demand summary ("morning overview" / overview on return) computed purely
/// from queried journal decisions and proposals.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorOverview {
    pub approved_count: usize,
    pub rejected_count: usize,
    pub answered_count: usize,
    pub hung_notices_count: usize,
    pub usage_warnings_count: usize,
    pub conflicts_count: usize,
    pub open_proposals_count: usize,
}

impl SupervisorOverview {
    pub fn from_records(
        decisions: &[SupervisorDecisionRecord],
        proposals: &[SupervisorProposalRecord],
    ) -> Self {
        let mut overview = Self::default();
        for decision in decisions {
            if decision.outcome == SupervisorDecisionOutcome::Conflict {
                overview.conflicts_count += 1;
                continue;
            }
            match &decision.action {
                Action::Approve { .. } => overview.approved_count += 1,
                Action::Reject { .. } => overview.rejected_count += 1,
                Action::Answer { .. } => overview.answered_count += 1,
                Action::Notify {
                    kind: SupervisorNoticeKind::HungToolCall,
                    ..
                } => overview.hung_notices_count += 1,
                Action::Notify {
                    kind: SupervisorNoticeKind::UsageWarning,
                    ..
                } => overview.usage_warnings_count += 1,
                Action::Direct { .. }
                | Action::ProposeArchive { .. }
                | Action::ProposeModel { .. }
                | Action::ProposeReview { .. } => {}
            }
        }
        overview.open_proposals_count = proposals
            .iter()
            .filter(|proposal| proposal.status == SupervisorProposalStatus::Pending)
            .count();
        overview
    }
}
