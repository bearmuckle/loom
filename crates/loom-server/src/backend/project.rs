use super::*;

impl InProcessBackend {
    pub(crate) fn reconcile_project_tasks_and_resume_queued(
        self: &Arc<Self>,
        reconcile_persisted_runs: bool,
    ) -> Result<()> {
        let Some(persistence) = self.persistence.as_ref() else {
            return Ok(());
        };
        let sessions = self.sessions()?.list_in_workspace(None, true);
        let session_ids = sessions
            .iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        let workspace_ids = sessions
            .iter()
            .map(|session| session.workspace_id)
            .collect::<BTreeSet<_>>();
        let mut project_ids = BTreeSet::new();
        for session_id in session_ids {
            let project_id = ProjectId::from_uuid(*session_id.as_uuid());
            if persistence.load_project_snapshot(project_id)?.is_some() {
                project_ids.insert(project_id);
            }
        }
        let connection = self.connect();
        for project_id in project_ids {
            let mut project_tasks = persistence.list_project_tasks(project_id)?;
            for task in &mut project_tasks {
                if reconcile_persisted_runs {
                    let latest_run =
                        persistence.load_latest_run_summary_for_session(task.target_session_id)?;
                    let recovered_status = latest_run
                        .as_ref()
                        .map(|summary| delegated_task_status_for_run_state(summary.snapshot.state))
                        .or_else(|| {
                            (task.status == loom_core::DelegatedTaskStatus::Running)
                                .then_some(loom_core::DelegatedTaskStatus::Queued)
                        });
                    if let Some(status) = recovered_status
                        && status != task.status
                        && persistence.update_delegated_task_status(
                            task.task_id,
                            status,
                            Timestamp::now(),
                        )?
                    {
                        let Some(updated_task) = persistence.load_delegated_task(task.task_id)?
                        else {
                            return Err(LoomError::not_found("delegated task", task.task_id));
                        };
                        *task = updated_task;
                        self.journal_project_task_update(task.clone())?;
                    }
                }
            }

            let task_statuses = project_tasks
                .iter()
                .map(|task| (task.task_id, task.status))
                .collect::<Vec<_>>();
            for task in &mut project_tasks {
                let failed_dependency = task.dependencies.iter().any(|dependency| {
                    task_statuses.iter().any(|(task_id, status)| {
                        task_id == dependency
                            && matches!(
                                status,
                                loom_core::DelegatedTaskStatus::Failed
                                    | loom_core::DelegatedTaskStatus::Cancelled
                            )
                    })
                });
                if task.status == loom_core::DelegatedTaskStatus::Queued
                    && failed_dependency
                    && persistence.update_delegated_task_status_if_queued(
                        task.task_id,
                        loom_core::DelegatedTaskStatus::Blocked,
                        Timestamp::now(),
                    )?
                {
                    *task = persistence
                        .load_delegated_task(task.task_id)?
                        .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
                    self.journal_project_task_update(task.clone())?;
                }
            }
            connection.reconcile_project_child_integrations(project_id)?;
        }
        for workspace_id in workspace_ids {
            connection
                .drain_workspace_project_admissions(workspace_id, reconcile_persisted_runs)?;
        }
        Ok(())
    }

    /// Journals one delegated-task update together with the child's own agent
    /// record.
    ///
    /// The task record only tells the requester that its delegated task moved;
    /// a client following the parent's stream learns the child's state from
    /// `ProjectAgentUpdated`, so a child that belongs to a parent reports its
    /// agent record to that parent before the task update reaches the
    /// requester. The snapshot read is best effort: the durable task update is
    /// the fact that must not be lost, so a failed lookup is logged and only
    /// the agent event is dropped.
    pub(crate) fn journal_project_task_update(
        &self,
        task: loom_core::DelegatedTaskRecord,
    ) -> Result<()> {
        let agent = match self.persistence.as_ref() {
            Some(persistence) => match persistence.load_project_snapshot(task.project_id) {
                Ok(project) => project.and_then(|project| {
                    project
                        .agents
                        .into_iter()
                        .find(|agent| agent.session_id == task.target_session_id)
                }),
                Err(error) => {
                    log::warn!(
                        "could not journal the state of child {} to its parent: {}",
                        task.target_session_id,
                        error.message
                    );
                    None
                }
            },
            None => None,
        };
        if let Some(agent) = agent
            && let Some(parent_session_id) = agent.parent_session_id
        {
            self.journal()?.append_server_event(
                parent_session_id,
                ServerEvent::ProjectAgentUpdated { agent },
            );
        }
        self.journal()?.append_server_event(
            task.requester_session_id,
            ServerEvent::ProjectTaskUpdated { task },
        );
        Ok(())
    }

    pub(crate) fn update_project_task_for_session_state(
        &self,
        session_id: AgentSessionId,
        state: AgentSessionState,
    ) -> Result<()> {
        let Some(next_status) = delegated_task_status_for_session_state(state) else {
            return Ok(());
        };
        let Some(persistence) = self.persistence.as_ref() else {
            return Ok(());
        };
        let Some(task) = persistence.load_delegated_task_for_target(session_id)? else {
            return Ok(());
        };
        let updated = persistence.update_delegated_task_status(
            task.task_id,
            next_status,
            Timestamp::now(),
        )?;
        if updated {
            let task = persistence
                .load_delegated_task(task.task_id)?
                .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
            self.journal_project_task_update(task)?;
        }
        // A finished sub agent can be reclaimed once its result is final; the
        // workspace must opt in, and code work waits for integration.
        if next_status == loom_core::DelegatedTaskStatus::Completed {
            self.auto_archive_completed_child(session_id)?;
        }
        Ok(())
    }

    /// Archives a completed delegated sub agent when its workspace has opted in.
    ///
    /// Only a task that is complete — and, for code work, already integrated —
    /// is reclaimed, so an unreviewed result never disappears. A refusal is
    /// logged and never fails the run checkpoint that triggered it.
    ///
    /// Archiving a session also reclaims its build cache, which is why this path
    /// removes it here: it archives through the catalog rather than through the
    /// connection's archive request, so nothing else would.
    ///
    /// Returns whether this call archived the session.
    pub(crate) fn auto_archive_completed_child(&self, session_id: AgentSessionId) -> Result<bool> {
        let Some(persistence) = self.persistence.as_ref() else {
            return Ok(false);
        };
        let Some(task) = persistence.load_delegated_task_for_target(session_id)? else {
            return Ok(false);
        };
        if task.status != loom_core::DelegatedTaskStatus::Completed {
            return Ok(false);
        }
        let session = self.sessions()?.get(session_id)?;
        if session.state == AgentSessionState::Archived {
            return Ok(false);
        }
        let enabled = self
            .workspace_configs()?
            .get(&session.workspace_id)
            .map(|config| config.auto_archive_completed_agents)
            .unwrap_or_else(|| WorkspaceConfig::default().auto_archive_completed_agents);
        if !enabled {
            return Ok(false);
        }
        if task.code_change
            && !persistence
                .load_project_worktree_by_task(task.task_id)?
                .is_some_and(|worktree| {
                    matches!(
                        worktree.status,
                        loom_core::ProjectWorktreeStatus::Integrated
                            | loom_core::ProjectWorktreeStatus::Removed
                    )
                })
        {
            // The code result still needs review and integration, so the agent
            // stays visible until the manager lands or removes its checkout.
            return Ok(false);
        }
        match self.sessions()?.archive(session_id) {
            Ok((_snapshot, record)) => {
                self.journal()?.append_session(record);
                log::info!("[loom-server] auto-archived completed sub agent {session_id}");
                // An archived session never runs again, so its reproducible
                // build output is reclaimed with the archive, exactly as the
                // archive request does it.
                self.remove_build_cache(session_id);
                self.acp_mcp.unregister_session(session_id);
                loom_providers::evict_harness_processes_for_session(session_id);
                Ok(true)
            }
            Err(error) => {
                log::warn!(
                    "[loom-server] could not auto-archive completed sub agent {session_id}: {}",
                    error.message
                );
                Ok(false)
            }
        }
    }

    /// Archives every completed delegated sub agent that has become eligible
    /// since its own completion or integration checkpoint.
    ///
    /// Auto-archive normally runs when a run finishes and when a code result is
    /// integrated. A workspace that enables the setting afterwards, or a worker
    /// that missed one of those moments, would otherwise keep its finished
    /// agents forever. The periodic maintenance pass calls this so the setting
    /// also reaches work that finished before it was turned on.
    ///
    /// Returns the sessions this pass archived.
    pub(crate) fn reconcile_auto_archive_completed_children(&self) -> Result<Vec<AgentSessionId>> {
        if self.persistence.is_none() {
            return Ok(Vec::new());
        }
        let mut completed = self
            .sessions()?
            .list_in_workspace(None, true)
            .into_iter()
            .filter(|session| session.state == AgentSessionState::Completed)
            .map(|session| session.id)
            .collect::<Vec<_>>();
        completed.sort_unstable();
        let mut archived = Vec::new();
        for session_id in completed {
            if self.auto_archive_completed_child(session_id)? {
                archived.push(session_id);
            }
        }
        Ok(archived)
    }

    /// Titles a project automatically from the work its root agent is doing.
    ///
    /// The candidate is the plan title the model proposed, or a title derived
    /// from the run's goal when it proposed no title. A project is only
    /// re-titled silently: a manual rename pins the title, its title source
    /// stops being `auto`, and automation never touches it again. Only a project
    /// root is titled, so a delegated sub agent keeps the name its manager gave
    /// it. Nothing here may fail a run, so every problem is logged and dropped.
    ///
    /// The caller runs this from the run observer, which already holds no
    /// session, config, or project lock: each guard is taken and released here
    /// before the rename, and the runtime lock is never touched.
    pub(crate) fn maybe_auto_title(
        self: &Arc<Self>,
        session_id: AgentSessionId,
        plan_title: Option<&str>,
        goal: &str,
    ) {
        if let Err(error) = self.try_auto_title(session_id, plan_title, goal) {
            log::debug!(
                "could not auto-title agent session {session_id}: {}",
                error.message
            );
        }
    }

    fn try_auto_title(
        self: &Arc<Self>,
        session_id: AgentSessionId,
        plan_title: Option<&str>,
        goal: &str,
    ) -> Result<()> {
        let session = self.sessions()?.get(session_id)?;
        if session.state == AgentSessionState::Archived {
            return Ok(());
        }
        if session.title_source != SessionTitleSource::Auto {
            return Ok(());
        }
        let enabled = self
            .workspace_configs()?
            .get(&session.workspace_id)
            .map(|config| config.auto_title_projects)
            .unwrap_or_else(|| WorkspaceConfig::default().auto_title_projects);
        if !enabled {
            return Ok(());
        }
        // A session with no project record counts as a root: a plain session is
        // its own project.
        let project = match &self.persistence {
            Some(persistence) => persistence.load_project_snapshot_for_session(session_id)?,
            None => None,
        };
        if let Some(project) = &project {
            let member = project
                .agents
                .iter()
                .find(|agent| agent.session_id == session_id);
            if member.is_some_and(|agent| agent.depth != 1 || agent.parent_session_id.is_some()) {
                return Ok(());
            }
        }

        let candidate =
            sanitize_title(plan_title.unwrap_or_default()).or_else(|| title_from_goal(goal));
        let Some(candidate) = candidate else {
            return Ok(());
        };
        if candidate == session.name || !titles_diverge(&session.name, &candidate) {
            return Ok(());
        }
        let (renamed, record) =
            self.sessions()?
                .rename_with_source(session_id, candidate, SessionTitleSource::Auto)?;
        match self.journal() {
            Ok(mut journal) => journal.append_session(record),
            Err(error) => {
                log::warn!(
                    "auto-title renamed agent session {session_id} to '{}' but its event was not journaled: {}",
                    renamed.name,
                    error.message
                );
            }
        }
        log::debug!(
            "auto-titled agent session {session_id} as '{}'",
            renamed.name
        );
        Ok(())
    }

    /// Notifies a child task's parent that the child has produced something.
    ///
    /// A child that finished while its own result never reached the manager is
    /// woken even with an empty inbox, and the run worker appends the notice that
    /// tells the manager to retrieve it at its next safe model-turn boundary. The
    /// parent is woken if its run is idle, so background children genuinely wake
    /// the manager instead of requiring it to hold a wait open. A notice is never
    /// appended here: a woken manager may be blocked on a tool approval, and a
    /// turn appended there would split its tool call from the tool result.
    pub(crate) fn notify_parent_of_child_activity(
        self: &Arc<Self>,
        child_session_id: AgentSessionId,
    ) -> Result<()> {
        let Some(persistence) = self.persistence.as_ref() else {
            return Ok(());
        };
        let Some(task) = persistence.load_delegated_task_for_target(child_session_id)? else {
            return Ok(());
        };
        let connection = self.connect();
        let terminal = matches!(
            task.status,
            loom_core::DelegatedTaskStatus::Completed
                | loom_core::DelegatedTaskStatus::Failed
                | loom_core::DelegatedTaskStatus::Cancelled
        );
        let wake = if terminal
            && connection
                .project_child_result_delivery(persistence.as_ref(), &task)?
                .state(true)
                .needs_retrieval()
        {
            ProjectWake::OnChildFinished
        } else {
            ProjectWake::OnInboxMessage
        };
        if let Err(error) = connection.wake_project_recipient(task.requester_session_id, wake) {
            log::debug!(
                "could not wake parent {} for child {}: {}",
                task.requester_session_id,
                child_session_id,
                error.message
            );
        }
        Ok(())
    }

    pub(crate) fn project_agent_tools(
        &self,
        session_id: AgentSessionId,
        model_id: ModelId,
        grants: ProjectAgentToolGrants,
    ) -> Result<Option<Arc<dyn ToolExtension>>> {
        let Some(persistence) = &self.persistence else {
            return Ok(None);
        };
        let Some(project) = persistence.load_project_snapshot_for_session(session_id)? else {
            return Ok(None);
        };
        if !project
            .agents
            .iter()
            .any(|agent| agent.session_id == session_id)
        {
            return Ok(None);
        }
        let can_delegate = grants.delegation
            && self
                .supported_capabilities
                .contains(Capability::CreateProjectChild);
        let can_delegate_code = can_delegate
            && grants.worktree
            && self
                .supported_capabilities
                .contains(Capability::CreateProjectWorktree);
        let can_message = grants.messaging
            && self
                .supported_capabilities
                .contains(Capability::SendProjectAgentMessage);
        let can_branch_message = grants.branch_messaging
            && self
                .supported_capabilities
                .contains(Capability::SendProjectBranchMessage);
        let can_inspect_children = grants.inspection
            && self
                .supported_capabilities
                .contains(Capability::ReadProject);
        let can_wait_children = grants.delegation
            && can_inspect_children
            && self
                .supported_capabilities
                .contains(Capability::CreateProjectChild);
        let can_control_children = grants.child_control
            && self
                .supported_capabilities
                .contains(Capability::ControlProjectChild);
        let can_review_children = grants.review
            && self
                .supported_capabilities
                .contains(Capability::ReadProjectChildReview);
        let can_integrate_children = grants.integration
            && self
                .supported_capabilities
                .contains(Capability::IntegrateProjectChild);
        let backend = self
            .self_reference
            .lock()
            .map_err(|_| {
                LoomError::new(
                    ErrorCode::Internal,
                    "backend self reference lock was poisoned",
                    true,
                )
            })?
            .clone();
        if backend.strong_count() == 0 {
            return Err(LoomError::new(
                ErrorCode::Internal,
                "project agent tools require a registered backend",
                true,
            ));
        }
        Ok(Some(Arc::new(ProjectAgentTools {
            backend,
            session_id,
            project_id: project.project_id,
            model_id,
            can_delegate,
            can_delegate_code,
            can_message,
            can_branch_message,
            can_inspect_children,
            can_wait_children,
            can_control_children,
            can_review_children,
            can_integrate_children,
        })))
    }

    /// Resolves effective project-agent tool grants when restoring a persisted
    /// run or switching models.
    ///
    /// Runs created before ACP MCP project-tool support (or started on a model
    /// without tool support) persisted all-false project grants. When the
    /// current provider supports native or MCP project tools, this re-derives
    /// the session's permitted grants from the durable project snapshot without
    /// exceeding `allowed_capabilities` or a delegated child's permissions.
    pub(crate) fn effective_project_agent_tool_grants(
        &self,
        session_id: AgentSessionId,
        persisted: ProjectAgentToolGrants,
        allowed_capabilities: &CapabilitySet,
        provider: &dyn ModelProvider,
    ) -> Result<ProjectAgentToolGrants> {
        if persisted.any() {
            return Ok(persisted);
        }
        let supports_tools = provider.descriptor().capabilities.tool_calling
            || provider.supports_mcp_project_tools();
        if !supports_tools {
            return Ok(persisted);
        }
        let Some(persistence) = &self.persistence else {
            return Ok(persisted);
        };
        let Some(project) = persistence.load_project_snapshot_for_session(session_id)? else {
            return Ok(persisted);
        };
        let Some(agent) = project
            .agents
            .iter()
            .find(|agent| agent.session_id == session_id)
        else {
            return Ok(persisted);
        };
        let permissions = if project.root_session_id == session_id {
            loom_core::ProjectAgentPermissions {
                delegation: true,
                branch_messaging: true,
                child_control: true,
                inspection: true,
                worktree_creation: true,
                review: true,
                integration: true,
            }
        } else {
            persistence
                .load_delegated_task_for_target(session_id)?
                .map(|task| task.permissions)
                .unwrap_or_default()
        };
        let has_cap = |cap: Capability| {
            self.supported_capabilities.contains(cap) && allowed_capabilities.contains(cap)
        };
        let delegation_allowed = permissions.delegation
            && has_cap(Capability::CreateProjectChild)
            && agent.depth < MAX_PROJECT_AGENT_DEPTH
            && (agent.depth <= 1 || has_cap(Capability::CreateNestedProjectChild));
        Ok(ProjectAgentToolGrants {
            delegation: delegation_allowed,
            messaging: has_cap(Capability::SendProjectAgentMessage),
            branch_messaging: permissions.branch_messaging
                && has_cap(Capability::SendProjectBranchMessage),
            inspection: permissions.inspection && has_cap(Capability::ReadProject),
            child_control: permissions.child_control && has_cap(Capability::ControlProjectChild),
            worktree: permissions.worktree_creation && has_cap(Capability::CreateProjectWorktree),
            review: permissions.review && has_cap(Capability::ReadProjectChildReview),
            integration: permissions.integration && has_cap(Capability::IntegrateProjectChild),
        })
    }

    /// Attaches Loom's session-scoped project tools to `tools`, and when
    /// `provider` drives an external ACP harness (`supports_mcp_project_tools`)
    /// also exposes the exact same `ToolExtension` over the worker's loopback
    /// HTTP MCP bridge so the harness can delegate, message, review, and
    /// integrate Loom sub-agents.
    pub(crate) fn with_project_agent_tools_for_provider(
        &self,
        tools: ToolExecutor,
        provider: &mut dyn ModelProvider,
        session_id: AgentSessionId,
        model_id: ModelId,
        grants: ProjectAgentToolGrants,
    ) -> Result<ToolExecutor> {
        match self.project_agent_tools(session_id, model_id, grants)? {
            Some(extension) => {
                if provider.supports_mcp_project_tools() && !extension.definitions().is_empty() {
                    let server = self
                        .acp_mcp
                        .register_session(session_id, Arc::clone(&extension))?;
                    provider.bind_mcp_servers(&[server]);
                }
                Ok(tools.with_extension(extension))
            }
            None => Ok(tools),
        }
    }

    pub(crate) fn accept_project_agent_message(
        self: &Arc<Self>,
        request_id: RequestId,
        trusted_sender_session_id: AgentSessionId,
        sender_can_message: bool,
        sender_can_branch_message: bool,
        mut draft: loom_core::AgentMessageDraft,
    ) -> Result<AcceptedProjectMessage> {
        if draft.body.trim().is_empty() || draft.body.len() > 16 * 1024 {
            return Err(LoomError::invalid_request(
                "agent message body must contain 1 to 16384 bytes",
            ));
        }
        let persistence = self.persistence.as_ref().ok_or_else(|| {
            LoomError::new(
                ErrorCode::UnsupportedCapability,
                "agent messaging requires durable storage",
                false,
            )
        })?;
        let project = persistence
            .load_project_snapshot(draft.project_id)?
            .ok_or_else(|| LoomError::not_found("project", draft.project_id))?;
        draft.sender_session_id = trusted_sender_session_id;
        let sender = project
            .agents
            .iter()
            .find(|agent| agent.session_id == trusted_sender_session_id)
            .ok_or_else(|| LoomError::invalid_request("message sender is not a project member"))?;
        let target = project
            .agents
            .iter()
            .find(|agent| agent.session_id == draft.target_session_id)
            .ok_or_else(|| LoomError::invalid_request("message target is not a project member"))?;
        let is_direct_route = sender.parent_session_id == Some(target.session_id)
            || target.parent_session_id == Some(sender.session_id);
        if let Some(task_id) = draft.task_id {
            let context_task = persistence
                .load_delegated_task(task_id)?
                .ok_or_else(|| LoomError::not_found("delegated task", task_id))?;
            if context_task.project_id != draft.project_id {
                return Err(LoomError::invalid_request(
                    "message task context must belong to the sender's project",
                ));
            }
        }
        let target_task = persistence.load_delegated_task_for_target(draft.target_session_id)?;
        let branch_route = !is_direct_route;
        if is_direct_route && !sender_can_message {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "direct project messaging is not granted to this run",
                false,
            ));
        }
        if branch_route
            && (!sender_can_branch_message
                || !project_member_branch_messaging_enabled(
                    persistence,
                    project.root_session_id,
                    target.session_id,
                )?)
        {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "branch messages require explicit sender and recipient grants",
                false,
            ));
        }
        // Only the kinds that ask for action may wake a finished member. A
        // `progress`, `result`, or `blocker` message is a report the recipient
        // reads when it runs next, so delivering one must not hand a finished
        // child new work it was not asked for.
        let wakes_recipient = matches!(
            draft.kind,
            loom_core::AgentMessageKind::Direction
                | loom_core::AgentMessageKind::Question
                | loom_core::AgentMessageKind::Answer
        );
        // A retried send keeps the identifier its first attempt was given, so
        // the delivery checks below only apply to a message that is not durable
        // yet. The wake is attempted for both: a retry repairs a delivery that
        // never happened.
        let already_accepted = persistence
            .load_agent_message_by_request(request_id)?
            .is_some();
        if !already_accepted {
            // A completed agent has only ended its current turn: its run can be
            // woken and resumed through the durable project inbox, so a durable
            // report from a child is still accepted and delivered. Failed,
            // cancelled, and archived recipients have no resume path, so a
            // message to them would be stranded.
            if matches!(
                target.state,
                AgentSessionState::Failed
                    | AgentSessionState::Cancelled
                    | AgentSessionState::Archived
            ) {
                return Err(LoomError::new(
                    ErrorCode::InvalidState,
                    "cannot message a terminal project agent that has no resume path; create a new task instead",
                    false,
                ));
            }
            if target_task.as_ref().is_some_and(|task| {
                matches!(
                    task.status,
                    loom_core::DelegatedTaskStatus::Failed
                        | loom_core::DelegatedTaskStatus::Cancelled
                )
            }) {
                return Err(LoomError::new(
                    ErrorCode::InvalidState,
                    "cannot message a terminal delegated task that has no resume path; create a new task instead",
                    false,
                ));
            }
            // A completed code task is finished work: its revision is what the
            // manager reviews and integrates, so resuming its run for a new
            // request would add commits behind a revision that may already be
            // landed. An action request to it therefore has no delivery path,
            // and is refused the way `control_project_child` `continue` refuses
            // a finished run, instead of being stranded in its inbox. A report
            // stays accepted: the member reads it if a later turn wakes it for
            // another reason, such as one of its own children finishing.
            if wakes_recipient
                && target_task.as_ref().is_some_and(|task| {
                    task.code_change && task.status == loom_core::DelegatedTaskStatus::Completed
                })
            {
                return Err(LoomError::new(
                    ErrorCode::InvalidState,
                    "the code child's delegated task is already complete, so its run cannot be resumed behind a revision that may be reviewed or integrated; create a new task instead",
                    false,
                ));
            }
        }
        let message = persistence.accept_agent_message(request_id, &draft)?;
        if !already_accepted {
            self.journal()?.append_server_event(
                draft.target_session_id,
                ServerEvent::ProjectAgentMessageAccepted {
                    message: message.clone(),
                },
            );
            if !branch_route && draft.target_session_id != project.root_session_id {
                self.journal()?.append_server_event(
                    project.root_session_id,
                    ServerEvent::ProjectAgentMessageAccepted {
                        message: message.clone(),
                    },
                );
            }
        }
        // The message is committed before the recipient is woken, so a failed
        // wake never loses it: the inbox stays pending and the sender is told
        // the message is waiting instead of that the send failed.
        let connection = self.connect();
        let routing = if wakes_recipient {
            connection.wake_project_recipient(draft.target_session_id, ProjectWake::OnInboxMessage)
        } else {
            connection.project_message_route(draft.target_session_id)
        };
        let route = match routing {
            Ok(route) => route,
            Err(error) => {
                log::warn!(
                    "project message {} for {} stays in its durable inbox because delivery routing failed: {}",
                    message.message_id,
                    draft.target_session_id,
                    error.message
                );
                ProjectMessageRoute::Queued
            }
        };
        Ok(AcceptedProjectMessage { message, route })
    }
}
