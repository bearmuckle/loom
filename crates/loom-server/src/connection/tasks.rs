use super::*;

impl InProcessConnection {
    pub(crate) fn session_task_supervisor(
        &self,
        session_id: AgentSessionId,
    ) -> Result<TaskSupervisor> {
        let filesystem = self.session_filesystem(session_id)?;
        let mut supervisors = self.backend.session_task_supervisors()?;
        let supervisor = if let Some(supervisor) = supervisors.get(&session_id) {
            supervisor.clone()
        } else {
            let supervisor = TaskSupervisor::new(filesystem.root())?;
            supervisors.insert(session_id, supervisor.clone());
            supervisor
        };
        supervisor.set_allowed_roots(
            filesystem
                .mounted_directories()?
                .into_iter()
                .map(|(_, source)| source)
                .collect(),
        )?;
        Ok(supervisor)
    }

    pub(crate) fn check_terminal_session(
        &self,
        session_id: AgentSessionId,
        terminal_id: loom_core::TerminalId,
    ) -> Result<()> {
        let owner = self
            .backend
            .session_terminals()?
            .get(&terminal_id)
            .copied()
            .ok_or_else(|| LoomError::not_found("terminal", terminal_id))?;
        if owner != session_id {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                "terminal does not belong to the requested session",
                false,
            ));
        }
        Ok(())
    }

    pub(crate) fn set_project_task_status(
        &self,
        persistence: &dyn Persistence,
        task: &mut loom_core::DelegatedTaskRecord,
        status: loom_core::DelegatedTaskStatus,
    ) -> Result<()> {
        if task.status == status {
            return Ok(());
        }
        if persistence.update_delegated_task_status(task.task_id, status, Timestamp::now())? {
            *task = persistence
                .load_delegated_task(task.task_id)?
                .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
            self.backend.journal()?.append_server_event(
                CURRENT_PROTOCOL_VERSION,
                task.requester_session_id,
                ServerEvent::ProjectTaskUpdated { task: task.clone() },
            );
        }
        Ok(())
    }

    pub(crate) fn workspace_project_tasks(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Vec<loom_core::DelegatedTaskRecord>> {
        let Some(persistence) = self.backend.persistence.as_ref() else {
            return Ok(Vec::new());
        };
        let mut project_ids = BTreeSet::new();
        for session in self
            .backend
            .sessions()?
            .list_in_workspace(Some(workspace_id), true)
        {
            if let Some(project) = persistence.load_project_snapshot_for_session(session.id)? {
                project_ids.insert(project.project_id);
            }
        }
        let mut tasks = Vec::new();
        for project_id in project_ids {
            tasks.extend(persistence.list_project_tasks(project_id)?);
        }
        tasks.sort_by_key(|task| (task.created_at, task.task_id));
        Ok(tasks)
    }

    pub(crate) fn schedule_project_task_if_ready(
        &self,
        task: &mut loom_core::DelegatedTaskRecord,
    ) -> Result<()> {
        let workspace_id = self
            .backend
            .sessions()?
            .get(task.target_session_id)?
            .workspace_id;
        self.drain_workspace_project_admissions(workspace_id, false)?;
        if let Some(persistence) = self.backend.persistence.as_ref()
            && let Some(updated_task) = persistence.load_delegated_task(task.task_id)?
        {
            *task = updated_task;
        }
        Ok(())
    }

    pub(crate) fn schedule_project_task_if_ready_under_admission(
        &self,
        task: &mut loom_core::DelegatedTaskRecord,
    ) -> Result<()> {
        if task.status != loom_core::DelegatedTaskStatus::Queued {
            return Ok(());
        }
        let target_session = self.backend.sessions()?.get(task.target_session_id)?;
        let persistence = self.backend.persistence.as_ref().ok_or_else(|| {
            LoomError::new(
                ErrorCode::UnsupportedCapability,
                "project task scheduling requires durable storage",
                false,
            )
        })?;
        *task = persistence
            .load_delegated_task(task.task_id)?
            .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
        if task.status != loom_core::DelegatedTaskStatus::Queued {
            return Ok(());
        }
        let tasks = persistence.list_project_tasks(task.project_id)?;
        let failed_dependency = task.dependencies.iter().any(|dependency| {
            tasks.iter().any(|candidate| {
                candidate.task_id == *dependency
                    && matches!(
                        candidate.status,
                        loom_core::DelegatedTaskStatus::Failed
                            | loom_core::DelegatedTaskStatus::Cancelled
                    )
            })
        });
        if failed_dependency {
            if persistence.update_delegated_task_status_if_queued(
                task.task_id,
                loom_core::DelegatedTaskStatus::Blocked,
                Timestamp::now(),
            )? {
                *task = persistence
                    .load_delegated_task(task.task_id)?
                    .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
                self.backend.journal()?.append_server_event(
                    CURRENT_PROTOCOL_VERSION,
                    task.requester_session_id,
                    ServerEvent::ProjectTaskUpdated { task: task.clone() },
                );
            }
            return Ok(());
        }
        if task.dependencies.iter().any(|dependency| {
            !tasks.iter().any(|candidate| {
                candidate.task_id == *dependency
                    && candidate.status == loom_core::DelegatedTaskStatus::Completed
            })
        }) {
            return Ok(());
        }
        let mut checkout = None;
        let worktree = persistence.load_project_worktree_by_task(task.task_id)?;
        if task.code_change && worktree.is_none() {
            return Err(LoomError::new(
                ErrorCode::RecoveryRequired,
                "code task is missing its durable worktree intent",
                true,
            ));
        }
        if let Some(mut worktree) = worktree {
            if let Err(error) = self.ensure_project_worktree_ready(&mut worktree) {
                log::warn!(
                    "project task {} is waiting for checkout recovery: {}",
                    task.task_id,
                    error.message
                );
                return Ok(());
            }
            if worktree.status != ProjectWorktreeStatus::Ready {
                return Ok(());
            }
            checkout = Some(worktree);
        }
        let concurrency_limit =
            self.workspace_project_agent_concurrency(target_session.workspace_id)?;
        let running_tasks = self
            .workspace_project_tasks(target_session.workspace_id)?
            .iter()
            .filter(|candidate| candidate.status == loom_core::DelegatedTaskStatus::Running)
            .count();
        if !project_agent_capacity_available(running_tasks, concurrency_limit) {
            return Ok(());
        }
        if persistence
            .load_latest_run_summary_for_session(task.target_session_id)?
            .is_some()
        {
            return Ok(());
        }
        if self.backend.sessions()?.get(task.target_session_id)?.state != AgentSessionState::Idle {
            return Ok(());
        }

        let context = task
            .context_references
            .iter()
            .map(|reference| format!("- {}: {}", reference.label, reference.uri))
            .collect::<Vec<_>>();
        let task_prompt = if context.is_empty() {
            task.intent.clone()
        } else {
            format!(
                "{}\n\nRelevant context:\n{}",
                task.intent,
                context.join("\n")
            )
        };
        let system_instructions = match (&checkout, task.code_change) {
            (Some(worktree), true) => format!(
                "You are a project code sub-agent working on one bounded task in your isolated Git worktree. Your repository root is `{}` and your assigned branch is `{}`. Modify only that checkout, commit the completed result on the assigned branch, and report the commit hash and summary to your parent. Do not directly access or alter your parent's checkout. If you have explicit nested project tools, use them to review and integrate your own children's work into this assigned checkout. Project: {}. Parent session: {}. Task ID: {}.",
                worktree.relative_path,
                worktree.branch_name,
                task.project_id,
                task.requester_session_id,
                task.task_id
            ),
            (Some(worktree), false) => format!(
                "You are a project read-only sub-agent working on one bounded task in an isolated checkout of your parent's revision. Your repository root is `{}` and your assigned branch is `{}`. Read and inspect that checkout freely to ground your work, but do not modify source code or repository files and do not commit: this checkout is never reviewed or integrated. Report progress and findings to the parent agent. Project: {}. Parent session: {}. Task ID: {}.",
                worktree.relative_path,
                worktree.branch_name,
                task.project_id,
                task.requester_session_id,
                task.task_id
            ),
            (None, _) => format!(
                "You are a non-code project sub-agent working on one bounded task. Do not modify source code or repository files. Report progress and findings to the parent agent. Project: {}. Parent session: {}. Task ID: {}.",
                task.project_id, task.requester_session_id, task.task_id
            ),
        };
        // A child checkout is pinned to the parent revision it was created
        // from, so the freshness recorded then tells the child how stale its
        // base may already be (#282). This appends the recorded value only; the
        // child's own run start measures the base again.
        let system_instructions = match checkout
            .as_ref()
            .and_then(|worktree| worktree.base_refresh.as_ref())
        {
            Some(base_refresh) => format!(
                "{system_instructions} Base freshness of your checkout: {}.",
                base_refresh.summary()
            ),
            None => system_instructions,
        };
        // Which optional dependencies a result's checks reached is material to
        // reviewing them, so every child is told to state it in its result.
        let system_instructions = format!(
            "{system_instructions} Before you report your result, state which optional dependencies your checks ran against, one line each: `live-db: yes` or `live-db: no`, `keychain: yes` or `keychain: no`, and `network: yes` or `network: no`. Write `no` when a check did not reach that dependency, so your parent can tell a green result that exercised a database, a secret service, or the network from one that did not. Never print credentials, connection strings, or tokens."
        );
        if !persistence.update_delegated_task_status_if_queued(
            task.task_id,
            loom_core::DelegatedTaskStatus::Running,
            Timestamp::now(),
        )? {
            *task = persistence
                .load_delegated_task(task.task_id)?
                .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
            return Ok(());
        }
        *task = persistence
            .load_delegated_task(task.task_id)?
            .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
        self.backend.journal()?.append_server_event(
            CURRENT_PROTOCOL_VERSION,
            task.requester_session_id,
            ServerEvent::ProjectTaskUpdated { task: task.clone() },
        );

        let result = self.start_run_with_options(StartRunInput {
            session_id: task.target_session_id,
            project_task_id: Some(task.task_id),
            task: task_prompt,
            model: Some(ModelId::new(task.model_id.clone())),
            thinking: task.thinking,
            system_instructions: Some(system_instructions),
            repository_instructions: None,
            options: AgentRuntimeOptions::default(),
        });
        match result {
            Ok(ServerResponse::Run(RunResponse::AgentRunStarted(_))) => Ok(()),
            Ok(_) => {
                persistence.update_delegated_task_status(
                    task.task_id,
                    loom_core::DelegatedTaskStatus::Blocked,
                    Timestamp::now(),
                )?;
                *task = persistence
                    .load_delegated_task(task.task_id)?
                    .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
                Err(LoomError::new(
                    ErrorCode::Internal,
                    "project child scheduler returned an unexpected response",
                    false,
                ))
            }
            Err(error) => {
                log::warn!("could not start delegated task {}: {}", task.task_id, error);
                persistence.update_delegated_task_status(
                    task.task_id,
                    loom_core::DelegatedTaskStatus::Blocked,
                    Timestamp::now(),
                )?;
                *task = persistence
                    .load_delegated_task(task.task_id)?
                    .ok_or_else(|| LoomError::not_found("delegated task", task.task_id))?;
                self.backend.journal()?.append_server_event(
                    CURRENT_PROTOCOL_VERSION,
                    task.requester_session_id,
                    ServerEvent::ProjectTaskUpdated { task: task.clone() },
                );
                Ok(())
            }
        }
    }
}
