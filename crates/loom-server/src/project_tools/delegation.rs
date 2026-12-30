use super::*;

impl ProjectAgentTools {
    pub(crate) fn load_wait_child_tasks(
        &self,
        task_ids: &[loom_core::TaskId],
    ) -> Result<Vec<loom_core::DelegatedTaskRecord>> {
        if task_ids.is_empty() || task_ids.len() > 50 {
            return Err(LoomError::invalid_request(
                "wait_for_project_children requires between one and fifty task IDs",
            ));
        }
        let unique = task_ids.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() != task_ids.len() {
            return Err(LoomError::invalid_request(
                "wait_for_project_children task IDs must be unique",
            ));
        }
        let backend = self.backend.upgrade().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "project backend is no longer available",
                true,
            )
        })?;
        let persistence = backend.persistence.as_ref().ok_or_else(|| {
            LoomError::new(
                ErrorCode::UnsupportedCapability,
                "project child waits require durable storage",
                false,
            )
        })?;
        task_ids
            .iter()
            .map(|task_id| {
                let task = persistence
                    .load_delegated_task(*task_id)?
                    .ok_or_else(|| LoomError::not_found("delegated task", *task_id))?;
                if task.project_id != self.project_id
                    || task.requester_session_id != self.session_id
                {
                    return Err(LoomError::new(
                        ErrorCode::AuthorizationDenied,
                        "wait_for_project_children accepts only direct child task IDs",
                        false,
                    ));
                }
                Ok(task)
            })
            .collect()
    }

    pub(crate) fn execute_wait_for_children(&self, call: &ToolCall) -> ToolResult {
        let arguments =
            match serde_json::from_value::<WaitForProjectChildrenArguments>(call.arguments.clone())
            {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid project child wait arguments: {error}"),
                    );
                }
            };
        match self.load_wait_child_tasks(&arguments.task_ids) {
            Ok(tasks)
                if tasks
                    .iter()
                    .all(|task| delegated_task_is_stopped(task.status)) =>
            {
                let Some(connection) = self.connection() else {
                    return ToolResult::failure(call, "project backend is no longer available");
                };
                let Some(persistence) = &connection.backend.persistence else {
                    return ToolResult::failure(
                        call,
                        "project child waits require durable storage",
                    );
                };
                let mut children = Vec::new();
                for task in &tasks {
                    // Return-ready says nothing about the payload: report whether
                    // the child's own result already reached this manager, so a
                    // silent child is visible instead of looking like a delivered
                    // result.
                    let delivery = match connection.project_child_result_delivery(persistence, task)
                    {
                        Ok(delivery) => delivery,
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    let state = delivery.state(true);
                    // A child that stopped without a result needs the manager's
                    // attention even though the wait is ready, so the reason it
                    // stopped travels with the result.
                    let paused_reason = match connection.project_child_pause_reason(task) {
                        Ok(reason) => reason,
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    // What the child's checks ran against is material to a green
                    // result, so it is read from the result the child reported
                    // and reported next to it.
                    let checks = project_child_check_environment(
                        delivery
                            .message
                            .as_ref()
                            .map(|message| message.body.as_str()),
                    );
                    let outcome = project_child_outcome(Some(task), true, paused_reason.as_ref());
                    children.push(serde_json::json!({
                        "task_id": task.task_id,
                        "child_name": task.child_name,
                        "status": task.status,
                        "code_change": task.code_change,
                        "outcome": outcome,
                        "paused_reason": paused_reason,
                        "result_state": state.as_str(),
                        "checks_ran_against": checks.to_json(),
                        "result_message_id": delivery.message.as_ref().map(|message| message.message_id),
                        "result_project_sequence": delivery.message.as_ref().map(|message| message.project_sequence),
                        "result_accepted_at": delivery.message.as_ref().map(|message| message.accepted_at),
                    }));
                }
                // A terminal child produced its final state; a parked one only
                // stopped, and cannot finish without a person or a control
                // action. Which of the two the caller wants is what `until`
                // selects, and a terminal wait names the parked children
                // separately so neither is lost.
                let (children, still_paused) = match arguments.until {
                    ProjectChildWaitUntil::Ready => (children, Vec::new()),
                    ProjectChildWaitUntil::Terminal => {
                        let mut terminal = Vec::new();
                        let mut paused = Vec::new();
                        for child in children {
                            if child["outcome"] == "terminal" {
                                terminal.push(child);
                            } else {
                                paused.push(child);
                            }
                        }
                        (terminal, paused)
                    }
                };
                let missing = children
                    .iter()
                    .chain(still_paused.iter())
                    .filter(|child| child["result_state"] == "missing")
                    .count();
                let attention = children
                    .iter()
                    .chain(still_paused.iter())
                    .filter(|child| child["outcome"] == "needs_attention")
                    .map(|child| {
                        let name = child["child_name"].as_str().unwrap_or_default();
                        let reason = child["paused_reason"]
                            .get("reason")
                            .and_then(|reason| reason.as_str())
                            .unwrap_or("unknown");
                        format!("{name} ({reason})")
                    })
                    .collect::<Vec<_>>();
                let unstated_checks = children
                    .iter()
                    .chain(still_paused.iter())
                    .filter(|child| child["checks_ran_against"]["stated"] == false)
                    .map(|child| child["child_name"].as_str().unwrap_or_default().to_owned())
                    .collect::<Vec<_>>();
                let outcome = if attention.is_empty() {
                    "terminal"
                } else {
                    "needs_attention"
                };
                let note = if missing > 0 {
                    format!(
                        "{missing} of the return-ready children never reported a result; read them with list_project_children before reporting completion. Code child results still require review and integration."
                    )
                } else {
                    "result_state reports whether each child's own result has already reached your transcript; an undelivered result is delivered when this wait resumes. outcome reports whether each child is terminal or needs_attention: a child that stopped without a result is not finished, and its paused_reason says why (an approval or a question needs a person in the child's own session, a provider or step failure is retried with retry_failed_step, and an exhausted budget stops again until the limits change). checks_ran_against reports the optional dependencies the child's result says its checks ran against, and `stated: false` means the result stayed silent about them. Code child results still require review and integration before the manager reports completion."
                        .to_owned()
                };
                let note = match arguments.until {
                    ProjectChildWaitUntil::Ready => note,
                    ProjectChildWaitUntil::Terminal => format!(
                        "{note} This wait collected terminal children only: still_paused names the {} child(ren) that stopped without reaching a terminal state, and they stay stopped until a person answers them or you take a control action.",
                        still_paused.len()
                    ),
                };
                let note = match unstated_checks.is_empty() {
                    true => note,
                    false => format!(
                        "{note} These children's results do not say which optional dependencies their checks reached: {}.",
                        unstated_checks.join(", ")
                    ),
                };
                ToolResult::success(
                    call,
                    serde_json::to_string(&serde_json::json!({
                        "return_ready": true,
                        "until": match arguments.until {
                            ProjectChildWaitUntil::Ready => "ready",
                            ProjectChildWaitUntil::Terminal => "terminal",
                        },
                        "outcome": outcome,
                        "needs_attention": attention,
                        "children": children,
                        "still_paused": still_paused,
                        "note": note,
                    }))
                    .unwrap_or_else(|error| format!("could not encode child wait result: {error}")),
                )
            }
            Ok(_) => ToolResult::failure(
                call,
                "child tasks are still running or queued; retry through the durable wait continuation",
            ),
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn connection(&self) -> Option<InProcessConnection> {
        self.backend.upgrade().map(|backend| InProcessConnection {
            backend,
            negotiated_capabilities: Arc::new(Mutex::new(None)),
            identity: Arc::new(Mutex::new(ConnectionIdentity::default())),
            pre_login: false,
            max_response_bytes: None,
        })
    }

    /// Resolves the model this agent uses at the time of the call.
    ///
    /// The captured model records what the run started or was restored with,
    /// and a model switch during the run updates only the live run's state, so
    /// an alias that reuses this agent's model has to read the running run
    /// instead of the captured id. A session without a registered running run
    /// (a direct tool call in a test, or a run that is not executing) keeps the
    /// captured id.
    pub(crate) fn current_model_id(&self) -> ModelId {
        let Some(backend) = self.backend.upgrade() else {
            return self.model_id.clone();
        };
        // Clone the candidate handles and release the run registry before any
        // run lock is taken, so a run transition never waits behind this read.
        let handles = match backend.runs() {
            Ok(runs) => runs
                .values()
                .filter(|handle| handle.session_id == self.session_id)
                .cloned()
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        let live = handles
            .into_iter()
            .filter(|handle| handle.is_running())
            .max_by_key(|handle| handle.run_id);
        match live {
            Some(handle) => handle.state().task.model,
            None => self.model_id.clone(),
        }
    }

    /// The child model policy of this agent's project, read on every call so a
    /// change applies to the next delegation without restarting the run.
    pub(crate) fn child_model_policy(&self) -> Result<loom_core::ProjectChildModelPolicy> {
        let Some(backend) = self.backend.upgrade() else {
            return Ok(loom_core::ProjectChildModelPolicy::default());
        };
        match backend.persistence.as_ref() {
            Some(persistence) => persistence.load_project_child_model_policy(self.project_id),
            None => Ok(loom_core::ProjectChildModelPolicy::default()),
        }
    }

    pub(crate) fn execute_delegation(&self, call: &ToolCall) -> ToolResult {
        self.execute_delegation_with_kind(call, false)
    }

    pub(crate) fn execute_code_delegation(&self, call: &ToolCall) -> ToolResult {
        self.execute_delegation_with_kind(call, true)
    }

    pub(crate) fn execute_delegation_with_kind(
        &self,
        call: &ToolCall,
        code_change: bool,
    ) -> ToolResult {
        let arguments =
            match serde_json::from_value::<DelegateProjectTaskArguments>(call.arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid project delegation arguments: {error}"),
                    );
                }
            };
        let run_grants = loom_core::ProjectAgentPermissions {
            delegation: self.can_delegate,
            branch_messaging: self.can_branch_message,
            child_control: self.can_control_children,
            inspection: self.can_inspect_children,
            worktree_creation: self.can_delegate_code,
            review: self.can_review_children,
            integration: self.can_integrate_children,
        };
        if !project_permissions_are_subset(arguments.permissions, run_grants) {
            return ToolResult::failure(
                call,
                "this agent run cannot grant one or more requested project permissions to a child",
            );
        }
        let Some(backend) = self.backend.upgrade() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        let connection = InProcessConnection {
            backend,
            negotiated_capabilities: Arc::new(Mutex::new(None)),
            identity: Arc::new(Mutex::new(ConnectionIdentity::default())),
            pre_login: false,
            max_response_bytes: None,
        };
        match connection.load_project_snapshot(self.project_id) {
            Ok(project)
                if project.agents.iter().any(|agent| {
                    agent.session_id == self.session_id && agent.project_id == self.project_id
                }) => {}
            Ok(_) => {
                return ToolResult::failure(call, "project delegation grant is no longer valid");
            }
            Err(error) => return ToolResult::failure(call, error.message),
        }
        let policy = match self.child_model_policy() {
            Ok(policy) => policy,
            Err(error) => {
                return ToolResult::failure(
                    call,
                    format!(
                        "could not read the project's child models: {}",
                        error.message
                    ),
                );
            }
        };
        let choice = delegated_child_model(
            arguments.model_id.as_deref(),
            arguments.kind.as_deref(),
            &policy,
            &self.current_model_id(),
        );
        let kind = arguments
            .kind
            .as_deref()
            .and_then(|kind| loom_core::normalize_child_model_kind(kind).ok());
        // A declared file scope is the allowlist or the explicit deny list the
        // child's commit is checked against at review and integration time. An
        // explicitly empty declaration is refused rather than read as none.
        let declared_scope = match (
            arguments.paths.as_deref(),
            arguments.out_of_scope.as_deref(),
        ) {
            (None, None) => None,
            (Some(_), Some(_)) => {
                return ToolResult::failure(
                    call,
                    "declare a child's file scope with `paths` or `out_of_scope`, not both",
                );
            }
            (Some(paths), None) => Some((loom_core::ProjectChildScopeMode::Paths, paths)),
            (None, Some(paths)) => Some((loom_core::ProjectChildScopeMode::OutOfScope, paths)),
        };
        let scope = match declared_scope {
            Some((mode, paths)) => match loom_core::ProjectChildScope::new(mode, paths) {
                Ok(scope) => Some(scope),
                Err(error) => return ToolResult::failure(call, error.message),
            },
            None => None,
        };
        if scope.is_some() && !code_change {
            return ToolResult::failure(
                call,
                "a declared file scope applies to a code child's commit; declare it on a code task",
            );
        }
        // A pinned base and a requested replay describe a code child's
        // checkout, which a read-only child never has reviewed or landed, so
        // both are refused on a non-code delegation instead of being ignored.
        let base = match arguments.base.as_deref() {
            None => None,
            Some(_) if !code_change => {
                return ToolResult::failure(
                    call,
                    "`base` selects the revision a code child's checkout is created from; declare it on a code task",
                );
            }
            Some(base) => {
                let base = base.trim();
                if base.is_empty() || base.len() > 64 {
                    return ToolResult::failure(
                        call,
                        "base must contain 1 to 64 bytes: `current` or a commit of the parent repository",
                    );
                }
                if base == "current" {
                    None
                } else {
                    Some(base.to_owned())
                }
            }
        };
        if arguments.rebase_before_report && !code_change {
            return ToolResult::failure(
                call,
                "`rebase_before_report` directs a code child's own commits to be replayed before it reports; declare it on a code task",
            );
        }
        // The requirement travels in the child's own task prompt, which is what
        // the child reads when its run starts, so a delegation that asks for a
        // replay is told to do it without a new persisted field.
        let intent = if arguments.rebase_before_report {
            format!(
                "{}\n\nBefore you report your result, replay your own commits onto your parent's current revision so your work sits on top of it: your checkout is a linked worktree of your parent's repository, so the parent's branch is visible from it, and `git rebase <that branch>` replays your commits while keeping their authors and messages. Create no merge commit. If the replay conflicts, report the conflicting paths and your committed revision instead of forcing it.",
                arguments.intent
            )
        } else {
            arguments.intent.clone()
        };
        if intent.len() > 16 * 1024 {
            return ToolResult::failure(
                call,
                "the delegation intent with the rebase requirement exceeds 16384 bytes; shorten the intent and retry",
            );
        }
        let rebase_before_report = serde_json::json!({
            "requested": arguments.rebase_before_report,
            "happened": false,
            "note": if arguments.rebase_before_report {
                "The child was told to replay its own commits onto your current revision before it reports, and nothing has been replayed yet. `happened` becomes true only when a replay is recorded: the child's `rebase` record reports a replay Loom performed, and review_project_child reports the base and result revisions it observes, so you can tell whether the child's commits already sit on your revision."
            } else {
                "No replay was asked for, so the child reports the commits its checkout holds on the base it was created from."
            },
        });
        let request_id = RequestId::from_uuid(*call.id.as_uuid());
        let spec = DelegatedTaskSpec {
            intent,
            model_id: choice.model_id,
            context_references: arguments.context_references,
            dependencies: arguments.dependencies,
            code_change,
            permissions: arguments.permissions,
            scope: scope.clone(),
        };
        match connection.create_project_child_from_base(
            request_id,
            self.session_id,
            arguments.child_name,
            spec,
            base.as_deref(),
        ) {
            Ok(ServerResponse::Project(ProjectResponse::ProjectChildCreated { task, child })) => {
                let mut output = serde_json::json!({
                    "task_id": task.task_id,
                    "child_session_id": child.session_id,
                    "status": task.status,
                    "child_name": task.child_name,
                    "intent": task.intent,
                    "model_id": task.model_id,
                    "model_source": choice.source,
                    "kind": kind,
                    "scope": scope,
                    "base": base,
                    "rebase_before_report": rebase_before_report,
                    "checkout_base": self.child_checkout_base(task.task_id),
                });
                // A child beyond the workspace's concurrency limit is accepted
                // rather than refused, so the result says that it has not
                // started, where it waits, and the bound it waits on.
                if task.status == loom_core::DelegatedTaskStatus::Queued {
                    let workspace_id = match connection.backend.sessions() {
                        Ok(sessions) => match sessions.get(task.target_session_id) {
                            Ok(session) => session.workspace_id,
                            Err(error) => return ToolResult::failure(call, error.message),
                        },
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    let queue = match connection.project_child_admission_queue(workspace_id) {
                        Ok(queue) => queue,
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    let position = queue.position(task.task_id);
                    output["queue_position"] = serde_json::json!(position);
                    output["queued_since"] = serde_json::json!(task.updated_at);
                    output["project_agent_concurrency_limit"] =
                        serde_json::json!(queue.concurrency_limit);
                    output["note"] = serde_json::json!(format!(
                        "The child is queued, not running: it is at position {} in the workspace's waiting order, and the workspace runs {} project agent(s) at once. It starts by itself when a running child releases a slot; list_project_children reports its current position.",
                        position
                            .map(|position| position.to_string())
                            .unwrap_or_else(|| "unknown".to_owned()),
                        queue.concurrency_limit,
                    ));
                }
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: true,
                    output: serde_json::to_string(&output).unwrap_or_else(|error| {
                        format!("could not encode delegation result: {error}")
                    }),
                }
            }
            Ok(_) => ToolResult::failure(call, "project delegation returned an unexpected result"),
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn execute_message(&self, call: &ToolCall) -> ToolResult {
        let arguments = match serde_json::from_value::<SendProjectAgentMessageArguments>(
            call.arguments.clone(),
        ) {
            Ok(arguments) => arguments,
            Err(error) => {
                return ToolResult::failure(
                    call,
                    format!("invalid project agent message arguments: {error}"),
                );
            }
        };
        if arguments.body.trim().is_empty() || arguments.body.len() > 16 * 1024 {
            return ToolResult::failure(call, "agent message body must contain 1 to 16384 bytes");
        }
        let Some(target_session_id) = arguments.target_session_id else {
            return ToolResult::failure(call, "target_session_id is required");
        };
        let Some(backend) = self.backend.upgrade() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        let draft = loom_core::AgentMessageDraft {
            project_id: self.project_id,
            task_id: arguments.task_id,
            sender_session_id: self.session_id,
            target_session_id,
            kind: arguments.kind,
            body: arguments.body,
        };
        match backend.accept_project_agent_message(
            RequestId::from_uuid(*call.id.as_uuid()),
            self.session_id,
            self.can_message,
            self.can_branch_message,
            draft,
        ) {
            Ok(accepted) => ToolResult {
                tool_call_id: call.id,
                name: call.name.clone(),
                success: true,
                output: serde_json::to_string(&serde_json::json!({
                    "message_id": accepted.message.message_id,
                    "project_sequence": accepted.message.project_sequence,
                    "accepted_at": accepted.message.accepted_at,
                    "target_session_id": accepted.message.target_session_id,
                    "kind": accepted.message.kind,
                    "delivery": accepted.route.as_str(),
                    "delivery_note": accepted.route.note(),
                }))
                .unwrap_or_else(|error| {
                    format!("could not encode project message result: {error}")
                }),
            },
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn execute_list_message_recipients(&self, call: &ToolCall) -> ToolResult {
        if let Err(error) =
            serde_json::from_value::<ListProjectMessageRecipientsArguments>(call.arguments.clone())
        {
            return ToolResult::failure(
                call,
                format!("invalid project message-recipient query: {error}"),
            );
        }
        let Some(backend) = self.backend.upgrade() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        let Some(persistence) = backend.persistence.as_ref() else {
            return ToolResult::failure(call, "project messaging requires durable storage");
        };
        let project = match persistence.load_project_snapshot(self.project_id) {
            Ok(Some(project)) => project,
            Ok(None) => return ToolResult::failure(call, "project no longer exists"),
            Err(error) => return ToolResult::failure(call, error.message),
        };
        let recipients = project
            .agents
            .iter()
            .filter(|agent| agent.session_id != self.session_id)
            .filter_map(|agent| {
                let name = if agent.session_id == project.root_session_id {
                    "project root".to_owned()
                } else {
                    project
                        .tasks
                        .iter()
                        .find(|task| task.target_session_id == agent.session_id)
                        .map(|task| task.child_name.clone())
                        .or_else(|| agent.task_summary.clone())
                        .unwrap_or_else(|| "project agent".to_owned())
                };
                match project_member_branch_messaging_enabled(
                    persistence,
                    project.root_session_id,
                    agent.session_id,
                ) {
                    Ok(true) => Some(Ok(serde_json::json!({
                        "session_id": agent.session_id,
                        "name": name,
                        "depth": agent.depth,
                        "parent_session_id": agent.parent_session_id,
                    }))),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect::<Result<Vec<_>>>();
        match recipients {
            Ok(recipients) => ToolResult {
                tool_call_id: call.id,
                name: call.name.clone(),
                success: true,
                output: serde_json::to_string(&recipients)
                    .unwrap_or_else(|error| format!("could not encode recipients: {error}")),
            },
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn execute_list_children(&self, call: &ToolCall) -> ToolResult {
        let arguments =
            match serde_json::from_value::<ListProjectChildrenArguments>(call.arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid project child query: {error}"),
                    );
                }
            };
        let Some(connection) = self.connection() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        let project = match connection.load_project_snapshot(self.project_id) {
            Ok(project) => project,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        if !project
            .agents
            .iter()
            .any(|agent| agent.session_id == self.session_id)
        {
            return ToolResult::failure(call, "project agent inspection grant is no longer valid");
        }
        let Some(persistence) = &connection.backend.persistence else {
            return ToolResult::failure(call, "project agent inspection requires durable storage");
        };
        let tasks = match persistence.list_project_tasks(self.project_id) {
            Ok(tasks) => tasks,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        // The concurrency limit is a workspace setting, so the queue a child
        // waits in spans every project of this workspace. Read it once for the
        // whole listing, so every queued child reports the same bound.
        let workspace_id = match connection
            .backend
            .sessions()
            .and_then(|sessions| sessions.get(self.session_id))
        {
            Ok(session) => session.workspace_id,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        let queue = match connection.project_child_admission_queue(workspace_id) {
            Ok(queue) => queue,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        // Read the child names before the per-child inspection below. That
        // inspection restores a child filesystem, which locks the same session
        // manager, and holding this non-reentrant guard across it self-deadlocks
        // the tool thread and stalls every request behind the lock.
        let names = {
            let sessions = match connection.backend.sessions() {
                Ok(sessions) => sessions,
                Err(error) => return ToolResult::failure(call, error.message),
            };
            project
                .agents
                .iter()
                .filter(|agent| agent.parent_session_id == Some(self.session_id))
                .map(|agent| {
                    (
                        agent.session_id,
                        sessions
                            .get(agent.session_id)
                            .map(|session| session.name.clone())
                            .unwrap_or_default(),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        let mut children = Vec::new();
        let mut check_warnings = Vec::new();
        for agent in project
            .agents
            .iter()
            .filter(|agent| agent.parent_session_id == Some(self.session_id))
        {
            let task = tasks
                .iter()
                .find(|task| task.target_session_id == agent.session_id);
            if let Some(selected) = arguments.task_id
                && task.is_none_or(|task| task.task_id != selected)
            {
                continue;
            }
            let name = names.get(&agent.session_id).cloned().unwrap_or_default();
            // The durable run summary carries the failure reason captured when
            // the child run failed, so the parent can tell an interrupted child
            // apart from one that produced nothing usable.
            let run = match persistence.load_latest_run_summary_for_session(agent.session_id) {
                Ok(run) => run,
                Err(error) => return ToolResult::failure(call, error.message),
            };
            // A message this manager sent is only known to be read when the
            // child's durable inbox cursor has passed it, so the count of
            // unread inbox messages is what makes a stranded message visible.
            let undelivered_messages =
                match project_member_undelivered_message_count(persistence, agent.session_id) {
                    Ok(count) => count,
                    Err(error) => return ToolResult::failure(call, error.message),
                };
            let worktree = match task {
                Some(task) => match persistence.load_project_worktree_by_task(task.task_id) {
                    Ok(worktree) => worktree,
                    Err(error) => return ToolResult::failure(call, error.message),
                },
                None => None,
            };
            // A finished code child's checkout is where its work still exists
            // when its run failed mid-flight, so the listing states that the work
            // is there instead of making the manager open a worktree path. A
            // child whose run stopped before it finished — paused, or blocked
            // waiting for input or approval — is in the same position: its
            // checkout is no longer moving, and what it wrote is the only place
            // that work exists, so it is reported too. A run that is still
            // progressing is skipped because its checkout is in motion, and so is
            // a child that has not started a run at all. A checkout that cannot
            // be inspected is reported as such rather than claiming that the
            // child left nothing behind.
            let checkout_is_settled = worktree.is_some()
                && (task.is_some_and(|task| delegated_task_is_terminal(task.status))
                    || run.as_ref().is_some_and(|summary| {
                        !matches!(
                            summary.snapshot.state,
                            AgentRunState::Planning
                                | AgentRunState::Executing
                                | AgentRunState::Evaluating
                        )
                    }));
            let (checkout_state, mut worktree_note) = match worktree.as_ref() {
                Some(worktree) => {
                    match self.inspect_project_child_checkout(worktree, checkout_is_settled) {
                        Ok(state) => (state, None),
                        Err(error) => (
                            None,
                            Some(format!(
                                "the child checkout could not be inspected: {}",
                                error.message
                            )),
                        ),
                    }
                }
                None => (None, None),
            };
            // A code child that committed its result reports the commit's own
            // identity, so the manager can recognise already-landed work from
            // the listing instead of running git in its own checkout.
            let commit_summary = match worktree.as_ref() {
                Some(worktree)
                    if task.is_some_and(|task| task.code_change) && checkout_is_settled =>
                {
                    match self.project_child_commit_summary(worktree) {
                        Ok(summary) => summary,
                        Err(error) => {
                            worktree_note = Some(format!(
                                "the child's committed result could not be read: {}",
                                error.message
                            ));
                            None
                        }
                    }
                }
                _ => None,
            };
            // A completed child's result is durable whether or not it ever
            // reached this manager, so every child entry reports the stored
            // result and its delivery state. Selecting one task returns the whole
            // stored result instead of a bounded excerpt.
            let delivery = match task {
                Some(task) => match connection.project_child_result_delivery(persistence, task) {
                    Ok(delivery) => Some((task, delivery)),
                    Err(error) => return ToolResult::failure(call, error.message),
                },
                None => None,
            };
            let result_state = delivery
                .as_ref()
                .map(|(task, delivery)| delivery.state(delegated_task_is_terminal(task.status)));
            // A stopped child reports why it stopped, read from the state its run
            // already records, so the manager does not have to tell an approval
            // wait from a provider outage, a budget stop, or a failed step.
            let paused_reason = match task {
                Some(task) => match connection.project_child_pause_reason(task) {
                    Ok(reason) => reason,
                    Err(error) => return ToolResult::failure(call, error.message),
                },
                None => None,
            };
            // A child whose stored task is queued and that has no run has not
            // started: it waits for a project agent slot, so it is reported as
            // queued rather than paused or running. A queued record that already
            // has a run is a started child whose stored status lags its run, so
            // the run-derived outcome is the truthful one.
            let queued = task
                .is_some_and(|task| task.status == loom_core::DelegatedTaskStatus::Queued)
                && run.is_none();
            let outcome = project_child_outcome(task, queued, paused_reason.as_ref());
            // A queued child has not started: its place in the waiting order and
            // the moment it joined the queue tell the manager why it is not
            // running and when its turn comes. A child that is running, stopped,
            // or finished reports neither.
            let queue_position = if queued {
                task.and_then(|task| queue.position(task.task_id))
            } else {
                None
            };
            let queued_since = if queued {
                task.map(|task| task.updated_at)
            } else {
                None
            };
            let (result_body, result_body_truncated) = match delivery.as_ref() {
                Some((_, delivery)) => match &delivery.message {
                    Some(message) if arguments.task_id.is_some() => {
                        (Some(message.body.clone()), false)
                    }
                    Some(message) => {
                        let excerpt = message
                            .body
                            .chars()
                            .take(PROJECT_CHILD_RESULT_EXCERPT_CHARS)
                            .collect::<String>();
                        let truncated = excerpt.len() < message.body.len();
                        (Some(excerpt), truncated)
                    }
                    None => (None, false),
                },
                None => (None, false),
            };
            // The optional dependency statement is read before the entry is
            // built, so its nested object does not deepen the entry macro.
            let checks = project_child_check_environment(
                delivery
                    .as_ref()
                    .and_then(|(_, delivery)| delivery.message.as_ref())
                    .map(|message| message.body.as_str()),
            );
            let mut entry = serde_json::json!({
                "session_id": agent.session_id,
                "name": name,
                "state": agent.state,
                "task_summary": agent.task_summary.as_ref().map(|summary| summary.chars().take(256).collect::<String>()),
                "task_id": task.map(|task| task.task_id),
                "task_status": task.map(|task| task.status),
                "model_id": task.map(|task| task.model_id.as_str()),
                "run_state": run.as_ref().map(|summary| summary.snapshot.state),
                "run_summary": run.as_ref().and_then(|summary| summary.snapshot.summary.as_ref()).map(|summary| summary.chars().take(256).collect::<String>()),
                "paused_reason": paused_reason,
                "outcome": outcome,
                "queue_position": queue_position,
                "queued_since": queued_since,
                "worktree_status": worktree.as_ref().map(|worktree| worktree.status),
                "base_revision": worktree.as_ref().map(|worktree| worktree.base_revision.as_str()),
                "commit_subject": commit_summary.as_ref().map(|summary| summary.commit_subject.as_str()),
                "patch_ids": commit_summary.as_ref().map(|summary| summary.patch_ids.clone()),
                "patch_ids_total": commit_summary.as_ref().map(|summary| summary.patch_ids_total),
                "changed_paths": commit_summary.as_ref().map(|summary| summary.changed_paths.clone()),
                "changed_paths_total": commit_summary.as_ref().map(|summary| summary.changed_paths_total),
                "commit_summary_truncated": commit_summary.as_ref().map(|summary| summary.truncated),
                "rebase": worktree.as_ref().and_then(|worktree| worktree.rebase.clone()),
                "result_revision": worktree.as_ref().and_then(|worktree| worktree.result_revision.clone()),
                "result_revision_is_base": worktree.as_ref().map(|worktree| worktree.result_revision.as_deref().is_none_or(|revision| revision == worktree.base_revision)),
                "integrated_revision": worktree.as_ref().and_then(|worktree| worktree.integrated_revision.clone()),
                "scope": worktree.as_ref().and_then(|worktree| worktree.scope.clone()),
                "scope_override": worktree.as_ref().and_then(|worktree| worktree.scope_override.clone()),
                "landed_by": worktree.as_ref().and_then(|worktree| worktree.landed_by),
                "worktree_uncommitted_path_count": checkout_state.as_ref().map(|state| state.uncommitted_paths),
                "worktree_uncommitted_line_delta": checkout_state.as_ref().map(|state| serde_json::json!({
                    "additions": state.additions,
                    "deletions": state.deletions,
                })),
                "worktree_head_is_base": checkout_state.as_ref().map(|state| state.head_is_base),
                "worktree_note": worktree_note,
                "result_state": result_state.map(|state| state.as_str()),
                "result_message_id": delivery.as_ref().and_then(|(_, delivery)| delivery.message.as_ref()).map(|message| message.message_id),
                "result_project_sequence": delivery.as_ref().and_then(|(_, delivery)| delivery.message.as_ref()).map(|message| message.project_sequence),
                "result_accepted_at": delivery.as_ref().and_then(|(_, delivery)| delivery.message.as_ref()).map(|message| message.accepted_at),
                "result_delivered": delivery.as_ref().is_some_and(|(_, delivery)| delivery.delivered()),
                "result_body": result_body,
                "result_body_truncated": result_body_truncated,
                "undelivered_messages": undelivered_messages,
                "updated_at": agent.updated_at,
            });
            entry["checks_ran_against"] = checks.to_json();
            if let Some(warning) =
                checks.warning(task.map_or(name.as_str(), |task| task.child_name.as_str()))
            {
                check_warnings.push(warning);
            }
            children.push(entry);
        }
        if let Some(selected) = arguments.task_id
            && children.is_empty()
        {
            return ToolResult::failure(
                call,
                format!("{selected} is not one of your direct child tasks"),
            );
        }
        children.sort_by(|left, right| {
            right["updated_at"]
                .as_u64()
                .cmp(&left["updated_at"].as_u64())
        });
        let truncated = children.len() > 50;
        children.truncate(50);
        let note = format!(
            "result_state reports whether each child's stored result reached this session: delivered, undelivered (accepted for delivery but not yet in your transcript), missing (a finished child never reported a result), or pending. outcome reports what the child means for you: queued (it has not started because every project agent slot in the workspace is busy), needs_attention (it is stopped and its paused_reason says why), terminal (it produced its final state), or running. A queued child also reports queue_position, its 1-based place in the workspace's waiting order, and queued_since, when it joined the queue; a position falls as the children ahead of it finish, stop, or are cancelled, and project_agent_concurrency_limit is the number of children the workspace runs at once. paused_reason is derived from the state the child's run already records: awaiting_approval (tool and input_digest), provider_error (kind, attempts, last_status), budget_exhausted (steps, tokens), step_failed (tool, error_kind), awaiting_input (question_id), or unknown when nothing recorded explains the stop. An approval or a question needs a person in the child's own session; a provider or step failure is retried with retry_failed_step. undelivered_messages counts the durable inbox messages the child has not read yet, so a message you sent that still waits is distinguishable from one the child consumed. For a code child whose run is not progressing — finished, paused, or blocked waiting for input or approval — worktree_uncommitted_path_count and worktree_uncommitted_line_delta report what its checkout still holds uncommitted, worktree_head_is_base says whether that checkout has no commit of its own yet, and result_revision_is_base says whether no reviewed result revision other than its base has been recorded. integrated_revision names the revision its reviewed result landed at, and landed_by says how it got there: integrated (Loom fast-forwarded, merged, or completed the record), already_present (the parent history already carried the reviewed patch), or replay (you recorded the landing yourself). A child whose run is still running reports none of the checkout fields, because its checkout is in motion. Work that is never reviewed and integrated, or abandoned, is not landed. Pass a child's task_id to return its whole stored result. A code child whose checkout is not in motion and whose committed result differs from its base also reports commit_subject, the patch_ids of its own commits and the changed_paths it touched, each bounded with its exact total and commit_summary_truncated set when either list was cut, and rebase, the record of a replay Loom performed, so work that is already landed is recognisable without running git yourself. checks_ran_against reports which optional dependencies the child's result says its checks ran against (live_db, keychain, network), read from its `live-db:`, `keychain:`, and `network:` lines, and stated is false when the result stayed silent about them. {}",
            check_warnings.join(" ")
        );
        ToolResult {
            tool_call_id: call.id,
            name: call.name.clone(),
            success: true,
            output: serde_json::to_string(&serde_json::json!({
                "children": children,
                "truncated": truncated,
                "project_agent_concurrency_limit": queue.concurrency_limit,
                "note": note
            }))
            .unwrap_or_else(|error| format!("could not encode project child status: {error}")),
        }
    }

    pub(crate) fn execute_control_child(&self, call: &ToolCall) -> ToolResult {
        let arguments =
            match serde_json::from_value::<ControlProjectChildArguments>(call.arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid project child control arguments: {error}"),
                    );
                }
            };
        let Some(connection) = self.connection() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        // A landing names the revision that carries the reviewed change and the
        // manager's evidence for it; every other action carries neither.
        let landing = match arguments.action {
            ProjectChildControlAction::MarkLanded => {
                let Some(revision) = arguments.revision else {
                    return ToolResult::failure(
                        call,
                        "mark_landed requires the revision that carries the reviewed change",
                    );
                };
                let Some(evidence) = arguments.evidence else {
                    return ToolResult::failure(
                        call,
                        "mark_landed requires evidence of how the reviewed change was landed",
                    );
                };
                Some(ProjectChildLanding { revision, evidence })
            }
            _ => None,
        };
        match connection.control_project_child(
            self.session_id,
            self.project_id,
            arguments.task_id,
            arguments.action,
            landing,
            arguments.onto,
        ) {
            Ok(outcome) => {
                // The reason the child is still parked travels with the outcome,
                // so a resumed approval wait says plainly that it still needs a
                // person's approval instead of inviting a blind resume.
                let paused_reason = match connection.project_child_pause_reason(&outcome.task) {
                    Ok(reason) => serde_json::to_value(reason).unwrap_or(Value::Null),
                    Err(error) => return ToolResult::failure(call, error.message),
                };
                let mut output = serde_json::json!({
                    "task_id": outcome.task.task_id,
                    "status": outcome.task.status,
                    "child_session_id": outcome.task.target_session_id,
                    "run_state": outcome.run.as_ref().map(|snapshot| snapshot.state),
                    "run_summary": outcome.run.as_ref().and_then(|snapshot| snapshot.summary.clone()),
                    "paused_reason": paused_reason.clone(),
                });
                if arguments.action == ProjectChildControlAction::Abandon {
                    // The outcome names what the manager left behind and says
                    // that it stays behind, so a closed child with uncommitted
                    // work is actionable rather than silent.
                    output["uncommitted_paths"] = serde_json::json!(outcome.uncommitted_paths);
                    output["note"] = serde_json::json!(
                        "The child was closed as failed without landing its work, so these uncommitted paths will not be integrated; its checkout is preserved for inspection and the completion guard no longer requires this result."
                    );
                }
                if let Some(worktree) = outcome.worktree.as_ref() {
                    // A landing names the revision that now carries the
                    // reviewed change, so the manager can confirm what was
                    // recorded without listing the child again.
                    output["integrated_revision"] = serde_json::json!(worktree.integrated_revision);
                    output["landed_by"] = serde_json::json!(worktree.landed_by);
                    output["note"] = serde_json::json!(
                        "The reviewed result is recorded as landed at this revision, so the completion guard no longer requires this child; nothing was applied to your checkout."
                    );
                }
                // A wait the parent cannot resolve says so plainly, so a resume
                // is never read as an invitation to keep retrying blindly.
                let still_waiting_on_a_person = matches!(
                    output["paused_reason"]
                        .get("reason")
                        .and_then(|tag| tag.as_str()),
                    Some("awaiting_approval" | "awaiting_input")
                );
                if still_waiting_on_a_person {
                    output["note"] = serde_json::json!(
                        "The child is still waiting, and this action cannot resolve that wait: a parent cannot grant a tool approval or answer a child's question, so a person has to do it in the child's own session."
                    );
                }
                // A child that is still waiting for a slot reports its place and
                // the bound it waits on, so an action that could not start it is
                // not read as one that did nothing.
                if outcome.task.status == loom_core::DelegatedTaskStatus::Queued
                    && outcome.run.is_none()
                {
                    let workspace_id = match connection.backend.sessions() {
                        Ok(sessions) => match sessions.get(outcome.task.target_session_id) {
                            Ok(session) => session.workspace_id,
                            Err(error) => return ToolResult::failure(call, error.message),
                        },
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    let queue = match connection.project_child_admission_queue(workspace_id) {
                        Ok(queue) => queue,
                        Err(error) => return ToolResult::failure(call, error.message),
                    };
                    let position = queue.position(outcome.task.task_id);
                    output["queue_position"] = serde_json::json!(position);
                    output["queued_since"] = serde_json::json!(outcome.task.updated_at);
                    output["project_agent_concurrency_limit"] =
                        serde_json::json!(queue.concurrency_limit);
                    output["note"] = serde_json::json!(format!(
                        "The child has not started: it is queued at position {} in the workspace's waiting order, and the workspace runs {} project agent(s) at once, so it starts when a running child releases a slot. Children ahead of it finishing or being cancelled move it forward.",
                        position
                            .map(|position| position.to_string())
                            .unwrap_or_else(|| "unknown".to_owned()),
                        queue.concurrency_limit,
                    ));
                }
                if let Some(rebase) = outcome.rebase.as_ref() {
                    // A rebase changed the child's own revision, so the report
                    // names both pairs and what ran to validate the result.
                    output = serde_json::json!({
                        "task_id": outcome.task.task_id,
                        "status": outcome.task.status,
                        "child_session_id": outcome.task.target_session_id,
                        "run_state": outcome.run.as_ref().map(|snapshot| snapshot.state),
                        "run_summary": outcome.run.as_ref().and_then(|snapshot| snapshot.summary.clone()),
                        "paused_reason": paused_reason,
                        "previous_base_revision": &rebase.previous_base_revision,
                        "previous_result_revision": &rebase.previous_result_revision,
                        "base_revision": &rebase.base_revision,
                        "result_revision": &rebase.result_revision,
                        "commit_ids_changed": rebase.commit_ids_changed,
                        "commits_before": rebase.commits_before,
                        "commits_after": rebase.commits_after,
                        "checks": rebase.checks.iter().map(|check| serde_json::json!({
                            "name": &check.name,
                            "command": &check.command,
                            "outcome": check.outcome.as_str(),
                            "detail": &check.detail,
                            "timeout_secs": check.timeout_secs,
                        })).collect::<Vec<_>>(),
                        "check_timeout_secs": rebase.check_timeout_secs,
                        "note": "The child's own commits were replayed onto base_revision and its branch now points at result_revision; it keeps each commit's author and message and created no merge commit. The checks above ran in the child checkout: a check reported as skipped did not run and says why. Review the child again before integrating it, because its result revision changed."
                    });
                }
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: true,
                    output: serde_json::to_string(&output).unwrap_or_else(|error| {
                        format!("could not encode project child control result: {error}")
                    }),
                }
            }
            Err(error) => ToolResult::failure(call, error.message),
        }
    }
}
