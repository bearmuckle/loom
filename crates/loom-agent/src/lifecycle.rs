use super::*;

/// Whether `provider` is an agent harness, Claude Code or Antigravity, whose
/// tool calls carry a permission decision back to the CLI.
pub(crate) fn carries_claude_code_permissions(provider: &dyn ModelProvider) -> bool {
    matches!(
        provider.descriptor().provider.as_str(),
        loom_model::CLAUDE_CODE_PROVIDER_ID | loom_model::ANTIGRAVITY_PROVIDER_ID
    )
}

/// Tells `provider` where the run works and where its build output belongs.
///
/// A provider built for a run, a model switch or a fresh credential is new and
/// has been told neither, while a harness that runs its own tools in the
/// checkout needs both.
pub(crate) fn bind_provider(
    provider: &mut dyn ModelProvider,
    tools: &ToolExecutor,
    approval_policy: &ApprovalPolicy,
) {
    provider.bind_workspace(tools.root());
    provider.bind_build_cache(tools.build_cache_root());
    provider.bind_additional_directories(&tools.attached_directories());
    provider.bind_approval_policy(approval_policy);
}

impl AgentRuntime {
    pub fn new(
        session_id: AgentSessionId,
        task: AgentTask,
        provider: Box<dyn ModelProvider>,
        tools: ToolExecutor,
    ) -> Self {
        Self::new_with_options(
            session_id,
            task,
            provider,
            tools,
            ApprovalPolicy::default(),
            AgentRuntimeOptions::default(),
        )
    }

    pub fn new_with_options(
        session_id: AgentSessionId,
        task: AgentTask,
        provider: Box<dyn ModelProvider>,
        tools: ToolExecutor,
        approval_policy: ApprovalPolicy,
        options: AgentRuntimeOptions,
    ) -> Self {
        let now = Timestamp::now();
        let run = AgentRunSnapshot {
            id: RunId::new(),
            attempt_id: loom_core::RunAttemptId::new(),
            control_revision: 0,
            session_id,
            task: task.task.clone(),
            model: task.model.clone(),
            state: AgentRunState::Planning,
            started_at: now,
            updated_at: now,
            completed_at: None,
            summary: None,
            evidence: Vec::new(),
            approval_policy: Some(approval_policy.clone()),
            // A run created here has no Jev switches pinned: the caller that
            // creates a run resolves them (workspace, project, session, and the
            // decider credential) and pins the result.
            jev: None,
        };
        let attempts = vec![loom_model::AgentRunAttemptRecord {
            run_id: run.id,
            session_id,
            id: run.attempt_id,
            number: 1,
            state: run.state,
            checkpoint_id: options.checkpoint_id,
            started_at: now,
            completed_at: None,
        }];
        let plan = AgentPlan {
            steps: Vec::new(),
            title: None,
        };
        let messages = initial_messages(&task);
        let message_timeline_ordinals = (0..messages.len())
            .map(|ordinal| u64::try_from(ordinal).expect("initial message count fits in u64"))
            .collect::<Vec<_>>();
        let next_timeline_ordinal =
            u64::try_from(messages.len()).expect("initial message count fits in u64");
        let mut tools = tools;
        tools.set_claude_code_permissions(carries_claude_code_permissions(provider.as_ref()));
        let mut provider = provider;
        bind_provider(provider.as_mut(), &tools, &approval_policy);
        Self {
            session_id,
            task,
            run,
            attempts,
            plan,
            provider: Some(provider),
            tools,
            messages,
            message_timeline_ordinals,
            next_timeline_ordinal,
            last_project_message_sequence: 0,
            last_queued_direction_sequence: 0,
            pending_approval: None,
            pending_tool_execution: None,
            pending_project_join: None,
            pending_input: None,
            last_failed_call: None,
            next_message_id: 0,
            active_message_id: None,
            approval_policy,
            options,
            usage: UsageSnapshot::default(),
            context_inspection: None,
            reported_context: None,
            context_checkpoint: None,
            provider_cursor: 0,
            step_id: None,
            step_index: 0,
            activities: Vec::new(),
            interactions: Vec::new(),
            denied_tool_calls: BTreeSet::new(),
            output_truncation_retries: 0,
            invalid_tool_call_retries: 0,
            goal: None,
            goal_claim: None,
            failed_decide_calls: 0,
            goal_continuations: 0,
            control: RunControl::new(),
            observer: None,
            flush_offset: 0,
            read_pool: pool::shared_read_pool(),
        }
    }

    pub fn new_with_policy(
        session_id: AgentSessionId,
        task: AgentTask,
        provider: Box<dyn ModelProvider>,
        tools: ToolExecutor,
        approval_policy: ApprovalPolicy,
    ) -> Self {
        Self::new_with_options(
            session_id,
            task,
            provider,
            tools,
            approval_policy,
            AgentRuntimeOptions::default(),
        )
    }

    pub fn new_with_policy_and_options(
        session_id: AgentSessionId,
        task: AgentTask,
        provider: Box<dyn ModelProvider>,
        tools: ToolExecutor,
        approval_policy: ApprovalPolicy,
        options: AgentRuntimeOptions,
    ) -> Self {
        Self::new_with_options(session_id, task, provider, tools, approval_policy, options)
    }

    /// Replaces the shared read-only tool pool. Test-only: production runtimes
    /// use the process-wide bounded pool so concurrency stays global.
    #[cfg(test)]
    pub(crate) fn set_read_pool(&mut self, pool: Arc<pool::BoundedPool>) {
        self.read_pool = pool;
    }
}
