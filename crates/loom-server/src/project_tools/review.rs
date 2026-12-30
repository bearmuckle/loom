use super::*;

pub(super) enum ReviewedResultIntegration {
    /// The recorded integration contains the reviewed revision.
    Integrated,
    /// The parent history carries every reviewed patch at this revision.
    AlreadyPresent { revision: String },
    /// Nothing recorded or present in the parent history carries the result.
    Missing,
}

/// Whether a delegated task has reached a state that produces no further
/// result.
pub(super) fn delegated_task_is_terminal(status: loom_core::DelegatedTaskStatus) -> bool {
    matches!(
        status,
        loom_core::DelegatedTaskStatus::Completed
            | loom_core::DelegatedTaskStatus::Failed
            | loom_core::DelegatedTaskStatus::Cancelled
    )
}

/// Whether a delegated task has stopped, whether or not it finished.
///
/// A blocked child is parked: it cannot finish without a person or a control
/// action, so a wait that kept sleeping on it would park the manager
/// indefinitely. The wait therefore ends on it and reports it, and `until`
/// decides whether it is collected or named separately.
pub(super) fn delegated_task_is_stopped(status: loom_core::DelegatedTaskStatus) -> bool {
    delegated_task_is_terminal(status) || status == loom_core::DelegatedTaskStatus::Blocked
}

/// How a manager reads one child's current state, so a stopped child that needs
/// a person's answer is not mistaken for one that finished, and a child waiting
/// for a concurrency slot is not mistaken for one that is running.
///
/// `queued` marks a child that the admission queue holds and that has not
/// started; `needs_attention` is a child that is parked with a reason (paused,
/// waiting for approval or input, or failed), `terminal` is one that produced its
/// final state, and `running` is one that is still working. This is the
/// distinction a later `until` argument can build on.
pub(super) fn project_child_outcome(
    task: Option<&loom_core::DelegatedTaskRecord>,
    queued: bool,
    paused_reason: Option<&ProjectChildPauseReason>,
) -> &'static str {
    if queued && task.is_some_and(|task| task.status == loom_core::DelegatedTaskStatus::Queued) {
        "queued"
    } else if paused_reason.is_some() {
        "needs_attention"
    } else if task.is_some_and(|task| delegated_task_is_terminal(task.status)) {
        "terminal"
    } else {
        "running"
    }
}

/// The optional dependencies one result states its checks ran against.
///
/// A result that names none of them is reported as `not_stated` instead of as
/// `no`, because a skipped dependency check and an unreported one are different
/// facts about a green result.
pub(super) struct ProjectChildCheckEnvironment {
    pub(super) live_db: &'static str,
    pub(super) keychain: &'static str,
    pub(super) network: &'static str,
}

impl ProjectChildCheckEnvironment {
    /// Whether the result stated every optional dependency.
    pub(super) fn is_stated(&self) -> bool {
        [self.live_db, self.keychain, self.network]
            .iter()
            .all(|value| *value != "not_stated")
    }

    pub(super) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "live_db": self.live_db,
            "keychain": self.keychain,
            "network": self.network,
            "stated": self.is_stated(),
        })
    }

    /// The sentence a listing or wait adds when a result does not say what its
    /// checks ran against, so a green result is not read as covering them.
    pub(super) fn warning(&self, child_name: &str) -> Option<String> {
        if self.is_stated() {
            return None;
        }
        let mut missing = Vec::new();
        for (label, value) in [
            ("live-db", self.live_db),
            ("keychain", self.keychain),
            ("network", self.network),
        ] {
            if value == "not_stated" {
                missing.push(label);
            }
        }
        Some(format!(
            "{child_name} did not state which optional dependencies its checks ran against ({}); the result is silent about whether those checks ran.",
            missing.join(", ")
        ))
    }
}

/// Most characters of a result body scanned for the dependency lines, so a long
/// result cannot make a listing expensive.
pub(super) const MAX_CHECK_ENVIRONMENT_SCAN_CHARS: usize = 16 * 1024;

/// Reads the optional dependencies a child's result says its checks ran
/// against.
///
/// The child is asked for three lines — `live-db: yes|no`, `keychain: yes|no`,
/// and `network: yes|no` — so the manager learns what a green result covered
/// without Loom probing a database, a secret service, or the network from the
/// child's process, which would have to touch credentials to answer.
pub(super) fn project_child_check_environment(body: Option<&str>) -> ProjectChildCheckEnvironment {
    let mut environment = ProjectChildCheckEnvironment {
        live_db: "not_stated",
        keychain: "not_stated",
        network: "not_stated",
    };
    let Some(body) = body else {
        return environment;
    };
    let bounded = body
        .chars()
        .take(MAX_CHECK_ENVIRONMENT_SCAN_CHARS)
        .collect::<String>();
    for line in bounded.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ']).trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase().replace('_', "-");
        let value = value.trim_start_matches(['*', ' ', '`']);
        let value = value.split_whitespace().next().unwrap_or_default();
        let value = match value.to_ascii_lowercase().as_str() {
            "yes" | "y" | "true" => "yes",
            "no" | "n" | "false" => "no",
            _ => continue,
        };
        match key.as_str() {
            "live-db" | "live db" | "database" => environment.live_db = value,
            "keychain" | "secret-service" => environment.keychain = value,
            "network" => environment.network = value,
            _ => {}
        }
    }
    environment
}

/// The tool result body of one child review.
///
/// A `stat` review never carries a patch body, and its file and commit listings
/// are bounded by the caller's budget. A `diff` review carries only the patch
/// the service already bounded, and names every path whose patch it cut short
/// or never reached.
pub(super) fn project_child_review_output(
    view: &ProjectChildReviewView,
    max_bytes: usize,
    context: u32,
    run: Option<&loom_persistence::DurableRunSummary>,
) -> serde_json::Value {
    let mut data = serde_json::json!({
        "worktree": &view.worktree,
        "status": &view.status,
        "base_revision": view.worktree.base_revision,
        "head_revision": view.status.head,
        "run_state": run.map(|summary| summary.snapshot.state),
        "run_summary": run.and_then(|summary| summary.snapshot.summary.clone()),
        "scope": project_child_scope_report(view.worktree.scope.as_ref(), &view.stat),
    });
    if let Some(diff) = view.diff.as_ref() {
        data["mode"] = serde_json::json!("diff");
        data["max_bytes"] = serde_json::json!(max_bytes);
        data["context"] = serde_json::json!(context);
        data["files"] = serde_json::to_value(&diff.files).unwrap_or_default();
        data["truncated_files"] = serde_json::json!(diff.truncated_paths);
        data["omitted_files"] = serde_json::json!(diff.omitted_paths);
        data["patch_bytes"] = serde_json::json!(
            diff.files
                .iter()
                .map(|file| file.patch.len())
                .sum::<usize>()
        );
        data["truncated"] =
            serde_json::json!(!diff.truncated_paths.is_empty() || !diff.omitted_paths.is_empty());
        data["note"] = serde_json::json!(
            "Each patch is bounded per file and in total. A cut patch ends with a marker line and its path is listed in truncated_files, while omitted_files names every path the budget never reached. Read any part of a file with read_child_file(task_id, path, line_start, line_end)."
        );
        return serde_json::json!({"type": "project_child_review", "data": data});
    }
    data["mode"] = serde_json::json!("stat");
    data["totals"] = serde_json::json!({
        "files": view.stat.len(),
        "additions": view.stat.iter().map(|stat| u64::from(stat.additions)).sum::<u64>(),
        "deletions": view.stat.iter().map(|stat| u64::from(stat.deletions)).sum::<u64>(),
        "commits": view.commits.len(),
    });
    // The listings are the only part of a summary that grows with the change,
    // so the caller's budget trims them and the status stays whole: a review
    // that named no path would be unable to say what changed at all.
    data["files"] = serde_json::json!([]);
    data["commits"] = serde_json::json!([]);
    let mut remaining = max_bytes.saturating_sub(
        serde_json::to_string(&data)
            .map(|encoded| encoded.len())
            .unwrap_or(0),
    );
    let mut files = Vec::new();
    for stat in &view.stat {
        let entry = serde_json::to_value(stat).unwrap_or_default();
        let length = serde_json::to_string(&entry).map_or(0, |encoded| encoded.len() + 1);
        if length > remaining {
            break;
        }
        remaining -= length;
        files.push(entry);
    }
    let mut commits = Vec::new();
    for commit in &view.commits {
        let entry = serde_json::json!({
            "revision": commit.revision,
            "subject": commit.summary,
            "patch_id": format!("{:016x}", commit.patch_id),
        });
        let length = serde_json::to_string(&entry).map_or(0, |encoded| encoded.len() + 1);
        if length > remaining {
            break;
        }
        remaining -= length;
        commits.push(entry);
    }
    let omitted_files = view.stat.len() - files.len();
    let omitted_commits = view.commits.len() - commits.len();
    data["files"] = serde_json::json!(files);
    data["commits"] = serde_json::json!(commits);
    data["omitted_files"] = serde_json::json!(omitted_files);
    data["omitted_commits"] = serde_json::json!(omitted_commits);
    data["truncated"] = serde_json::json!(omitted_files > 0 || omitted_commits > 0);
    data["note"] = serde_json::json!(
        "A stat review carries no patch bodies: each path reports its kind of change and line counts, and each commit its subject and patch id. The file and commit listings are bounded by max_bytes, while the worktree record and checkout status are always returned. Pass mode `diff` with paths, max_bytes, and context for a bounded patch, or read an exact line range with read_child_file(task_id, path, line_start, line_end)."
    );
    serde_json::json!({"type": "project_child_review", "data": data})
}

/// The scope part of a child review.
///
/// A review that names no declaration says so instead of reporting the change
/// in scope, because an undeclared scope checks nothing. A declared one reports
/// whether the change stays inside it, and names every out-of-scope path with
/// its line counts and whether the child created it.
pub(super) fn project_child_scope_report(
    scope: Option<&loom_core::ProjectChildScope>,
    stat: &[loom_core::GitRevisionFileStat],
) -> serde_json::Value {
    let Some(scope) = scope else {
        return serde_json::json!({
            "declared": false,
            "note": "No file scope was declared for this child, so its change is not checked against one. A delegation declares one with `paths` or `out_of_scope`.",
        });
    };
    let out_of_scope = scope.out_of_scope(stat).collect::<Vec<_>>();
    let total = out_of_scope.len();
    let new_files = out_of_scope
        .iter()
        .filter(|stat| stat.change == loom_core::GitRevisionChangeKind::New)
        .map(|stat| stat.path.clone())
        .collect::<Vec<_>>();
    // A review is bounded whatever the size of the change, so the named paths
    // stop at the same bound a diff review accepts and the rest are counted.
    let truncated = out_of_scope.len() > MAX_REVIEW_PATHS;
    let out_of_scope = out_of_scope
        .iter()
        .take(MAX_REVIEW_PATHS)
        .map(|stat| {
            serde_json::json!({
                "path": stat.path,
                "change": stat.change,
                "additions": stat.additions,
                "deletions": stat.deletions,
                "binary": stat.binary,
                "new": stat.change == loom_core::GitRevisionChangeKind::New,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "declared": true,
        "mode": scope.mode,
        "paths": scope.paths,
        "in_scope": total == 0,
        "out_of_scope": out_of_scope,
        "out_of_scope_total": total,
        "new_out_of_scope_files": new_files.iter().take(MAX_REVIEW_PATHS).cloned().collect::<Vec<_>>(),
        "new_out_of_scope_files_total": new_files.len(),
        "truncated": truncated,
        "note": "A declared path covers itself and every path below it, so a directory declaration covers the files in it. The out-of-scope paths are the ones this review would refuse at integration, and they stop at the review's path bound while out_of_scope_total stays exact.",
    })
}

/// The sentence a delegation tool description ends with: how this project
/// chooses a child's model, so the agent knows which kinds exist and what each
/// runs on without a separate lookup.
pub(crate) fn child_model_guidance(policy: &loom_core::ProjectChildModelPolicy) -> String {
    if policy.is_empty() {
        return " This project sets no child models, so a child reuses your model unless you \
                 pass model_id."
            .to_owned();
    }
    let mut parts = policy
        .by_kind
        .iter()
        .map(|(kind, model)| format!("kind `{kind}` runs on `{model}`"))
        .collect::<Vec<_>>();
    match &policy.default_model_id {
        Some(model) => parts.push(format!("any other child runs on `{model}`")),
        None => parts.push("any other child reuses your model".to_owned()),
    }
    format!(
        " This project chooses child models: {}. Pass `kind` to pick the kind of work; pass \
         model_id only to override the project.",
        parts.join("; ")
    )
}

impl ProjectAgentTools {
    pub(crate) fn execute_review_child(&self, call: &ToolCall) -> ToolResult {
        let arguments =
            match serde_json::from_value::<ReviewProjectChildArguments>(call.arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid project child review arguments: {error}"),
                    );
                }
            };
        let max_bytes = match arguments.max_bytes {
            None => DEFAULT_REVIEW_MAX_BYTES,
            Some(0) => {
                return ToolResult::failure(call, "max_bytes must be at least 1 byte");
            }
            Some(bytes) => match usize::try_from(bytes) {
                Ok(bytes) if bytes <= MAX_REVIEW_REQUEST_BYTES => bytes,
                _ => {
                    return ToolResult::failure(
                        call,
                        format!("max_bytes must be at most {MAX_REVIEW_REQUEST_BYTES} bytes"),
                    );
                }
            },
        };
        let context = match arguments.context {
            None => 0,
            Some(context) if context > MAX_REVIEW_CONTEXT_LINES => {
                return ToolResult::failure(
                    call,
                    format!("context must be at most {MAX_REVIEW_CONTEXT_LINES} lines"),
                );
            }
            Some(context) => u32::try_from(context).unwrap_or(0),
        };
        if arguments.paths.len() > MAX_REVIEW_PATHS {
            return ToolResult::failure(
                call,
                format!("a review may name at most {MAX_REVIEW_PATHS} paths"),
            );
        }
        let Some(connection) = self.connection() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        match connection.get_project_child_review_view(
            self.project_id,
            self.session_id,
            arguments.task_id,
            &ProjectChildReviewRequest {
                mode: arguments.mode,
                paths: &arguments.paths,
                max_bytes,
                context,
            },
        ) {
            Ok(view) => {
                // Include the durable run state and summary so a failed child's
                // reason is visible alongside its retained (uncommitted) work.
                let run = connection
                    .backend
                    .persistence
                    .as_ref()
                    .and_then(|persistence| {
                        persistence
                            .load_delegated_task(view.worktree.task_id)
                            .ok()
                            .flatten()
                            .and_then(|task| {
                                persistence
                                    .load_latest_run_summary_for_session(task.target_session_id)
                                    .ok()
                                    .flatten()
                            })
                    });
                let output = project_child_review_output(&view, max_bytes, context, run.as_ref());
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: true,
                    output: serde_json::to_string(&output)
                        .unwrap_or_else(|error| format!("could not encode child review: {error}")),
                }
            }
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn execute_read_child_file(&self, call: &ToolCall) -> ToolResult {
        let arguments =
            match serde_json::from_value::<ReadProjectChildFileArguments>(call.arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::failure(
                        call,
                        format!("invalid child file read arguments: {error}"),
                    );
                }
            };
        let line_start = match arguments.line_start {
            None => None,
            Some(line_start) => match usize::try_from(line_start) {
                Ok(line_start) => Some(line_start),
                Err(_) => {
                    return ToolResult::failure(call, "line_start does not fit this platform");
                }
            },
        };
        let line_end = match arguments.line_end {
            None => None,
            Some(line_end) => match usize::try_from(line_end) {
                Ok(line_end) => Some(line_end),
                Err(_) => {
                    return ToolResult::failure(call, "line_end does not fit this platform");
                }
            },
        };
        let Some(connection) = self.connection() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        match connection.read_project_child_file(
            self.project_id,
            self.session_id,
            arguments.task_id,
            &arguments.path,
            line_start,
            line_end,
        ) {
            Ok(slice) => {
                let lines = slice
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(offset, text)| {
                        serde_json::json!({
                            "line": slice.line_start + offset,
                            "text": text,
                        })
                    })
                    .collect::<Vec<_>>();
                let output = serde_json::json!({
                    "type": "project_child_file",
                    "data": {
                        "task_id": arguments.task_id,
                        "path": slice.path,
                        "line_start": slice.line_start,
                        "line_end": slice.line_end,
                        "total_lines": slice.total_lines,
                        "truncated": slice.truncated,
                        "lines": lines,
                        "note": "Line numbers count from 1. Request the next range with read_child_file when truncated is true or when the file is longer than this range."
                    }
                });
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: true,
                    output: serde_json::to_string(&output).unwrap_or_else(|error| {
                        format!("could not encode child file read: {error}")
                    }),
                }
            }
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    pub(crate) fn execute_integrate_child(&self, call: &ToolCall) -> ToolResult {
        let arguments = match serde_json::from_value::<IntegrateProjectChildArguments>(
            call.arguments.clone(),
        ) {
            Ok(arguments) => arguments,
            Err(error) => {
                return ToolResult::failure(
                    call,
                    format!("invalid project child integration arguments: {error}"),
                );
            }
        };
        if arguments.expected_parent_revision.trim().is_empty()
            || arguments.expected_parent_revision.len() > 64
        {
            return ToolResult::failure(
                call,
                "expected_parent_revision must contain 1 to 64 bytes",
            );
        }
        // An out-of-scope landing is recorded with the manager's reason, so it is
        // refused here when the reason is missing rather than landing silently.
        let scope_override = if arguments.allow_out_of_scope {
            let reason = arguments.reason.unwrap_or_default();
            let reason = reason.trim();
            if reason.is_empty() || reason.len() > loom_core::MAX_PROJECT_CHILD_SCOPE_REASON_BYTES {
                return ToolResult::failure(
                    call,
                    format!(
                        "allow_out_of_scope requires a reason of 1 to {} bytes stating why the out-of-scope commit is landed",
                        loom_core::MAX_PROJECT_CHILD_SCOPE_REASON_BYTES
                    ),
                );
            }
            Some(ProjectChildScopeOverrideRequest {
                reason: reason.to_owned(),
            })
        } else {
            None
        };
        let Some(connection) = self.connection() else {
            return ToolResult::failure(call, "project backend is no longer available");
        };
        match connection.integrate_project_child(
            RequestId::from_uuid(*call.id.as_uuid()),
            self.project_id,
            self.session_id,
            arguments.task_id,
            ProjectChildIntegrationRequest {
                expected_parent_revision: arguments.expected_parent_revision,
                scope_override,
                strategy: arguments.strategy,
                allow_merge: arguments.allow_merge,
            },
        ) {
            Ok(ServerResponse::Project(ProjectResponse::ProjectChildWorktreeUpdated(worktree))) => {
                let integration = worktree.integration.clone();
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: true,
                    output: serde_json::to_string(&serde_json::json!({
                        "task_id": worktree.task_id,
                        "status": worktree.status,
                        "integrated_revision": worktree.integrated_revision,
                        "landed_by": worktree.landed_by,
                        "strategy": integration.as_ref().map(|integration| integration.strategy),
                        "previous_revision": integration.as_ref().map(|integration| integration.previous_revision.as_str()),
                        "parent_revision": integration.as_ref().map(|integration| integration.parent_revision.as_str()),
                        "commits": integration.as_ref().map(|integration| integration.commits),
                        "history_rewritten": integration.as_ref().map(|integration| integration.history_rewritten),
                        "checks": integration.as_ref().map(|integration| integration.checks.clone()),
                        "scope": worktree.scope,
                        "scope_override": worktree.scope_override,
                        "note": "The reviewed result is recorded as integrated at integrated_revision, reached with the reported strategy; landed_by stays `integrated` for every strategy Loom performed. `checks` lists each bounded check the replay ran or skipped, and is empty for a strategy that ran none.",
                    }))
                    .unwrap_or_else(|error| format!("could not encode child integration: {error}")),
                }
            }
            Ok(_) => ToolResult::failure(
                call,
                "project child integration returned an unexpected result",
            ),
            Err(error) => ToolResult::failure(call, error.message),
        }
    }
}
