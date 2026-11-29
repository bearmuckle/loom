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
];

/// Tool names that must never be blanket-allowlisted as read-only via policy
/// configuration because their effect depends on their arguments or mutates state.
const FORBIDDEN_BLANKET_READ_ONLY_TOOLS: &[&str] = &[
    "run_command",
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
    "github_create_issue",
    "github_update_issue",
    "github_comment",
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
/// Matches the exact argument shape of `loom-tools` (`{"command": "...", "args": [...]}`):
/// a missing or non-string `command`, non-array `args`, or non-string element
/// fails closed.
fn is_read_only_run_command(arguments: &Value) -> bool {
    let Some(command) = arguments.get("command").and_then(Value::as_str) else {
        return false;
    };
    let args = match arguments.get("args") {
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
    ReadOnlyCommandPolicy::enabled().classify(command, &args) == ActionKind::Read
}
