//! The `loom-text/1` event projection.
//!
//! One event becomes a fixed `kind` word and a `body` string. Text output is
//! `<seq> <kind> <body>\n` with the body escaped so it can never span a line;
//! JSON output reuses the same two fields, so the two formats can never drift.
//! Every kind and every fallback variant name is an explicit match arm spelled
//! exactly like its snake_case serde name: no `Debug` output reaches a user.

use loom_core::{
    AgentMessageKind, AgentSessionState, DelegatedTaskStatus, EventSequence, LimitStatus,
    ProjectWorktreeCleanupDisposition, ProjectWorktreeRecord, ProjectWorktreeStatus, Timestamp,
};
use loom_model::ToolCall;
use loom_protocol::{AgentEvent, AgentRunState, ServerEvent, ToolResult};
use serde_json::Value;

/// One projected event: the fixed kind word and the unescaped body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Rendered {
    pub kind: &'static str,
    pub body: String,
}

/// Keeps the first and last halves of a string that is over budget, rounded to
/// UTF-8 character boundaries, with the exact byte count of what was dropped in
/// between.
pub(crate) fn bound(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let half = budget / 2;
    let mut head_end = half.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - (budget - half);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}[... {omitted} bytes omitted ...]{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// Escapes a body so it cannot contain a raw newline and cannot be mistaken for
/// a second field.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\u{0}'..='\u{1f}' | '\u{7f}' => {
                escaped.push_str(&format!("\\x{:02X}", character as u32));
            }
            other => escaped.push(other),
        }
    }
    escaped
}

/// The single physical line of one event.
pub(crate) fn line(sequence: EventSequence, rendered: &Rendered) -> String {
    let body = escape(&rendered.body);
    if body.is_empty() {
        format!("{sequence} {}\n", rendered.kind)
    } else {
        format!("{sequence} {} {body}\n", rendered.kind)
    }
}

/// The single physical line of one `peek` event: the time the line reports,
/// then the sequence, kind, and body of [`line`].
///
/// `peek` is the verb that answers "what happened and when", so its line carries
/// the time before the kind; `events` keeps the `<seq> <kind> <body>` shape of
/// its documented follow output.
pub(crate) fn line_at(sequence: EventSequence, at: Timestamp, rendered: &Rendered) -> String {
    let at = format_timestamp(at);
    let body = escape(&rendered.body);
    if body.is_empty() {
        format!("{sequence} {at} {}\n", rendered.kind)
    } else {
        format!("{sequence} {at} {} {body}\n", rendered.kind)
    }
}

/// The time an event records for itself, or `None` when it carries none.
///
/// The wire envelope carries no timestamp of its own, so a caller names the time
/// an event reports and falls back to the time the client read it. Activities and
/// run snapshots are the events that record one.
pub(crate) fn event_time(event: &ServerEvent) -> Option<Timestamp> {
    let ServerEvent::Agent { event } = event else {
        return None;
    };
    match event {
        AgentEvent::RunStarted { snapshot } => Some(snapshot.started_at),
        AgentEvent::RunCompleted { snapshot } => {
            Some(snapshot.completed_at.unwrap_or(snapshot.updated_at))
        }
        AgentEvent::ActivityRecorded { activity, .. } => {
            Some(activity.completed_at.unwrap_or(activity.started_at))
        }
        _ => None,
    }
}

/// A duration the way the desktop client labels one: milliseconds below a
/// second, one decimal of a second below a minute, and minutes with whole
/// seconds above it.
pub(crate) fn format_duration(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        format!("{milliseconds}ms")
    } else if milliseconds < 60_000 {
        format!("{:.1}s", milliseconds as f64 / 1_000.0)
    } else {
        format!(
            "{}m {}s",
            milliseconds / 60_000,
            (milliseconds % 60_000) / 1_000
        )
    }
}

/// A recorded time as RFC 3339 in UTC with milliseconds, so a line can be
/// compared with a log without knowing the reader's time zone.
pub(crate) fn format_timestamp(at: Timestamp) -> String {
    const MILLIS_PER_DAY: u64 = 86_400_000;
    let millis = at.as_unix_millis();
    let (year, month, day) = civil_date((millis / MILLIS_PER_DAY) as i64);
    let of_day = millis % MILLIS_PER_DAY;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        (of_day % 3_600_000) / 60_000,
        (of_day % 60_000) / 1_000,
        of_day % 1_000
    )
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
///
/// Howard Hinnant's `civil_from_days`: the era starts in March, which puts the
/// leap day at the end of a year and keeps the month arithmetic linear.
fn civil_date(days_since_epoch: i64) -> (i64, i64, i64) {
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = match shifted_month < 10 {
        true => shifted_month + 3,
        false => shifted_month - 9,
    };
    let year = match month <= 2 {
        true => year_of_era + era * 400 + 1,
        false => year_of_era + era * 400,
    };
    (year, month, day)
}

/// The value a redacted field prints instead of its content.
const REDACTED: &str = "[redacted]";

/// How much of a running tool call's arguments `status` prints. It is smaller
/// than the `--max-bytes` budget of an event payload because the line is a
/// summary of the run, not a transcript of it.
pub(crate) const RUNNING_ARGUMENTS_BYTES: usize = 512;

/// The key fragments that name a credential, so the value under one is never
/// printed. `key` covers `api_key`, `apikey`, `access_key`, and `private_key`.
const CREDENTIAL_KEY_PARTS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
    "cookie",
    "key",
];

/// The prefixes a credential carries whatever key it is stored under, so an API
/// key pasted into an argument, or an authorization header, is redacted too.
const CREDENTIAL_VALUE_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "bearer ",
];

fn is_credential_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    CREDENTIAL_KEY_PARTS.iter().any(|part| key.contains(part))
}

fn carries_credential(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    CREDENTIAL_VALUE_PREFIXES
        .iter()
        .any(|prefix| value.starts_with(prefix))
}

/// The copy of `arguments` that can be printed: the value under a credential key,
/// and a string that starts with a credential prefix, is replaced by
/// `[redacted]`.
pub(crate) fn redacted_arguments(arguments: &Value) -> Value {
    match arguments {
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| {
                    let value = match is_credential_key(key) {
                        true => Value::String(REDACTED.to_owned()),
                        false => redacted_arguments(value),
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redacted_arguments).collect()),
        Value::String(text) if carries_credential(text) => Value::String(REDACTED.to_owned()),
        other => other.clone(),
    }
}

/// The arguments of a tool call as one escaped line part: credentials are
/// redacted before the JSON is bounded, so no secret is printed even when the
/// payload is longer than the budget.
pub(crate) fn arguments_text(arguments: &Value, budget: usize) -> String {
    escape(&bound(&json_text(&redacted_arguments(arguments)), budget))
}

/// The JSON object one event becomes in `--format jsonl`.
pub(crate) fn json_line(
    sequence: EventSequence,
    stream_epoch: Option<&str>,
    session_id: &str,
    rendered: &Rendered,
    event: &ServerEvent,
) -> Value {
    serde_json::json!({
        "seq": sequence.value(),
        "stream_epoch": stream_epoch,
        "session_id": session_id,
        "kind": rendered.kind,
        "text": escape(&rendered.body),
        "event": serde_json::to_value(event).unwrap_or(Value::Null),
    })
}

fn body(kind: &'static str, parts: impl IntoIterator<Item = String>) -> Rendered {
    let body = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Rendered { kind, body }
}

fn name(kind: &'static str, value: &str) -> Rendered {
    body(kind, [value.to_owned()])
}

fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn call_arguments(call: &ToolCall, budget: usize) -> String {
    bound(&json_text(&call.arguments), budget)
}

/// Projects one server event with the `--max-bytes` budget for bounded text,
/// which is tool payloads and a project message body.
pub(crate) fn render(event: &ServerEvent, budget: usize) -> Rendered {
    match event {
        ServerEvent::AgentSessionCreated { .. } => body("session_created", []),
        ServerEvent::AgentSessionStateChanged { previous, current } => body(
            "session_state",
            [
                session_state_name(*previous).to_owned(),
                session_state_name(*current).to_owned(),
            ],
        ),
        ServerEvent::AgentSessionRenamed { name: renamed, .. } => name("session_renamed", renamed),
        ServerEvent::AgentSessionGoalChanged { goal, .. } => match goal {
            Some(goal) => name("session_goal", goal),
            None => name("session_goal", "cleared"),
        },
        ServerEvent::AgentSessionTitleSourceChanged { source, .. } => {
            body("session_title_source", [source_name(*source).to_owned()])
        }
        ServerEvent::AgentSessionIntendedModelChanged {
            model, thinking, ..
        } => match model {
            Some(model) => {
                let mut fields = vec![model.clone()];
                if let Some(level) = thinking {
                    fields.push(format!("thinking={level}"));
                }
                body("session_intended_model", fields)
            }
            None => body("session_intended_model", ["cleared".to_owned()]),
        },
        ServerEvent::AgentSessionArchived { .. } => body("session_archived", []),
        ServerEvent::AgentSessionRestored { .. } => body("session_restored", []),
        ServerEvent::Agent { event } => render_agent(event, budget),
        ServerEvent::ProjectAgentCreated { agent } => {
            let parent = agent.parent_session_id.map(|parent| parent.to_string());
            body(
                "project_child_created",
                [
                    "project".to_owned(),
                    agent.project_id.to_string(),
                    "child".to_owned(),
                    agent.session_id.to_string(),
                    "parent".to_owned(),
                    or_dash(parent.as_deref()).to_owned(),
                    "depth".to_owned(),
                    agent.depth.to_string(),
                    "state".to_owned(),
                    session_state_name(agent.state).to_owned(),
                ],
            )
        }
        ServerEvent::ProjectAgentUpdated { agent } => body(
            "project_child_state_changed",
            [
                "project".to_owned(),
                agent.project_id.to_string(),
                "child".to_owned(),
                agent.session_id.to_string(),
                "state".to_owned(),
                session_state_name(agent.state).to_owned(),
            ],
        ),
        ServerEvent::ProjectTaskUpdated { task } => body(
            "project_task_updated",
            [
                "project".to_owned(),
                task.project_id.to_string(),
                "task".to_owned(),
                task.task_id.to_string(),
                task_status_name(task.status).to_owned(),
                "child".to_owned(),
                task.target_session_id.to_string(),
                task.child_name.clone(),
            ],
        ),
        ServerEvent::ProjectAgentMessageAccepted { message } => body(
            "project_message",
            [
                "project".to_owned(),
                message.project_id.to_string(),
                "message".to_owned(),
                message.message_id.to_string(),
                message_kind_name(message.kind).to_owned(),
                "from".to_owned(),
                message.sender_session_id.to_string(),
                "to".to_owned(),
                message.target_session_id.to_string(),
                "seq".to_owned(),
                message.project_sequence.to_string(),
                bound(&message.body, budget),
            ],
        ),
        ServerEvent::ProjectChildWorktreeUpdated { worktree } => render_worktree(worktree),
        other => name("event", server_event_name(other)),
    }
}

fn render_agent(event: &AgentEvent, budget: usize) -> Rendered {
    match event {
        AgentEvent::RunStarted { snapshot } => body(
            "run_started",
            [
                snapshot.id.to_string(),
                run_state_name(snapshot.state).to_owned(),
            ],
        ),
        AgentEvent::ModelChanged { model, .. } => {
            body("model_changed", [model.as_str().to_owned()])
        }
        AgentEvent::PlanProposed { plan, .. } => body("plan", [plan.steps.len().to_string()]),
        AgentEvent::StepStarted { run_id, index, .. } => {
            body("step_started", [run_id.to_string(), index.to_string()])
        }
        AgentEvent::StepCompleted { run_id, index, .. } => {
            body("step_completed", [run_id.to_string(), index.to_string()])
        }
        AgentEvent::ProviderError { error, .. } => body(
            "error",
            [
                "provider".to_owned(),
                error.code.to_string(),
                error.message.clone(),
            ],
        ),
        AgentEvent::ContextError { error, .. } => body(
            "error",
            [
                "context".to_owned(),
                error.code.to_string(),
                error.message.clone(),
            ],
        ),
        AgentEvent::RecoveryRequired { reason, .. } => {
            body("error", ["recovery".to_owned(), reason.clone()])
        }
        AgentEvent::AssistantMessageDelta { text, .. } => name("assistant", text),
        AgentEvent::ReasoningDelta { text, .. } => name("reasoning", text),
        AgentEvent::UserMessage { text, .. } => name("user", text),
        AgentEvent::NeedsInput { prompt, .. } => name("question", prompt),
        AgentEvent::ToolCallRequested { call, .. } => body(
            "tool_call",
            [call.name.clone(), call_arguments(call, budget)],
        ),
        AgentEvent::ToolApprovalRequired { call, .. } => body(
            "pending_approval",
            [call.name.clone(), call_arguments(call, budget)],
        ),
        AgentEvent::ToolApprovalDecided {
            tool_call_id,
            decision,
            ..
        } => body(
            "approval_decided",
            [
                tool_call_id.to_string(),
                approval_name(*decision).to_owned(),
            ],
        ),
        AgentEvent::ToolCallStarted { call, .. } => {
            body("tool_start", [call.name.clone(), call.id.to_string()])
        }
        AgentEvent::ToolOutputChunk {
            tool_call_id,
            chunk,
            ..
        } => body(
            "tool_output",
            [tool_call_id.to_string(), bound(chunk, budget)],
        ),
        AgentEvent::ToolCallCompleted { result, .. } => tool_done(result, budget),
        AgentEvent::RunLimitReached { run_id, status } => body(
            "limit",
            [run_id.to_string(), json_text(&json_value(status))],
        ),
        AgentEvent::RunStateChanged { run_id, state } => body(
            "run_state",
            [run_id.to_string(), run_state_name(*state).to_owned()],
        ),
        AgentEvent::RunCompleted { snapshot } => body(
            "run_completed",
            [
                snapshot.id.to_string(),
                run_state_name(snapshot.state).to_owned(),
                snapshot.summary.clone().unwrap_or_default(),
            ],
        ),
        other => name("event", agent_event_name(other)),
    }
}

fn tool_done(result: &ToolResult, budget: usize) -> Rendered {
    let outcome = if result.success { "ok" } else { "error" };
    body(
        "tool_done",
        [
            result.tool_call_id.to_string(),
            outcome.to_owned(),
            bound(&result.output, budget),
        ],
    )
}

fn json_value(status: &LimitStatus) -> Value {
    serde_json::to_value(status).unwrap_or(Value::Null)
}

/// The `-` placeholder this projection uses for an absent value.
fn or_dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

/// Projects one worktree record.
///
/// The kind names the lifecycle step the record's status carries: `integrating`
/// is `project_integration_started`, `integrated` is
/// `project_integration_completed`, `conflict` is `project_integration_conflict`,
/// the cleanup statuses (`cleanup_pending`, `retained`, `removed`) share
/// `project_worktree_cleanup`, and every other status is
/// `project_worktree_updated`. The body therefore always carries the identity of
/// the checkout and its revisions, and appends the conflict paths, the cleanup
/// disposition, and the note of a record that has them, because a forced
/// discard records there what it threw away.
fn render_worktree(worktree: &ProjectWorktreeRecord) -> Rendered {
    let mut parts = vec![
        "project".to_owned(),
        worktree.project_id.to_string(),
        "worktree".to_owned(),
        worktree.worktree_name.clone(),
        worktree_status_name(worktree.status).to_owned(),
        "task".to_owned(),
        worktree.task_id.to_string(),
        worktree.relative_path.clone(),
        "base".to_owned(),
        worktree.base_revision.clone(),
        "result".to_owned(),
        or_dash(worktree.result_revision.as_deref()).to_owned(),
        "integrated".to_owned(),
        or_dash(worktree.integrated_revision.as_deref()).to_owned(),
    ];
    if !worktree.conflict_paths.is_empty() {
        parts.push("conflicts".to_owned());
        parts.push(worktree.conflict_paths.join(","));
    }
    // Only a cleanup step has a disposition: the statuses that reach here are
    // the ones the cleanup verb records.
    if matches!(
        worktree.status,
        ProjectWorktreeStatus::CleanupPending
            | ProjectWorktreeStatus::Retained
            | ProjectWorktreeStatus::Removed
    ) {
        parts.push("disposition".to_owned());
        parts.push(or_dash(worktree.cleanup_disposition.map(cleanup_disposition_name)).to_owned());
    }
    if let Some(note) = &worktree.error {
        parts.push("note".to_owned());
        parts.push(note.clone());
    }
    body(worktree_kind(worktree.status), parts)
}

/// The kind word of a worktree status: the lifecycle step the status records.
const fn worktree_kind(status: ProjectWorktreeStatus) -> &'static str {
    match status {
        ProjectWorktreeStatus::Integrating => "project_integration_started",
        ProjectWorktreeStatus::Integrated => "project_integration_completed",
        ProjectWorktreeStatus::Conflict => "project_integration_conflict",
        ProjectWorktreeStatus::CleanupPending
        | ProjectWorktreeStatus::Retained
        | ProjectWorktreeStatus::Removed => "project_worktree_cleanup",
        ProjectWorktreeStatus::Creating
        | ProjectWorktreeStatus::Ready
        | ProjectWorktreeStatus::Stale
        | ProjectWorktreeStatus::RecoveryRequired => "project_worktree_updated",
    }
}

pub(crate) const fn session_state_name(state: AgentSessionState) -> &'static str {
    match state {
        AgentSessionState::Idle => "idle",
        AgentSessionState::Queued => "queued",
        AgentSessionState::Planning => "planning",
        AgentSessionState::AwaitingApproval => "awaiting_approval",
        AgentSessionState::Paused => "paused",
        AgentSessionState::Executing => "executing",
        AgentSessionState::Evaluating => "evaluating",
        AgentSessionState::NeedsInput => "needs_input",
        AgentSessionState::Completed => "completed",
        AgentSessionState::Failed => "failed",
        AgentSessionState::Cancelled => "cancelled",
        AgentSessionState::Archived => "archived",
    }
}

/// The status word of a delegated task: the protocol's serde spelling, stated
/// explicitly so a wire rename cannot change the text contract.
pub(crate) const fn task_status_name(status: DelegatedTaskStatus) -> &'static str {
    match status {
        DelegatedTaskStatus::Queued => "queued",
        DelegatedTaskStatus::Running => "running",
        DelegatedTaskStatus::Blocked => "blocked",
        DelegatedTaskStatus::Completed => "completed",
        DelegatedTaskStatus::Failed => "failed",
        DelegatedTaskStatus::Cancelled => "cancelled",
    }
}

/// The cleanup disposition's spelling, stated explicitly for the same reason.
pub(crate) const fn cleanup_disposition_name(
    disposition: ProjectWorktreeCleanupDisposition,
) -> &'static str {
    match disposition {
        ProjectWorktreeCleanupDisposition::Retain => "retain",
        ProjectWorktreeCleanupDisposition::RemoveClean => "remove_clean",
        ProjectWorktreeCleanupDisposition::DiscardChanges => "discard_changes",
    }
}

const fn message_kind_name(kind: AgentMessageKind) -> &'static str {
    match kind {
        AgentMessageKind::Progress => "progress",
        AgentMessageKind::Result => "result",
        AgentMessageKind::Question => "question",
        AgentMessageKind::Blocker => "blocker",
        AgentMessageKind::Direction => "direction",
        AgentMessageKind::Answer => "answer",
    }
}

pub(crate) const fn run_state_name(state: AgentRunState) -> &'static str {
    match state {
        AgentRunState::Planning => "planning",
        AgentRunState::Executing => "executing",
        AgentRunState::AwaitingApproval => "awaiting_approval",
        AgentRunState::Paused => "paused",
        AgentRunState::NeedsInput => "needs_input",
        AgentRunState::Evaluating => "evaluating",
        AgentRunState::Completed => "completed",
        AgentRunState::Failed => "failed",
        AgentRunState::Cancelled => "cancelled",
    }
}

/// The status word of a worktree: the protocol's serde spelling, stated
/// explicitly so a wire rename cannot change the text contract.
pub(crate) const fn worktree_status_name(status: ProjectWorktreeStatus) -> &'static str {
    match status {
        ProjectWorktreeStatus::Creating => "creating",
        ProjectWorktreeStatus::Ready => "ready",
        ProjectWorktreeStatus::Stale => "stale",
        ProjectWorktreeStatus::Conflict => "conflict",
        ProjectWorktreeStatus::Integrating => "integrating",
        ProjectWorktreeStatus::Integrated => "integrated",
        ProjectWorktreeStatus::RecoveryRequired => "recovery_required",
        ProjectWorktreeStatus::CleanupPending => "cleanup_pending",
        ProjectWorktreeStatus::Retained => "retained",
        ProjectWorktreeStatus::Removed => "removed",
    }
}

/// The one `worktree` record line `status --tree` and `project worktrees` print,
/// so a record reads the same in either verb.
///
/// The name and path lead, so the `worktree <name> <path>` header of the
/// single-worktree verbs is already a prefix of this line.
pub(crate) fn worktree_line(worktree: &ProjectWorktreeRecord) -> String {
    format!(
        "worktree {} {} {} {} {} {} {}\n",
        escape(&worktree.worktree_name),
        escape(&worktree.relative_path),
        worktree_status_name(worktree.status),
        worktree.task_id,
        worktree.base_revision,
        worktree.result_revision.as_deref().unwrap_or("-"),
        worktree.integrated_revision.as_deref().unwrap_or("-"),
    )
}

fn source_name(source: loom_core::SessionTitleSource) -> &'static str {
    match source {
        loom_core::SessionTitleSource::Auto => "auto",
        loom_core::SessionTitleSource::Manual => "manual",
    }
}

fn approval_name(decision: loom_protocol::ApprovalDecision) -> &'static str {
    match decision {
        loom_protocol::ApprovalDecision::Approved => "approved",
        loom_protocol::ApprovalDecision::Rejected => "rejected",
    }
}

/// The snake_case name of a server event, for the fallback `event` line.
pub(crate) const fn server_event_name(event: &ServerEvent) -> &'static str {
    match event {
        ServerEvent::ProjectChildWorktreeUpdated { .. } => "project_child_worktree_updated",
        ServerEvent::ProjectTaskUpdated { .. } => "project_task_updated",
        ServerEvent::ProjectAgentMessageAccepted { .. } => "project_agent_message_accepted",
        ServerEvent::ProjectAgentCreated { .. } => "project_agent_created",
        ServerEvent::ProjectAgentUpdated { .. } => "project_agent_updated",
        ServerEvent::AgentSessionCreated { .. } => "agent_session_created",
        ServerEvent::AgentSessionStateChanged { .. } => "agent_session_state_changed",
        ServerEvent::AgentSessionForked { .. } => "agent_session_forked",
        ServerEvent::AgentSessionRenamed { .. } => "agent_session_renamed",
        ServerEvent::AgentSessionGoalChanged { .. } => "agent_session_goal_changed",
        ServerEvent::AgentSessionTitleSourceChanged { .. } => "agent_session_title_source_changed",
        ServerEvent::AgentSessionIntendedModelChanged { .. } => {
            "agent_session_intended_model_changed"
        }
        ServerEvent::AgentSessionArchived { .. } => "agent_session_archived",
        ServerEvent::AgentSessionRestored { .. } => "agent_session_restored",
        ServerEvent::Agent { .. } => "agent",
        ServerEvent::SessionFilesystemChanged { .. } => "session_filesystem_changed",
        ServerEvent::Terminal { .. } => "terminal",
        ServerEvent::Task { .. } => "task",
        ServerEvent::ProviderHealthChanged { .. } => "provider_health_changed",
        ServerEvent::Collaboration { .. } => "collaboration",
        ServerEvent::SessionRosterChanged { .. } => "session_roster_changed",
        ServerEvent::SessionAccessRequested { .. } => "session_access_requested",
        ServerEvent::SessionAccessRequestResolved { .. } => "session_access_request_resolved",
    }
}

/// The snake_case name of an agent event, for the fallback `event` line.
pub(crate) const fn agent_event_name(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::RunStarted { .. } => "run_started",
        AgentEvent::ModelChanged { .. } => "model_changed",
        AgentEvent::PlanProposed { .. } => "plan_proposed",
        AgentEvent::StepStarted { .. } => "step_started",
        AgentEvent::StepCompleted { .. } => "step_completed",
        AgentEvent::ContextInspected { .. } => "context_inspected",
        AgentEvent::ProviderError { .. } => "provider_error",
        AgentEvent::ContextError { .. } => "context_error",
        AgentEvent::AssistantMessageDelta { .. } => "assistant_message_delta",
        AgentEvent::ReasoningDelta { .. } => "reasoning_delta",
        AgentEvent::UserMessage { .. } => "user_message",
        AgentEvent::NeedsInput { .. } => "needs_input",
        AgentEvent::ToolCallRequested { .. } => "tool_call_requested",
        AgentEvent::ToolApprovalRequired { .. } => "tool_approval_required",
        AgentEvent::ToolPolicyEvaluated { .. } => "tool_policy_evaluated",
        AgentEvent::ToolApprovalDecided { .. } => "tool_approval_decided",
        AgentEvent::ToolCallStarted { .. } => "tool_call_started",
        AgentEvent::ToolOutputChunk { .. } => "tool_output_chunk",
        AgentEvent::ToolCallCompleted { .. } => "tool_call_completed",
        AgentEvent::ActivityRecorded { .. } => "activity_recorded",
        AgentEvent::RunUsage { .. } => "run_usage",
        AgentEvent::RunUsageUpdated { .. } => "run_usage_updated",
        AgentEvent::RunLimitReached { .. } => "run_limit_reached",
        AgentEvent::UsageLimitsReported { .. } => "usage_limits_reported",
        AgentEvent::RecoveryRequired { .. } => "recovery_required",
        AgentEvent::RunStateChanged { .. } => "run_state_changed",
        AgentEvent::RunCompleted { .. } => "run_completed",
    }
}
