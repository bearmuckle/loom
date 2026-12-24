use super::*;

/// The small badge that marks a `decide` call as Jev in the transcript.
///
/// The component library's badge overlays a dot, a count, or an icon on its
/// child, and what a decide row needs is the model's name as a word, so this is
/// a plain rounded label.
pub(crate) fn jev_badge(id: (&'static str, u64)) -> gpui_kit::AnyElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label("Jev decision model")
        .flex_shrink_0()
        .rounded_full()
        .bg(theme::accent_hover())
        .px_1()
        .text_xs()
        .text_color(theme::accent_foreground())
        .child("Jev")
        .into_any()
}

/// A long command is cut to keep the tool row on one line.
pub(crate) const COMMAND_TITLE_LIMIT: usize = 80;

/// The single-line label shown for a tool block. A search is summarized as the
/// query plus how many hits it found, and a command as the command itself,
/// because the bare action does not say whether anything matched or which
/// program ran.
pub(crate) fn tool_display_title(part: &ToolPart) -> String {
    match part.name.as_str() {
        "search_text" => search_display_title(part),
        "run_command" => command_display_title(part),
        _ => part.title.clone(),
    }
}

fn search_display_title(part: &ToolPart) -> String {
    let Some(query) = search_query(part) else {
        return part.title.clone();
    };
    let Some(output) = part.output.as_deref() else {
        return format!("Search \"{query}\"");
    };
    match search_hit_count(output) {
        0 => format!("Search \"{query}\" · no hits"),
        1 => format!("Search \"{query}\" · 1 hit"),
        hits => format!("Search \"{query}\" · {hits} hits"),
    }
}

/// Shows the command on one line; the full command and working directory stay in
/// the expanded detail.
fn command_display_title(part: &ToolPart) -> String {
    let command = part
        .detail
        .as_deref()
        .and_then(|detail| detail.lines().next())
        .map(str::trim)
        .filter(|command| !command.is_empty());
    match command {
        Some(command) => compact_activity_text(command, COMMAND_TITLE_LIMIT),
        None => part.title.clone(),
    }
}

/// Recovers the search query from a tool block. The title carries it when the
/// call arguments are known; after a restore the query survives in the detail
/// line instead.
fn search_query(part: &ToolPart) -> Option<String> {
    let from_quoted = |text: &str| {
        let rest = text.strip_prefix('"')?;
        let end = rest.find('"')?;
        Some(rest[..end].to_owned())
    };
    if let Some(rest) = part.title.strip_prefix("Search ")
        && let Some(query) = from_quoted(rest)
    {
        return Some(query);
    }
    part.detail.as_deref().and_then(from_quoted)
}

/// Counts the matching lines in a `search_text` result. Matches render as
/// `path:line:content`; context lines use `-` in place of the colons.
pub(crate) fn search_hit_count(output: &str) -> usize {
    output
        .lines()
        .filter(|line| {
            let Some((_path, rest)) = line.split_once(':') else {
                return false;
            };
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            digits > 0 && rest[digits..].starts_with(':')
        })
        .count()
}

pub(crate) fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

pub(crate) fn string_argument(arguments: &serde_json::Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// A short human intent for a tool call, used as the tool block title.
pub(crate) fn tool_title(name: &str, arguments: &serde_json::Value) -> String {
    let path = || string_argument(arguments, "path");
    match name {
        "read_file" => path().map_or_else(|| "Read file".to_owned(), |p| format!("Read {p}")),
        "write_file" => path().map_or_else(|| "Edit file".to_owned(), |p| format!("Edit {p}")),
        "list_files" => path().map_or_else(|| "List files".to_owned(), |p| format!("List {p}")),
        "glob" => {
            let Some(pattern) = string_argument(arguments, "pattern") else {
                return "Find files".to_owned();
            };
            let pattern = compact_activity_text(&pattern, 40);
            string_argument(arguments, "path").map_or_else(
                || format!("Find \"{pattern}\""),
                |path| format!("Find \"{pattern}\" in {path}"),
            )
        }
        "search_text" => string_argument(arguments, "query").map_or_else(
            || "Search text".to_owned(),
            |query| format!("Search \"{}\"", compact_activity_text(&query, 40)),
        ),
        "web_search" => string_argument(arguments, "query").map_or_else(
            || "Web search".to_owned(),
            |query| format!("Web search \"{}\"", compact_activity_text(&query, 40)),
        ),
        "apply_patch" => path().map_or_else(|| "Apply patch".to_owned(), |p| format!("Edit {p}")),
        "run_command" => {
            let Some(command) = string_argument(arguments, "command") else {
                return "Run command".to_owned();
            };
            let args = arguments
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            command_purpose(&command, &args)
        }
        "propose_plan" => "Propose a plan".to_owned(),
        "claim_goal_reached" => "Claim goal reached".to_owned(),
        "ask_user" => "Ask the user".to_owned(),
        // A decide call is Jev, the read-only decision model, so the row names it
        // and quotes what it was asked rather than showing a bare tool name.
        "decide" => match arguments
            .get("questions")
            .and_then(serde_json::Value::as_array)
            .and_then(|questions| questions.first())
            .and_then(|question| {
                string_argument(question, "instructions")
                    .or_else(|| string_argument(question, "id"))
            }) {
            Some(question) => format!("Ask Jev \"{}\"", compact_activity_text(&question, 40)),
            None => "Ask Jev".to_owned(),
        },
        "delegate_project_task" | "delegate_project_code_task" => {
            let code = name == "delegate_project_code_task";
            match string_argument(arguments, "child_name") {
                Some(child) => format!(
                    "Delegate {}sub-agent \"{}\"",
                    if code { "code " } else { "" },
                    compact_activity_text(&child, 40)
                ),
                None => format!("Delegate {}sub-agent", if code { "code " } else { "" }),
            }
        }
        "wait_for_project_children" => {
            let count = arguments
                .get("task_ids")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            match count {
                0 => "Wait for sub-agents".to_owned(),
                1 => "Wait for 1 sub-agent".to_owned(),
                count => format!("Wait for {count} sub-agents"),
            }
        }
        "control_project_child" => match string_argument(arguments, "action").as_deref() {
            Some("continue") => "Continue sub-agent".to_owned(),
            Some("retry_failed_step") => "Retry sub-agent step".to_owned(),
            Some("cancel") => "Cancel sub-agent".to_owned(),
            Some("abandon") => "Abandon sub-agent result".to_owned(),
            _ => "Control sub-agent".to_owned(),
        },
        "send_project_agent_message" => "Message sub-agent".to_owned(),
        "list_project_message_recipients" => "List message recipients".to_owned(),
        "list_project_children" => "List sub-agents".to_owned(),
        "review_project_child" => "Review sub-agent".to_owned(),
        "integrate_project_child" => "Integrate sub-agent".to_owned(),
        "github_list_pull_requests" => string_argument(arguments, "repository").map_or_else(
            || "List pull requests".to_owned(),
            |repository| format!("List pull requests in {repository}"),
        ),
        "github_get_pull_request" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => format!("Read {repository}#{number}"),
                (Some(repository), None) => format!("Read pull request in {repository}"),
                _ => "Read pull request".to_owned(),
            }
        }
        "github_create_pull_request" => match (
            string_argument(arguments, "repository"),
            string_argument(arguments, "head"),
            string_argument(arguments, "base"),
        ) {
            (Some(repository), Some(head), Some(base)) => {
                format!("Open {head} -> {base} in {repository}")
            }
            (Some(repository), _, _) => format!("Open pull request in {repository}"),
            _ => "Open pull request".to_owned(),
        },
        "github_push_branch" => {
            let repository = string_argument(arguments, "repository");
            let branch = string_argument(arguments, "branch");
            let remote_branch = string_argument(arguments, "remote_branch");
            let tag = arguments
                .get("tag")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let delete = arguments
                .get("delete")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let target = branch.as_deref().or(remote_branch.as_deref());
            if delete {
                match (repository, target) {
                    (Some(repository), Some(target)) => {
                        format!("Delete {target} from {repository}")
                    }
                    (Some(repository), None) => format!("Delete remote ref in {repository}"),
                    (None, Some(target)) => format!("Delete {target}"),
                    (None, None) => "Delete remote ref".to_owned(),
                }
            } else if tag {
                match (repository, target) {
                    (Some(repository), Some(tag)) => format!("Push tag {tag} to {repository}"),
                    (Some(repository), None) => format!("Push tag to {repository}"),
                    (None, Some(tag)) => format!("Push tag {tag}"),
                    (None, None) => "Push tag".to_owned(),
                }
            } else {
                match (repository, branch) {
                    (Some(repository), Some(branch)) => match remote_branch {
                        Some(remote) => format!("Push {branch} to {remote} in {repository}"),
                        None => format!("Push {branch} to {repository}"),
                    },
                    (Some(repository), None) => match remote_branch {
                        Some(remote) => format!("Push to {remote} in {repository}"),
                        None => format!("Push branch to {repository}"),
                    },
                    (None, Some(branch)) => match remote_branch {
                        Some(remote) => format!("Push {branch} to {remote}"),
                        None => format!("Push {branch}"),
                    },
                    (None, None) => match remote_branch {
                        Some(remote) => format!("Push to {remote}"),
                        None => "Push branch".to_owned(),
                    },
                }
            }
        }
        "github_list_remote_refs" => {
            let repository = string_argument(arguments, "repository");
            let branch = string_argument(arguments, "branch");
            match (repository, branch) {
                (Some(repository), Some(branch)) => {
                    format!("Read refs of {repository} for {branch}")
                }
                (Some(repository), None) => format!("Read refs of {repository}"),
                (None, Some(branch)) => format!("Read remote refs for {branch}"),
                (None, None) => "Read remote refs".to_owned(),
            }
        }
        "github_fetch" => string_argument(arguments, "repository").map_or_else(
            || "Refresh origin".to_owned(),
            |repository| format!("Refresh origin for {repository}"),
        ),
        "github_list_issues" => string_argument(arguments, "repository").map_or_else(
            || "List issues".to_owned(),
            |repository| format!("List issues in {repository}"),
        ),
        "github_get_issue" => github_number_title(arguments, "Read"),
        "github_get_comments" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Read comments on {repository}#{number}")
                }
                (Some(repository), None) => format!("Read comments in {repository}"),
                _ => "Read comments".to_owned(),
            }
        }
        "github_create_issue" => string_argument(arguments, "repository").map_or_else(
            || "Open issue".to_owned(),
            |repository| format!("Open issue in {repository}"),
        ),
        "github_update_issue" => github_number_title(arguments, "Update"),
        "github_comment" => github_number_title(arguments, "Comment on"),
        "github_update_pull_request" => github_number_title(arguments, "Update"),
        "github_mark_pull_request_ready_for_review" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Mark {repository}#{number} ready for review")
                }
                (Some(repository), None) => format!("Mark pull request in {repository} ready"),
                _ => "Mark pull request ready for review".to_owned(),
            }
        }
        "github_convert_pull_request_to_draft" => {
            let repository = string_argument(arguments, "repository");
            let number = arguments.get("number").and_then(serde_json::Value::as_u64);
            match (repository, number) {
                (Some(repository), Some(number)) => {
                    format!("Convert {repository}#{number} to draft")
                }
                (Some(repository), None) => {
                    format!("Convert pull request in {repository} to draft")
                }
                _ => "Convert pull request to draft".to_owned(),
            }
        }
        "github_add_labels" => github_number_title(arguments, "Label"),
        "github_remove_labels" => github_number_title(arguments, "Remove labels from"),
        other => other.to_owned(),
    }
}

/// Renders `verb owner/name#number`, degrading gracefully when either field is
/// missing from the arguments.
fn github_number_title(arguments: &serde_json::Value, verb: &str) -> String {
    let repository = string_argument(arguments, "repository");
    let number = arguments.get("number").and_then(serde_json::Value::as_u64);
    match (repository, number) {
        (Some(repository), Some(number)) => format!("{verb} {repository}#{number}"),
        (Some(repository), None) => format!("{verb} {repository}"),
        _ => verb.to_owned(),
    }
}

pub(crate) fn tool_title_for_activity(activity: &AgentActivityRecord) -> String {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => String::new(),
        AgentActivityData::ToolCall { call, .. } => tool_title(&call.name, &call.arguments),
        AgentActivityData::File {
            operation, path, ..
        } => match operation {
            FileActivityOperation::List => path
                .clone()
                .map_or_else(|| "List files".to_owned(), |path| format!("List {path}")),
            FileActivityOperation::Read => path
                .clone()
                .map_or_else(|| "Read file".to_owned(), |path| format!("Read {path}")),
            FileActivityOperation::Write => path
                .clone()
                .map_or_else(|| "Edit file".to_owned(), |path| format!("Edit {path}")),
        },
        AgentActivityData::Search { query, path, .. } => {
            let suffix = path
                .as_deref()
                .map_or_else(String::new, |path| format!(" in {path}"));
            format!("Search \"{}\"{suffix}", compact_activity_text(query, 40))
        }
        AgentActivityData::Command { command, args, .. } => command_purpose(command, args),
    }
}

pub(crate) fn tool_status(status: AgentActivityStatus) -> ToolPartStatus {
    match status {
        AgentActivityStatus::Started => ToolPartStatus::Running,
        AgentActivityStatus::Completed => ToolPartStatus::Completed,
        AgentActivityStatus::Failed => ToolPartStatus::Failed,
        AgentActivityStatus::AwaitingApproval => ToolPartStatus::AwaitingApproval,
        AgentActivityStatus::AwaitingInput => ToolPartStatus::AwaitingInput,
        AgentActivityStatus::Cancelled => ToolPartStatus::Cancelled,
    }
}

pub(crate) fn tool_part_from_call(call: &loom_model::ToolCall, status: ToolPartStatus) -> ToolPart {
    ToolPart {
        id: call.id,
        name: call.name.clone(),
        title: tool_title(&call.name, &call.arguments),
        status,
        detail: tool_detail(call),
        output: None,
        elapsed_ms: None,
        approval_pending: status == ToolPartStatus::AwaitingApproval,
        policy: None,
    }
}

/// The tool block for a policy decision, which the backend journals before it
/// acts on the decision.
///
/// A denial is projected as its own status as soon as the decision arrives, so
/// a refusal the policy made is never presented as a tool that merely failed.
/// A decision the run still has to act on keeps the call's pending status; the
/// start, approval and completion events that follow settle it.
pub(crate) fn tool_part_from_policy(
    call: &loom_model::ToolCall,
    evaluation: &loom_core::PolicyEvaluation,
) -> ToolPart {
    let status = match evaluation.decision {
        loom_core::PolicyDecision::Deny => ToolPartStatus::Denied,
        loom_core::PolicyDecision::Allow | loom_core::PolicyDecision::RequireApproval => {
            ToolPartStatus::Queued
        }
    };
    let mut part = tool_part_from_call(call, status);
    part.policy = Some(evaluation.clone());
    part
}

/// The lowercase name of an action kind, for the policy note a denied call
/// shows next to the reason the policy gave.
pub(crate) const fn action_kind_label(action: loom_core::ActionKind) -> &'static str {
    match action {
        loom_core::ActionKind::Read => "read",
        loom_core::ActionKind::Write => "write",
        loom_core::ActionKind::Command => "command",
        loom_core::ActionKind::Network => "network",
        loom_core::ActionKind::Destructive => "destructive",
    }
}

/// The policy note for a call the policy denied: the action kind that was
/// evaluated and the reason the policy gave. Nothing else records the action
/// kind, and a denial is the decision rather than a failure, so the note is
/// what makes the refusal legible. A call with no denial has no note, which is
/// how a failure without a prior evaluation keeps its plain failed rendition.
pub(crate) fn tool_policy_note(part: &ToolPart) -> Option<String> {
    let policy = part
        .policy
        .as_ref()
        .filter(|policy| policy.decision == loom_core::PolicyDecision::Deny)?;
    let mut note = format!("{} action", action_kind_label(policy.action));
    let reason = policy.reason.trim();
    if !reason.is_empty() {
        note.push_str(" · ");
        note.push_str(reason);
    }
    Some(note)
}

/// The longest failure reason shown in the note under a tool row. The note
/// summarizes an output the row can also expand, so it stays short enough to
/// read at a glance.
pub(crate) const MAX_TOOL_FAILURE_REASON_CHARS: usize = 200;

/// The reason a failed call gave, as the always-visible note under its row can
/// show it.
///
/// A failed row reported only its status label, which left the reason behind
/// the disclosure. The note carries the reason itself, collapsed onto one line
/// because the row it belongs to is one line, and bounded because the expanded
/// row still holds the whole output. `None` when the call did not fail or its
/// result carried no reason, so a failure with nothing to say gains no empty
/// note.
pub(crate) fn tool_failure_reason(part: &ToolPart) -> Option<String> {
    if part.status != ToolPartStatus::Failed {
        return None;
    }
    let collapsed = part
        .output
        .as_deref()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    // Bounding marks a cut with a line of its own, which the one-line note folds
    // back into the text it summarizes.
    let reason = bounded_to(&collapsed, MAX_TOOL_FAILURE_REASON_CHARS);
    Some(reason.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The call an activity records, or `None` for a model turn. Every tool activity
/// shape carries the call it ran, which is what keeps the call's arguments
/// available after a reload.
pub(crate) fn activity_call(activity: &AgentActivityRecord) -> Option<&loom_model::ToolCall> {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => None,
        AgentActivityData::ToolCall { call, .. }
        | AgentActivityData::File { call, .. }
        | AgentActivityData::Search { call, .. }
        | AgentActivityData::Command { call, .. } => Some(call),
    }
}

pub(crate) fn tool_part_from_activity(activity: &AgentActivityRecord) -> Option<ToolPart> {
    let call = activity_call(activity)?;
    let detail = match &activity.data {
        // These activity shapes carry the call, which already summarizes the
        // arguments; the title names the target, so the detail adds whatever the
        // title omits (a line range, a glob, a depth) and nothing more.
        AgentActivityData::ToolCall { .. }
        | AgentActivityData::File { .. }
        | AgentActivityData::Search { .. } => tool_detail(call),
        AgentActivityData::Command {
            command, args, cwd, ..
        } => {
            let mut detail = command_line(command, args);
            if let Some(cwd) = cwd {
                detail.push_str(&format!("\nDirectory: {cwd}"));
            }
            Some(detail)
        }
        AgentActivityData::ModelTurn { .. } => None,
    };
    Some(ToolPart {
        id: call.id,
        name: call.name.clone(),
        title: tool_title_for_activity(activity),
        status: tool_status(activity.status),
        detail,
        output: activity_output(activity)
            .map(|output| bounded(&humanize_tool_output(&call.name, output))),
        elapsed_ms: activity.elapsed_ms,
        approval_pending: activity.status == AgentActivityStatus::AwaitingApproval,
        policy: None,
    })
}

pub(crate) fn activity_output(activity: &AgentActivityRecord) -> Option<&str> {
    match &activity.data {
        AgentActivityData::ModelTurn { .. } => None,
        AgentActivityData::ToolCall { result, .. }
        | AgentActivityData::File { result, .. }
        | AgentActivityData::Search { result, .. }
        | AgentActivityData::Command { result, .. } => result
            .as_ref()
            .map(|result| result.output.as_str())
            .filter(|output| !output.is_empty()),
    }
}

pub(crate) fn compact_activity_text(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut label = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

pub(crate) fn command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command.to_owned())
        .chain(args.iter().map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_/.:=".contains(c))
            {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn command_purpose(command: &str, args: &[String]) -> String {
    let executable = command.rsplit(['/', '\\']).next().unwrap_or(command);
    // Shell wrappers are common; use their script to recognize familiar work.
    if matches!(executable, "sh" | "bash" | "zsh")
        && let Some(script) = args
            .windows(2)
            .find_map(|pair| matches!(pair[0].as_str(), "-c" | "-lc").then_some(pair[1].as_str()))
    {
        let mut words = script.split_whitespace();
        if let Some(program) = words.next() {
            return command_purpose(program, &words.map(str::to_owned).collect::<Vec<_>>());
        }
    }
    let action = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str);
    match (executable, action) {
        ("cargo", Some("test" | "llvm-cov")) => "Run tests".to_owned(),
        ("cargo", Some("clippy")) => "Check code quality".to_owned(),
        ("cargo", Some("fmt")) if args.iter().any(|arg| arg == "--check") => {
            "Check formatting".to_owned()
        }
        ("cargo", Some("fmt")) => "Format code".to_owned(),
        ("cargo", Some("build" | "check")) => "Check the build".to_owned(),
        ("npm" | "pnpm" | "yarn", Some("test")) | ("pytest", _) => "Run tests".to_owned(),
        ("git", Some("status" | "diff" | "log" | "show")) => {
            "Inspect repository changes".to_owned()
        }
        ("rg" | "grep" | "find", _) => "Search the workspace".to_owned(),
        ("ls" | "cat" | "sed" | "head" | "tail" | "pwd", _) => "Inspect workspace files".to_owned(),
        _ => {
            let program = if executable.is_empty() {
                "command"
            } else {
                executable
            };
            let detail = action.map_or_else(String::new, |action| format!(" {action}"));
            format!(
                "Run {}",
                compact_activity_text(&format!("{program}{detail}"), 40)
            )
        }
    }
}

pub(crate) fn is_redundant_completion_summary(summary: &str) -> bool {
    summary.starts_with("Completed task:")
}
