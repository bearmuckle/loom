//! The control and supervision verbs: `send`, `answer`, `approve`, `deny`,
//! `stop`, `wait`, `status`, `liveness`, and `result`.
//!
//! Every run-scoped verb reads `Collaboration/GetRunRevision` and acts with
//! that revision. `send`, `answer`, `approve`, and `deny` retry once after a
//! `Conflict` because their intent is idempotent; `stop` refuses the conflict
//! unless `--retry-on-conflict` is given, so a stale revision cannot interrupt
//! a run whose state the caller has not seen.
//!
//! `--request-id` names the id of the verb's own mutation, and only of that
//! mutation: the revision reads before it are ordinary fresh-id reads. A
//! repeated key is answered from the worker's idempotency cache, and the
//! `--json` envelope then reports `replayed: true`. `stop --archive` keys its
//! archive under an id derived from the same key, so a replay neither
//! interrupts nor archives twice.

use std::{
    io::Write,
    time::{Duration, Instant},
};

use loom_core::{
    AgentSessionId, AgentSessionState, Capability, ErrorCode, GitFileStatusKind, ProjectSnapshot,
    RequestId, RunControlAction, RunId, RunRevision, SessionRepository, Timestamp, ToolCallId,
    UsageSnapshot,
};
use loom_protocol::{
    ActivityDetail, AgentActivityData, AgentActivityStatus, AgentRunSnapshot,
    AgentRunSnapshotProjection, AgentSessionSnapshotProjection, ClientRequest,
    CollaborationRequest, CollaborationResponse, ProjectRequest, ProjectResponse,
    RepositoryRequest, RepositoryResponse, RunActionOutcome, ServerResponse, SessionRequest,
    SessionResponse, TaskRequest, TaskResponse, UsageRequest, UsageResponse,
};
use serde_json::{Value, json};

use crate::cli::args::{Invocation, StatusFormat, WaitUntil};
use crate::cli::client::Client;
use crate::cli::exit;
use crate::cli::text::{
    self, escape, run_state_name, session_state_name, task_status_name, worktree_line,
};

use super::{Caller, Failure, Outcome, child_models, derived_id, emit, handshake};

/// How long `wait` waits before its first poll returns nothing new.
const WAIT_MIN_DELAY: Duration = Duration::from_millis(250);
/// The longest `wait` sleeps between polls.
const WAIT_MAX_DELAY: Duration = Duration::from_secs(2);

/// `send`: a follow-up direction to the run.
pub(super) async fn send<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    run_id: RunId,
    text: &str,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let outcome = act(
        &mut caller,
        run_id,
        true,
        request_id,
        "direct the agent",
        |expected| {
            ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
                run_id,
                expected,
                text: text.to_owned(),
            })
        },
    )
    .await?;
    finish_action(
        invocation,
        "send",
        None,
        &outcome,
        caller.primary,
        caller.replayed(),
        out,
    )
}

/// `answer`: the answer to the question the run waits on.
pub(super) async fn answer<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    run_id: RunId,
    text: &str,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let outcome = act(
        &mut caller,
        run_id,
        true,
        request_id,
        "answer the agent question",
        |expected| {
            ClientRequest::Collaboration(CollaborationRequest::AnswerAgentQuestion {
                run_id,
                expected,
                text: text.to_owned(),
            })
        },
    )
    .await?;
    finish_action(
        invocation,
        "answer",
        None,
        &outcome,
        caller.primary,
        caller.replayed(),
        out,
    )
}

/// `approve`: approve the blocked tool call.
pub(super) async fn approve<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    run_id: RunId,
    tool_call_id: ToolCallId,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let outcome = act(
        &mut caller,
        run_id,
        true,
        request_id,
        "approve the tool call",
        |expected| {
            ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                run_id,
                expected,
                action: RunControlAction::Approve { tool_call_id },
            })
        },
    )
    .await?;
    finish_action(
        invocation,
        "approve",
        Some(tool_call_id),
        &outcome,
        caller.primary,
        caller.replayed(),
        out,
    )
}

/// `deny`: reject the blocked tool call with an optional reason.
pub(super) async fn deny<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    run_id: RunId,
    tool_call_id: ToolCallId,
    reason: Option<&str>,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let outcome = act(
        &mut caller,
        run_id,
        true,
        request_id,
        "deny the tool call",
        |expected| {
            ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                run_id,
                expected,
                action: RunControlAction::Reject {
                    tool_call_id,
                    reason: reason.map(str::to_owned),
                },
            })
        },
    )
    .await?;
    finish_action(
        invocation,
        "deny",
        Some(tool_call_id),
        &outcome,
        caller.primary,
        caller.replayed(),
        out,
    )
}

/// `stop`: interrupt the run, and archive the session afterwards when asked.
/// A stale revision is refused unless `--retry-on-conflict` is given.
pub(super) async fn stop<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    run_id: RunId,
    archive: Option<AgentSessionId>,
    retry_on_conflict: bool,
    request_id: Option<RequestId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let outcome = act(
        &mut caller,
        run_id,
        retry_on_conflict,
        request_id,
        "stop the run",
        |expected| {
            ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                run_id,
                expected,
                action: RunControlAction::Interrupt,
            })
        },
    )
    .await?;
    let RunActionOutcome::Accepted { run, revision, .. } = &outcome else {
        unreachable!("a conflict is reported by `act`")
    };
    let mut archived = false;
    if let Some(session_id) = archive {
        // The archive is keyed by an id derived from the interrupt's key, so a
        // repeated `stop --archive` replays both mutations instead of
        // interrupting and archiving a second time. Without a key the
        // derivation answers a fresh id, as an unkeyed command always did.
        let (request_id, response) = caller
            .call_with_id(
                derived_id(request_id, "archive"),
                ClientRequest::Session(SessionRequest::ArchiveAgentSession { session_id }),
            )
            .await?;
        match response {
            ServerResponse::Session(SessionResponse::AgentSessionArchived(_)) => archived = true,
            _ => return Err(Failure::unexpected(request_id, "session archive")),
        }
    }
    let state = run_state_name(run.state);
    if !invocation.globals.json {
        emit(out, &format!("stopped {} {state}\n", run.id))?;
        if archived {
            emit(
                out,
                &format!("archived {}\n", archive.expect("archived names a session")),
            )?;
        }
    }
    let data = json!({
        "action": "stop",
        "run": run_value(run),
        "revision": revision,
        "archived": archive.filter(|_| archived).map(|id| id.to_string()),
    });
    Ok(Outcome::new(data, caller.primary).with_replayed(caller.replayed()))
}

/// Reads the run's current revision.
async fn revision<C: Client>(
    caller: &mut Caller<'_, C>,
    run_id: RunId,
) -> Result<RunRevision, Failure> {
    let (request_id, response) = caller
        .call(ClientRequest::Collaboration(
            CollaborationRequest::GetRunRevision { run_id },
        ))
        .await?;
    match response {
        ServerResponse::Collaboration(CollaborationResponse::RunRevision { revision, .. }) => {
            Ok(revision)
        }
        _ => Err(Failure::unexpected(request_id, "run revision")),
    }
}

/// Reads the revision, sends one run action, and retries once after a conflict
/// when `retry` allows it. `project send` shares it, so a direction to a
/// delegated child's run has exactly the rules of `send`.
pub(super) async fn act<C: Client, F>(
    caller: &mut Caller<'_, C>,
    run_id: RunId,
    retry: bool,
    request_id: Option<RequestId>,
    what: &str,
    make: F,
) -> Result<RunActionOutcome, Failure>
where
    F: Fn(RunRevision) -> ClientRequest,
{
    // The caller's key, when it named one, is the id of this mutation; without
    // a key every attempt is a new request.
    let key = request_id.unwrap_or_default();
    let expected = revision(caller, run_id).await?;
    let (request_id, response) = caller.call_with_id(key, make(expected)).await?;
    let outcome = run_action(request_id, response)?;
    if matches!(outcome, RunActionOutcome::Conflict { .. }) {
        if !retry {
            return Err(Failure::conflict(
                request_id,
                format!(
                    "the run moved since it was read; refusing to {what} against a stale revision \
                     (pass --retry-on-conflict to re-read and retry)"
                ),
            ));
        }
        // The caller's intent is idempotent, so re-read once and act again. The
        // retry is a new request: the worker caches the answer it gave the
        // first attempt under that key, and a retry carrying a re-read revision
        // is a different request, so reusing the key would only be refused as a
        // key reused for another mutation. A conflict applied nothing, so a
        // fresh id is safe.
        let refreshed = revision(caller, run_id).await?;
        let (request_id, response) = caller.call(make(refreshed)).await?;
        let outcome = run_action(request_id, response)?;
        if matches!(outcome, RunActionOutcome::Conflict { .. }) {
            return Err(Failure::conflict(
                request_id,
                format!("the run moved again while trying to {what}"),
            ));
        }
        return Ok(outcome);
    }
    Ok(outcome)
}

fn run_action(
    request_id: RequestId,
    response: ServerResponse,
) -> Result<RunActionOutcome, Failure> {
    match response {
        ServerResponse::Collaboration(CollaborationResponse::RunAction(outcome)) => Ok(*outcome),
        _ => Err(Failure::unexpected(request_id, "run action")),
    }
}

/// Emits the text and payload of one accepted run action.
pub(super) fn finish_action(
    invocation: &Invocation,
    action: &str,
    tool_call_id: Option<ToolCallId>,
    outcome: &RunActionOutcome,
    request_id: Option<RequestId>,
    replayed: bool,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let RunActionOutcome::Accepted { run, revision, .. } = outcome else {
        unreachable!("a conflict is reported by `act`")
    };
    let state = run_state_name(run.state);
    if !invocation.globals.json {
        match (action, tool_call_id) {
            ("send", _) => emit(out, &format!("sent {} {state}\n", run.id))?,
            ("answer", _) => emit(out, &format!("answered {} {state}\n", run.id))?,
            ("approve", Some(tool_call_id)) => {
                emit(
                    out,
                    &format!("approved {tool_call_id} {} {state}\n", run.id),
                )?;
            }
            ("deny", Some(tool_call_id)) => {
                emit(out, &format!("denied {tool_call_id} {} {state}\n", run.id))?;
            }
            _ => emit(out, &format!("{action} {} {state}\n", run.id))?,
        }
    }
    let mut data = json!({
        "action": action,
        "run": run_value(run),
        "revision": revision,
    });
    if let Some(tool_call_id) = tool_call_id {
        data["tool_call_id"] = json!(tool_call_id.to_string());
    }
    Ok(Outcome::new(data, request_id).with_replayed(replayed))
}

/// The run fields every control verb reports.
fn run_value(run: &AgentRunSnapshot) -> Value {
    json!({
        "id": run.id.to_string(),
        "session_id": run.session_id.to_string(),
        "state": run_state_name(run.state),
        "attempt_id": run.attempt_id.to_string(),
        "control_revision": run.control_revision,
    })
}

/// `wait`: poll until the run blocks or reaches a terminal state.
///
/// A blocked observation is exit `3`; any terminal state is exit `0`, whether
/// the run completed, failed, or was cancelled, because `data.state` (and the
/// text line) names the outcome. The deadline is exit `4`.
pub(super) async fn wait<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    session_id: AgentSessionId,
    until: WaitUntil,
    timeout_secs: u64,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut delay = WAIT_MIN_DELAY;
    loop {
        let (_, projection) = session_projection(&mut caller, session_id).await?;
        let Some(active) = projection.active_run.as_ref() else {
            // A session without a run is not working, so neither mode has a
            // state to observe; the deadline reports that plainly.
            return wait_deadline(caller, session_id, until, timeout_secs);
        };
        let state = active.run.state;
        let blocked = matches!(
            state,
            loom_protocol::AgentRunState::AwaitingApproval
                | loom_protocol::AgentRunState::NeedsInput
        );
        let terminal = matches!(
            state,
            loom_protocol::AgentRunState::Completed
                | loom_protocol::AgentRunState::Failed
                | loom_protocol::AgentRunState::Cancelled
        );
        // A blocked run never reaches a terminal state without a person, so
        // both modes report it at once instead of holding the caller for a
        // decision it was told not to make.
        if blocked || terminal {
            let revision = revision(&mut caller, active.run.id).await?;
            let tool_call_id = active.pending_approval.as_ref().map(|call| call.id);
            let code = wait_exit_code(state);
            if !invocation.globals.json {
                emit(
                    out,
                    &format!("run {} {}\n", active.run.id, run_state_name(state)),
                )?;
                if blocked {
                    emit(
                        out,
                        &format!(
                            "blocked {} {} {}\n",
                            active.run.id,
                            active.run.attempt_id,
                            tool_call_id
                                .map(|id| id.to_string())
                                .unwrap_or_else(|| "-".to_owned())
                        ),
                    )?;
                    // The blocked line names the run and the tool call, but the
                    // exact command that unblocks it is what a supervisor copies.
                    if let Some(command) = approve_command(active.run.id, tool_call_id) {
                        emit(out, &format!("approve {command}\n"))?;
                    }
                }
            }
            let data = json!({
                "session": session_id.to_string(),
                "until": until_name(until),
                "run": run_value(&active.run),
                "run_id": active.run.id.to_string(),
                "state": run_state_name(state),
                "attempt_id": active.run.attempt_id.to_string(),
                "tool_call_id": tool_call_id.map(|id| id.to_string()),
                "approve_command": approve_command(active.run.id, tool_call_id),
                "revision": revision,
                "blocked": blocked,
                "terminal": terminal,
            });
            return Ok(Outcome::new(data, caller.primary).with_code(code));
        }
        let now = Instant::now();
        if now >= deadline {
            return wait_deadline(caller, session_id, until, timeout_secs);
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(delay.min(remaining)).await;
        delay = (delay * 2).min(WAIT_MAX_DELAY);
    }
}

/// The exact command that approves `tool_call_id` of `run_id`, so a blocked
/// report carries what a supervisor copies instead of only the ids.
fn approve_command(run_id: RunId, tool_call_id: Option<ToolCallId>) -> Option<String> {
    tool_call_id
        .map(|tool_call_id| format!("loom-cli approve --run {run_id} --tool-call {tool_call_id}"))
}

/// The timeout failure `wait` reports when the deadline passes first.
fn wait_deadline<C: Client>(
    caller: Caller<'_, C>,
    session_id: AgentSessionId,
    until: WaitUntil,
    timeout_secs: u64,
) -> Result<Outcome, Failure> {
    Err(Failure::Timeout {
        request_id: caller.primary,
        message: format!(
            "session {session_id} did not reach {} within {timeout_secs}s",
            until_name(until)
        ),
    })
}

/// The exit code an observed run state reports: a pending approval or question
/// is `3`, and every terminal state is `0` whatever the run outcome, because
/// the reported state distinguishes completed, failed, and cancelled.
fn wait_exit_code(state: loom_protocol::AgentRunState) -> i32 {
    match state {
        loom_protocol::AgentRunState::AwaitingApproval
        | loom_protocol::AgentRunState::NeedsInput => exit::BLOCKED,
        _ => exit::OK,
    }
}

fn until_name(until: WaitUntil) -> &'static str {
    match until {
        WaitUntil::Blocked => "blocked",
        WaitUntil::Terminal => "terminal",
    }
}

/// `status`: the session and its latest run, derived into a declaration, plus
/// the project projection when `--tree` asks for it.
pub(super) async fn status<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    session_id: AgentSessionId,
    format: StatusFormat,
    tree: bool,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    let negotiated = handshake(&mut caller, &invocation.verb).await?;
    let (_, projection) = session_projection(&mut caller, session_id).await?;
    // The usage read is optional: an older worker or a token without
    // `ReadUsage` still gets the rest of the status, and Jev is then unknown.
    let jev = match negotiated.capabilities.contains(Capability::ReadUsage) {
        true => session_jev_usage(&mut caller, session_id).await,
        false => None,
    };
    let run = projection.active_run.as_ref().map(|active| &active.run);
    let running = projection.active_run.as_ref().and_then(running_tool);
    let declaration = declaration(run.map(|run| run.state));
    let state = run.map(|run| run_state_name(run.state)).unwrap_or("idle");
    let project = match tree {
        true => Some(project_tree(&mut caller, session_id, &projection).await?),
        false => None,
    };
    if !invocation.globals.json {
        match format {
            StatusFormat::Verb => emit(
                out,
                &format!(
                    "{declaration}: {state} {}\n",
                    run.map(|run| run.id.to_string())
                        .unwrap_or_else(|| "-".to_owned())
                ),
            )?,
            StatusFormat::Text => {
                emit(
                    out,
                    &format!(
                        "session {} {} {}\n",
                        projection.session.id,
                        session_state_name(projection.session.state),
                        escape(&projection.session.name)
                    ),
                )?;
                if let Some(active) = &projection.active_run {
                    emit(
                        out,
                        &format!(
                            "run {} {}\n",
                            active.run.id,
                            run_state_name(active.run.state)
                        ),
                    )?;
                    // The tool a run is executing is what "working" means in
                    // practice, so the line names it with how long it has been
                    // running and the arguments it was called with.
                    if let Some(tool) = &running {
                        emit(
                            out,
                            &format!(
                                "tool {} {} {} {}\n",
                                escape(&tool.name),
                                tool.id,
                                tool.elapsed(),
                                tool.arguments()
                            ),
                        )?;
                    }
                    // The tree reports the requested session's pending
                    // decision once, as a `decision` line.
                    if project.is_none()
                        && let Some(pending) = &active.pending_approval
                    {
                        emit(out, &format!("pending {}\n", pending.id))?;
                    }
                }
                if let Some(project) = &project {
                    emit_project(out, project)?;
                }
                if let Some(jev) = jev.as_ref().filter(|jev| jev.calls > 0) {
                    emit(out, &format!("{}\n", jev.line()))?;
                }
            }
        }
    }
    let mut data = json!({
        "session": projection.session,
        "run": projection.active_run.as_ref().map(|active| run_value(&active.run)),
        "state": state,
        "verdict": declaration,
        "declaration": format!(
            "{declaration}: {state} {}",
            run.map(|run| run.id.to_string())
                .unwrap_or_else(|| "-".to_owned())
        ),
        "pending_tool_call": projection
            .active_run
            .as_ref()
            .and_then(|active| active.pending_approval.as_ref().map(|call| call.id.to_string())),
        "running_tool": running.as_ref().map(RunningTool::value),
        // Every `jev_*` field is null when the usage could not be read, so 0
        // always means "no decide call" and never "unknown".
        "jev_calls": jev.as_ref().map(|jev| jev.calls),
        "jev_tokens": jev.as_ref().map(JevUsage::total_tokens),
        "jev_input_tokens": jev.as_ref().map(|jev| jev.input_tokens),
        "jev_output_tokens": jev.as_ref().map(|jev| jev.output_tokens),
        "jev_cached_input_tokens": jev.as_ref().map(|jev| jev.cached_input_tokens),
        "jev_model": jev
            .as_ref()
            .map(|jev| jev.model.trim())
            .filter(|model| !model.is_empty()),
    });
    if let Some(project) = &project {
        data["project"] = project_value(project);
    }
    Ok(Outcome::new(data, caller.primary))
}

/// The Jev usage one session recorded, as `status` reports it.
///
/// A supervising bot needs to say how much of a session's work was advisory
/// decision calls, and the decision model's tokens are not the chat model's, so
/// they are read from the usage request's own bucket instead of being inferred.
struct JevUsage {
    calls: u64,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    /// The decision model the runs reported, empty when the session total has no
    /// single one.
    model: String,
}

impl JevUsage {
    /// The figures of a session usage snapshot; zero calls when the session
    /// made no counted decide call.
    fn from_usage(usage: &UsageSnapshot) -> Self {
        let decider = &usage.decider;
        Self {
            calls: decider.calls,
            input_tokens: decider.input_tokens,
            output_tokens: decider.output_tokens,
            cached_input_tokens: decider.cached_input_tokens,
            model: decider.model.clone(),
        }
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// The one line a supervisor reads: the call count, the tokens Jev reported,
    /// and the model when the session named one.
    fn line(&self) -> String {
        let mut line = format!(
            "jev {} call{} {} in / {} out",
            self.calls,
            if self.calls == 1 { "" } else { "s" },
            self.input_tokens,
            self.output_tokens
        );
        if !self.model.trim().is_empty() {
            line.push(' ');
            line.push_str(self.model.trim());
        }
        line
    }
}

/// Reads the session's Jev usage, which `status` reports so a supervisor can say
/// how many decide calls a session made and what they cost.
///
/// The usage request is a separate read from the session projection: the
/// projection carries the run, and the usage bucket is what says how much of the
/// work was advisory decision calls.
///
/// A refused, failed, or unexpected answer is `None` (unknown) rather than a
/// failure, so `status` keeps working against a worker that cannot report it.
async fn session_jev_usage<C: Client>(
    caller: &mut Caller<'_, C>,
    session_id: AgentSessionId,
) -> Option<JevUsage> {
    match caller
        .call(ClientRequest::Usage(UsageRequest::GetSessionUsage {
            session_id,
        }))
        .await
    {
        Ok((_, ServerResponse::Usage(UsageResponse::SessionUsage { usage, .. })))
            if !usage.decider.unreported =>
        {
            Some(JevUsage::from_usage(&usage))
        }
        // A server older than Jev accounting answers without the bucket, so
        // its counts are unknown, not zero.
        Ok(_) | Err(_) => None,
    }
}

/// The tool call a run is executing right now.
///
/// A call that finished, a call parked on an approval or a question, and a run
/// whose newest activity is a model turn are all reported as no running tool:
/// only a started activity that carries a call is one.
struct RunningTool {
    name: String,
    id: ToolCallId,
    /// How long the call has been running when the verb printed it.
    elapsed_ms: u64,
    arguments: Value,
}

impl RunningTool {
    /// The duration the call has been running, as the short label a supervisor
    /// reads without parsing milliseconds.
    fn elapsed(&self) -> String {
        text::format_duration(self.elapsed_ms)
    }

    /// The arguments as one escaped line part: credentials redacted, then
    /// bounded, so no secret and no unbounded payload reaches the output.
    fn arguments(&self) -> String {
        text::arguments_text(&self.arguments, text::RUNNING_ARGUMENTS_BYTES)
    }

    fn value(&self) -> Value {
        json!({
            "name": self.name,
            "tool_call_id": self.id.to_string(),
            "elapsed_ms": self.elapsed_ms,
            "elapsed": self.elapsed(),
            "arguments": self.arguments(),
        })
    }
}

/// The tool call of `active` that is executing, or `None` when nothing is.
fn running_tool(active: &AgentRunSnapshotProjection) -> Option<RunningTool> {
    let activity = active
        .activities
        .iter()
        .filter(|activity| activity.status == AgentActivityStatus::Started)
        .max_by_key(|activity| (activity.timeline_ordinal, activity.started_at))?;
    let call = match &activity.data {
        AgentActivityData::ToolCall { call, .. }
        | AgentActivityData::File { call, .. }
        | AgentActivityData::Search { call, .. }
        | AgentActivityData::Command { call, .. } => call,
        AgentActivityData::ModelTurn { .. } => return None,
    };
    Some(RunningTool {
        name: call.name.clone(),
        id: call.id,
        elapsed_ms: Timestamp::now()
            .as_unix_millis()
            .saturating_sub(activity.started_at.as_unix_millis()),
        arguments: call.arguments.clone(),
    })
}

/// The project projection of one session: the worker's records plus the verdict
/// words and decisions this client derives from them.
struct ProjectTree {
    snapshot: ProjectSnapshot,
    verdict: &'static str,
    decisions: Vec<Decision>,
    /// The project's child models, or `None` when the worker did not report
    /// them.
    child_models: Option<loom_core::ProjectChildModelPolicy>,
}

/// One pending approval or question a project agent waits on.
enum Decision {
    Approval {
        session_id: AgentSessionId,
        run_id: RunId,
        run_state: &'static str,
        tool_call_id: ToolCallId,
        tool_name: String,
    },
    Question {
        session_id: AgentSessionId,
        run_id: RunId,
        run_state: &'static str,
        question: String,
    },
}

impl Decision {
    fn value(&self) -> Value {
        match self {
            Self::Approval {
                session_id,
                run_id,
                run_state,
                tool_call_id,
                tool_name,
            } => json!({
                "session_id": session_id.to_string(),
                "run_id": run_id.to_string(),
                "run_state": run_state,
                "kind": "approval",
                "tool_call_id": tool_call_id.to_string(),
                "tool_name": tool_name,
            }),
            Self::Question {
                session_id,
                run_id,
                run_state,
                question,
            } => json!({
                "session_id": session_id.to_string(),
                "run_id": run_id.to_string(),
                "run_state": run_state,
                "kind": "question",
                "question": question,
            }),
        }
    }
}

/// Reads the project of `session_id`, then the metadata of every blocked agent
/// in it: the project record says an agent waits, but only the session
/// projection says on which approval or question. A failed read is the verb's
/// failure, so a partial tree is never printed.
async fn project_tree<C: Client>(
    caller: &mut Caller<'_, C>,
    session_id: AgentSessionId,
    requested: &AgentSessionSnapshotProjection,
) -> Result<ProjectTree, Failure> {
    let (request_id, response) = caller
        .call(ClientRequest::Project(
            ProjectRequest::GetProjectSnapshotForSession { session_id },
        ))
        .await?;
    let snapshot = match response {
        ServerResponse::Project(ProjectResponse::ProjectSnapshot(snapshot)) => snapshot,
        _ => return Err(Failure::unexpected(request_id, "project snapshot")),
    };
    let verdict = project_verdict(snapshot.agents.iter().map(|agent| agent.state));
    let mut decisions = Vec::new();
    let mut listed = false;
    for agent in &snapshot.agents {
        let decision = if agent.session_id == session_id {
            listed = true;
            pending_decision(requested)
        } else if matches!(
            agent.state,
            AgentSessionState::AwaitingApproval | AgentSessionState::NeedsInput
        ) {
            let (_, projection) = session_projection(caller, agent.session_id).await?;
            pending_decision(&projection)
        } else {
            None
        };
        decisions.extend(decision);
    }
    // A snapshot that does not list the requested session still reports its own
    // decision, after every listed agent's.
    if !listed {
        decisions.extend(pending_decision(requested));
    }
    let child_models = child_models::optional(caller, session_id).await?;
    Ok(ProjectTree {
        snapshot,
        verdict,
        decisions,
        child_models,
    })
}

/// The decision one session waits on, taken from its own projection.
fn pending_decision(projection: &AgentSessionSnapshotProjection) -> Option<Decision> {
    let active = projection.active_run.as_ref()?;
    let session_id = projection.session.id;
    let run_id = active.run.id;
    let run_state = run_state_name(active.run.state);
    if let Some(call) = &active.pending_approval {
        return Some(Decision::Approval {
            session_id,
            run_id,
            run_state,
            tool_call_id: call.id,
            tool_name: call.name.clone(),
        });
    }
    active
        .pending_input
        .clone()
        .map(|question| Decision::Question {
            session_id,
            run_id,
            run_state,
            question,
        })
}

/// The project verdict, which is the first matching word of the per-agent
/// verdicts. `archived` is the last resort, so it only wins when every agent is
/// archived, and a project with no agent at all is `done`.
fn project_verdict(states: impl IntoIterator<Item = AgentSessionState>) -> &'static str {
    let verdicts = states.into_iter().map(agent_verdict).collect::<Vec<_>>();
    for word in ["blocked", "paused", "working", "failed", "done"] {
        if verdicts.contains(&word) {
            return word;
        }
    }
    if verdicts.is_empty() {
        "done"
    } else {
        "archived"
    }
}

/// The verdict word of one session state: the `status` word set plus `archived`.
fn agent_verdict(state: AgentSessionState) -> &'static str {
    match state {
        AgentSessionState::Idle | AgentSessionState::Completed => "done",
        AgentSessionState::Queued
        | AgentSessionState::Planning
        | AgentSessionState::Executing
        | AgentSessionState::Evaluating => "working",
        AgentSessionState::AwaitingApproval | AgentSessionState::NeedsInput => "blocked",
        AgentSessionState::Paused => "paused",
        AgentSessionState::Failed | AgentSessionState::Cancelled => "failed",
        AgentSessionState::Archived => "archived",
    }
}

/// The text lines of the project projection: the project, its root, one line
/// per agent, task, and worktree with that worktree's conflict paths, then the
/// decisions in agent order.
fn emit_project(out: &mut dyn Write, project: &ProjectTree) -> Result<(), Failure> {
    let snapshot = &project.snapshot;
    emit(
        out,
        &format!("project {} {}\n", snapshot.project_id, project.verdict),
    )?;
    if let Some(parent) = &snapshot.parent_project_id {
        emit(out, &format!("parent {parent}\n"))?;
    }
    emit(out, &format!("root {}\n", snapshot.root_session_id))?;
    if let Some(policy) = &project.child_models {
        child_models::emit_policy(out, policy)?;
    }
    for agent in &snapshot.agents {
        emit(
            out,
            &format!(
                "agent {} {} {} {} {}\n",
                agent.session_id,
                agent.depth,
                session_state_name(agent.state),
                agent_verdict(agent.state),
                agent
                    .task_summary
                    .as_deref()
                    .map(escape)
                    .unwrap_or_else(|| "-".to_owned()),
            ),
        )?;
    }
    for task in &snapshot.tasks {
        emit(
            out,
            &format!(
                "task {} {} {}\n",
                task.task_id,
                task_status_name(task.status),
                escape(&task.child_name),
            ),
        )?;
    }
    for worktree in &snapshot.worktrees {
        emit(out, &worktree_line(worktree))?;
        for path in &worktree.conflict_paths {
            emit(
                out,
                &format!(
                    "conflict {} {}\n",
                    escape(&worktree.worktree_name),
                    escape(path)
                ),
            )?;
        }
    }
    for decision in &project.decisions {
        match decision {
            Decision::Approval {
                session_id,
                run_id,
                tool_call_id,
                tool_name,
                ..
            } => emit(
                out,
                &format!(
                    "decision approval {session_id} {run_id} {tool_call_id} {}\n",
                    escape(tool_name)
                ),
            )?,
            Decision::Question {
                session_id,
                run_id,
                question,
                ..
            } => emit(
                out,
                &format!(
                    "decision question {session_id} {run_id} {}\n",
                    escape(question)
                ),
            )?,
        }
    }
    Ok(())
}

/// The `data.project` payload: the protocol records serialized as they are,
/// with the derived verdict on each agent and the derived decisions.
fn project_value(project: &ProjectTree) -> Value {
    let snapshot = &project.snapshot;
    json!({
        "id": snapshot.project_id.to_string(),
        "root_session_id": snapshot.root_session_id.to_string(),
        "parent_project_id": snapshot.parent_project_id.map(|id| id.to_string()),
        "verdict": project.verdict,
        "counts": {
            "agents": snapshot.agents.len(),
            "tasks": snapshot.tasks.len(),
            "worktrees": snapshot.worktrees.len(),
            "decisions": project.decisions.len(),
        },
        "agents": snapshot
            .agents
            .iter()
            .map(|agent| {
                let mut value = serde_json::to_value(agent).unwrap_or(Value::Null);
                if let Some(object) = value.as_object_mut() {
                    object.insert("verdict".to_owned(), json!(agent_verdict(agent.state)));
                }
                value
            })
            .collect::<Vec<_>>(),
        "tasks": snapshot
            .tasks
            .iter()
            .map(|task| serde_json::to_value(task).unwrap_or(Value::Null))
            .collect::<Vec<_>>(),
        "worktrees": snapshot
            .worktrees
            .iter()
            .map(|worktree| serde_json::to_value(worktree).unwrap_or(Value::Null))
            .collect::<Vec<_>>(),
        "decisions": project
            .decisions
            .iter()
            .map(Decision::value)
            .collect::<Vec<_>>(),
        "child_models": project.child_models.as_ref().map(child_models::policy_value),
    })
}

/// The declaration word derived from a run state. No worker writes this; the
/// client derives it, and `status --format verb` prints it.
fn declaration(state: Option<loom_protocol::AgentRunState>) -> &'static str {
    use loom_protocol::AgentRunState;
    match state {
        None | Some(AgentRunState::Completed) => "done",
        Some(AgentRunState::Planning)
        | Some(AgentRunState::Executing)
        | Some(AgentRunState::Evaluating) => "working",
        Some(AgentRunState::AwaitingApproval) | Some(AgentRunState::NeedsInput) => "blocked",
        Some(AgentRunState::Paused) => "paused",
        Some(AgentRunState::Failed) | Some(AgentRunState::Cancelled) => "failed",
    }
}

/// `liveness`: whether the session is alive, dead, gone, or unknown.
pub(super) async fn liveness<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    session_id: AgentSessionId,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let response = session_projection(&mut caller, session_id).await;
    let (verdict, state, code) = match response {
        Ok((_, projection)) => {
            let state = projection.session.state;
            let verdict = if matches!(
                state,
                AgentSessionState::Archived
                    | AgentSessionState::Completed
                    | AgentSessionState::Failed
                    | AgentSessionState::Cancelled
            ) {
                "dead"
            } else {
                "alive"
            };
            (verdict, Some(state), exit::OK)
        }
        // A transport failure never becomes `gone`: the worker was not reached,
        // so its answer is unknown rather than a missing session.
        Err(Failure::Transport { .. }) => ("unknown", None, exit::UNREACHABLE),
        Err(Failure::Server { error, .. }) if error.code == ErrorCode::NotFound => {
            ("gone", None, exit::GONE)
        }
        Err(other) => return Err(other),
    };
    if !invocation.globals.json {
        emit(out, &format!("liveness {verdict} {session_id}\n"))?;
    }
    let data = json!({
        "session": session_id.to_string(),
        "verdict": verdict,
        "state": state.map(session_state_name),
    });
    Ok(Outcome::new(data, caller.primary).with_code(code))
}

/// `result`: branch, head, diffstat, changed paths, and task evidence.
pub(super) async fn result<C: Client>(
    client: &mut C,
    invocation: &Invocation,
    session_id: AgentSessionId,
    task: Option<loom_core::TaskId>,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let mut caller = Caller::new(client);
    handshake(&mut caller, &invocation.verb).await?;
    let (request_id, response) = caller
        .call(ClientRequest::Repository(
            RepositoryRequest::ListSessionRepositories { session_id },
        ))
        .await?;
    let repositories = match response {
        ServerResponse::Repository(RepositoryResponse::SessionRepositories { repositories }) => {
            repositories
        }
        _ => return Err(Failure::unexpected(request_id, "session repositories")),
    };
    let mut reported = Vec::new();
    for repository in &repositories {
        reported.push(repository_result(&mut caller, session_id, repository).await?);
    }
    let evidence = match task {
        Some(task_id) => {
            let (request_id, response) = caller
                .call(ClientRequest::Task(TaskRequest::GetSessionTaskEvidence {
                    session_id,
                    task_id,
                }))
                .await?;
            match response {
                ServerResponse::Task(TaskResponse::TaskEvidence { evidence }) => evidence,
                _ => return Err(Failure::unexpected(request_id, "task evidence")),
            }
        }
        None => Vec::new(),
    };
    let empty = reported.is_empty() && evidence.is_empty();
    if !invocation.globals.json {
        emit(out, &format!("session {session_id}\n"))?;
        if empty {
            emit(out, "nothing to report\n")?;
        }
        for repository in &reported {
            emit(
                out,
                &format!(
                    "repository {} {}\n",
                    repository["id"].as_str().unwrap_or("-"),
                    escape(repository["path"].as_str().unwrap_or("-"))
                ),
            )?;
            emit(
                out,
                &format!("branch {}\n", repository["branch"].as_str().unwrap_or("-")),
            )?;
            emit(
                out,
                &format!("head {}\n", repository["head"].as_str().unwrap_or("-")),
            )?;
            emit(
                out,
                &format!(
                    "diffstat {} {} {}\n",
                    repository["diffstat"]["files"],
                    repository["diffstat"]["added"],
                    repository["diffstat"]["removed"]
                ),
            )?;
            for changed in repository["changed_paths"].as_array().into_iter().flatten() {
                emit(
                    out,
                    &format!(
                        "changed {} {}\n",
                        changed["status"].as_str().unwrap_or("unknown"),
                        escape(changed["path"].as_str().unwrap_or("-"))
                    ),
                )?;
            }
        }
        if task.is_some() && evidence.is_empty() {
            emit(out, "evidence none\n")?;
        }
        for link in &evidence {
            emit(
                out,
                &format!("evidence {} {}\n", escape(&link.label), escape(&link.uri)),
            )?;
        }
    }
    let data = json!({
        "session": session_id.to_string(),
        "repositories": reported,
        "evidence": evidence,
        "empty": empty,
    });
    Ok(Outcome::new(data, caller.primary))
}

/// The status and diff of one attached repository, as `result` reports it.
async fn repository_result<C: Client>(
    caller: &mut Caller<'_, C>,
    session_id: AgentSessionId,
    repository: &SessionRepository,
) -> Result<Value, Failure> {
    let (request_id, response) = caller
        .call(ClientRequest::Repository(
            RepositoryRequest::GetSessionVcsStatus {
                session_id,
                repository_id: repository.id,
            },
        ))
        .await?;
    let status = match response {
        ServerResponse::Repository(RepositoryResponse::VcsStatus(status)) => status,
        _ => return Err(Failure::unexpected(request_id, "repository status")),
    };
    let (request_id, response) = caller
        .call(ClientRequest::Repository(
            RepositoryRequest::GetSessionVcsDiff {
                session_id,
                repository_id: repository.id,
                path: None,
                staged: false,
            },
        ))
        .await?;
    let diff = match response {
        ServerResponse::Repository(RepositoryResponse::VcsDiff(diff)) => diff,
        _ => return Err(Failure::unexpected(request_id, "repository diff")),
    };
    let added = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == loom_core::GitDiffLineKind::Added)
        .count();
    let removed = diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == loom_core::GitDiffLineKind::Removed)
        .count();
    let changed_paths = status
        .files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "status": file_status_name(file.worktree),
                "conflicted": file.conflicted,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "id": repository.id.to_string(),
        "path": repository.path,
        "source": repository.source,
        "branch": status.branch,
        "head": status.head,
        "clean": status.clean,
        "changed_paths": changed_paths,
        "diffstat": {
            "files": status.files.len(),
            "added": added,
            "removed": removed,
        },
        "diff_truncated": diff.truncated,
    }))
}

/// The status word of one changed file, which `result` and the worktree review
/// report the same way.
pub(super) fn file_status_name(kind: GitFileStatusKind) -> &'static str {
    match kind {
        GitFileStatusKind::Added => "added",
        GitFileStatusKind::Modified => "modified",
        GitFileStatusKind::Deleted => "deleted",
        GitFileStatusKind::Renamed => "renamed",
        GitFileStatusKind::Copied => "copied",
        GitFileStatusKind::Untracked => "untracked",
        GitFileStatusKind::Ignored => "ignored",
        GitFileStatusKind::Conflicted => "conflicted",
        GitFileStatusKind::Unknown => "unknown",
    }
}

/// The metadata projection of one session.
pub(super) async fn session_projection<C: Client>(
    caller: &mut Caller<'_, C>,
    session_id: AgentSessionId,
) -> Result<(RequestId, AgentSessionSnapshotProjection), Failure> {
    let (request_id, response) = caller
        .call(ClientRequest::Session(
            SessionRequest::GetAgentSessionSnapshotMetadata {
                session_id,
                activity_detail: ActivityDetail::Full,
            },
        ))
        .await?;
    match response {
        ServerResponse::Session(SessionResponse::AgentSessionSnapshot(projection)) => {
            Ok((request_id, *projection))
        }
        _ => Err(Failure::unexpected(request_id, "session metadata")),
    }
}

#[cfg(test)]
mod tests {
    use loom_core::{AgentSessionState, DelegatedTaskStatus, ProjectWorktreeStatus, UsageSnapshot};
    use loom_protocol::AgentRunState;

    use crate::cli::exit;
    use crate::cli::text::{task_status_name, worktree_status_name};

    use super::{JevUsage, agent_verdict, project_verdict, wait_exit_code};

    #[test]
    fn jev_usage_reports_the_decide_count_and_tokens_a_supervisor_needs() {
        let mut usage = UsageSnapshot::default();
        assert_eq!(
            JevUsage::from_usage(&usage).calls,
            0,
            "a session that made no decide call reports zero, not unknown"
        );

        usage.add_decider("jev-1.13", 12, 3, 0);
        let jev = JevUsage::from_usage(&usage);
        assert_eq!(jev.calls, 1);
        assert_eq!(jev.total_tokens(), 15);
        assert_eq!(jev.line(), "jev 1 call 12 in / 3 out jev-1.13");

        usage.add_decider("jev-1.13", 5, 2, 4);
        let jev = JevUsage::from_usage(&usage);
        assert_eq!(jev.calls, 2);
        assert_eq!(jev.cached_input_tokens, 4);
        assert_eq!(jev.total_tokens(), 22);
        assert_eq!(jev.line(), "jev 2 calls 17 in / 5 out jev-1.13");

        // A session total that sums several runs names no single model.
        let mut session = UsageSnapshot::default();
        session.decider.calls = 3;
        session.decider.input_tokens = 9;
        session.decider.output_tokens = 4;
        let jev = JevUsage::from_usage(&session);
        assert_eq!(jev.line(), "jev 3 calls 9 in / 4 out");
    }

    #[test]
    fn a_terminal_wait_is_success_and_a_blocked_wait_is_blocked() {
        for state in [
            AgentRunState::Completed,
            AgentRunState::Failed,
            AgentRunState::Cancelled,
        ] {
            assert_eq!(wait_exit_code(state), exit::OK, "{state:?}");
        }
        for state in [AgentRunState::AwaitingApproval, AgentRunState::NeedsInput] {
            assert_eq!(wait_exit_code(state), exit::BLOCKED, "{state:?}");
        }
    }

    #[test]
    fn every_session_state_has_a_verdict_word() {
        for (state, verdict) in [
            (AgentSessionState::Idle, "done"),
            (AgentSessionState::Queued, "working"),
            (AgentSessionState::Planning, "working"),
            (AgentSessionState::Executing, "working"),
            (AgentSessionState::Evaluating, "working"),
            (AgentSessionState::AwaitingApproval, "blocked"),
            (AgentSessionState::NeedsInput, "blocked"),
            (AgentSessionState::Paused, "paused"),
            (AgentSessionState::Completed, "done"),
            (AgentSessionState::Failed, "failed"),
            (AgentSessionState::Cancelled, "failed"),
            (AgentSessionState::Archived, "archived"),
        ] {
            assert_eq!(agent_verdict(state), verdict, "{state:?}");
        }
    }

    #[test]
    fn a_project_verdict_is_the_first_matching_word() {
        use AgentSessionState::{Archived, AwaitingApproval, Executing, Failed, Idle, Paused};

        assert_eq!(project_verdict(std::iter::empty()), "done");
        assert_eq!(project_verdict([Archived, Archived]), "archived");
        assert_eq!(project_verdict([Idle, Archived]), "done");
        assert_eq!(project_verdict([Idle, AwaitingApproval, Paused]), "blocked");
        assert_eq!(project_verdict([Paused, Executing]), "paused");
        assert_eq!(project_verdict([Executing, Failed]), "working");
        assert_eq!(project_verdict([Failed, Archived]), "failed");
    }

    #[test]
    fn task_and_worktree_statuses_use_the_protocol_spelling() {
        for (status, name) in [
            (DelegatedTaskStatus::Queued, "queued"),
            (DelegatedTaskStatus::Running, "running"),
            (DelegatedTaskStatus::Blocked, "blocked"),
            (DelegatedTaskStatus::Completed, "completed"),
            (DelegatedTaskStatus::Failed, "failed"),
            (DelegatedTaskStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(task_status_name(status), name, "{status:?}");
        }
        for (status, name) in [
            (ProjectWorktreeStatus::Creating, "creating"),
            (ProjectWorktreeStatus::Ready, "ready"),
            (ProjectWorktreeStatus::Stale, "stale"),
            (ProjectWorktreeStatus::Conflict, "conflict"),
            (ProjectWorktreeStatus::Integrating, "integrating"),
            (ProjectWorktreeStatus::Integrated, "integrated"),
            (ProjectWorktreeStatus::RecoveryRequired, "recovery_required"),
            (ProjectWorktreeStatus::CleanupPending, "cleanup_pending"),
            (ProjectWorktreeStatus::Retained, "retained"),
            (ProjectWorktreeStatus::Removed, "removed"),
        ] {
            assert_eq!(worktree_status_name(status), name, "{status:?}");
        }
    }
}
