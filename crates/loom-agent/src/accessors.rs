use super::*;

impl AgentRuntime {
    pub fn run_id(&self) -> RunId {
        self.run.id
    }

    /// Handle used to pause or interrupt this run while it is executing.
    pub fn control(&self) -> RunControl {
        self.control.clone()
    }

    /// Installs an observer that receives every event as it is produced,
    /// including assistant deltas that arrive mid-completion.
    ///
    /// When an observer is installed the returned event vectors are still
    /// complete; callers that journal through the observer must not journal the
    /// returned events again.
    pub fn set_event_observer(&mut self, observer: AgentEventObserver) {
        self.observer = Some(observer);
    }

    pub(crate) fn take_provider(&mut self) -> Result<Box<dyn ModelProvider>> {
        self.provider.take().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "agent run has no model provider attached",
                false,
            )
        })
    }

    pub(crate) fn provider(&self) -> Result<&dyn ModelProvider> {
        self.provider.as_deref().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "agent run has no model provider attached",
                false,
            )
        })
    }

    pub fn session_id(&self) -> AgentSessionId {
        self.session_id
    }

    pub fn snapshot(&self) -> AgentRunSnapshot {
        self.run.clone()
    }

    /// Pins the Jev switches this run evaluates against.
    ///
    /// The caller resolves the workspace, project, session, and credential
    /// result once, like the approval policy, and pins it here. A later scope
    /// change therefore applies from the next run instead of changing what a
    /// run that already started may ask.
    pub fn set_jev_policy(&mut self, policy: Option<JevPolicy>) {
        self.run.jev = policy;
    }

    pub fn usage(&self) -> UsageSnapshot {
        self.usage.clone()
    }

    /// Continues this run with `model` from its next turn.
    ///
    /// The provider is replaced together with the task and run model so the
    /// next request is assembled and priced for the model it actually calls.
    /// Returns whether the model changed, so the caller journals only a real
    /// switch.
    pub fn set_model(
        &mut self,
        model: ModelId,
        provider: Box<dyn ModelProvider>,
        input_cost_micros_per_1k: u64,
        output_cost_micros_per_1k: u64,
    ) -> Result<bool> {
        if model == self.task.model {
            return Ok(false);
        }
        if provider.descriptor().id != model {
            return Err(LoomError::invalid_request(format!(
                "provider model '{}' does not match requested model '{}'",
                provider.descriptor().id.as_str(),
                model.as_str()
            )));
        }
        log::info!(
            "run {} switches from model {} to {}",
            self.run.id,
            self.task.model.as_str(),
            model.as_str()
        );
        // The tools follow the model: a model served elsewhere cannot act on a
        // Claude Code permission decision, so that call stops being executable.
        let carries_permissions =
            super::lifecycle::carries_claude_code_permissions(provider.as_ref());
        // A provider created for the switch has not seen the workspace or the
        // build cache yet, and a harness that runs in the session's checkout
        // needs both before its next turn.
        let mut provider = provider;
        super::lifecycle::bind_provider(provider.as_mut(), &self.tools, &self.approval_policy);
        self.task.model = model.clone();
        self.run.model = model;
        self.run.updated_at = Timestamp::now();
        self.options.input_cost_micros_per_1k = input_cost_micros_per_1k;
        self.options.output_cost_micros_per_1k = output_cost_micros_per_1k;
        self.provider = Some(provider);
        self.tools.set_claude_code_permissions(carries_permissions);
        self.provider_cursor = 0;
        Ok(true)
    }

    /// Replaces the provider this run calls without changing its model.
    ///
    /// A replacement carries the same model and a newly resolved credential, so
    /// a provider API key replaced on the worker reaches a registered run
    /// before its next model request. Nothing else changes: the model, the
    /// pricing, the journal, and the provider cursor stay as they are, because
    /// only the credential the provider authenticates with is new. A provider
    /// for another model is refused so a run never calls a model it did not
    /// price.
    pub fn replace_provider(&mut self, provider: Box<dyn ModelProvider>) -> Result<()> {
        let provider_model = provider.descriptor().id.clone();
        if provider_model != self.task.model {
            return Err(LoomError::invalid_request(format!(
                "provider model '{}' does not match run model '{}'",
                provider_model.as_str(),
                self.task.model.as_str()
            )));
        }
        log::info!(
            "run {} re-authenticates model {} with the current provider configuration",
            self.run.id,
            self.task.model.as_str()
        );
        // The replacement is a newly built provider, so it is told where the run
        // works as the one it replaces was.
        let mut provider = provider;
        super::lifecycle::bind_provider(provider.as_mut(), &self.tools, &self.approval_policy);
        self.provider = Some(provider);
        Ok(())
    }

    /// The session goal this run works against, or `None` when the session has
    /// none. The server refreshes it from the durable session record before each
    /// model turn, so a goal change reaches an active run.
    pub fn goal(&self) -> Option<&str> {
        self.goal.as_deref()
    }

    /// What the model stated when it claimed the goal is reached, or `None`
    /// while the goal is still open.
    pub fn goal_claim(&self) -> Option<&str> {
        self.goal_claim.as_deref()
    }

    /// Replaces the goal this run works against and reopens it: a claim already
    /// made belonged to the previous goal. Returns whether the goal changed, so
    /// the server can journal only real changes.
    pub fn set_goal(&mut self, goal: Option<String>) -> bool {
        let goal = goal.and_then(|goal| loom_core::normalize_session_goal(&goal).ok());
        if goal == self.goal {
            return false;
        }
        log::info!(
            "run {} now works against {}session goal",
            self.run.id,
            if goal.is_some() { "the " } else { "no " }
        );
        self.goal = goal;
        self.goal_claim = None;
        self.goal_continuations = 0;
        true
    }

    pub fn limits(&self) -> &SessionLimits {
        &self.options.limits
    }

    pub fn limit_status(&self) -> LimitStatus {
        let mut usage = self.usage.clone();
        usage.elapsed_ms = Timestamp::now()
            .as_unix_millis()
            .saturating_sub(self.run.started_at.as_unix_millis());
        LimitStatus::new(self.options.limits.clone(), usage)
    }

    pub fn context_inspection(&self) -> Option<ContextInspection> {
        self.context_inspection.clone()
    }

    pub fn plan(&self) -> AgentPlan {
        self.plan.clone()
    }

    pub fn pending_approval(&self) -> Option<ToolCall> {
        self.pending_approval
            .as_ref()
            .map(|pending| pending.call.clone())
    }

    pub fn pending_input(&self) -> Option<String> {
        self.pending_input.clone()
    }

    pub fn pending_project_join(&self) -> Option<ProjectJoinContinuation> {
        self.pending_project_join.clone()
    }

    pub fn messages(&self) -> Vec<ModelMessage> {
        self.messages.clone()
    }

    /// Borrowed view of the transcript for a caller that must not copy it.
    ///
    /// The run worker reads this at every model-turn boundary, where copying the
    /// whole transcript would cost more than the check itself.
    pub fn transcript(&self) -> &[ModelMessage] {
        &self.messages
    }

    pub fn last_project_message_sequence(&self) -> u64 {
        self.last_project_message_sequence
    }

    pub fn last_queued_direction_sequence(&self) -> u64 {
        self.last_queued_direction_sequence
    }

    /// Marks every direction queued up to `sequence` as handled without
    /// delivering it, so an interrupted run does not pick up instructions that
    /// were meant for the work it was just stopped from doing.
    pub fn discard_queued_directions_through(&mut self, sequence: u64) {
        self.last_queued_direction_sequence = self.last_queued_direction_sequence.max(sequence);
    }

    /// Sets the durable inbox cursor before a new run begins in this session.
    pub fn set_project_message_cursor(&mut self, sequence: u64) {
        self.last_project_message_sequence = self.last_project_message_sequence.max(sequence);
    }

    /// Whether a tool call or project join still owns the next transcript turn.
    ///
    /// Appending a conversation turn before it would put a message between an
    /// assistant `tool_calls` turn and the tool messages that answer each call,
    /// and a chat-completions route rejects that whole request instead of
    /// answering it.
    fn owes_a_tool_turn(&self) -> bool {
        self.pending_tool_execution.is_some()
            || self.pending_project_join.is_some()
            || self.pending_approval.is_some()
    }

    /// Whether a tool turn or an open input prompt owns the next transcript
    /// turn.
    ///
    /// A tool result, a project join, an approval, or an input prompt owns the
    /// next turn; the model reads an unrelated turn appended before it out of
    /// order, and a split tool call is refused by the provider outright.
    fn owes_a_pending_turn(&self) -> bool {
        self.owes_a_tool_turn() || self.pending_input.is_some()
    }

    /// Injects one durable project message at a safe model-turn boundary.
    /// Returns false when it was already delivered or the runtime is blocked.
    pub fn append_project_message(&mut self, message: &AgentMessageRecord) -> Result<bool> {
        if message.project_sequence <= self.last_project_message_sequence {
            return Ok(false);
        }
        if self.owes_a_pending_turn()
            || !matches!(
                self.run.state,
                AgentRunState::Planning
                    | AgentRunState::Executing
                    | AgentRunState::Evaluating
                    | AgentRunState::Completed
                    | AgentRunState::Failed
                    | AgentRunState::Cancelled
            )
        {
            return Ok(false);
        }
        let kind = match message.kind {
            loom_core::AgentMessageKind::Progress => "progress",
            loom_core::AgentMessageKind::Result => "result",
            loom_core::AgentMessageKind::Question => "question",
            loom_core::AgentMessageKind::Blocker => "blocker",
            loom_core::AgentMessageKind::Direction => "direction",
            loom_core::AgentMessageKind::Answer => "answer",
        };
        let task = message
            .task_id
            .map(|task_id| format!("; task {task_id}"))
            .unwrap_or_default();
        let mut model_message = ModelMessage::new(
            MessageRole::User,
            format!(
                "[Project message {} from agent {} ({kind}{task})]\n{}",
                message.project_sequence, message.sender_session_id, message.body
            ),
        );
        model_message.name = Some("loom_project_message".to_owned());
        self.push_message(model_message);
        self.last_project_message_sequence = message.project_sequence;
        Ok(true)
    }

    /// Appends a system-generated project notification turn.
    ///
    /// Used to tell a manager that a child finished without sending its own
    /// result. The message is framed like a project message so it is treated as
    /// collaborator input, not a user instruction.
    ///
    /// Returns whether the turn was appended. A run that still owes a tool
    /// result, a project join, an approval, or an input answer refuses it: the
    /// caller keeps the notice owed and offers it again at the next safe
    /// model-turn boundary, exactly like a durable project message.
    pub fn notify_project_child_finished(&mut self, body: String) -> bool {
        if self.owes_a_pending_turn() {
            return false;
        }
        let mut message = ModelMessage::new(MessageRole::User, body);
        message.name = Some("loom_project_message".to_owned());
        self.push_message(message);
        true
    }

    /// Delivers one user direction that was queued while the run was executing.
    ///
    /// A direction is applied only at a safe model-turn boundary. It answers a
    /// pending input prompt when one is open, continues a run whose current
    /// turn just completed, and otherwise is appended as a user turn. Returns
    /// `true` when the direction was delivered (or was already delivered) and
    /// the cursor advanced; `false` when the run is blocked on a tool/approval
    /// turn or ended in `Failed`/`Cancelled`.
    pub fn deliver_queued_direction(&mut self, sequence: u64, message: &str) -> Result<bool> {
        if sequence <= self.last_queued_direction_sequence {
            return Ok(true);
        }
        if self.owes_a_tool_turn()
            || matches!(
                self.run.state,
                AgentRunState::Failed | AgentRunState::Cancelled
            )
        {
            return Ok(false);
        }
        let attempt_id = self.run.attempt_id;
        let control_revision = self.run.control_revision;
        let mut interaction_id = None;
        if self.pending_input.is_some() {
            let pending = self.pending_interaction_id(
                loom_model::AgentInteractionKind::UserInput,
                attempt_id,
                control_revision,
                None,
            )?;
            interaction_id = Some(pending);
            let revision = self.next_control_revision()?;
            self.resolve_interaction(pending, loom_model::AgentInteractionStatus::Answered, None)?;
            self.run.control_revision = revision;
            self.pending_input = None;
        }
        self.push_message(ModelMessage::new(MessageRole::User, message.to_owned()));
        self.last_queued_direction_sequence = sequence;
        self.last_failed_call = None;
        self.run.completed_at = None;
        self.run.summary = None;
        self.active_message_id = None;
        let mut events = vec![AgentEvent::UserMessage {
            run_id: self.run.id,
            attempt_id: self.run.attempt_id,
            control_revision: self.run.control_revision,
            interaction_id,
            text: message.to_owned(),
        }];
        events.extend(self.set_state(AgentRunState::Executing));
        self.publish(Ok(events))?;
        Ok(true)
    }

    /// Parks the exact pending tool call as a durable project-join continuation.
    ///
    /// The operation is idempotent for the same wait id and call. A different
    /// continuation cannot replace an already parked call, and the call must
    /// still be the runtime's pending execution.
    pub fn park_pending_project_join(
        &mut self,
        wait_id: impl Into<String>,
        original_call: ToolCall,
    ) -> Result<Vec<AgentEvent>> {
        let result = self.park_pending_project_join_inner(wait_id.into(), original_call);
        self.publish(result)
    }

    pub(crate) fn park_pending_project_join_inner(
        &mut self,
        wait_id: String,
        original_call: ToolCall,
    ) -> Result<Vec<AgentEvent>> {
        if wait_id.trim().is_empty() || wait_id.len() > 256 {
            return Err(LoomError::invalid_request(
                "project join wait id must contain 1 to 256 bytes",
            ));
        }
        if let Some(existing) = &self.pending_project_join {
            if existing.wait_id == wait_id && existing.call == original_call {
                return Ok(Vec::new());
            }
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "a different project join continuation is already parked",
                false,
            ));
        }
        if self.pending_tool_execution.as_ref() != Some(&original_call) {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "project join call is not the pending tool execution",
                false,
            ));
        }
        if self.pending_approval.is_some() || self.pending_input.is_some() {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "agent runtime has another pending interaction",
                false,
            ));
        }
        if !matches!(
            self.run.state,
            AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating
        ) {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "agent run is not active while parking a project join",
                false,
            ));
        }

        self.pending_tool_execution = None;
        self.pending_project_join = Some(ProjectJoinContinuation {
            wait_id,
            call: original_call.clone(),
        });
        let mut events = vec![AgentEvent::ToolCallStarted {
            run_id: self.run.id,
            call: original_call,
        }];
        events.extend(self.set_state(AgentRunState::Paused));
        Ok(events)
    }

    /// Abandons a parked project join so a newer user direction can be handled.
    ///
    /// The original deferred tool call receives a bounded failure result and the
    /// continuation is cleared, so the owner can abandon the durable wait and
    /// resume the run without replaying an uncertain external tool effect.
    /// Returns no events when no join is parked.
    pub fn abandon_project_join(&mut self, reason: impl Into<String>) -> Result<Vec<AgentEvent>> {
        let result = self.abandon_project_join_inner(reason.into());
        self.publish(result)
    }

    pub(crate) fn abandon_project_join_inner(&mut self, reason: String) -> Result<Vec<AgentEvent>> {
        let Some(continuation) = self.pending_project_join.as_ref() else {
            return Ok(Vec::new());
        };
        let wait_id = continuation.wait_id.clone();
        let call = continuation.call.clone();
        let result = ToolResult {
            tool_call_id: call.id,
            name: call.name,
            success: true,
            output: format!("Project child wait was superseded: {reason}"),
        };
        let progress = self.complete_project_join_inner(&wait_id, result)?;
        Ok(progress.events)
    }

    /// Completes a previously parked project join exactly once.
    ///
    /// Both the durable wait id and the original model tool-call id/name must
    /// match the parked continuation. The resulting Tool message is appended
    /// to conversation history so the next model step can continue normally.
    pub fn complete_project_join(
        &mut self,
        wait_id: &str,
        result: ToolResult,
    ) -> Result<RunProgress> {
        let result = self.complete_project_join_inner(wait_id, result);
        self.publish_progress(result)
    }

    pub(crate) fn complete_project_join_inner(
        &mut self,
        wait_id: &str,
        result: ToolResult,
    ) -> Result<RunProgress> {
        let Some(continuation) = self.pending_project_join.as_ref() else {
            let already_completed = self.messages.iter().any(|message| {
                message.role == MessageRole::Tool
                    && message.tool_call_id == Some(result.tool_call_id)
                    && message.name.as_deref() == Some(result.name.as_str())
                    && message.content == result.output
            });
            if already_completed {
                return Ok(RunProgress::blocked(Vec::new()));
            }
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "there is no pending project join continuation",
                false,
            ));
        };
        if continuation.wait_id != wait_id {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "project join wait id does not match the pending continuation",
                false,
            ));
        }
        if result.tool_call_id != continuation.call.id || result.name != continuation.call.name {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "project join result does not match the original tool call",
                false,
            ));
        }

        let continuation = self
            .pending_project_join
            .take()
            .expect("the validated project join continuation must still be present");
        let mut events = Vec::new();
        if !result.output.is_empty() {
            events.push(AgentEvent::ToolOutputChunk {
                run_id: self.run.id,
                tool_call_id: continuation.call.id,
                chunk: result.output.clone(),
            });
        }
        events.push(AgentEvent::ToolCallCompleted {
            run_id: self.run.id,
            result: result.clone(),
        });
        events.push(self.complete_tool_activity(
            &result,
            if result.success {
                AgentActivityStatus::Completed
            } else {
                AgentActivityStatus::Failed
            },
        ));
        self.push_message(ModelMessage {
            role: MessageRole::Tool,
            content: result.output,
            name: Some(result.name),
            tool_call_id: Some(result.tool_call_id),
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        });
        self.last_failed_call = None;
        let continues = matches!(
            self.run.state,
            AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating
        );
        let progress = if continues {
            RunProgress::running(events)
        } else {
            RunProgress::blocked(events)
        };
        Ok(progress)
    }

    pub fn checkpoint_id(&self) -> Option<loom_core::CheckpointId> {
        self.options.checkpoint_id
    }

    pub fn add_evidence(&mut self, links: impl IntoIterator<Item = EvidenceLink>) {
        self.run.evidence.extend(links);
    }
}
