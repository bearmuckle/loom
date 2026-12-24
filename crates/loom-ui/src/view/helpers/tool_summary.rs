use super::*;

/// The icon shown for a tool, by tool name.
pub(crate) fn tool_icon(name: &str) -> AssetIconName {
    match name {
        "read_file" => AssetIconName::FileText,
        "write_file" | "apply_patch" => AssetIconName::Pencil,
        "list_files" => AssetIconName::FolderOpen,
        "glob" => AssetIconName::FolderOpen,
        "search_text" => AssetIconName::Search,
        "github_list_pull_requests" => AssetIconName::List,
        "github_get_pull_request" => AssetIconName::GitBranch,
        "github_create_pull_request" => AssetIconName::GitMerge,
        "github_push_branch" => AssetIconName::ArrowUp,
        "github_list_remote_refs" => AssetIconName::List,
        "github_fetch" => AssetIconName::RefreshCw,
        "github_list_issues" => AssetIconName::List,
        "github_get_issue" => AssetIconName::FileText,
        "github_get_comments" => AssetIconName::MessageSquare,
        "github_create_issue" => AssetIconName::List,
        "github_update_issue" => AssetIconName::Pencil,
        "github_comment" => AssetIconName::MessageSquare,
        "github_update_pull_request" => AssetIconName::Pencil,
        "github_mark_pull_request_ready_for_review" => AssetIconName::Check,
        "github_convert_pull_request_to_draft" => AssetIconName::Pencil,
        "github_add_labels" => AssetIconName::List,
        "github_remove_labels" => AssetIconName::List,
        "web_search" => AssetIconName::Globe,
        "run_command" => AssetIconName::SquareTerminal,
        "propose_plan" => AssetIconName::ListChecks,
        "claim_goal_reached" => AssetIconName::Check,
        "delegate_project_task" => AssetIconName::UserPlus,
        "delegate_project_code_task" => AssetIconName::GitBranch,
        "wait_for_project_children" => AssetIconName::Clock,
        "control_project_child" => AssetIconName::Workflow,
        "send_project_agent_message" => AssetIconName::MessageSquare,
        "list_project_message_recipients" => AssetIconName::Users,
        "list_project_children" => AssetIconName::List,
        "review_project_child" => AssetIconName::Eye,
        "integrate_project_child" => AssetIconName::GitMerge,
        _ => AssetIconName::Wrench,
    }
}

/// The summary title for a collapsed group of same-kind tool calls.
pub(crate) fn tool_group_label(name: &str, count: usize) -> String {
    match name {
        "read_file" => format!("Read {count} files"),
        "write_file" | "apply_patch" => format!("Edited {count} files"),
        "list_files" => format!("Listed {count} directories"),
        "glob" => format!("Matched {count} globs"),
        "search_text" => format!("Searched {count} times"),
        "github_list_pull_requests" => format!("Listed pull requests {count} times"),
        "github_get_pull_request" => format!("Read {count} pull requests"),
        "github_create_pull_request" => format!("Opened {count} pull requests"),
        "github_push_branch" => format!("Pushed {count} branches"),
        "github_list_remote_refs" => format!("Listed remote refs {count} times"),
        "github_fetch" => format!("Refreshed origin {count} times"),
        "github_list_issues" => format!("Listed issues {count} times"),
        "github_get_issue" => format!("Read {count} issues"),
        "github_get_comments" => format!("Read comments {count} times"),
        "github_create_issue" => format!("Opened {count} issues"),
        "github_update_issue" => format!("Updated {count} issues"),
        "github_comment" => format!("Commented {count} times"),
        "github_update_pull_request" => format!("Updated {count} pull requests"),
        "github_mark_pull_request_ready_for_review" => {
            format!("Marked {count} pull requests ready")
        }
        "github_convert_pull_request_to_draft" => {
            format!("Converted {count} pull requests to draft")
        }
        "github_add_labels" => format!("Labeled {count} times"),
        "github_remove_labels" => format!("Unlabeled {count} times"),
        "run_command" => format!("Ran {count} commands"),
        "web_search" => format!("Searched the web {count} times"),
        "propose_plan" => format!("Proposed {count} plans"),
        "claim_goal_reached" => format!("Claimed the goal {count} times"),
        "ask_user" => format!("Asked the user {count} times"),
        "decide" => format!("Asked Jev {count} times"),
        "delegate_project_task" => format!("Delegated {count} sub-agents"),
        "delegate_project_code_task" => format!("Delegated {count} code sub-agents"),
        "wait_for_project_children" => format!("Waited on sub-agents {count} times"),
        "control_project_child" => format!("Controlled sub-agents {count} times"),
        "send_project_agent_message" => format!("Messaged sub-agents {count} times"),
        "list_project_message_recipients" => {
            format!("Listed message recipients {count} times")
        }
        "list_project_children" => format!("Listed sub-agents {count} times"),
        "review_project_child" => format!("Reviewed {count} sub-agents"),
        "integrate_project_child" => format!("Integrated {count} sub-agents"),
        other => format!("{other} × {count}"),
    }
}

/// A compact noun for one tool type, used by the transcript's usage summary.
pub(crate) fn tool_usage_label(name: &str) -> &str {
    match name {
        "read_file" => "Read",
        "write_file" | "apply_patch" => "Edit",
        "list_files" => "List",
        "glob" => "Glob",
        "search_text" => "Search",
        "github_list_pull_requests" => "List PRs",
        "github_get_pull_request" => "Read PR",
        "github_create_pull_request" => "Open PR",
        "github_push_branch" => "Push",
        "github_list_remote_refs" => "Read refs",
        "github_fetch" => "Fetch",
        "github_list_issues" => "List issues",
        "github_get_issue" => "Read issue",
        "github_get_comments" => "Read comments",
        "github_create_issue" => "Open issue",
        "github_update_issue" => "Update issue",
        "github_comment" => "Comment",
        "github_update_pull_request" => "Update PR",
        "github_mark_pull_request_ready_for_review" => "Ready PR",
        "github_convert_pull_request_to_draft" => "Draft PR",
        "github_add_labels" => "Label",
        "github_remove_labels" => "Unlabel",
        "run_command" => "Run",
        "web_search" => "Web search",
        "propose_plan" => "Plan",
        "claim_goal_reached" => "Goal",
        "ask_user" => "Ask",
        "decide" => "Jev",
        "delegate_project_task" => "Delegate",
        "delegate_project_code_task" => "Delegate code",
        "wait_for_project_children" => "Wait",
        "control_project_child" => "Control",
        "send_project_agent_message" => "Message",
        "list_project_message_recipients" => "List recipients",
        "list_project_children" => "List agents",
        "review_project_child" => "Review",
        "integrate_project_child" => "Integrate",
        other => other,
    }
}

/// Summarizes a run of tool calls by type and invocation count, keeping the
/// order in which each type first appears. The transcript shows this as the
/// single collapsed line above the detailed tool presentation.
pub(crate) fn tool_usage_summary(tools: &[&ToolPart]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for tool in tools {
        let name = tool.name.as_str();
        if let Some(entry) = counts.iter_mut().find(|(existing, _)| *existing == name) {
            entry.1 += 1;
        } else {
            counts.push((name, 1));
        }
    }
    counts
        .into_iter()
        .map(|(name, count)| format!("{} ×{count}", tool_usage_label(name)))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The aggregate status for a collapsed group of tool calls. Active work and
/// pending calls keep the group from reading as done until every call has
/// settled. At that point a failure only dominates when nothing succeeded: a
/// response that recovered from a failed call reads as done, with the failures
/// called out by `tool_failure_count` instead of condemning the whole run. A
/// policy denial settles the group the same way: it is the outcome only when
/// nothing succeeded, and otherwise it is reported as a denial note.
pub(crate) fn tool_group_status(tools: &[&ToolPart]) -> ToolPartStatus {
    let has = |status| tools.iter().any(|tool| tool.status == status);
    let active = tools.iter().any(|tool| {
        matches!(
            tool.status,
            ToolPartStatus::Running
                | ToolPartStatus::AwaitingApproval
                | ToolPartStatus::AwaitingInput
        )
    });
    if active {
        ToolPartStatus::Running
    } else if has(ToolPartStatus::Queued) {
        ToolPartStatus::Queued
    } else if has(ToolPartStatus::Failed) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Failed
    } else if has(ToolPartStatus::Denied) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Denied
    } else if has(ToolPartStatus::Cancelled) && !has(ToolPartStatus::Completed) {
        ToolPartStatus::Cancelled
    } else {
        ToolPartStatus::Completed
    }
}

/// How many calls in a run failed. Paired with an aggregate status of `Completed`
/// this keeps individual failures visible without reading the run as failed.
pub(crate) fn tool_failure_count(tools: &[&ToolPart]) -> usize {
    tools
        .iter()
        .filter(|tool| tool.status == ToolPartStatus::Failed)
        .count()
}

/// How many calls in a run the workspace policy denied. A denial is a decision,
/// not a failure, so it is counted separately and never reported as a failure.
pub(crate) fn tool_denial_count(tools: &[&ToolPart]) -> usize {
    tools
        .iter()
        .filter(|tool| tool.status == ToolPartStatus::Denied)
        .count()
}

/// The notes a collapsed run's aggregate status does not already report: how
/// many calls failed and how many the policy denied. A run that recovered still
/// says what happened to the calls that did not succeed.
pub(crate) fn tool_outcome_notes(
    tools: &[&ToolPart],
    status: ToolPartStatus,
) -> Vec<(ToolPartStatus, String)> {
    let mut notes = Vec::new();
    let failed = tool_failure_count(tools);
    if failed > 0 && status != ToolPartStatus::Failed {
        notes.push((ToolPartStatus::Failed, format!("{failed} failed")));
    }
    let denied = tool_denial_count(tools);
    if denied > 0 && status != ToolPartStatus::Denied {
        notes.push((ToolPartStatus::Denied, format!("{denied} denied by policy")));
    }
    notes
}

/// Whether a run of tool calls contains one that is blocked on the user. The
/// approval and input controls live inside the individual tool blocks, so a run
/// that contains one must open even though the summary is collapsed by default.
pub(crate) fn tool_needs_attention(tools: &[&ToolPart]) -> bool {
    tools.iter().any(|tool| {
        matches!(
            tool.status,
            ToolPartStatus::AwaitingApproval | ToolPartStatus::AwaitingInput
        )
    })
}

/// The tool calls of one gathered run, in the order they arrived.
pub(crate) fn run_tool_parts(parts: &[AssistantPart]) -> Vec<&ToolPart> {
    parts
        .iter()
        .filter_map(|part| match part {
            AssistantPart::Tool(tool) => Some(tool.as_ref()),
            _ => None,
        })
        .collect()
}

/// Whether a transcript disclosure is open. A choice the user recorded wins
/// over `automatic`, which is the state the output detail level or a running,
/// approval-gated, or input-gated tool would open on its own. Without that
/// precedence the disclosure would spring back open after every click.
pub(crate) fn disclosure_expanded<K: Ord>(
    choices: &BTreeMap<K, bool>,
    key: &K,
    automatic: bool,
) -> bool {
    choices.get(key).copied().unwrap_or(automatic)
}

/// Renders a tool result as a patch when it looks like one, otherwise as code.
pub(crate) fn render_tool_output(
    id: impl Into<gpui_kit::ElementId>,
    part: &ToolPart,
) -> gpui_kit::AnyElement {
    let Some(output) = &part.output else {
        return div().into_any();
    };
    if syntax::looks_like_patch(output) {
        render_patch_block(id, output)
    } else {
        let language = tool_output_language(part);
        let numbered = !matches!(language, Language::Bash | Language::Text);
        render_code_block(id, output, language, numbered)
    }
}

/// The structured arguments shown under a tool block. Returns `None` for the
/// argument shapes that carry no information (`null` or an empty object) so the
/// transcript never renders a bare `null`. Known tools get a readable summary
/// instead of their raw JSON arguments; only unknown/extension tools fall back
/// to serialized JSON.
pub(crate) fn tool_detail(call: &loom_model::ToolCall) -> Option<String> {
    match call.name.as_str() {
        "delegate_project_task" | "delegate_project_code_task" => {
            string_argument(&call.arguments, "intent")
                .map(|intent| bounded_to(intent.trim(), 600))
                .filter(|intent| !intent.is_empty())
        }
        "wait_for_project_children" => {
            let ids = call
                .arguments
                .get("task_ids")
                .and_then(serde_json::Value::as_array)?;
            let joined = ids
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(|id| id.chars().take(8).collect::<String>())
                .collect::<Vec<_>>()
                .join(", ");
            Some(if joined.is_empty() {
                format!("{} child tasks", ids.len())
            } else {
                format!("Waiting on {joined}")
            })
        }
        "send_project_agent_message" => {
            let kind = string_argument(&call.arguments, "kind").unwrap_or_default();
            let body = bounded_to(
                string_argument(&call.arguments, "body")
                    .unwrap_or_default()
                    .trim(),
                600,
            );
            if body.is_empty() {
                None
            } else if kind.is_empty() {
                Some(body)
            } else {
                Some(format!("[{kind}] {body}"))
            }
        }
        "control_project_child"
        | "review_project_child"
        | "integrate_project_child"
        | "list_project_children"
        | "list_project_message_recipients" => None,
        // Core tools summarize their arguments instead of dumping raw JSON, and
        // omit the detail when the title already carries the same information.
        "read_file" => {
            let start = call
                .arguments
                .get("line_start")
                .and_then(serde_json::Value::as_u64);
            let end = call
                .arguments
                .get("line_end")
                .and_then(serde_json::Value::as_u64);
            match (start, end) {
                (Some(start), Some(end)) => Some(format!("Lines {start}–{end}")),
                (Some(start), None) => Some(format!("From line {start}")),
                (None, Some(end)) => Some(format!("Through line {end}")),
                (None, None) => None,
            }
        }
        "list_files" => {
            let mut parts = Vec::new();
            if let Some(glob) = string_argument(&call.arguments, "glob") {
                parts.push(format!("glob {glob}"));
            }
            if let Some(depth) = call
                .arguments
                .get("depth")
                .and_then(serde_json::Value::as_u64)
            {
                parts.push(format!("depth {depth}"));
            }
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        "search_text" => {
            let mut parts = Vec::new();
            if let Some(path) = string_argument(&call.arguments, "path") {
                parts.push(format!("in {path}"));
            }
            if let Some(glob) = string_argument(&call.arguments, "glob") {
                parts.push(format!("glob {glob}"));
            }
            if call
                .arguments
                .get("regex")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                parts.push("regex".to_owned());
            }
            if call
                .arguments
                .get("case_sensitive")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                parts.push("case-sensitive".to_owned());
            }
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        "web_search" => {
            let domains = call
                .arguments
                .get("domains")
                .and_then(serde_json::Value::as_array)
                .map(|domains| {
                    domains
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            (!domains.is_empty()).then(|| format!("Domains: {domains}"))
        }
        "propose_plan" => {
            let steps = call
                .arguments
                .get("steps")
                .and_then(serde_json::Value::as_array)?;
            if steps.is_empty() {
                return None;
            }
            let detail = steps
                .iter()
                .enumerate()
                .map(|(index, step)| {
                    format!("{}. {}", index + 1, step.as_str().unwrap_or_default())
                })
                .collect::<Vec<_>>()
                .join("\n");
            Some(bounded_to(&detail, 600))
        }
        "ask_user" => string_argument(&call.arguments, "prompt")
            .map(|prompt| bounded_to(prompt.trim(), 600))
            .filter(|prompt| !prompt.is_empty()),
        "decide" => decide_display_detail(&call.arguments),
        "claim_goal_reached" => string_argument(&call.arguments, "summary")
            .map(|summary| bounded_to(summary.trim(), 600))
            .filter(|summary| !summary.is_empty()),
        "apply_patch" => {
            let edits = call
                .arguments
                .get("edits")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            (edits > 0).then(|| format!("{edits} edit{}", if edits == 1 { "" } else { "s" }))
        }
        "run_command" => {
            let command = string_argument(&call.arguments, "command")?;
            let args = call
                .arguments
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut detail = command_line(&command, &args);
            if let Some(cwd) = string_argument(&call.arguments, "cwd") {
                detail.push_str(&format!("\nDirectory: {cwd}"));
            }
            Some(detail)
        }
        // These arguments are already summarized in the title.
        "glob"
        | "github_list_pull_requests"
        | "github_get_pull_request"
        | "github_create_pull_request"
        | "github_push_branch"
        | "github_list_remote_refs"
        | "github_fetch"
        | "github_list_issues"
        | "github_get_issue"
        | "github_get_comments"
        | "github_create_issue"
        | "github_update_issue"
        | "github_comment"
        | "github_update_pull_request"
        | "github_mark_pull_request_ready_for_review"
        | "github_convert_pull_request_to_draft"
        | "github_add_labels"
        | "github_remove_labels" => None,
        _ => match &call.arguments {
            serde_json::Value::Null => None,
            serde_json::Value::Object(map) if map.is_empty() => None,
            arguments => Some(bounded_to(
                &serde_json::to_string(arguments).unwrap_or_default(),
                180,
            )),
        },
    }
}

/// The question an `ask_user` call asks, or `None` for any other call. The
/// prompt and its choices are read from the call's own arguments, so the
/// transcript can render the question from the call that asked it.
pub(crate) fn agent_question(call: &loom_model::ToolCall) -> Option<AgentQuestion> {
    if call.name != ASK_USER_TOOL {
        return None;
    }
    let prompt = string_argument(&call.arguments, "prompt")?
        .trim()
        .to_owned();
    if prompt.is_empty() {
        return None;
    }
    Some(AgentQuestion {
        prompt,
        choices: question_choices(&call.arguments),
    })
}

/// The choices a question offers, in the order the call listed them. Blank
/// repeats and choices over the length bound are dropped, and the list stops at
/// the count bound, so a model cannot flood the question with answers no reader
/// could take in.
fn question_choices(arguments: &serde_json::Value) -> Vec<String> {
    let Some(offered) = arguments
        .get("options")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut choices: Vec<String> = Vec::new();
    for offered in offered {
        let Some(choice) = offered
            .as_str()
            .map(str::trim)
            .filter(|choice| !choice.is_empty() && choice.len() <= MAX_QUESTION_CHOICE_BYTES)
        else {
            continue;
        };
        if choices.iter().any(|existing| existing == choice) {
            continue;
        }
        if choices.len() == MAX_QUESTION_CHOICES {
            break;
        }
        choices.push(choice.to_owned());
    }
    choices
}

impl LoomView {
    /// The call an activity recorded for `id`, when the activity is known. A
    /// tool part keeps only what it presents, so the arguments the call ran with
    /// are read back from the activity that recorded them.
    pub(crate) fn recorded_call(&self, id: loom_core::ToolCallId) -> Option<&loom_model::ToolCall> {
        self.activity_records
            .values()
            .find_map(|activity| activity_call(activity).filter(|call| call.id == id))
    }

    /// The question a tool part asks. The call's own arguments are the source,
    /// so the prompt and its choices survive a reload; the part's detail stands
    /// in for the prompt when no activity records the call, which is all a
    /// transcript message rebuilt without its arguments can offer.
    pub(crate) fn question_for(&self, part: &ToolPart) -> Option<AgentQuestion> {
        if let Some(question) = self.recorded_call(part.id).and_then(agent_question) {
            return Some(question);
        }
        Some(AgentQuestion {
            prompt: part.detail.clone()?,
            choices: Vec::new(),
        })
    }
}

/// The question a `decide` call asked, as the expanded block reads it.
///
/// The state the answer was grounded in and every question with its offered
/// options are shown, because the answer is only readable next to the options it
/// chose between. A malformed call with neither has no detail to show.
fn decide_display_detail(arguments: &serde_json::Value) -> Option<String> {
    let state = string_argument(arguments, "state")
        .map(|state| state.trim().to_owned())
        .filter(|state| !state.is_empty());
    let questions = arguments
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .filter_map(|question| {
                    let label = string_argument(question, "instructions")
                        .or_else(|| string_argument(question, "id"))?;
                    let options = question
                        .get("options")
                        .and_then(serde_json::Value::as_array)
                        .map(|options| {
                            options
                                .iter()
                                .filter_map(|option| string_argument(option, "label"))
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default();
                    Some(if options.is_empty() {
                        label
                    } else {
                        format!("{label}: {options}")
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if state.is_none() && questions.is_empty() {
        return None;
    }
    let mut detail = String::new();
    if let Some(state) = state {
        detail.push_str(&format!("State: {state}"));
    }
    for question in questions {
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(&question);
    }
    Some(bounded_to(&detail, 600))
}

/// Rewrites a `decide` result into the answer it carries: the chosen option with
/// Jev's confidence, and the model and tokens the call cost. A failed call or a
/// result that is not a decision document keeps its raw output.
fn decide_display_output(value: &serde_json::Value, raw: &str) -> String {
    let Some(answers) = value.get("answers").and_then(serde_json::Value::as_object) else {
        return raw.to_owned();
    };
    if answers.is_empty() {
        return raw.to_owned();
    }
    let mut lines = answers
        .iter()
        .map(|(question, answer)| {
            let choice = string_field(answer, "choice").unwrap_or_else(|| "-".to_owned());
            match answer.get("confidence").and_then(serde_json::Value::as_f64) {
                Some(confidence) => format!("{question}: {choice} ({confidence:.2})"),
                None => format!("{question}: {choice}"),
            }
        })
        .collect::<Vec<_>>();
    let model = string_field(value, "model").filter(|model| !model.trim().is_empty());
    let usage = value.get("usage");
    let tokens = usage.map(|usage| {
        let count = |field: &str| {
            usage
                .get(field)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        format!(
            "{} in / {} out",
            count("input_tokens"),
            count("output_tokens")
        )
    });
    let mut facts = Vec::new();
    if let Some(model) = model {
        facts.push(format!("Jev {model}"));
    }
    if let Some(tokens) = tokens {
        facts.push(tokens);
    }
    if !facts.is_empty() {
        lines.push(facts.join(" · "));
    }
    lines.join("\n")
}

/// Rewrites a project-agent tool's JSON result into a short human-readable
/// summary. Other tools keep their raw output.
pub(crate) fn humanize_tool_output(name: &str, output: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return output.to_owned();
    };
    match name {
        "decide" => decide_display_output(&value, output),
        "delegate_project_task" | "delegate_project_code_task" => {
            let child =
                string_field(&value, "child_name").unwrap_or_else(|| "sub-agent".to_owned());
            let status = string_field(&value, "status").unwrap_or_else(|| "created".to_owned());
            let mut summary = format!("Created sub-agent \"{child}\" · {status}");
            if let Some(task_id) = string_field(&value, "task_id") {
                let short = task_id.chars().take(8).collect::<String>();
                summary.push_str(&format!("\ntask {short}"));
            }
            summary
        }
        "wait_for_project_children" => {
            let ready = value
                .get("return_ready")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let children = value
                .get("children")
                .and_then(serde_json::Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut summary = if ready {
                "All selected children are return-ready".to_owned()
            } else {
                "Selected children are not ready yet".to_owned()
            };
            summary.push_str(&format!(
                "\n{} child{}:",
                children.len(),
                if children.len() == 1 { "" } else { "ren" }
            ));
            for child in children {
                let name =
                    string_field(child, "child_name").unwrap_or_else(|| "sub-agent".to_owned());
                let status = string_field(child, "status").unwrap_or_else(|| "unknown".to_owned());
                let code = child
                    .get("code_change")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                summary.push_str(&format!(
                    "\n  {name}: {status}{}",
                    if code { " (code)" } else { "" }
                ));
            }
            summary
        }
        "control_project_child" => match string_field(&value, "status") {
            Some(status) => format!("Sub-agent now {status}"),
            None => output.to_owned(),
        },
        "send_project_agent_message" => match value
            .get("project_sequence")
            .and_then(serde_json::Value::as_u64)
        {
            Some(sequence) => format!("Message accepted · #{sequence}"),
            None => output.to_owned(),
        },
        "integrate_project_child" => match string_field(&value, "status") {
            Some(status) => format!("Integrated · {status}"),
            None => output.to_owned(),
        },
        _ => output.to_owned(),
    }
}

/// The detail lines shown under a tool block. A command's own line is already
/// the row title, so only its extra lines (a working directory) remain.
pub(crate) fn tool_display_detail(part: &ToolPart) -> Option<String> {
    let detail = part.detail.as_deref()?;
    if part.name != "run_command" {
        return Some(detail.to_owned());
    }
    let rest = detail.split_once('\n').map_or("", |(_, rest)| rest);
    (!rest.trim().is_empty()).then(|| rest.to_owned())
}

/// Whether expanding a tool block would reveal anything. A block whose result is
/// only the action already shown on the row has nothing to expand, so it offers
/// no disclosure control.
/// Whether a result that exists nowhere else is shown. A failed call's output
/// is shown as well: the row summarizes the reason in a note, so expanding the
/// row has to reach the whole error that note was cut from. A denial's reason
/// is the policy's own statement and is shown by `tool_policy_note` instead of
/// as tool output.
pub(crate) fn tool_shows_output(part: &ToolPart) -> bool {
    part.status != ToolPartStatus::Denied
        && part
            .output
            .as_deref()
            .is_some_and(|output| !output.is_empty())
        && loom_protocol::tool_result_kind(&part.name).keeps_body()
}

/// Whether expanding a tool block would reveal anything. A block whose result is
/// only the action already shown on the row has nothing to expand, so it offers
/// no disclosure control.
pub(crate) fn tool_has_body(part: &ToolPart) -> bool {
    tool_display_detail(part).is_some() || tool_shows_output(part)
}
