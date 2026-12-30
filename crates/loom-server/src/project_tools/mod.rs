use super::*;

/// Characters of a stored child result a multi-child listing carries. Selecting
/// one child returns the whole stored result instead, so nothing is unreachable.
const PROJECT_CHILD_RESULT_EXCERPT_CHARS: usize = 512;

/// Names the manager's escape from a blocked code child, so a completion guard
/// that no integration can satisfy is never a dead end.
const PROJECT_CHILD_COMPLETION_ESCAPE: &str = " If the child's work cannot be landed, close the task with control_project_child action `abandon`, which reports its uncommitted paths and releases this guard.";

/// Whether the reviewed result of a code child reached the parent history.
///
/// A manager can land a reviewed change itself, so an absent integration record
/// is not proof that the work is unlanded. The guard therefore distinguishes a
/// recorded or ancestral integration from a patch that the parent history
/// already carries, and blocks only when neither holds.
mod delegation;
mod review;
use review::*;

impl ToolExtension for ProjectAgentTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = Vec::new();
        let child_model_guidance = if self.can_delegate || self.can_delegate_code {
            match self.child_model_policy() {
                Ok(policy) => child_model_guidance(&policy),
                Err(error) => {
                    log::debug!(
                        "could not read project {} child models for tool guidance: {}",
                        self.project_id,
                        error.message
                    );
                    String::new()
                }
            }
        } else {
            String::new()
        };
        if self.can_delegate {
            definitions.push(ToolDefinition {
                name: "delegate_project_task".to_owned(),
                description: "Create a bounded non-code child agent task in this project. The child is read-only: when the project has one clean Git repository it receives its own isolated checkout of your current revision, so delegate by objective and reference files by path instead of pasting their contents. A child beyond the workspace's project agent concurrency limit is accepted instead of refused: it reports status queued with its queue_position, queued_since, and the effective limit, and it starts by itself when a running child releases a slot. ".to_owned() + &child_model_guidance,
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "child_name": {"type": "string", "minLength": 1, "maxLength": 128},
                        "intent": {"type": "string", "minLength": 1, "maxLength": 16384},
                        "model_id": {"type": "string", "minLength": 1, "maxLength": loom_persistence::MAX_MODEL_ID_BYTES, "description": "Optional provider/model ID that overrides the project's child models. Omit this field, or use `current`, to let the project choose by kind and default, falling back to this agent's model."},
                        "kind": {"type": "string", "minLength": 1, "maxLength": loom_core::MAX_CHILD_MODEL_KIND_BYTES, "description": "Optional kind of work, such as cheap, coding, review, or vision. The project may map a kind to a model; an unmapped kind uses the project's default child model."},
                        "context_references": {
                            "type": "array",
                            "maxItems": 128,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": {"type": "string"},
                                    "uri": {"type": "string"}
                                },
                                "required": ["label", "uri"],
                                "additionalProperties": false
                            }
                        },
                        "dependencies": {
                            "type": "array",
                            "maxItems": 128,
                            "items": {"type": "string", "format": "uuid"}
                        },
                        "permissions": {
                            "type": "object",
                            "properties": {
                                "delegation": {"type": "boolean"},
                                "branch_messaging": {"type": "boolean"},
                                "child_control": {"type": "boolean"},
                                "inspection": {"type": "boolean"},
                                "worktree_creation": {"type": "boolean"},
                                "review": {"type": "boolean"},
                                "integration": {"type": "boolean"}
                            },
                            "additionalProperties": false
                        }
                    },
                    "required": ["child_name", "intent"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_delegate_code {
            definitions.push(ToolDefinition {
                name: "delegate_project_code_task".to_owned(),
                description: "Create a bounded code-changing child task in an isolated Git worktree based on the project's clean current revision. The child must commit its result and report the commit. Only use this for source changes; the child cannot access the parent checkout. Describe the intended change rather than quoting code, because the child reads its own checkout. Pass `paths` to declare the files its commit may touch, or `out_of_scope` to name the files it must leave alone; both are repository-relative, and a path covers itself and every path below it, so `crates/loom-vcs/src` covers `crates/loom-vcs/src/lib.rs`. Review and integration compare the child's commit with the declaration. Pass `base` to create the checkout from a revision of the parent repository instead of its current revision, which is what to do when you intend to keep committing on the parent; pass `rebase_before_report` to tell the child to replay its own commits onto your current revision before it reports, and the result says whether a rebase was asked for, whether one happened, and where the recorded replay is reported. A child beyond the workspace's project agent concurrency limit is accepted instead of refused: it reports status queued with its queue_position, queued_since, and the effective limit, and it starts by itself when a running child releases a slot.".to_owned() + &child_model_guidance,
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "child_name": {"type": "string", "minLength": 1, "maxLength": 128},
                        "intent": {"type": "string", "minLength": 1, "maxLength": 16384},
                        "model_id": {"type": "string", "minLength": 1, "maxLength": loom_persistence::MAX_MODEL_ID_BYTES, "description": "Optional provider/model ID that overrides the project's child models. Omit this field, or use `current`, to let the project choose by kind and default, falling back to this agent's model."},
                        "kind": {"type": "string", "minLength": 1, "maxLength": loom_core::MAX_CHILD_MODEL_KIND_BYTES, "description": "Optional kind of work, such as cheap, coding, review, or vision. The project may map a kind to a model; an unmapped kind uses the project's default child model."},
                        "context_references": {
                            "type": "array",
                            "maxItems": 128,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": {"type": "string"},
                                    "uri": {"type": "string"}
                                },
                                "required": ["label", "uri"],
                                "additionalProperties": false
                            }
                        },
                        "dependencies": {
                            "type": "array",
                            "maxItems": 128,
                            "items": {"type": "string", "format": "uuid"}
                        },
                        "paths": {
                            "type": "array",
                            "maxItems": loom_core::MAX_PROJECT_CHILD_SCOPE_PATHS,
                            "items": {"type": "string", "minLength": 1, "maxLength": loom_core::MAX_PROJECT_CHILD_SCOPE_PATH_BYTES},
                            "description": "Repository-relative paths the child's commit may touch. A declared path covers itself and every path below it."
                        },
                        "out_of_scope": {
                            "type": "array",
                            "maxItems": loom_core::MAX_PROJECT_CHILD_SCOPE_PATHS,
                            "items": {"type": "string", "minLength": 1, "maxLength": loom_core::MAX_PROJECT_CHILD_SCOPE_PATH_BYTES},
                            "description": "Repository-relative paths the child's commit must leave alone; the inverse of `paths`, for when an allowlist is impractical. A declared path covers itself and every path below it."
                        },
                        "base": {"type": "string", "minLength": 1, "maxLength": 64, "description": "The revision this child's checkout is created from: `current` (the parent's current revision, the default) or a commit of the parent repository."},
                        "rebase_before_report": {"type": "boolean", "description": "Tell the child to replay its own commits onto the parent's current revision before it reports."},
                        "permissions": {
                            "type": "object",
                            "properties": {
                                "delegation": {"type": "boolean"},
                                "branch_messaging": {"type": "boolean"},
                                "child_control": {"type": "boolean"},
                                "inspection": {"type": "boolean"},
                                "worktree_creation": {"type": "boolean"},
                                "review": {"type": "boolean"},
                                "integration": {"type": "boolean"}
                            },
                            "additionalProperties": false
                        }
                    },
                    "required": ["child_name", "intent"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_message || self.can_branch_message {
            definitions.push(ToolDefinition {
                name: "send_project_agent_message".to_owned(),
                description: "Send a durable message to an explicitly named project member. Direct parent-child routes use the direct messaging grant; non-adjacent routes require the sender and recipient to have independent branch-messaging grants. task_id supplies optional context and never selects the recipient. A direction, question, or answer wakes an idle or finished member so it can act on the message; progress, result, and blocker wait for the recipient's next turn. The result reports whether the message reached a live turn, woke the recipient, waits for a parked wait, or is queued, and list_project_children reports each child's undelivered inbox messages. The sender is bound to this agent run.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "target_session_id": {"type": "string", "format": "uuid"},
                        "task_id": {"type": "string", "format": "uuid"},
                        "kind": {"type": "string", "enum": ["progress", "result", "question", "blocker", "direction", "answer"]},
                        "body": {"type": "string", "minLength": 1, "maxLength": 16384}
                    },
                    "required": ["target_session_id", "kind", "body"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_branch_message {
            definitions.push(ToolDefinition {
                name: "list_project_message_recipients".to_owned(),
                description: "List only project members who have an explicit branch-messaging grant, so you can address an authorized non-adjacent recipient by session ID.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            });
        }
        if self.can_inspect_children {
            definitions.push(ToolDefinition {
                name: "list_project_children".to_owned(),
                description: "Inspect the current status of your direct child agents and their delegated tasks in this project. Each child reports its stored result and whether that result reached this session, so a completed child whose result never arrived stays retrievable: pass its task_id to return the whole stored result instead of a bounded excerpt. Each child also reports how many durable inbox messages it has not read yet, so a message you sent can be told apart from one that is still undelivered. A stopped child reports its paused_reason and an outcome of needs_attention or terminal, so an approval wait is told apart from a provider outage, an exhausted budget, or a failed tool step before you choose a control action. A child that has not started because every project agent slot is busy reports an outcome of queued with its queue_position, queued_since, and project_agent_concurrency_limit, so a waiting child is told apart from a paused or running one. A code child with a committed result also reports that commit's subject, its patch ids, and the paths it changed, so you can tell whether the work is already landed without running git yourself; both lists are bounded and name their exact total. Each result that reached you also reports which optional dependencies its checks ran against, read from the `live-db:`, `keychain:`, and `network:` lines of the result, and a result that stayed silent about them says so.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": {"type": "string", "format": "uuid", "description": "Optional direct-child task ID; when given, only that child is listed and its stored result is returned in full."}
                    },
                    "additionalProperties": false
                }),
            });
        }
        if self.can_wait_children {
            definitions.push(ToolDefinition {
                name: "wait_for_project_children".to_owned(),
                description: "Wait until the listed direct child tasks are return-ready, releasing this manager's agent slot while they run. The result includes terminal child states and whether each child's own result reached your transcript, and reports per child whether it is terminal or needs_attention: a child that stopped without a result reports a paused_reason, so an approval wait is told apart from a provider outage, an exhausted budget, or a failed tool step. `until` selects what the result collects: `ready` (the default) lists every child that stopped, and `terminal` lists only the children that completed, failed, or were cancelled and names the parked ones under still_paused, because a parked child cannot finish without a person or a control action. The wait ends once every listed child has stopped, terminal or parked, so a parked child never sleeps the manager indefinitely. Code results still need review and integration before the overall task is complete.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_ids": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 50,
                            "items": {"type": "string", "format": "uuid"}
                        },
                        "until": {"type": "string", "enum": ["ready", "terminal"], "description": "`ready` (the default) collects every child that stopped; `terminal` collects only terminal children and names parked ones separately."}
                    },
                    "required": ["task_ids"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_control_children {
            definitions.push(ToolDefinition {
                name: "control_project_child".to_owned(),
                description: "Continue a paused child, retry a failed child run, cancel a live child, abandon a finished child whose work you will not land, record that you landed a reviewed result yourself, or rebase a finished child's own commits onto a newer base. Address children only by delegated task_id. Cancel also removes a queued child that has not started yet, without touching any other child. Retry re-runs the failed tool step when a tool step is what failed; when the model or provider call is what failed there is no step to re-run, so the run resumes from its checkpoint and the child can finish and commit the work its checkout already holds. Abandon closes a finished child as failed, reports any uncommitted paths it left in its checkout, states that this work will not be landed, and releases the completion guard for that child; the checkout is preserved for inspection. mark_landed records a reviewed result you landed yourself — by cherry-picking, replaying, or squashing the child's commits — with the revision that carries the reviewed change and evidence of how it landed; the revision is checked against the reviewed content, so a revision that does not hold it is refused. rebase replays a finished child's own commits onto the revision you name, keeping each commit's author and message and creating no merge commit, then runs its bounded checks and records the new base and result revision; it refuses a dirty child checkout, a commit already contained in the target, a target that does not descend from the child's base, a conflicted replay, and a replay that would touch a file the reviewed change never touched, and restores the child's branch when a check fails.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": {"type": "string", "format": "uuid"},
                        "action": {"type": "string", "enum": ["continue", "retry_failed_step", "cancel", "abandon", "mark_landed", "rebase"]},
                        "revision": {"type": "string", "minLength": 1, "maxLength": 64, "description": "Revision in the parent repository that carries the reviewed change; required by mark_landed."},
                        "evidence": {"type": "string", "minLength": 1, "maxLength": 4096, "description": "How the reviewed change was landed, for example the cherry-pick or squash commit you made; required by mark_landed."},
                        "onto": {"type": "string", "minLength": 1, "maxLength": 64, "description": "Where rebase replays the child's own commits: a commit id of the parent repository, or `main` for the parent checkout's current head. Required by rebase and never merged with a new parent checkout."}
                    },
                    "required": ["task_id", "action"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_review_children {
            definitions.push(ToolDefinition {
                name: "review_project_child".to_owned(),
                description: "Review a code child by task_id. The default `stat` mode returns its checkout status, each changed path with its kind of change and line counts, and its commits with subjects and patch ids, so a large or move-only change is reviewed without its patch. It also reports whether the change stays inside the file scope the delegation declared: `in_scope` is true or false, every out-of-scope path is named with its line counts and whether it is a new file, and a child whose delegation declared no scope says so instead of reporting it in scope. `mode: \"diff\"` returns a bounded patch instead: `paths` limits it, `max_bytes` caps each file, `context` sets context lines, and every truncation is marked. Reviewing a paused or blocked child is the cheapest triage: its checkout is no longer moving, so the review returns the uncommitted work it left behind, and the run_state and run_summary fields say why it stopped. Read the rest of a file with `read_child_file`.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": {"type": "string", "format": "uuid"},
                        "mode": {"type": "string", "enum": ["stat", "diff"], "description": "`stat` (default) or `diff`."},
                        "paths": {"type": "array", "maxItems": MAX_REVIEW_PATHS, "items": {"type": "string", "minLength": 1, "maxLength": 4096}, "description": "Paths a diff review is limited to."},
                        "max_bytes": {"type": "integer", "minimum": 1, "maximum": MAX_REVIEW_REQUEST_BYTES, "description": "Byte budget for one file in diff mode."},
                        "context": {"type": "integer", "minimum": 0, "maximum": MAX_REVIEW_CONTEXT_LINES, "description": "Unified context lines."}
                    },
                    "required": ["task_id"],
                    "additionalProperties": false
                }),
            });
            definitions.push(ToolDefinition {
                name: "read_child_file".to_owned(),
                description: "Read an exact line range of one file in a reviewed code child's checkout, with line numbers. The path must stay inside the checkout and a range is at most 400 lines. Use it for the rest of a file a review truncated.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": {"type": "string", "format": "uuid"},
                        "path": {"type": "string", "minLength": 1, "maxLength": 4096, "description": "Path relative to the checkout root."},
                        "line_start": {"type": "integer", "minimum": 1, "description": "First line, from 1."},
                        "line_end": {"type": "integer", "minimum": 1, "description": "Last line; defaults to a 400 line range."}
                    },
                    "required": ["task_id", "path"],
                    "additionalProperties": false
                }),
            });
        }
        if self.can_integrate_children {
            definitions.push(ToolDefinition {
                name: "integrate_project_child".to_owned(),
                description: "Integrate a completed, reviewed code child's committed revision into your clean parent checkout. Supply the base revision reported by review. `strategy` chooses how: `fast-forward` (the default) advances your checkout to the child's own commits and is refused when they do not already descend from your current revision, `rebase` replays the child's own commits onto your current revision — keeping each commit's author and message and creating no merge commit — runs the same bounded checks as control_project_child `rebase`, and then advances to the result, while `merge` creates a merge commit only when the repository's own instructions permit one. A merge is refused by default when the parent checkout's `AGENTS.md` forbids merge commits, and `allow_merge` overrides that rule explicitly. A conflict is refused with its paths preserved and neither checkout modified; nothing is force-applied or partially landed. A commit that touches a path outside the file scope its delegation declared is refused and the offending paths are named; pass `allow_out_of_scope` with a `reason` to land it anyway, which records the reason and the accepted paths on the child's record.".to_owned(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": {"type": "string", "format": "uuid"},
                        "expected_parent_revision": {"type": "string", "minLength": 1, "maxLength": 64},
                        "strategy": {"type": "string", "enum": ["fast-forward", "rebase", "merge"], "description": "How the reviewed result lands: `fast-forward` (the default, refused when not applicable), `rebase` to replay the child's own commits onto your current revision, or `merge` when the repository permits a merge commit."},
                        "allow_merge": {"type": "boolean", "description": "Land a merge even when the parent checkout's AGENTS.md forbids merge commits."},
                        "allow_out_of_scope": {"type": "boolean", "description": "Land a commit that touches paths outside the declared file scope."},
                        "reason": {"type": "string", "minLength": 1, "maxLength": loom_core::MAX_PROJECT_CHILD_SCOPE_REASON_BYTES, "description": "Why the out-of-scope commit is landed; required with allow_out_of_scope and recorded with the override."}
                    },
                    "required": ["task_id", "expected_parent_revision"],
                    "additionalProperties": false
                }),
            });
        }
        definitions
    }

    fn action_kind(&self, call: &ToolCall) -> Option<loom_core::ActionKind> {
        match call.name.as_str() {
            "delegate_project_task" if self.can_delegate => Some(loom_core::ActionKind::Write),
            "delegate_project_code_task" if self.can_delegate_code => {
                Some(loom_core::ActionKind::Write)
            }
            // Project messaging is a bounded internal coordination action. It
            // uses the low-risk policy tier so routine reports do not require
            // per-message approval; routing is checked against live project
            // membership and direct parent-child relationships.
            "send_project_agent_message" if self.can_message || self.can_branch_message => {
                Some(loom_core::ActionKind::Read)
            }
            "list_project_message_recipients" if self.can_branch_message => {
                Some(loom_core::ActionKind::Read)
            }
            "list_project_children" if self.can_inspect_children => {
                Some(loom_core::ActionKind::Read)
            }
            "wait_for_project_children" if self.can_wait_children => {
                Some(loom_core::ActionKind::Read)
            }
            "control_project_child" if self.can_control_children => {
                Some(loom_core::ActionKind::Write)
            }
            "review_project_child" | "read_child_file" if self.can_review_children => {
                Some(loom_core::ActionKind::Read)
            }
            "integrate_project_child" if self.can_integrate_children => {
                Some(loom_core::ActionKind::Write)
            }
            _ => None,
        }
    }

    fn execute(&self, call: &ToolCall) -> ToolResult {
        match call.name.as_str() {
            "delegate_project_task" if self.can_delegate => self.execute_delegation(call),
            "delegate_project_code_task" if self.can_delegate_code => {
                self.execute_code_delegation(call)
            }
            "send_project_agent_message" if self.can_message || self.can_branch_message => {
                self.execute_message(call)
            }
            "list_project_message_recipients" if self.can_branch_message => {
                self.execute_list_message_recipients(call)
            }
            "list_project_children" if self.can_inspect_children => {
                self.execute_list_children(call)
            }
            "wait_for_project_children" if self.can_wait_children => {
                self.execute_wait_for_children(call)
            }
            "control_project_child" if self.can_control_children => {
                self.execute_control_child(call)
            }
            "review_project_child" if self.can_review_children => self.execute_review_child(call),
            "read_child_file" if self.can_review_children => self.execute_read_child_file(call),
            "integrate_project_child" if self.can_integrate_children => {
                self.execute_integrate_child(call)
            }
            _ => ToolResult::failure(call, format!("unknown project agent tool '{}'", call.name)),
        }
    }

    fn prepare_deferred(&self, call: &ToolCall) -> Result<Option<String>> {
        if call.name != "wait_for_project_children" || !self.can_wait_children {
            return Ok(None);
        }
        let arguments =
            serde_json::from_value::<WaitForProjectChildrenArguments>(call.arguments.clone())
                .map_err(|error| {
                    // The call must fail here rather than run as if no wait was
                    // requested: an unreadable payload cannot be parked.
                    let error = LoomError::new(
                        ErrorCode::MalformedPayload,
                        format!("invalid project child wait arguments: {error}"),
                        false,
                    );
                    log::error!(
                        "project child wait call {} could not be decoded: {}",
                        call.id,
                        error.message,
                    );
                    error
                })?;
        let tasks = self
            .load_wait_child_tasks(&arguments.task_ids)
            .inspect_err(|error| {
                // A transient persistence failure must not read as "nothing to
                // wait for": report it so the manager call fails instead.
                log::error!(
                    "project child wait call {} could not load its child tasks: {}",
                    call.id,
                    error.message,
                );
            })?;
        if tasks
            .iter()
            .any(|task| !delegated_task_is_stopped(task.status))
        {
            Ok(Some(call.id.to_string()))
        } else {
            Ok(None)
        }
    }

    fn completion_blocker(&self) -> Option<String> {
        let Some(backend) = self.backend.upgrade() else {
            return Some(
                "project state is unavailable; verify child work before reporting completion"
                    .to_owned(),
            );
        };
        let persistence = backend.persistence.as_ref()?;
        let tasks = match persistence.list_project_tasks(self.project_id) {
            Ok(tasks) => tasks,
            Err(_) => {
                return Some(
                    "project child state could not be confirmed; inspect child tasks before reporting completion"
                        .to_owned(),
                );
            }
        };
        for task in tasks
            .iter()
            .filter(|task| task.requester_session_id == self.session_id)
        {
            // Active children no longer block a manager from ending its turn:
            // the manager may reply to the user and be woken when the child
            // reports back. Only unreviewed or unintegrated code results keep
            // the guard, because silently abandoning them risks losing work.
            if task.code_change && task.status == loom_core::DelegatedTaskStatus::Completed {
                match persistence.load_project_worktree_by_task(task.task_id) {
                    Ok(Some(worktree)) => {
                        let Some(result_revision) = worktree.result_revision.as_deref() else {
                            return Some(format!(
                                "completed code child task {} ({}) has not had its result reviewed.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                                task.task_id, task.child_name
                            ));
                        };
                        if worktree.status != ProjectWorktreeStatus::Removed {
                            match project_child_worktree_status(&backend, &worktree) {
                                Ok(status)
                                    if status.clean
                                        && status.head.as_deref() == Some(result_revision) => {}
                                Ok(_) => {
                                    return Some(format!(
                                        "completed code child task {} ({}) changed after review or has uncommitted work; review its current checkout before reporting completion.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                                        task.task_id, task.child_name
                                    ));
                                }
                                Err(_) => {
                                    return Some(format!(
                                        "the live checkout for code child task {} ({}) could not be confirmed.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                                        task.task_id, task.child_name
                                    ));
                                }
                            }
                        }
                        if result_revision != worktree.base_revision {
                            match self.reviewed_result_is_integrated(&worktree, result_revision) {
                                Ok(ReviewedResultIntegration::Integrated) => {}
                                Ok(ReviewedResultIntegration::AlreadyPresent { revision }) => {
                                    // The manager landed the reviewed change
                                    // itself, so the guard records that instead
                                    // of refusing work that is already in the
                                    // parent history.
                                    self.record_project_child_patch_landing(
                                        &worktree,
                                        result_revision,
                                        &revision,
                                    );
                                }
                                Ok(ReviewedResultIntegration::Missing) => {
                                    let detail = match worktree.integrated_revision.as_deref() {
                                        Some(integrated_revision) => format!(
                                            "its recorded integration at {integrated_revision} does not contain the reviewed result {result_revision}"
                                        ),
                                        None => {
                                            "no integration is recorded for its result".to_owned()
                                        }
                                    };
                                    return Some(format!(
                                        "completed code child task {} ({}) has a reviewed result that still needs integration: {detail}.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                                        task.task_id, task.child_name
                                    ));
                                }
                                Err(_) => {
                                    return Some(format!(
                                        "integration state for code child task {} ({}) could not be confirmed.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                                        task.task_id, task.child_name
                                    ));
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        return Some(format!(
                            "completed code child task {} ({}) has no durable worktree record to verify.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                            task.task_id, task.child_name
                        ));
                    }
                    Err(_) => {
                        return Some(format!(
                            "integration state for code child task {} ({}) could not be confirmed.{PROJECT_CHILD_COMPLETION_ESCAPE}",
                            task.task_id, task.child_name
                        ));
                    }
                }
            }
        }
        None
    }
}

/// Most commits and changed paths one listing entry names, so a listing of many
/// children stays bounded and every cut is counted.
const MAX_LISTED_CHILD_COMMITS: usize = 8;
const MAX_LISTED_CHILD_PATHS: usize = 20;

/// What a code child's committed result holds, as the manager listing reports
/// it.
struct ProjectChildCommitSummary {
    /// The subject of the child's tip commit, which describes what it produced.
    commit_subject: String,
    /// Bounded identities of the child's own commits.
    patch_ids: Vec<String>,
    patch_ids_total: usize,
    /// Bounded paths the committed change touches.
    changed_paths: Vec<String>,
    changed_paths_total: usize,
    /// Whether either list was cut short of its exact total.
    truncated: bool,
}

/// Live state of one finished code child's checkout, as the manager listing
/// reports it.
///
/// The listing is where a manager decides whether to retry, land, or abandon a
/// finished child, so the work that child left in its checkout has to be visible
/// there instead of only by opening the worktree path.
struct ProjectChildCheckoutState {
    uncommitted_paths: u32,
    additions: u32,
    deletions: u32,
    /// Whether the checkout is still on the revision it was created from, so it
    /// holds no commit of its own yet.
    head_is_base: bool,
}

impl ProjectAgentTools {
    /// Reads the reportable state from a live checkout status.
    fn project_child_checkout_state_from_status(
        status: &loom_vcs::GitRepositoryStatus,
        base_revision: &str,
    ) -> ProjectChildCheckoutState {
        ProjectChildCheckoutState {
            uncommitted_paths: u32::try_from(status.files.len()).unwrap_or(u32::MAX),
            additions: status
                .files
                .iter()
                .map(|file| file.index_additions.saturating_add(file.worktree_additions))
                .fold(0, u32::saturating_add),
            deletions: status
                .files
                .iter()
                .map(|file| file.index_deletions.saturating_add(file.worktree_deletions))
                .fold(0, u32::saturating_add),
            head_is_base: status.head.as_deref() == Some(base_revision),
        }
    }

    /// Inspects one code child's checkout for the manager listing.
    ///
    /// A child whose run is still progressing keeps writing its checkout, so a
    /// count taken now would change on its next turn and say nothing the manager
    /// can act on; `checkout_is_settled` is false for that child and for one that
    /// has not started a run. Every stopped child — paused, waiting for input or
    /// approval, or finished — is settled, and its uncommitted work is reported,
    /// so a blocked child's work is visible without opening its path. A checkout
    /// that is already removed or being removed holds nothing to report. An
    /// inspection failure is returned so the caller can report it rather than
    /// claim the checkout is clean.
    fn inspect_project_child_checkout(
        &self,
        worktree: &ProjectWorktreeRecord,
        checkout_is_settled: bool,
    ) -> Result<Option<ProjectChildCheckoutState>> {
        if !checkout_is_settled
            || matches!(
                worktree.status,
                ProjectWorktreeStatus::Removed | ProjectWorktreeStatus::CleanupPending
            )
        {
            return Ok(None);
        }
        let backend = self.backend.upgrade().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "project backend is no longer available",
                true,
            )
        })?;
        let status = project_child_worktree_status(&backend, worktree)?;
        Ok(Some(Self::project_child_checkout_state_from_status(
            &status,
            &worktree.base_revision,
        )))
    }

    /// Reads what a code child's committed result holds, so the manager listing
    /// can say whether the work is already landed without the manager running
    /// git in its own checkout.
    ///
    /// The commit subject, the patch ids, and the changed paths come from the
    /// same helpers a review uses. Both lists are bounded and carry their exact
    /// totals, so a large change cannot grow the listing, and a child that has
    /// not committed anything or whose checkout is being removed reports
    /// nothing instead of an empty result that reads like a landed change.
    fn project_child_commit_summary(
        &self,
        worktree: &ProjectWorktreeRecord,
    ) -> Result<Option<ProjectChildCommitSummary>> {
        let Some(result_revision) = worktree.result_revision.as_deref() else {
            return Ok(None);
        };
        if result_revision == worktree.base_revision
            || matches!(
                worktree.status,
                ProjectWorktreeStatus::Removed | ProjectWorktreeStatus::CleanupPending
            )
        {
            return Ok(None);
        }
        let service = self
            .connection()
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::Internal,
                    "project backend is no longer available",
                    true,
                )
            })?
            .open_project_child_worktree(worktree)?;
        // The walk is newest first, so its first entry is the child's tip and
        // its subject describes the result the manager would land.
        let commits = service.patch_commits_since(&worktree.base_revision, result_revision)?;
        let Some(tip) = commits.first() else {
            return Ok(None);
        };
        let stat = service.review_stat_from_revision(&worktree.base_revision)?;
        let patch_ids_total = commits.len();
        let changed_paths_total = stat.len();
        let patch_ids = commits
            .iter()
            .take(MAX_LISTED_CHILD_COMMITS)
            .map(|commit| format!("{:016x}", commit.patch_id))
            .collect::<Vec<_>>();
        let changed_paths = stat
            .iter()
            .take(MAX_LISTED_CHILD_PATHS)
            .map(|stat| stat.path.clone())
            .collect::<Vec<_>>();
        Ok(Some(ProjectChildCommitSummary {
            commit_subject: tip.summary.clone(),
            truncated: patch_ids_total > patch_ids.len()
                || changed_paths_total > changed_paths.len(),
            patch_ids,
            patch_ids_total,
            changed_paths,
            changed_paths_total,
        }))
    }

    /// Reports whether the reviewed result revision reached the parent history.
    ///
    /// Integration records the parent revision after integration, not
    /// necessarily the child revision: a fast-forward records the child
    /// revision, while a merge records the merge commit and the "already
    /// present" path records the parent HEAD. The guard's intent is that the
    /// reviewed change is in the parent history, so ancestry rather than
    /// equality decides a recorded integration, and a landing the manager
    /// performed itself is recognised by the reviewed content the recorded
    /// revision holds or by the same patch appearing in the parent history.
    ///
    /// [`ReviewedResultIntegration::Missing`] means none of those checks holds,
    /// and `Err` means the parent repository could not be inspected, so the
    /// guard can report that state instead of asserting the result is
    /// un-integrated.
    fn reviewed_result_is_integrated(
        &self,
        worktree: &ProjectWorktreeRecord,
        result_revision: &str,
    ) -> Result<ReviewedResultIntegration> {
        let connection = self.connection().ok_or_else(|| {
            LoomError::new(
                ErrorCode::RecoveryRequired,
                "project backend is no longer available",
                true,
            )
        })?;
        let parent_git =
            connection.session_git(worktree.parent_session_id, worktree.parent_repository_id)?;
        if let Some(integrated_revision) = worktree.integrated_revision.as_deref() {
            if integrated_revision == result_revision
                || parent_git.is_ancestor_revision(result_revision, integrated_revision)?
            {
                return Ok(ReviewedResultIntegration::Integrated);
            }
            // A landing Loom did not perform — a replay or a squash the manager
            // recorded — is identified by the reviewed content its revision
            // holds. A child that advanced after that landing no longer matches,
            // so the record cannot stand in for an integration that never
            // happened.
            if parent_git
                .change_carry(
                    &worktree.base_revision,
                    result_revision,
                    integrated_revision,
                )?
                .is_carried()
            {
                return Ok(ReviewedResultIntegration::Integrated);
            }
        }
        let Some(parent_revision) = parent_git.status()?.head else {
            return Ok(ReviewedResultIntegration::Missing);
        };
        // A parent that contains the reviewed revision already carries the
        // whole result, whatever the record says.
        if parent_git.is_ancestor_revision(result_revision, &parent_revision)? {
            return Ok(ReviewedResultIntegration::AlreadyPresent {
                revision: parent_revision,
            });
        }
        // A manager who cherry-picks or replays the reviewed change leaves no
        // integration and no record of its own, so the parent history is
        // searched for the same patches. Every reviewed commit has to be
        // present: a result that landed only partly is reported as missing, so
        // it still blocks and the manager is pushed to the integrate or abandon
        // path.
        let reviewed = parent_git.patch_commits_since(&worktree.base_revision, result_revision)?;
        if reviewed.is_empty() {
            return Ok(ReviewedResultIntegration::Missing);
        }
        let landed = parent_git.patch_commits_since(&worktree.base_revision, &parent_revision)?;
        let mut landed_by_patch = BTreeMap::new();
        for commit in &landed {
            landed_by_patch
                .entry(commit.patch_id)
                .or_insert(commit.revision.as_str());
        }
        // The walks are newest first, so the first match is the parent commit
        // that carries the reviewed tip of the child.
        let mut carried = None;
        for commit in &reviewed {
            let Some(revision) = landed_by_patch.get(&commit.patch_id) else {
                return Ok(ReviewedResultIntegration::Missing);
            };
            carried.get_or_insert((*revision).to_owned());
        }
        match carried {
            Some(revision) => Ok(ReviewedResultIntegration::AlreadyPresent { revision }),
            None => Ok(ReviewedResultIntegration::Missing),
        }
    }

    /// Records that the parent history already carries a reviewed result.
    ///
    /// This is bookkeeping for a landing the manager performed itself: nothing
    /// is applied to any checkout and no child is archived from here, because
    /// the manager has not asked for either. A write that fails is logged and
    /// never turns a genuinely landed result into a refusal.
    fn record_project_child_patch_landing(
        &self,
        worktree: &ProjectWorktreeRecord,
        result_revision: &str,
        landed_revision: &str,
    ) {
        let Some(backend) = self.backend.upgrade() else {
            return;
        };
        let Some(persistence) = backend.persistence.as_ref() else {
            return;
        };
        let mut landed = worktree.clone();
        landed.status = ProjectWorktreeStatus::Integrated;
        landed.result_revision = Some(result_revision.to_owned());
        landed.integrated_revision = Some(landed_revision.to_owned());
        landed.landed_by = Some(ProjectWorktreeLandedBy::AlreadyPresent);
        landed.conflict_paths.clear();
        landed.error = None;
        landed.updated_at = Timestamp::now();
        if let Err(error) = persistence.save_project_worktree(&landed) {
            log::warn!(
                "could not record that the parent history already carries the reviewed result of code child task {}: {}",
                landed.task_id,
                error.message
            );
        }
    }

    /// Manager-facing summary of the revision a delegated child checkout was
    /// created from, together with its drift from the default-branch tip that
    /// the recorded refresh resolved.
    ///
    /// The value is the refresh recorded when the checkout was created, so a
    /// cached `origin/*` ref is never presented as a current tip. `None` means
    /// the child has no durable worktree record yet.
    pub(crate) fn child_checkout_base(
        &self,
        task_id: loom_core::TaskId,
    ) -> Option<serde_json::Value> {
        let backend = self.backend.upgrade()?;
        let worktree = backend
            .persistence
            .as_ref()?
            .load_project_worktree_by_task(task_id)
            .ok()??;
        let refresh = worktree.base_refresh?;
        Some(serde_json::json!({
            "base_revision": worktree.base_revision,
            "summary": refresh.summary(),
            "reported_at": refresh.reported_at(),
            "refresh": refresh,
        }))
    }
}

#[cfg(test)]
mod tests;
