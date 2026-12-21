use super::*;
use crate::context_report;

/// Loom-owned tone and behavior block sent with every model request, whether or
/// not a client supplied its own system instructions. It is composed per step,
/// so it is never persisted or duplicated into the stored transcript prefix or
/// the run configuration.
pub(crate) const GENERAL_AGENT_INSTRUCTIONS: &str = r#"General agent instructions:
- Be concise and factual. No small talk, no emojis, no "hope this helps", no apologies.
- Use a neutral, technical tone. Keep the language simple; avoid jargon.
- Prefer bullet points and short paragraphs.
- If uncertain, say "Unknown" and list what you would need to confirm.
- Do not anthropomorphize; no feelings, opinions, or motivations.
- When giving steps, use numbered lists.
- When proposing code, include only the minimal code needed and explain assumptions briefly."#;

/// User-supplied system instructions followed by the server-owned built-in
/// blocks: the session goal, the general agent instructions, and the tool
/// guidance derived from the tools actually advertised this step. The built-in
/// blocks are composed in a stable order and separated by a blank line, so they
/// stay consistent with the request without being persisted or duplicated into
/// the stored transcript prefix. The result is never empty.
pub(crate) fn system_instructions_with_builtin_guidance(
    system_instructions: Option<&str>,
    goal: Option<&str>,
    tools: &[loom_model::ToolDefinition],
) -> String {
    let mut blocks = Vec::with_capacity(4);
    if let Some(system_instructions) = system_instructions.filter(|text| !text.trim().is_empty()) {
        blocks.push(system_instructions.to_owned());
    }
    let has_claim_tool = tools
        .iter()
        .any(|tool| tool.name == ToolKind::ClaimGoalReached.name());
    if let Some(goal) = goal_instructions(goal, has_claim_tool) {
        blocks.push(goal);
    }
    blocks.push(GENERAL_AGENT_INSTRUCTIONS.to_owned());
    if let Some(guidance) = loom_tools::tool_guidance(tools) {
        blocks.push(guidance);
    }
    blocks.join("\n\n")
}

/// The standing objective a goal-driven run works against, stated on every
/// request so it survives transcript compaction and a resumed run. The wording
/// is what makes the goal behaviour instead of a label: keep working, finish
/// only with a claim when Loom's claim tool is available, and ask the user
/// instead of stopping silently.
pub(crate) fn goal_instructions(goal: Option<&str>, has_claim_tool: bool) -> Option<String> {
    let goal = goal.map(str::trim).filter(|goal| !goal.is_empty())?;
    if has_claim_tool {
        Some(format!(
            "Goal-driven work:\n- The user set this goal for the session: {goal}\n- Work against the goal. Inspect, change, and verify until it is reached, and do not stop early to report progress or ask what to do next while work you can do remains.\n- The run finishes only after you call `claim_goal_reached` with the evidence that shows the goal is reached; then give the user the result.\n- If you cannot continue without a decision or information only the user can provide, call `ask_user` instead of claiming the goal."
        ))
    } else {
        Some(format!(
            "Goal-driven work:\n- The user set this goal for the session: {goal}\n- Work against the goal. Inspect, change, and verify until it is reached, and do not stop early while work you can do remains.\n- Report the result and verification evidence once the goal is reached, or clearly ask the user if you cannot continue without a decision or information only they can provide."
        ))
    }
}

impl AgentRuntime {
    /// Drives the run until it finishes or needs a human.
    pub(crate) fn advance(&mut self) -> Result<Vec<AgentEvent>> {
        let mut events = Vec::new();
        loop {
            if self.advance_step(&mut events)? == StepOutcome::Blocked {
                return Ok(events);
            }
        }
    }

    /// Runs one model step. An owner that drives the run itself calls this so
    /// the run does not hold its lock across the whole loop.
    pub fn run_step(&mut self) -> Result<RunProgress> {
        let mut events = Vec::new();
        let outcome = self.advance_step(&mut events);
        match outcome {
            Ok(outcome) => {
                let events = self.publish(Ok(events))?;
                Ok(RunProgress {
                    events,
                    continues: outcome == StepOutcome::Continue,
                })
            }
            Err(error) => {
                let _ = self.publish(Ok(events));
                Err(error)
            }
        }
    }

    pub(crate) fn advance_step(&mut self, events: &mut Vec<AgentEvent>) -> Result<StepOutcome> {
        if let Some(control_events) = self.apply_control_request() {
            events.extend(control_events);
            return Ok(StepOutcome::Blocked);
        }
        if self.pending_project_join.is_some() {
            return Ok(StepOutcome::Blocked);
        }
        if let Some(call) = self.pending_tool_execution.clone() {
            match self.tools.prepare_deferred(&call) {
                Ok(Some(wait_id)) => {
                    events.extend(self.park_pending_project_join_inner(wait_id, call)?);
                    return Ok(StepOutcome::Blocked);
                }
                Ok(None) => {}
                Err(error) => {
                    // The extension could not decide whether the call must be
                    // parked (for example a transient persistence error while
                    // reading child state). Fail the call instead of running it
                    // as if no wait had been requested.
                    log::warn!(
                        "tool '{}' could not be prepared for deferral (run {}): {}",
                        call.name,
                        self.run.id,
                        error.message,
                    );
                    self.pending_tool_execution = None;
                    events.extend(self.set_state(AgentRunState::Executing));
                    self.fail_tool_call(&call, error.message, events);
                    self.last_failed_call = None;
                    return Ok(StepOutcome::Continue);
                }
            }
            self.pending_tool_execution = None;
            events.extend(self.set_state(AgentRunState::Executing));
            self.execute_tool(&call, events);
            self.last_failed_call = None;
            return Ok(StepOutcome::Continue);
        }
        if self.pending_approval.is_some()
            || matches!(
                self.run.state,
                AgentRunState::Completed
                    | AgentRunState::Failed
                    | AgentRunState::Cancelled
                    | AgentRunState::Paused
                    | AgentRunState::NeedsInput
            )
        {
            return Ok(StepOutcome::Blocked);
        }
        if let Some(status) = self.exceeded_limits() {
            events.push(AgentEvent::RunLimitReached {
                run_id: self.run.id,
                status,
            });
            events.extend(self.finish_failed(loom_model::AGENT_RUN_LIMIT_FAILURE_REASON));
            return Ok(StepOutcome::Blocked);
        }
        if self
            .messages
            .last()
            .is_some_and(|message| message.role == MessageRole::Tool)
        {
            events.extend(self.set_state(AgentRunState::Evaluating));
        } else if self.run.state != AgentRunState::Executing {
            events.extend(self.set_state(AgentRunState::Executing));
        }
        let (request, inspection) = match self.model_request() {
            Ok(request) => request,
            Err(error) => {
                events.push(AgentEvent::ContextError {
                    run_id: self.run.id,
                    error: error.clone(),
                });
                if error.code == ErrorCode::ContextLimitExceeded {
                    let mut status = self.limit_status();
                    status.exceeded.push(LimitKind::ContextTokens);
                    events.push(AgentEvent::RunLimitReached {
                        run_id: self.run.id,
                        status,
                    });
                }
                events.extend(self.finish_failed(error.message));
                return Ok(StepOutcome::Blocked);
            }
        };
        self.context_checkpoint = inspection.summary.clone();
        self.context_inspection = Some(inspection.clone());
        if context_report::is_visible_change(self.reported_context.as_ref(), &inspection) {
            self.reported_context = Some(inspection.clone());
            events.push(AgentEvent::ContextInspected {
                run_id: self.run.id,
                inspection,
            });
        }
        let step_id = StepId::new();
        self.step_id = Some(step_id);
        let step_index = self.step_index;
        events.push(AgentEvent::StepStarted {
            run_id: self.run.id,
            step_id,
            index: step_index,
        });
        let model_activity_id = ActivityId::new();
        let model_started_at = Timestamp::now();
        events.push(self.start_activity(AgentActivityRecord {
            id: model_activity_id,
            run_id: self.run.id,
            timeline_ordinal: 0,
            parent_id: None,
            step_id: Some(step_id),
            kind: AgentActivityKind::ModelTurn,
            status: AgentActivityStatus::Started,
            started_at: model_started_at,
            completed_at: None,
            elapsed_ms: None,
            data: AgentActivityData::ModelTurn {
                model: self.task.model.clone(),
            },
        }));
        self.provider_cursor = self.provider_cursor.saturating_add(1);
        self.flush_prefix(events);
        let base = self.flush_offset;
        let token = self.control.stream_token();
        let mut provider = self.take_provider()?;
        let can_claim_goal = provider.descriptor().capabilities.tool_calling;
        let mut ctx = StepContext::new(
            step_id,
            self.step_index,
            model_activity_id,
            self.messages.len(),
            can_claim_goal,
        );
        let stream_result = provider.stream(&request, &token, &mut |event| {
            self.handle_stream_event(event, &mut ctx)
        });
        self.provider = Some(provider);
        let StepContext {
            events: step_events,
            published,
            saw_tool_call,
            completed,
            completion_guarded,
            continue_after_goal,
            continue_after_truncation,
            finished,
            buffered_tools,
            deferred_block,
            ..
        } = ctx;
        events.extend(step_events);
        self.flush_offset = base.saturating_add(published);
        if !buffered_tools.is_empty() {
            if matches!(
                self.run.state,
                AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
            ) {
                // The turn failed while it was still producing calls. Answer
                // them as not run so every call keeps a result, and leave the
                // terminal state alone instead of reporting the run active.
                self.answer_unexecuted_tools(buffered_tools, events);
            } else {
                // Tool execution is its own phase: report it as executing instead
                // of leaving the run in the evaluating state set for the model turn.
                events.extend(self.set_state(AgentRunState::Executing));
                self.flush_tool_calls(buffered_tools, events);
            }
        }
        let model_status = match &stream_result {
            Err(_) if self.control.is_stopping() => AgentActivityStatus::Cancelled,
            Err(_) => AgentActivityStatus::Failed,
            Ok(()) if !saw_tool_call && !completed => AgentActivityStatus::Failed,
            Ok(()) => AgentActivityStatus::Completed,
        };
        events.push(self.complete_activity(model_activity_id, model_status, model_started_at));
        match stream_result {
            Ok(()) => {}
            Err(error) if self.control.is_stopping() => {
                // A pause or interrupt cancelled the in-flight completion.
                debug_assert_eq!(error.code, ErrorCode::RequestCancelled);
            }
            Err(error) => {
                self.step_id = None;
                events.push(AgentEvent::ProviderError {
                    run_id: self.run.id,
                    error: error.clone(),
                });
                events.extend(self.finish_failed(error.message));
                return Ok(StepOutcome::Blocked);
            }
        }
        // The turn's allowed calls ran above, so the blocking interaction a
        // later call stopped at is entered now: the run goes straight from
        // `Executing` to the state that interaction owns.
        if let Some(block) = deferred_block {
            events.extend(self.enter_deferred_block(block));
        }
        if let Some(events_from_control) = self.apply_control_request() {
            events.extend(events_from_control);
            return Ok(StepOutcome::Blocked);
        }
        if finished {
            return Ok(StepOutcome::Blocked);
        }
        if !saw_tool_call && !completed {
            self.step_id = None;
            events.extend(self.finish_failed("model returned an empty stream"));
            return Ok(StepOutcome::Blocked);
        }
        if completed && !saw_tool_call {
            if completion_guarded || continue_after_goal || continue_after_truncation {
                return Ok(StepOutcome::Continue);
            }
            return Ok(StepOutcome::Blocked);
        }
        Ok(StepOutcome::Continue)
    }

    /// Executes the tool calls buffered during one model turn. Consecutive
    /// read-only calls run concurrently; writes, commands, and other calls run
    /// sequentially in model order. Results are always recorded in model order.
    fn flush_tool_calls(&mut self, calls: Vec<ToolCall>, events: &mut Vec<AgentEvent>) {
        let mut index = 0;
        while index < calls.len() {
            let is_read_only = self.tools.joins_read_batch(&calls[index]);
            if is_read_only {
                let mut end = index;
                while end < calls.len() && self.tools.joins_read_batch(&calls[end]) {
                    end += 1;
                }
                let batch = calls[index..end].to_vec();
                self.execute_read_only_batch(&batch, events);
                index = end;
            } else {
                let _ = self.execute_tool(&calls[index], events);
                index += 1;
            }
        }
        if !calls.is_empty() {
            self.last_failed_call = None;
        }
    }

    /// Enters the blocking interaction one call of a finished model turn needs.
    ///
    /// The state that owns the interaction is set before the pending intent is
    /// recorded, so no reader of the runtime or of an exported state can see a
    /// pending approval or input while the run is `Executing`.
    fn enter_deferred_block(&mut self, block: DeferredBlock) -> Vec<AgentEvent> {
        match block {
            DeferredBlock::Approval {
                call,
                step_id,
                step_index,
                control_revision,
            } => {
                self.step_id = None;
                self.step_index = self.step_index.saturating_add(1);
                let mut events = vec![AgentEvent::StepCompleted {
                    run_id: self.run.id,
                    step_id,
                    index: step_index,
                }];
                events.extend(self.set_state(AgentRunState::AwaitingApproval));
                let interaction_id = self.open_interaction(
                    loom_model::AgentInteractionKind::ToolApproval,
                    "Tool approval requested".to_owned(),
                    Some(call.id),
                    control_revision,
                );
                self.pending_approval = Some(PendingApproval { call: call.clone() });
                events.push(
                    self.update_activity_status(call.id, AgentActivityStatus::AwaitingApproval),
                );
                events.push(AgentEvent::ToolApprovalRequired {
                    run_id: self.run.id,
                    attempt_id: self.run.attempt_id,
                    control_revision,
                    interaction_id,
                    call,
                });
                events
            }
            DeferredBlock::Input {
                call,
                prompt,
                step_id,
                step_index,
                control_revision,
            } => {
                self.step_id = None;
                self.step_index = self.step_index.saturating_add(1);
                let mut events = vec![AgentEvent::StepCompleted {
                    run_id: self.run.id,
                    step_id,
                    index: step_index,
                }];
                events.extend(self.set_state(AgentRunState::NeedsInput));
                let interaction_id = self.open_interaction(
                    loom_model::AgentInteractionKind::UserInput,
                    prompt.clone(),
                    None,
                    control_revision,
                );
                self.pending_input = Some(prompt.clone());
                self.push_message(ModelMessage {
                    role: MessageRole::Tool,
                    content: format!("Waiting for user input: {prompt}"),
                    name: Some(call.name.clone()),
                    tool_call_id: Some(call.id),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    provider_session: None,
                });
                events
                    .push(self.update_activity_status(call.id, AgentActivityStatus::AwaitingInput));
                events.push(AgentEvent::NeedsInput {
                    run_id: self.run.id,
                    attempt_id: self.run.attempt_id,
                    control_revision,
                    interaction_id,
                    prompt,
                });
                events
            }
        }
    }

    /// Answers calls of a turn that failed while they were still buffered, so
    /// every call keeps a tool result without reporting the terminal run as
    /// executing again.
    fn answer_unexecuted_tools(&mut self, calls: Vec<ToolCall>, events: &mut Vec<AgentEvent>) {
        for call in calls {
            let output = format!(
                "not run: the run was already {:?} when this call was ready",
                self.run.state
            );
            self.fail_tool_call(&call, output, events);
        }
    }

    fn execute_read_only_batch(&mut self, calls: &[ToolCall], events: &mut Vec<AgentEvent>) {
        for call in calls {
            events.push(AgentEvent::ToolCallStarted {
                run_id: self.run.id,
                call: call.clone(),
            });
        }
        // Publish the starts before executing so blocked reads report as running.
        self.flush_prefix(events);
        let tools = self.tools.clone();
        let cancel = self.control.stream_token();
        // A decide call past the run's decision budget is answered with a
        // refusal instead of being sent, counting the batch's earlier decides.
        let mut scheduled_decides = 0u64;
        let refusals = calls
            .iter()
            .map(|call| {
                let refusal = self.decide_budget_refusal(call, scheduled_decides);
                if refusal.is_none() && call.name == loom_model::DECIDE_TOOL_NAME {
                    scheduled_decides += 1;
                }
                refusal
            })
            .collect::<Vec<_>>();
        // Read-only calls overlap on a bounded, shared pool instead of a fresh
        // thread per call, so a large batch cannot exhaust OS threads.
        let runnable = calls
            .iter()
            .zip(&refusals)
            .filter(|(_, refusal)| refusal.is_none())
            .map(|(call, _)| call.clone())
            .collect::<Vec<_>>();
        let jobs = runnable
            .iter()
            .cloned()
            .map(|call| {
                let tools = tools.clone();
                let cancel = cancel.clone();
                move || tools.execute_with_cancel(&call, &cancel)
            })
            .collect::<Vec<_>>();
        let mut executed = self
            .read_pool
            .execute_batch(jobs)
            .into_iter()
            .enumerate()
            .map(|(index, outcome)| {
                outcome.unwrap_or_else(|_| ToolResult {
                    tool_call_id: runnable[index].id,
                    name: runnable[index].name.clone(),
                    success: false,
                    output: "tool execution failed".to_owned(),
                })
            });
        let mut results = Vec::with_capacity(refusals.len());
        for refusal in refusals {
            match refusal {
                Some(refusal) => results.push(refusal),
                None => {
                    if let Some(result) = executed.next() {
                        self.note_decide_attempt(&result);
                        results.push(result);
                    }
                }
            }
        }
        for result in &results {
            self.record_tool_result(result, events);
            self.flush_prefix(events);
        }
    }

    fn record_tool_result(&mut self, result: &ToolResult, events: &mut Vec<AgentEvent>) {
        if !result.output.is_empty() {
            events.push(AgentEvent::ToolOutputChunk {
                run_id: self.run.id,
                tool_call_id: result.tool_call_id,
                chunk: result.output.clone(),
            });
        }
        events.push(AgentEvent::ToolCallCompleted {
            run_id: self.run.id,
            result: result.clone(),
        });
        let status = if result.success {
            AgentActivityStatus::Completed
        } else {
            AgentActivityStatus::Failed
        };
        events.push(self.complete_tool_activity(result, status));
        self.push_tool_message(result);
        self.count_decider_usage(result, events);
    }

    /// Applies one streamed model event to the run.
    ///
    /// This runs inside the provider's stream callback, so an assistant delta is
    /// journaled while the completion is still arriving.
    pub(crate) fn handle_stream_event(
        &mut self,
        event: ModelStreamEvent,
        ctx: &mut StepContext,
    ) -> Result<StreamFlow> {
        let flow = self.handle_stream_event_inner(event, ctx);
        self.tag_provider_session(ctx);
        publish_events(self.observer.as_deref(), &ctx.events, &mut ctx.published);
        flow
    }

    pub(crate) fn handle_stream_event_inner(
        &mut self,
        event: ModelStreamEvent,
        ctx: &mut StepContext,
    ) -> Result<StreamFlow> {
        match event {
            ModelStreamEvent::TextDelta { text } => {
                if !text.is_empty() {
                    self.append_assistant_text(&text);
                    let message_id = self.assistant_message_id();
                    ctx.events.push(AgentEvent::AssistantMessageDelta {
                        run_id: self.run.id,
                        message_id,
                        text,
                    });
                }
            }
            ModelStreamEvent::ReasoningDelta { text } => {
                // Record the field even when empty so a thinking-mode provider
                // sees it echoed back on the next request; only surface non-empty
                // reasoning to the transcript.
                self.append_assistant_reasoning(&text);
                if !text.is_empty() {
                    let message_id = self.assistant_message_id();
                    ctx.events.push(AgentEvent::ReasoningDelta {
                        run_id: self.run.id,
                        message_id,
                        text,
                    });
                }
            }
            ModelStreamEvent::ProviderSession { id } => ctx.provider_session = Some(id),
            ModelStreamEvent::ToolCallDelta { call } => {
                self.active_message_id = None;
                if self
                    .options
                    .limits
                    .max_tool_calls
                    .is_some_and(|limit| self.usage.tool_calls >= limit)
                {
                    let status = self.limit_status();
                    ctx.events.push(AgentEvent::RunLimitReached {
                        run_id: self.run.id,
                        status,
                    });
                    ctx.events
                        .extend(self.finish_failed(loom_model::AGENT_RUN_LIMIT_FAILURE_REASON));
                    self.step_id = None;
                    ctx.finished = true;
                    return Ok(StreamFlow::Stop);
                }
                self.usage.add_tool_call();
                self.append_assistant_tool_call(call.clone());
                self.output_truncation_retries = 0;
                self.invalid_tool_call_retries = 0;
                ctx.events.push(AgentEvent::RunUsageUpdated {
                    run_id: self.run.id,
                    usage: self.usage.clone(),
                });
                ctx.saw_tool_call = true;
                // Tool work is progress toward the goal, so a later empty stop is
                // answered with a fresh continuation budget instead of one left
                // over from before this turn.
                self.goal_continuations = 0;
                ctx.events
                    .push(self.start_tool_activity(&call, Some(ctx.activity_id)));
                ctx.events.push(AgentEvent::ToolCallRequested {
                    run_id: self.run.id,
                    call: call.clone(),
                });
                let kind = ToolKind::from_name(&call.name);
                let Some(action_kind) = self.tools.action_kind(&call) else {
                    let output = format!("unknown tool '{}'", call.name);
                    let result = ToolResult {
                        tool_call_id: call.id,
                        name: call.name.clone(),
                        success: false,
                        output: output.clone(),
                    };
                    ctx.events.push(AgentEvent::ToolCallCompleted {
                        run_id: self.run.id,
                        result: result.clone(),
                    });
                    ctx.events
                        .push(self.complete_tool_activity(&result, AgentActivityStatus::Failed));
                    self.push_message(ModelMessage {
                        role: MessageRole::Tool,
                        content: output.clone(),
                        name: Some(result.name.clone()),
                        tool_call_id: Some(result.tool_call_id),
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        provider_session: None,
                    });
                    self.step_id = None;
                    self.step_index = self.step_index.saturating_add(1);
                    ctx.events.push(AgentEvent::StepCompleted {
                        run_id: self.run.id,
                        step_id: ctx.step_id,
                        index: ctx.step_index,
                    });
                    return Ok(StreamFlow::Stop);
                };
                let evaluation = self
                    .tools
                    .policy_evaluation(&call, &self.approval_policy)
                    .unwrap_or_else(|| {
                        PolicyEvaluation::evaluate(&self.approval_policy, action_kind, &call.name)
                    })
                    // The run evaluates the policy it pinned when it started, so
                    // a denial states that pin and what would change it.
                    .pinned_to_run(self.run.id);
                ctx.events.push(AgentEvent::ToolPolicyEvaluated {
                    run_id: self.run.id,
                    call: call.clone(),
                    evaluation: evaluation.clone(),
                });
                if matches!(evaluation.decision, loom_core::PolicyDecision::Deny) {
                    let result = ToolResult {
                        tool_call_id: call.id,
                        name: call.name.clone(),
                        success: false,
                        output: evaluation.reason,
                    };
                    ctx.events.push(AgentEvent::ToolCallCompleted {
                        run_id: self.run.id,
                        result: result.clone(),
                    });
                    ctx.events
                        .push(self.complete_tool_activity(&result, AgentActivityStatus::Failed));
                    self.step_id = None;
                    self.step_index = self.step_index.saturating_add(1);
                    ctx.events.push(AgentEvent::StepCompleted {
                        run_id: self.run.id,
                        step_id: ctx.step_id,
                        index: ctx.step_index,
                    });
                    self.push_message(ModelMessage {
                        role: MessageRole::Tool,
                        content: result.output,
                        name: Some(result.name),
                        tool_call_id: Some(result.tool_call_id),
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        provider_session: None,
                    });
                    return Ok(StreamFlow::Stop);
                }
                if matches!(
                    evaluation.decision,
                    loom_core::PolicyDecision::RequireApproval
                ) {
                    if self.denied_tool_calls.contains(&tool_call_signature(&call)) {
                        let result = ToolResult {
                            tool_call_id: call.id,
                            name: call.name.clone(),
                            success: false,
                            output: "this action was rejected earlier in the run; choose a different approach".to_owned(),
                        };
                        ctx.events.push(AgentEvent::ToolCallCompleted {
                            run_id: self.run.id,
                            result: result.clone(),
                        });
                        ctx.events.push(
                            self.complete_tool_activity(&result, AgentActivityStatus::Failed),
                        );
                        self.push_message(ModelMessage {
                            role: MessageRole::Tool,
                            content: result.output,
                            name: Some(result.name),
                            tool_call_id: Some(call.id),
                            tool_calls: Vec::new(),
                            reasoning_content: None,
                            provider_session: None,
                        });
                        return Ok(StreamFlow::Continue);
                    }
                    let control_revision = self.next_control_revision()?;
                    self.run.control_revision = control_revision;
                    // Earlier calls in this turn are still allowed and must run
                    // in `Executing` first, so the approval is entered after
                    // the turn's buffered calls ran. Entering it here would
                    // leave the run `Executing` with a pending approval, which
                    // the durable state rejects.
                    ctx.deferred_block = Some(DeferredBlock::Approval {
                        call,
                        step_id: ctx.step_id,
                        step_index: ctx.step_index,
                        control_revision,
                    });
                    ctx.finished = true;
                    return Ok(StreamFlow::Stop);
                }
                if kind == Some(ToolKind::ClaimGoalReached) {
                    return self.handle_goal_claim(&call, ctx);
                }
                if kind == Some(ToolKind::ProposePlan) {
                    let steps = call
                        .arguments
                        .get("steps")
                        .and_then(serde_json::Value::as_array)
                        .map(|steps| {
                            steps
                                .iter()
                                .enumerate()
                                .filter_map(|(index, step)| {
                                    step.as_str().filter(|step| !step.trim().is_empty()).map(
                                        |description| AgentPlanStep {
                                            id: format!("step-{}", index + 1),
                                            description: description.to_owned(),
                                        },
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if steps.is_empty() {
                        let output = "propose_plan requires a non-empty steps array".to_owned();
                        let result = ToolResult {
                            tool_call_id: call.id,
                            name: call.name.clone(),
                            success: false,
                            output: output.clone(),
                        };
                        ctx.events.push(AgentEvent::ToolCallCompleted {
                            run_id: self.run.id,
                            result: result.clone(),
                        });
                        ctx.events.push(
                            self.complete_tool_activity(&result, AgentActivityStatus::Failed),
                        );
                        self.step_id = None;
                        self.step_index = self.step_index.saturating_add(1);
                        ctx.events.push(AgentEvent::StepCompleted {
                            run_id: self.run.id,
                            step_id: ctx.step_id,
                            index: ctx.step_index,
                        });
                        self.push_message(ModelMessage {
                            role: MessageRole::Tool,
                            content: output,
                            name: Some(call.name.clone()),
                            tool_call_id: Some(call.id),
                            tool_calls: Vec::new(),
                            reasoning_content: None,
                            provider_session: None,
                        });
                        return Ok(StreamFlow::Stop);
                    }
                    // The title is a naming hint the server validates, so it
                    // is passed through as the model wrote it: trimmed, and an
                    // empty string is no hint at all.
                    let title = call
                        .arguments
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|title| !title.is_empty())
                        .map(str::to_owned);
                    self.plan = AgentPlan {
                        steps: steps.clone(),
                        title: title.clone(),
                    };
                    ctx.events.push(AgentEvent::PlanProposed {
                        run_id: self.run.id,
                        plan: self.plan.clone(),
                    });
                    let result = ToolResult::success(&call, "plan proposed".to_owned());
                    ctx.events.push(AgentEvent::ToolCallCompleted {
                        run_id: self.run.id,
                        result: result.clone(),
                    });
                    ctx.events
                        .push(self.complete_tool_activity(&result, AgentActivityStatus::Completed));
                    self.push_message(ModelMessage {
                        role: MessageRole::Tool,
                        content: result.output.clone(),
                        name: Some(result.name.clone()),
                        tool_call_id: Some(result.tool_call_id),
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        provider_session: None,
                    });
                    self.step_id = None;
                    self.step_index = self.step_index.saturating_add(1);
                    ctx.events.push(AgentEvent::StepCompleted {
                        run_id: self.run.id,
                        step_id: ctx.step_id,
                        index: ctx.step_index,
                    });
                    return Ok(StreamFlow::Stop);
                }
                if kind == Some(ToolKind::AskUser) {
                    let Some(prompt) = call
                        .arguments
                        .get("prompt")
                        .and_then(serde_json::Value::as_str)
                        .filter(|prompt| {
                            !prompt.trim().is_empty()
                                && prompt.len() <= MAX_INTERACTION_PROMPT_BYTES
                        })
                    else {
                        let output = format!(
                            "ask_user requires a non-empty prompt of at most {MAX_INTERACTION_PROMPT_BYTES} bytes"
                        );
                        let result = ToolResult {
                            tool_call_id: call.id,
                            name: call.name.clone(),
                            success: false,
                            output: output.clone(),
                        };
                        ctx.events.push(AgentEvent::ToolCallCompleted {
                            run_id: self.run.id,
                            result: result.clone(),
                        });
                        ctx.events.push(
                            self.complete_tool_activity(&result, AgentActivityStatus::Failed),
                        );
                        self.step_id = None;
                        self.step_index = self.step_index.saturating_add(1);
                        ctx.events.push(AgentEvent::StepCompleted {
                            run_id: self.run.id,
                            step_id: ctx.step_id,
                            index: ctx.step_index,
                        });
                        self.push_message(ModelMessage {
                            role: MessageRole::Tool,
                            content: output,
                            name: Some(call.name.clone()),
                            tool_call_id: Some(call.id),
                            tool_calls: Vec::new(),
                            reasoning_content: None,
                            provider_session: None,
                        });
                        return Ok(StreamFlow::Stop);
                    };
                    let control_revision = self.next_control_revision()?;
                    self.run.control_revision = control_revision;
                    let prompt = prompt.to_owned();
                    // Answered after the turn's allowed calls ran, for the same
                    // reason as a tool approval.
                    ctx.deferred_block = Some(DeferredBlock::Input {
                        call,
                        prompt,
                        step_id: ctx.step_id,
                        step_index: ctx.step_index,
                        control_revision,
                    });
                    ctx.finished = true;
                    return Ok(StreamFlow::Stop);
                }
                // Deferred tools (project joins) need the step boundary so the
                // run can park durably; queue them for the run driver like the
                // previous single-tool path.
                match self.tools.prepare_deferred(&call) {
                    Ok(Some(_)) => {
                        self.pending_tool_execution = Some(call.clone());
                        self.step_id = None;
                        self.step_index = self.step_index.saturating_add(1);
                        ctx.events.push(AgentEvent::StepCompleted {
                            run_id: self.run.id,
                            step_id: ctx.step_id,
                            index: ctx.step_index,
                        });
                        return Ok(StreamFlow::Stop);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        // The extension could not decide whether the call must
                        // be parked. Answer it with a tool error inside the same
                        // turn instead of running it as if no wait had been
                        // requested.
                        log::warn!(
                            "tool '{}' could not be prepared for deferral (run {}): {}",
                            call.name,
                            self.run.id,
                            error.message,
                        );
                        self.fail_tool_call(
                            &call,
                            format!(
                                "{}. Retry the call once the project child state can be read.",
                                error.message,
                            ),
                            &mut ctx.events,
                        );
                        return Ok(StreamFlow::Continue);
                    }
                }
                // Every remaining policy decision allows execution. Buffer the
                // call so consecutive read-only calls in this model turn can run
                // concurrently once the completion is fully received.
                ctx.buffered_tools.push(call);
                return Ok(StreamFlow::Continue);
            }
            ModelStreamEvent::InvalidToolCall { name, reason } => {
                // The provider could not decode this call's arguments. Answer it
                // with a tool error inside the same turn instead of failing the
                // run, so the model can resend the call with valid arguments.
                self.active_message_id = None;
                if self.invalid_tool_call_retries >= MAX_INVALID_TOOL_CALL_RETRIES {
                    // The model kept sending undecodable arguments. Record the
                    // degraded call (no arguments) so an explicit
                    // `retry_failed_step` re-dispatches it: the tool then reports
                    // an argument error and the model reads that feedback from
                    // the transcript instead of the parent having to delegate
                    // the task again from scratch.
                    let call = ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: name.clone(),
                        arguments: serde_json::json!({}),
                    };
                    let reason_message = format!(
                        "the model sent undecodable arguments for tool '{name}' \
                         {} times in a row; the last reason was: {reason}",
                        self.invalid_tool_call_retries,
                    );
                    log::warn!(
                        "giving up after {} undecodable argument payloads for tool '{name}' \
                         (run {}): {reason}",
                        self.invalid_tool_call_retries,
                        self.run.id,
                    );
                    self.last_failed_call = Some(call);
                    ctx.events.extend(self.finish_failed(reason_message));
                    self.step_id = None;
                    ctx.finished = true;
                    return Ok(StreamFlow::Stop);
                }
                self.usage.add_tool_call();
                ctx.events.push(AgentEvent::RunUsageUpdated {
                    run_id: self.run.id,
                    usage: self.usage.clone(),
                });
                let call = ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: name.clone(),
                    arguments: serde_json::json!({}),
                };
                // Record the call on the assistant turn so transcript repair
                // keeps the tool answer below instead of dropping it as
                // orphaned, which would hide the error from the model.
                self.append_assistant_tool_call(call.clone());
                ctx.events
                    .push(self.start_tool_activity(&call, Some(ctx.activity_id)));
                ctx.events.push(AgentEvent::ToolCallRequested {
                    run_id: self.run.id,
                    call: call.clone(),
                });
                let output = format!(
                    "tool '{name}' was not called because its arguments could not be read: \
                     {reason} Resend the call with valid, complete JSON arguments."
                );
                let result = ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: false,
                    output: output.clone(),
                };
                ctx.events.push(AgentEvent::ToolCallCompleted {
                    run_id: self.run.id,
                    result: result.clone(),
                });
                ctx.events
                    .push(self.complete_tool_activity(&result, AgentActivityStatus::Failed));
                self.push_message(ModelMessage {
                    role: MessageRole::Tool,
                    content: output,
                    name: Some(call.name.clone()),
                    tool_call_id: Some(call.id),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    provider_session: None,
                });
                self.invalid_tool_call_retries = self.invalid_tool_call_retries.saturating_add(1);
                log::warn!(
                    "tool '{name}' arguments could not be decoded; answered the call with a tool \
                     error (run {}, attempt {} of {MAX_INVALID_TOOL_CALL_RETRIES}): {reason}",
                    self.run.id,
                    self.invalid_tool_call_retries,
                );
                ctx.saw_tool_call = true;
                return Ok(StreamFlow::Continue);
            }
            ModelStreamEvent::Limits { limits } => {
                ctx.events.push(AgentEvent::UsageLimitsReported {
                    run_id: self.run.id,
                    limits,
                });
            }
            ModelStreamEvent::ContextUsage {
                used_tokens,
                total_tokens,
            } => {
                if total_tokens > 0 {
                    let inspection = loom_core::ContextInspection {
                        items: Vec::new(),
                        total_tokens: used_tokens,
                        included_tokens: used_tokens,
                        omitted_tokens: 0,
                        budget: loom_core::ContextBudget {
                            context_window: Some(total_tokens),
                            requested_input_tokens: None,
                            reserved_output_tokens: 0,
                            effective_input_tokens: Some(total_tokens),
                        },
                        compacted: false,
                        summary: self.context_checkpoint.clone(),
                    };
                    self.context_inspection = Some(inspection.clone());
                    self.reported_context = Some(inspection.clone());
                    ctx.events.push(AgentEvent::ContextInspected {
                        run_id: self.run.id,
                        inspection,
                    });
                }
            }
            ModelStreamEvent::ProviderCost { cost_micros } => {
                if cost_micros > 0 {
                    self.usage.add_cost_micros(cost_micros);
                    ctx.events.push(AgentEvent::RunUsageUpdated {
                        run_id: self.run.id,
                        usage: self.usage.clone(),
                    });
                }
            }
            ModelStreamEvent::Plan { plan } => {
                if !plan.steps.is_empty() {
                    self.plan = plan.clone();
                    ctx.events.push(AgentEvent::PlanProposed {
                        run_id: self.run.id,
                        plan,
                    });
                }
            }
            ModelStreamEvent::Usage { usage } => {
                self.usage.add_tokens(
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cached_input_tokens,
                );
                self.usage.add_cost_micros(
                    usage
                        .input_tokens
                        .saturating_mul(self.options.input_cost_micros_per_1k)
                        .saturating_add(
                            usage
                                .output_tokens
                                .saturating_mul(self.options.output_cost_micros_per_1k),
                        )
                        / 1_000,
                );
                ctx.events.push(AgentEvent::RunUsage {
                    run_id: self.run.id,
                    usage,
                });
                ctx.events.push(AgentEvent::RunUsageUpdated {
                    run_id: self.run.id,
                    usage: self.usage.clone(),
                });
                if let Some(status) = self.exceeded_limits() {
                    ctx.events.push(AgentEvent::RunLimitReached {
                        run_id: self.run.id,
                        status,
                    });
                    ctx.events
                        .extend(self.finish_failed(loom_model::AGENT_RUN_LIMIT_FAILURE_REASON));
                    self.step_id = None;
                    ctx.finished = true;
                    return Ok(StreamFlow::Stop);
                }
            }
            ModelStreamEvent::Completed { reason } => {
                ctx.completed = true;
                self.step_id = None;
                self.step_index = self.step_index.saturating_add(1);
                ctx.events.push(AgentEvent::StepCompleted {
                    run_id: self.run.id,
                    step_id: ctx.step_id,
                    index: ctx.step_index,
                });
                if !ctx.saw_tool_call {
                    if matches!(reason, loom_model::FinishReason::Stop) {
                        self.output_truncation_retries = 0;
                        if let Some(blocker) = self.tools.completion_blocker() {
                            self.active_message_id = None;
                            self.push_message(ModelMessage {
                                role: MessageRole::User,
                                content: format!("Project completion is blocked: {blocker}"),
                                name: Some("loom_project_completion_guard".to_owned()),
                                tool_call_id: None,
                                tool_calls: Vec::new(),
                                reasoning_content: None,
                                provider_session: None,
                            });
                            ctx.completion_guarded = true;
                        } else if self.continue_toward_goal(ctx) {
                            // The continuation is a user turn, and the step
                            // continues into another model request.
                        } else if self.goal.is_some()
                            && self.goal_claim.is_none()
                            && ctx.can_claim_goal
                        {
                            ctx.events
                                .extend(self.finish_completed_after_unclaimed_goal());
                        } else {
                            ctx.events.extend(self.finish_completed());
                        }
                    } else if matches!(reason, loom_model::FinishReason::Cancelled) {
                        ctx.events.extend(self.finish_cancelled());
                    } else if matches!(reason, loom_model::FinishReason::Length) {
                        if self.output_truncation_retries >= MAX_OUTPUT_TRUNCATION_RETRIES {
                            ctx.events.extend(self.finish_failed(
                                "the model kept reaching the output token limit without finishing",
                            ));
                        } else {
                            self.output_truncation_retries =
                                self.output_truncation_retries.saturating_add(1);
                            self.active_message_id = None;
                            self.push_message(ModelMessage {
                                role: MessageRole::User,
                                content:
                                    "Your previous response was cut off because it reached the \
                                     output token limit. Continue from where it stopped, keep the \
                                     answer concise, and prefer a tool call or a short summary."
                                        .to_owned(),
                                name: Some("loom_output_limit_continuation".to_owned()),
                                tool_call_id: None,
                                tool_calls: Vec::new(),
                                reasoning_content: None,
                                provider_session: None,
                            });
                            ctx.continue_after_truncation = true;
                            log::warn!(
                                "model output was truncated by the output token limit (run {}, \
                                 continuation {} of {})",
                                self.run.id,
                                self.output_truncation_retries,
                                MAX_OUTPUT_TRUNCATION_RETRIES,
                            );
                        }
                    } else if let loom_model::FinishReason::ErrorWithMessage { message } = reason {
                        ctx.events.extend(self.finish_failed(message));
                    } else if matches!(reason, loom_model::FinishReason::Error) {
                        log::error!(
                            "model stream ended with an error finish reason and no provider details (run {})",
                            self.run.id
                        );
                        ctx.events.extend(self.finish_failed(
                            "the model reported an error, but the provider supplied no details",
                        ));
                    } else {
                        ctx.events
                            .extend(self.finish_failed(format!("model finished with {reason:?}")));
                    }
                }
            }
        }
        if self.pending_approval.is_some()
            || matches!(
                self.run.state,
                AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
            )
        {
            ctx.finished = true;
            return Ok(StreamFlow::Stop);
        }
        if self.control.is_stopping() {
            return Ok(StreamFlow::Stop);
        }
        Ok(StreamFlow::Continue)
    }

    /// Answers a `claim_goal_reached` call. A valid claim records the evidence
    /// that lets the goal-driven run finish; an invalid one is answered as a
    /// tool error so the model keeps working instead of ending the run on a
    /// claim it could not support.
    fn handle_goal_claim(&mut self, call: &ToolCall, ctx: &mut StepContext) -> Result<StreamFlow> {
        if self.goal.is_none() {
            self.fail_tool_call(
                call,
                "claim_goal_reached is not available because the session has no goal; finish with a normal reply"
                    .to_owned(),
                &mut ctx.events,
            );
            self.complete_step(ctx);
            return Ok(StreamFlow::Stop);
        }
        let summary = call
            .arguments
            .get("summary")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|summary| !summary.is_empty() && summary.len() <= MAX_GOAL_CLAIM_BYTES)
            .map(str::to_owned);
        let Some(summary) = summary else {
            self.fail_tool_call(
                call,
                format!(
                    "claim_goal_reached requires a non-empty summary of at most \
                     {MAX_GOAL_CLAIM_BYTES} bytes stating the evidence that the goal is \
                     reached; keep working and claim again when you can show it"
                ),
                &mut ctx.events,
            );
            self.complete_step(ctx);
            return Ok(StreamFlow::Stop);
        };
        self.goal_claim = Some(summary.clone());
        self.goal_continuations = 0;
        let result = ToolResult::success(call, format!("Goal claimed reached: {summary}"));
        ctx.events.push(AgentEvent::ToolCallCompleted {
            run_id: self.run.id,
            result: result.clone(),
        });
        ctx.events
            .push(self.complete_tool_activity(&result, AgentActivityStatus::Completed));
        self.push_message(ModelMessage {
            role: MessageRole::Tool,
            content: result.output.clone(),
            name: Some(result.name.clone()),
            tool_call_id: Some(result.tool_call_id),
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        });
        self.complete_step(ctx);
        log::info!(
            "run {} claimed its session goal is reached: {summary}",
            self.run.id
        );
        Ok(StreamFlow::Stop)
    }

    /// Keeps a goal-driven run working when the model ended its turn without
    /// claiming the goal. Returns whether a continuation was queued.
    ///
    /// The continuation is bounded so a model that keeps stopping without a
    /// claim cannot spend the session budget on empty turns; tool work between
    /// turns resets the budget because it is progress.
    fn continue_toward_goal(&mut self, ctx: &mut StepContext) -> bool {
        if !ctx.can_claim_goal {
            return false;
        }
        let Some(goal) = self.goal.clone() else {
            return false;
        };
        if self.goal_claim.is_some() {
            return false;
        }
        if self.goal_continuations >= MAX_GOAL_CONTINUATIONS {
            return false;
        }
        self.goal_continuations = self.goal_continuations.saturating_add(1);
        self.active_message_id = None;
        self.push_message(ModelMessage {
            role: MessageRole::User,
            content: format!(
                "You ended your turn without claiming that the session goal is reached. \
                 Goal: {goal}\nContinue working toward it now with tools. If it is reached, \
                 call `claim_goal_reached` with the evidence and then give the user the \
                 result. If you need the user, call `ask_user`."
            ),
            name: Some(GOAL_CONTINUATION_MESSAGE.to_owned()),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        });
        ctx.continue_after_goal = true;
        log::info!(
            "run {} ended its turn without claiming its session goal; continuing ({} of {})",
            self.run.id,
            self.goal_continuations,
            MAX_GOAL_CONTINUATIONS,
        );
        true
    }

    /// Closes the current step after the runtime answered a control tool itself.
    fn complete_step(&mut self, ctx: &mut StepContext) {
        self.step_id = None;
        self.step_index = self.step_index.saturating_add(1);
        ctx.events.push(AgentEvent::StepCompleted {
            run_id: self.run.id,
            step_id: ctx.step_id,
            index: ctx.step_index,
        });
    }

    pub(crate) fn validate_control_revision(
        &self,
        attempt_id: loom_core::RunAttemptId,
        expected_control_revision: u64,
    ) -> Result<()> {
        if self.run.attempt_id != attempt_id
            || self.run.control_revision != expected_control_revision
        {
            return Err(LoomError::new(
                ErrorCode::Conflict,
                "agent interaction belongs to a different attempt or control revision",
                false,
            ));
        }
        Ok(())
    }

    pub(crate) fn next_control_revision(&self) -> Result<u64> {
        self.run.control_revision.checked_add(1).ok_or_else(|| {
            LoomError::new(
                ErrorCode::InvalidState,
                "agent control revision is exhausted",
                false,
            )
        })
    }

    pub(crate) fn model_request(&self) -> Result<(ModelRequest, ContextInspection)> {
        let provider = self.provider()?;
        let initial_count = initial_messages(&self.task).len();
        let source = self.messages.get(initial_count..).unwrap_or_default();
        // Repair legacy transcripts before budgeting, so repair cannot reinsert
        // an oversized output after the assembler has removed it.
        let mut conversation = repair_tool_transcript(source.to_vec(), source);
        // The chat model reads only Jev's answers: the model name and token
        // usage a `decide` result keeps for display and accounting are not
        // decision input and would cost context tokens on every request.
        for message in &mut conversation {
            if message.role == MessageRole::Tool
                && message.name.as_deref() == Some(loom_model::DECIDE_TOOL_NAME)
                && let Some(content) = loom_model::decision_result_for_model(&message.content)
            {
                message.content = content;
            }
        }
        let checkpoint = match self.context_checkpoint.as_ref() {
            Some(summary)
                if summary.projection_version == CONTEXT_PROJECTION_VERSION
                    && summary.source_message_count <= conversation.len()
                    && summary.source_digest
                        == context_projection_digest(
                            &conversation[..summary.source_message_count],
                        )? =>
            {
                Some(summary)
            }
            _ => None,
        };
        let boundary = checkpoint.map_or(0, |summary| summary.source_message_count);
        let mut options = self.options.context.clone();
        // Explicit overrides may lower, but never raise, a known model limit.
        // Unknown models use a conservative bounded fallback instead of an
        // unlimited conversation. Users can supply a known window explicitly.
        options.context_window =
            match (options.context_window, provider.descriptor().context_window) {
                (Some(requested), Some(model)) => Some(requested.min(u64::from(model))),
                (Some(requested), None) => Some(requested),
                (None, model) => Some(model.map_or(8_192, u64::from)),
            };
        for model_limit in [
            provider.descriptor().max_input_tokens.map(u64::from),
            self.options.limits.max_input_tokens,
        ]
        .into_iter()
        .flatten()
        {
            options.max_input_tokens = Some(
                options
                    .max_input_tokens
                    .map_or(model_limit, |requested| requested.min(model_limit)),
            );
        }
        let mut reserve = loom_context::output_reserve_for_model(
            &options,
            provider.descriptor().max_output_tokens.map(u64::from),
        );
        if let Some(session_output_limit) = self.options.limits.max_output_tokens {
            reserve = reserve.min(session_output_limit.saturating_sub(self.usage.output_tokens));
        }
        if reserve == 0 {
            return Err(LoomError::new(
                ErrorCode::ContextLimitExceeded,
                "no output tokens remain in the agent session budget",
                false,
            ));
        }
        reserve = reserve.min(u64::from(u32::MAX));
        options.reserved_output_tokens = Some(reserve);
        let budget = loom_core::ContextBudget::new(
            options.context_window,
            options.max_input_tokens,
            reserve,
        )?;
        let mut tools = if provider.descriptor().capabilities.tool_calling {
            self.tools.definitions()
        } else {
            Vec::new()
        };
        // The claim tool is only meaningful for a session that has a goal, so a
        // goal-less run is not asked to use it.
        if self.goal.is_none() {
            tools.retain(|tool| tool.name != ToolKind::ClaimGoalReached.name());
        }
        let system_instructions = system_instructions_with_builtin_guidance(
            self.task.system_instructions.as_deref(),
            self.goal.as_deref(),
            &tools,
        );
        let completion = CompletionOptions {
            max_output_tokens: Some(reserve as u32),
            ..Default::default()
        };
        let tool_tokens = provider.count_tokens(&ModelRequest {
            model: self.task.model.clone(),
            messages: Vec::new(),
            tools: tools.clone(),
            options: completion.clone(),
        });
        let message_limit = budget
            .effective_input_tokens
            .unwrap_or(u64::MAX)
            .saturating_sub(tool_tokens);
        let message_options = ContextAssemblyOptions {
            context_window: None,
            max_input_tokens: Some(message_limit),
            reserved_output_tokens: Some(reserve),
        };
        let assembly = ContextAssembler::assemble_with_counter(
            &ContextInput {
                system_instructions: Some(system_instructions),
                repository_instructions: self.task.repository_instructions.clone(),
                task: self.task.task.clone(),
                conversation: conversation[boundary..].to_vec(),
                existing_summary: checkpoint.map(|summary| summary.text.clone()),
                latest_user_message: conversation
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, message)| message.role == MessageRole::User)
                    .filter(|(index, _)| *index < boundary)
                    .map(|(_, message)| message.content.clone()),
            },
            &message_options,
            |message| {
                provider.count_tokens(&ModelRequest {
                    model: self.task.model.clone(),
                    messages: vec![message.clone()],
                    tools: Vec::new(),
                    options: completion.clone(),
                })
            },
        )
        .map_err(|mut error| {
            // Name the model limits so a too-small window is visible from the
            // run's error, not only that the budget was exceeded.
            if error.code == ErrorCode::ContextLimitExceeded {
                error.message = format!(
                    "{} (model {}: window {} tokens, output reserve {reserve}, tool schemas \
                     {tool_tokens})",
                    error.message,
                    self.task.model.as_str(),
                    budget
                        .context_window
                        .map_or_else(|| "unknown".to_owned(), |window| window.to_string()),
                );
            }
            error
        })?;
        let mut messages = assembly.messages;
        echo_reasoning_on_assistant_turns(&mut messages, !tools.is_empty());
        let request = ModelRequest {
            model: self.task.model.clone(),
            messages,
            tools,
            options: completion,
        };
        let request_tokens = provider.count_tokens(&request);
        if budget
            .effective_input_tokens
            .is_some_and(|limit| request_tokens > limit)
        {
            return Err(LoomError::new(
                ErrorCode::ContextLimitExceeded,
                format!(
                    "assembled messages and tools use {request_tokens} tokens, above the context budget"
                ),
                false,
            ));
        }
        let mut inspection = assembly.inspection;
        inspection.budget = budget;
        inspection.included_tokens = request_tokens;
        inspection.total_tokens = inspection
            .total_tokens
            .saturating_add(tool_tokens)
            .max(request_tokens);
        if let Some(summary) = &mut inspection.summary {
            summary.source_message_count += boundary;
            summary.projection_version = CONTEXT_PROJECTION_VERSION;
            summary.source_digest =
                context_projection_digest(&conversation[..summary.source_message_count])?;
        }
        if provider.descriptor().context_window.is_none()
            && self.options.context.context_window.is_none()
        {
            inspection.items.push(loom_core::ContextItem {
                kind: loom_core::ContextItemKind::SystemInstructions,
                label: "Model context window unknown; using an 8192-token fallback".to_owned(),
                estimated_tokens: 0,
                included: true,
                omission_reason: None,
            });
        }
        Ok((request, inspection))
    }
}
