use super::*;

impl AgentRuntime {
    pub(crate) fn exceeded_limits(&mut self) -> Option<LimitStatus> {
        self.usage.elapsed_ms = Timestamp::now()
            .as_unix_millis()
            .saturating_sub(self.run.started_at.as_unix_millis());
        let status = LimitStatus::new(self.options.limits.clone(), self.usage.clone());
        status.is_exceeded().then_some(status)
    }

    pub(crate) fn append_assistant_text(&mut self, text: &str) {
        if let Some(last) = self.messages.last_mut()
            && last.role == MessageRole::Assistant
        {
            last.content.push_str(text);
            return;
        }
        self.push_message(ModelMessage::new(MessageRole::Assistant, text));
    }

    /// Keeps provider reasoning on the assistant turn so providers that require
    /// it to be echoed back (DeepSeek thinking mode) accept the next request.
    pub(crate) fn append_assistant_reasoning(&mut self, text: &str) {
        if let Some(last) = self.messages.last_mut()
            && last.role == MessageRole::Assistant
        {
            last.reasoning_content
                .get_or_insert_with(String::new)
                .push_str(text);
            return;
        }
        let mut message = ModelMessage::new(MessageRole::Assistant, "");
        message.reasoning_content = Some(text.to_owned());
        self.push_message(message);
    }

    /// Keeps the harness conversation the step reported on the step's own
    /// assistant message, where a provider built after a restart looks for it.
    /// The id may arrive before that message exists, so this runs after every
    /// streamed event; a step that writes no assistant message keeps nothing.
    pub(crate) fn tag_provider_session(&mut self, ctx: &StepContext) {
        let Some(id) = &ctx.provider_session else {
            return;
        };
        if let Some(message) = self.messages.get_mut(ctx.first_message..).and_then(|step| {
            step.iter_mut()
                .rev()
                .find(|message| message.role == MessageRole::Assistant)
        }) && message.provider_session.as_ref() != Some(id)
        {
            message.provider_session = Some(id.clone());
        }
    }

    pub(crate) fn append_assistant_tool_call(&mut self, call: ToolCall) {
        if let Some(last) = self.messages.last_mut()
            && last.role == MessageRole::Assistant
        {
            last.tool_calls.push(call);
            return;
        }
        self.push_message(ModelMessage {
            role: MessageRole::Assistant,
            content: String::new(),
            name: None,
            tool_call_id: None,
            tool_calls: vec![call],
            reasoning_content: None,
            provider_session: None,
        });
    }

    pub(crate) fn assistant_message_id(&mut self) -> u64 {
        if let Some(message_id) = self.active_message_id {
            return message_id;
        }
        let message_id = self.next_message_id;
        self.next_message_id = self.next_message_id.saturating_add(1);
        self.active_message_id = Some(message_id);
        message_id
    }

    pub(crate) fn set_state(&mut self, state: AgentRunState) -> Vec<AgentEvent> {
        if matches!(
            state,
            AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
        ) {
            self.abandon_pending_interactions(self.run.attempt_id);
            self.pending_approval = None;
            self.pending_tool_execution = None;
            self.pending_input = None;
        }
        if self.run.state == state {
            return Vec::new();
        }
        self.run.state = state;
        let updated_at = Timestamp::now();
        self.run.updated_at = updated_at;
        let attempt = self
            .attempts
            .iter_mut()
            .rfind(|attempt| attempt.id == self.run.attempt_id)
            .expect("the current run attempt must be recorded");
        attempt.state = state;
        attempt.completed_at = if matches!(
            state,
            AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
        ) {
            Some(updated_at)
        } else {
            None
        };
        vec![AgentEvent::RunStateChanged {
            run_id: self.run.id,
            state,
        }]
    }

    pub(crate) fn finish_completed(&mut self) -> Vec<AgentEvent> {
        let mut events = self.set_state(AgentRunState::Completed);
        self.run.completed_at = Some(Timestamp::now());
        self.run.summary = Some(format!("Completed task: {}", self.task.task));
        events.push(AgentEvent::RunCompleted {
            snapshot: self.run.clone(),
        });
        events
    }

    /// Completes a goal-driven run that kept ending its turns without claiming
    /// the goal, after the continuation budget ran out. The summary says the
    /// goal was never claimed so the result is not read as a reached goal.
    pub(crate) fn finish_completed_after_unclaimed_goal(&mut self) -> Vec<AgentEvent> {
        log::warn!(
            "run {} completed without claiming its session goal after {} continuations",
            self.run.id,
            self.goal_continuations,
        );
        let mut events = self.set_state(AgentRunState::Completed);
        self.run.completed_at = Some(Timestamp::now());
        self.run.summary = Some(format!(
            "Completed task: {} (the goal was not claimed reached)",
            self.task.task
        ));
        events.push(AgentEvent::RunCompleted {
            snapshot: self.run.clone(),
        });
        events
    }

    pub(crate) fn finish_cancelled(&mut self) -> Vec<AgentEvent> {
        let mut events = self.set_state(AgentRunState::Cancelled);
        self.run.completed_at = Some(Timestamp::now());
        self.run.summary = Some("Model cancelled the run".to_owned());
        events.push(AgentEvent::RunCompleted {
            snapshot: self.run.clone(),
        });
        events
    }

    /// Fails a run before it starts executing, reporting the real reason in the
    /// transcript and session state instead of a cancellation. The server uses
    /// this when a queued run is rejected before admission.
    pub fn fail(&mut self, reason: impl Into<String>) -> Result<Vec<AgentEvent>> {
        let events = self.finish_failed(reason);
        self.publish(Ok(events))
    }

    pub(crate) fn finish_failed(&mut self, reason: impl Into<String>) -> Vec<AgentEvent> {
        let reason = reason.into();
        // Every producer of a failed run routes through here, so this one line
        // reports the failure reason for the whole runtime.
        log::warn!(
            "agent run {} failed in session {} (attempt {}, model {}): {reason}",
            self.run.id,
            self.run.session_id,
            self.run.attempt_id,
            self.run.model.as_str()
        );
        let mut events = self.set_state(AgentRunState::Failed);
        self.run.completed_at = Some(Timestamp::now());
        self.run.summary = Some(format!(
            "{}{reason}",
            loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX
        ));
        events.push(AgentEvent::RunCompleted {
            snapshot: self.run.clone(),
        });
        events
    }
}
