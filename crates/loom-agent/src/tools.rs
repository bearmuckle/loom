use super::*;

impl AgentRuntime {
    /// Refreshes the GitHub token, write grant, and repository-access fact from
    /// the backend so a settings change applies to an already-registered run at
    /// the next step.
    pub fn set_github_access(
        &mut self,
        token: Option<String>,
        write_access: bool,
        repository_access: bool,
    ) {
        self.tools
            .set_github_access(token, write_access, repository_access);
    }

    pub(crate) fn execute_tool(
        &mut self,
        call: &ToolCall,
        events: &mut Vec<AgentEvent>,
    ) -> ToolResult {
        events.push(AgentEvent::ToolCallStarted {
            run_id: self.run.id,
            call: call.clone(),
        });
        // Publish the start before running the tool so a long or blocked command
        // is reported as running instead of queued.
        self.flush_prefix(events);
        let cancel = self.control.stream_token();
        let result = match self.decide_budget_refusal(call, 0) {
            Some(refusal) => refusal,
            None => {
                let result = self.tools.execute_with_cancel(call, &cancel);
                self.note_decide_attempt(&result);
                result
            }
        };
        if !result.output.is_empty() {
            events.push(AgentEvent::ToolOutputChunk {
                run_id: self.run.id,
                tool_call_id: call.id,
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
        self.push_tool_message(&result);
        self.count_decider_usage(&result, events);
        self.flush_prefix(events);
        result
    }

    /// Records a tool result in the transcript.
    ///
    /// The stored transcript keeps a `decide` result whole, so Jev's model and
    /// tokens stay visible after a reload; `model_request` strips them before
    /// the chat model reads the result.
    pub(crate) fn push_tool_message(&mut self, result: &ToolResult) {
        self.push_message(ModelMessage {
            role: MessageRole::Tool,
            content: result.output.clone(),
            name: Some(result.name.clone()),
            tool_call_id: Some(result.tool_call_id),
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        });
    }

    /// A failed result for a `decide` call that would exceed the run's decision
    /// budget, or `None` when the call may run. `scheduled` counts the decide
    /// calls of the same batch already allowed ahead of this one.
    ///
    /// Jev is advisory and billed apart from the chat model, so the session
    /// limits do not measure it; this cap is what bounds its spend per run.
    pub(crate) fn decide_budget_refusal(
        &self,
        call: &ToolCall,
        scheduled: u64,
    ) -> Option<ToolResult> {
        if call.name != loom_model::DECIDE_TOOL_NAME {
            return None;
        }
        let cap = self.decide_call_cap();
        let used = self
            .usage
            .decider
            .calls
            .saturating_add(self.failed_decide_calls)
            .saturating_add(scheduled);
        (used >= cap).then(|| ToolResult {
            tool_call_id: call.id,
            name: call.name.clone(),
            success: false,
            output: format!(
                "the decide budget of {cap} calls per run is used up; decide without Jev"
            ),
        })
    }

    /// Counts an executed `decide` call that Jev did not answer. An answered
    /// call is counted by its usage instead (`count_decider_usage`).
    pub(crate) fn note_decide_attempt(&mut self, result: &ToolResult) {
        if result.name == loom_model::DECIDE_TOOL_NAME
            && loom_model::decision_result_usage(result).is_none()
        {
            self.failed_decide_calls = self.failed_decide_calls.saturating_add(1);
        }
    }

    /// The run's `decide` cap: the pinned Jev policy's value, or the default
    /// when the run has no policy.
    pub(crate) fn decide_call_cap(&self) -> u64 {
        self.run.jev.as_ref().map_or(
            MAX_DECIDE_CALLS_PER_RUN,
            loom_core::JevPolicy::decide_call_cap,
        )
    }

    /// Counts the usage Jev reported for one completed `decide` result.
    ///
    /// The usage is read from the result itself, which is the same durable
    /// `ToolCallCompleted` fact, so the count and the result cannot diverge.
    /// Jev is not the chat model, so its tokens go into their own bucket and the
    /// run publishes a fresh usage snapshot right after the completion.
    pub(crate) fn count_decider_usage(
        &mut self,
        result: &ToolResult,
        events: &mut Vec<AgentEvent>,
    ) {
        let Some(call) = loom_model::decision_result_usage(result) else {
            return;
        };
        self.usage.add_decider(
            &call.model,
            call.usage.input_tokens,
            call.usage.output_tokens,
            call.usage.cached_input_tokens,
        );
        events.push(AgentEvent::RunUsageUpdated {
            run_id: self.run.id,
            usage: self.usage.clone(),
        });
    }

    /// Answers a tool call that was not executed with a failure result and
    /// records it in the transcript, so the model reads the reason instead of
    /// the call disappearing from the conversation.
    pub(crate) fn fail_tool_call(
        &mut self,
        call: &ToolCall,
        message: String,
        events: &mut Vec<AgentEvent>,
    ) -> ToolResult {
        let result = ToolResult {
            tool_call_id: call.id,
            name: call.name.clone(),
            success: false,
            output: message,
        };
        events.push(AgentEvent::ToolCallCompleted {
            run_id: self.run.id,
            result: result.clone(),
        });
        events.push(self.complete_tool_activity(&result, AgentActivityStatus::Failed));
        self.push_message(ModelMessage {
            role: MessageRole::Tool,
            content: result.output.clone(),
            name: Some(result.name.clone()),
            tool_call_id: Some(result.tool_call_id),
            tool_calls: Vec::new(),
            reasoning_content: None,
            provider_session: None,
        });
        result
    }

    pub(crate) fn start_activity(&mut self, mut activity: AgentActivityRecord) -> AgentEvent {
        activity.timeline_ordinal = self.allocate_timeline_ordinal();
        let run_id = activity.run_id;
        self.activities.push(activity.clone());
        AgentEvent::ActivityRecorded { run_id, activity }
    }

    pub(crate) fn allocate_timeline_ordinal(&mut self) -> u64 {
        let ordinal = self.next_timeline_ordinal;
        self.next_timeline_ordinal = ordinal
            .checked_add(1)
            .expect("run timeline ordinal space is exhausted");
        ordinal
    }

    pub(crate) fn push_message(&mut self, message: ModelMessage) {
        let ordinal = self.allocate_timeline_ordinal();
        self.message_timeline_ordinals.push(ordinal);
        self.messages.push(message);
    }

    /// The first tool call the model requested that has no matching tool result.
    /// An unanswered call means a step was interrupted between the model
    /// response and the tool result being recorded.
    pub(crate) fn next_unanswered_tool_call(&self) -> Option<ToolCall> {
        let answered = self
            .messages
            .iter()
            .filter_map(|message| message.tool_call_id)
            .collect::<BTreeSet<_>>();
        self.messages
            .iter()
            .filter(|message| message.role == MessageRole::Assistant)
            .flat_map(|message| message.tool_calls.iter())
            .find(|call| !answered.contains(&call.id))
            .cloned()
    }

    pub(crate) fn start_tool_activity(
        &mut self,
        call: &ToolCall,
        parent_id: Option<ActivityId>,
    ) -> AgentEvent {
        let (kind, data) = activity_data_for_call(call, None);
        self.start_activity(AgentActivityRecord {
            id: ActivityId::new(),
            run_id: self.run.id,
            timeline_ordinal: 0,
            parent_id,
            step_id: self.step_id,
            kind,
            status: AgentActivityStatus::Started,
            started_at: Timestamp::now(),
            completed_at: None,
            elapsed_ms: None,
            data,
        })
    }

    pub(crate) fn update_activity_status(
        &mut self,
        tool_call_id: loom_core::ToolCallId,
        status: AgentActivityStatus,
    ) -> AgentEvent {
        let Some(index) = self
            .activities
            .iter()
            .rposition(|activity| activity_contains_call(activity, tool_call_id))
        else {
            log::warn!(
                "tool activity for call {tool_call_id} missing before status update ({status:?}); recording fallback activity"
            );
            return self.start_activity(AgentActivityRecord {
                id: ActivityId::new(),
                run_id: self.run.id,
                timeline_ordinal: 0,
                parent_id: None,
                step_id: self.step_id,
                kind: AgentActivityKind::ToolCall,
                status,
                started_at: Timestamp::now(),
                completed_at: None,
                elapsed_ms: None,
                data: AgentActivityData::ToolCall {
                    call: ToolCall {
                        id: tool_call_id,
                        name: "tool".to_owned(),
                        arguments: serde_json::Value::Null,
                    },
                    result: None,
                },
            });
        };
        let mut activity = self.activities[index].clone();
        activity.status = status;
        self.activities[index] = activity.clone();
        AgentEvent::ActivityRecorded {
            run_id: self.run.id,
            activity,
        }
    }

    pub(crate) fn complete_tool_activity(
        &mut self,
        result: &ToolResult,
        status: AgentActivityStatus,
    ) -> AgentEvent {
        let index = self
            .activities
            .iter()
            .rposition(|activity| activity_contains_call(activity, result.tool_call_id));
        let Some(index) = index else {
            return self.start_activity(AgentActivityRecord {
                id: ActivityId::new(),
                run_id: self.run.id,
                timeline_ordinal: 0,
                parent_id: None,
                step_id: self.step_id,
                kind: AgentActivityKind::ToolCall,
                status,
                started_at: Timestamp::now(),
                completed_at: Some(Timestamp::now()),
                elapsed_ms: Some(0),
                data: AgentActivityData::ToolCall {
                    call: ToolCall {
                        id: result.tool_call_id,
                        name: result.name.clone(),
                        arguments: serde_json::Value::Null,
                    },
                    result: Some(result.clone()),
                },
            });
        };
        let mut activity = self.activities[index].clone();
        let completed_at = Timestamp::now();
        activity.status = status;
        activity.completed_at = Some(completed_at);
        activity.elapsed_ms = Some(
            completed_at
                .as_unix_millis()
                .saturating_sub(activity.started_at.as_unix_millis()),
        );
        activity.data = activity_data_with_result(activity.data, result.clone());
        self.activities[index] = activity.clone();
        AgentEvent::ActivityRecorded {
            run_id: self.run.id,
            activity,
        }
    }

    pub(crate) fn complete_activity(
        &mut self,
        activity_id: ActivityId,
        status: AgentActivityStatus,
        started_at: Timestamp,
    ) -> AgentEvent {
        let completed_at = Timestamp::now();
        let activity = self
            .activities
            .iter_mut()
            .find(|activity| activity.id == activity_id)
            .expect("started activity must be present");
        activity.status = status;
        activity.completed_at = Some(completed_at);
        activity.elapsed_ms = Some(
            completed_at
                .as_unix_millis()
                .saturating_sub(started_at.as_unix_millis()),
        );
        AgentEvent::ActivityRecorded {
            run_id: self.run.id,
            activity: activity.clone(),
        }
    }

    pub(crate) fn take_pending(
        &mut self,
        tool_call_id: loom_core::ToolCallId,
    ) -> Result<PendingApproval> {
        let pending = self.pending_approval.take().ok_or_else(|| {
            LoomError::new(
                ErrorCode::InvalidState,
                "agent run is not waiting for tool approval",
                false,
            )
        })?;
        if pending.call.id != tool_call_id {
            self.pending_approval = Some(pending);
            return Err(LoomError::invalid_request(format!(
                "tool approval is waiting for '{}'",
                tool_call_id
            )));
        }
        Ok(pending)
    }

    pub(crate) fn open_interaction(
        &mut self,
        kind: loom_model::AgentInteractionKind,
        prompt: String,
        tool_call_id: Option<loom_core::ToolCallId>,
        control_revision: u64,
    ) -> InteractionId {
        let id = InteractionId::new();
        self.interactions.push(AgentInteractionRecord {
            id,
            run_id: self.run.id,
            session_id: self.session_id,
            attempt_id: self.run.attempt_id,
            control_revision,
            kind,
            status: loom_model::AgentInteractionStatus::Pending,
            tool_call_id,
            prompt,
            decision: None,
            created_at: Timestamp::now(),
            resolved_at: None,
        });
        id
    }

    pub(crate) fn pending_interaction_id(
        &self,
        kind: loom_model::AgentInteractionKind,
        attempt_id: loom_core::RunAttemptId,
        control_revision: u64,
        tool_call_id: Option<loom_core::ToolCallId>,
    ) -> Result<InteractionId> {
        self.interactions
            .iter()
            .rev()
            .find(|interaction| {
                interaction.kind == kind
                    && interaction.status == loom_model::AgentInteractionStatus::Pending
                    && interaction.attempt_id == attempt_id
                    && interaction.control_revision == control_revision
                    && interaction.tool_call_id == tool_call_id
            })
            .map(|interaction| interaction.id)
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::InvalidState,
                    "pending run interaction is missing from durable history",
                    false,
                )
            })
    }

    pub(crate) fn resolve_interaction(
        &mut self,
        interaction_id: InteractionId,
        status: loom_model::AgentInteractionStatus,
        decision: Option<ApprovalDecision>,
    ) -> Result<()> {
        let interaction = self
            .interactions
            .iter_mut()
            .find(|interaction| interaction.id == interaction_id)
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::InvalidState,
                    "run interaction is missing from runtime history",
                    false,
                )
            })?;
        if interaction.status != loom_model::AgentInteractionStatus::Pending {
            return Err(LoomError::invalid_state(
                "run interaction has already been resolved",
            ));
        }
        interaction.status = status;
        interaction.decision = decision;
        interaction.resolved_at = Some(Timestamp::now());
        Ok(())
    }

    pub(crate) fn abandon_pending_interactions(&mut self, attempt_id: loom_core::RunAttemptId) {
        let resolved_at = Timestamp::now();
        for interaction in &mut self.interactions {
            if interaction.attempt_id == attempt_id
                && interaction.status == loom_model::AgentInteractionStatus::Pending
            {
                interaction.status = loom_model::AgentInteractionStatus::Abandoned;
                interaction.resolved_at = Some(resolved_at);
            }
        }
    }
}
