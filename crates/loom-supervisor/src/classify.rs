//! Strict, fail-closed read-only classification for tool approvals.
//!
//! Read-only means:
//! 1. An explicit allowlist of known read-only Loom tools (plus any explicit
//!    non-shell tool names configured in `policy.afk.extra_read_only_tools`).
//! 2. For `run_command`, ONLY commands accepted by
//!    [`loom_core::ReadOnlyCommandPolicy::enabled()`] (`ls`, `cat`,
//!    `git status`/`log`/`diff`/`show`, `rg`, etc. with explicit safe options,
//!    no shell metacharacters, and no escaping paths).
//!
//! Everything else fails closed (`false`). Arbitrary shell commands are NEVER
//! treated as read-only by guessing from free text.

use loom_core::{ActionKind, ReadOnlyCommandPolicy};
use serde_json::Value;

/// Built-in Loom tools that provably only read or produce non-mutating queries.
pub const BUILTIN_READ_ONLY_TOOLS: &[&str] = &[
    "list_files",
    "read_file",
    "search_text",
    "glob",
    "propose_plan",
    "ask_user",
    "claim_goal_reached",
    "decide",
    "read_child_file",
    "review_project_child",
    "list_project_children",
    "wait_for_project_children",
    "list_project_message_recipients",
];

/// Tool names that must never be blanket-allowlisted as read-only via policy
/// configuration because their effect depends on their arguments or mutates state.
const FORBIDDEN_BLANKET_READ_ONLY_TOOLS: &[&str] = &[
    "run_command",
    "claude_code_permission",
    "apply_patch",
    "write_file",
    "edit_file",
    "delete_file",
    "bash",
    "sh",
    "zsh",
    "shell",
    "exec",
    "github_push_branch",
    "github_create_pull_request",
    "github_update_pull_request",
    "github_mark_pull_request_ready_for_review",
    "github_convert_pull_request_to_draft",
    "github_create_issue",
    "github_update_issue",
    "github_comment",
    "github_add_labels",
    "github_remove_labels",
    "delegate_project_task",
    "delegate_project_code_task",
    "control_project_child",
    "integrate_project_child",
];

/// Keys accepted on a `run_command` tool call (`RunCommandArguments` in `loom-tools`).
const KNOWN_RUN_COMMAND_KEYS: &[&str] = &["command", "args", "cwd", "timeout_ms"];

/// Shell structure characters refused in `cwd` (matching `loom_core::policy`).
const SHELL_STRUCTURE: &[char] = &[
    '|', '&', ';', '<', '>', '`', '$', '(', ')', '{', '}', '*', '?', '[', ']', '\\', '"', '\'',
    '#', '!', '\n', '\r', '\0',
];

/// Returns `true` if `tool_name` is forbidden from appearing in
/// `extra_read_only_tools`.
pub fn is_forbidden_blanket_read_only_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    FORBIDDEN_BLANKET_READ_ONLY_TOOLS.contains(&lower.as_str())
}

/// Returns `true` only when `(tool_name, arguments)` is provably read-only
/// under the explicit tool allowlist or [`ReadOnlyCommandPolicy`].
///
/// Fails closed on unknown tools, write tools, malformed `run_command`
/// arguments, shell wrappers, shell metacharacters, and paths escaping the
/// session tree.
pub fn is_read_only_tool_call(
    tool_name: &str,
    arguments: &Value,
    extra_read_only_tools: &[String],
) -> bool {
    if tool_name == "run_command" {
        return is_read_only_run_command(arguments);
    }
    if BUILTIN_READ_ONLY_TOOLS.contains(&tool_name) {
        return true;
    }
    if is_forbidden_blanket_read_only_tool(tool_name) {
        return false;
    }
    extra_read_only_tools
        .iter()
        .any(|allowed| allowed.trim() == tool_name)
}

/// Evaluates a `run_command` tool call strictly through
/// [`ReadOnlyCommandPolicy::enabled()`].
///
/// Matches the exact argument shape of `loom-tools`
/// (`{"command": "...", "args": [...], "cwd"?: "...", "timeout_ms"?: u64}`):
/// a non-object payload, any unknown key, a missing or non-string `command`,
/// non-array `args`, non-string element, non-string or escaping `cwd`, or
/// invalid `timeout_ms` fails closed.
fn is_read_only_run_command(arguments: &Value) -> bool {
    let Some(object) = arguments.as_object() else {
        return false;
    };
    if object
        .keys()
        .any(|key| !KNOWN_RUN_COMMAND_KEYS.contains(&key.as_str()))
    {
        return false;
    }
    let Some(command) = object.get("command").and_then(Value::as_str) else {
        return false;
    };
    if command.trim().is_empty() {
        return false;
    }
    let args = match object.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                let Some(arg) = item.as_str() else {
                    return false;
                };
                parsed.push(arg.to_owned());
            }
            parsed
        }
        Some(_) => return false,
    };
    match object.get("cwd") {
        None | Some(Value::Null) => {}
        Some(Value::String(cwd)) => {
            if !is_scoped_relative_path(cwd) {
                return false;
            }
        }
        Some(_) => return false,
    }
    match object.get("timeout_ms") {
        None | Some(Value::Null) => {}
        Some(Value::Number(value)) if value.as_u64().is_some() => {}
        Some(_) => return false,
    }
    ReadOnlyCommandPolicy::enabled().classify(command, &args) == ActionKind::Read
}

/// Whether `path` stays strictly inside the session tree (relative path, no
/// leading `/` or `\`, no Windows drive or UNC prefix, no `..` segment, and no
/// shell structure or NUL characters).
fn is_scoped_relative_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if path.chars().any(|ch| SHELL_STRUCTURE.contains(&ch)) {
        return false;
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    if path.len() >= 2 && path.as_bytes()[1] == b':' {
        return false;
    }
    !path.split(['/', '\\']).any(|segment| segment == "..")
}
