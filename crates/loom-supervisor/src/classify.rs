//! Strict, fail-closed read-only classification for tool approvals.
//!
//! Read-only means:
//! 1. An explicit allowlist of known read-only Loom tools (plus any explicit
//!    non-shell tool names configured in `policy.afk.extra_read_only_tools`).
//! 2. For `run_command`, ONLY commands accepted by
//!    [`loom_core::ReadOnlyCommandPolicy::enabled()`] (`ls`, `cat`,
//!    `git status`/`log`/`diff`/`show`, `rg`, etc. with explicit safe options,
//!    no shell metacharacters, and no escaping paths), OR — only when the
//!    built-in policy does not accept the call — a bare program name explicitly
//!    allowlisted in `policy.afk.extra_read_only_commands` invoked with only
//!    safe help/version flags (`-h`, `--help`, `--version`, `-V`) and safe
//!    operands.
//!
//! Everything else fails closed (`false`). Arbitrary shell commands are NEVER
//! treated as read-only by guessing from free text, and extra commands can
//! never widen built-in programs such as `git`.

use loom_core::{ActionKind, ReadOnlyCommandPolicy};
use serde::{Deserialize, Serialize};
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
pub const FORBIDDEN_BLANKET_READ_ONLY_TOOLS: &[&str] = &[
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

/// Program names that must never be added to `afk.extra_read_only_commands`
/// because they are shells/wrappers, interpreters/runtimes, mutators,
/// network/write-capable tools, or positional-subcommand mutators that cannot
/// be classified safely even without dash-options.
pub const FORBIDDEN_EXTRA_COMMANDS: &[&str] = &[
    // Shells and wrappers
    "sh",
    "bash",
    "zsh",
    "fish",
    "csh",
    "tcsh",
    "ksh",
    "dash",
    "ash",
    "pwsh",
    "powershell",
    "cmd",
    "busybox",
    "sudo",
    "doas",
    "su",
    "env",
    "xargs",
    "find",
    "parallel",
    "timeout",
    "nice",
    "nohup",
    "watch",
    "entr",
    "stdbuf",
    "script",
    "rlwrap",
    "chroot",
    "unshare",
    "nsenter",
    "firejail",
    // Interpreters and runtimes / build tools
    "python",
    "python2",
    "python3",
    "pypy",
    "pypy3",
    "node",
    "nodejs",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "lua",
    "luajit",
    "awk",
    "gawk",
    "nawk",
    "mawk",
    "sed",
    "make",
    "cmake",
    "ninja",
    "cargo",
    "go",
    "rustc",
    "npm",
    "npx",
    "yarn",
    "pnpm",
    "pip",
    "pip3",
    "uv",
    "pipx",
    "bunx",
    "tsx",
    "gcc",
    "clang",
    "javac",
    "Rscript",
    "julia",
    // Known filesystem / process / system mutators
    "rm",
    "rmdir",
    "mv",
    "cp",
    "ln",
    "chmod",
    "chown",
    "chgrp",
    "dd",
    "shred",
    "truncate",
    "tee",
    "mkdir",
    "touch",
    "install",
    "unlink",
    "vi",
    "vim",
    "nvim",
    "emacs",
    "nano",
    "kill",
    "killall",
    "pkill",
    "mount",
    "umount",
    "systemctl",
    "patch",
    "tar",
    // Network / write-capable / positional-subcommand mutators
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "ftp",
    "docker",
    "podman",
    "kubectl",
    "gh",
    "helm",
    "terraform",
    "sqlite3",
    "psql",
    "mysql",
    "redis-cli",
];

/// Tiny help/version dash-option set permitted on extra safe-shell commands.
///
/// Any other dash-option (including `-v`, `-c`, `-e`, `-f`, `--exec`,
/// `--eval`, `-o`, `--output`) fails closed.
const EXTRA_COMMAND_ALLOWED_OPTIONS: &[&str] = &["-h", "--help", "--version", "-V"];

/// Keys accepted on a `run_command` tool call (`RunCommandArguments` in `loom-tools`).
const KNOWN_RUN_COMMAND_KEYS: &[&str] = &["command", "args", "cwd", "timeout_ms"];

/// Shell structure characters refused in `cwd` and extra-command arguments
/// (matching `loom_core::policy`).
const SHELL_STRUCTURE: &[char] = &[
    '|', '&', ';', '<', '>', '`', '$', '(', ')', '{', '}', '*', '?', '[', ']', '\\', '"', '\'',
    '#', '!', '\n', '\r', '\0',
];

/// Read-only catalog of built-in and forbidden tools and safe-shell programs,
/// derived directly from the classifier's constants so clients never hardcode
/// or drift from server rules.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SupervisorAllowlistCatalog {
    #[serde(default)]
    pub builtin_read_only_tools: Vec<String>,
    #[serde(default)]
    pub builtin_read_only_commands: Vec<String>,
    #[serde(default)]
    pub forbidden_tools: Vec<String>,
    #[serde(default)]
    pub forbidden_commands: Vec<String>,
}

impl SupervisorAllowlistCatalog {
    /// Builds the live catalog from the classifier and `loom_core` constants.
    pub fn current() -> Self {
        Self {
            builtin_read_only_tools: BUILTIN_READ_ONLY_TOOLS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            builtin_read_only_commands: ReadOnlyCommandPolicy::builtin_program_names()
                .map(str::to_owned)
                .collect(),
            forbidden_tools: FORBIDDEN_BLANKET_READ_ONLY_TOOLS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            forbidden_commands: FORBIDDEN_EXTRA_COMMANDS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }
}

/// Returns `true` if `tool_name` is forbidden from appearing in
/// `extra_read_only_tools`.
pub fn is_forbidden_blanket_read_only_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    FORBIDDEN_BLANKET_READ_ONLY_TOOLS.contains(&lower.as_str())
}

/// Strips a trailing Windows executable/script extension (`.exe`, `.cmd`,
/// `.bat`) from an already-lowercased command name.
fn strip_windows_script_suffix(lower: &str) -> &str {
    lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .unwrap_or(lower)
}

/// Returns `true` when `rest` is a trailing version-like suffix after a
/// forbidden command stem: optional `-` (or `.` when `stem_ends_with_digit`),
/// followed by one or more dot-separated ASCII digit segments (e.g. `3.12`,
/// `3.12.1`, `20`, `-20`, `5.38`, or `.45` after `sqlite3`).
fn is_version_suffix(stem_ends_with_digit: bool, rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let version = if let Some(after_dash) = rest.strip_prefix('-') {
        after_dash
    } else if stem_ends_with_digit && let Some(after_dot) = rest.strip_prefix('.') {
        after_dot
    } else {
        rest
    };
    !version.is_empty()
        && version
            .split('.')
            .all(|segment| !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()))
}

/// Returns `true` if `command` matches `forbidden_entry` case-insensitively,
/// either exactly (after stripping `.exe`/`.cmd`/`.bat`) or with a trailing
/// version suffix (digits, dotted versions, and optional `-`).
pub fn matches_forbidden_extra_command(command: &str, forbidden_entry: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    let stem = strip_windows_script_suffix(&lower);
    let forbidden_lower = forbidden_entry.to_ascii_lowercase();
    if lower == forbidden_lower || stem == forbidden_lower {
        return true;
    }
    if let Some(rest) = stem.strip_prefix(forbidden_lower.as_str()) {
        let stem_ends_with_digit = forbidden_lower
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_digit);
        return is_version_suffix(stem_ends_with_digit, rest);
    }
    false
}

/// Returns `true` if `command` is forbidden from appearing in
/// `extra_read_only_commands` (case-insensitive, stripping trailing
/// `.exe`/`.cmd`/`.bat`, and matching versioned suffixes like `python3.12`,
/// `node20`, `node-20`, `perl5.38`).
pub fn is_forbidden_extra_command(command: &str) -> bool {
    FORBIDDEN_EXTRA_COMMANDS
        .iter()
        .any(|forbidden| matches_forbidden_extra_command(command, forbidden))
}

/// Returns `true` if `command` is a valid bare program name for
/// `extra_read_only_commands` (`^[A-Za-z0-9][A-Za-z0-9._+-]*$`, no path
/// separators, no whitespace, no shell metacharacters, no `.`/`..`).
pub fn is_valid_extra_command_name(command: &str) -> bool {
    let mut chars = command.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-'))
}

/// Returns `true` only when `(tool_name, arguments)` is provably read-only
/// under the explicit tool allowlist, [`ReadOnlyCommandPolicy`], or the
/// conservative `extra_read_only_commands` allowlist.
///
/// Fails closed on unknown tools, write tools, malformed `run_command`
/// arguments, shell wrappers, shell metacharacters, and paths escaping the
/// session tree.
pub fn is_read_only_tool_call(
    tool_name: &str,
    arguments: &Value,
    extra_read_only_tools: &[String],
    extra_read_only_commands: &[String],
) -> bool {
    if tool_name == "run_command" {
        return is_read_only_run_command(arguments, extra_read_only_commands);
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

/// Evaluates a `run_command` tool call through
/// [`ReadOnlyCommandPolicy::enabled()`] first, and only if that does not accept
/// it, falls back to the conservative `extra_read_only_commands` allowlist.
///
/// Matches the exact argument shape of `loom-tools`
/// (`{"command": "...", "args": [...], "cwd"?: "...", "timeout_ms"?: u64}`):
/// a non-object payload, any unknown key, a missing or non-string `command`,
/// non-array `args`, non-string element, non-string or escaping `cwd`, or
/// invalid `timeout_ms` fails closed.
fn is_read_only_run_command(arguments: &Value, extra_read_only_commands: &[String]) -> bool {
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
    if ReadOnlyCommandPolicy::enabled().classify(command, &args) == ActionKind::Read {
        return true;
    }
    is_read_only_extra_command(command, &args, extra_read_only_commands)
}

/// Evaluates `command` against `extra_read_only_commands` under conservative
/// fail-closed rules:
/// - `command` must be a bare program name (no path separators), not forbidden,
///   not a built-in `ReadOnlyCommandPolicy` program (so extras can never widen
///   built-ins like `git`), and explicitly listed in `extra_read_only_commands`.
/// - Every argument must be free of shell metacharacters, control characters,
///   `..`, and absolute/drive paths.
/// - Dash-options are restricted to `-h`, `--help`, `--version`, and `-V`.
fn is_read_only_extra_command(
    command: &str,
    args: &[String],
    extra_read_only_commands: &[String],
) -> bool {
    if !is_valid_extra_command_name(command) {
        return false;
    }
    if is_forbidden_extra_command(command) || ReadOnlyCommandPolicy::is_builtin_program(command) {
        return false;
    }
    if !extra_read_only_commands
        .iter()
        .any(|allowed| allowed.trim() == command)
    {
        return false;
    }
    args.iter().all(|arg| is_safe_extra_command_arg(arg))
}

fn is_safe_extra_command_arg(arg: &str) -> bool {
    if arg
        .chars()
        .any(|ch| ch.is_control() || SHELL_STRUCTURE.contains(&ch))
    {
        return false;
    }
    if arg.contains("..") {
        return false;
    }
    if arg.starts_with('-') {
        return EXTRA_COMMAND_ALLOWED_OPTIONS.contains(&arg);
    }
    if arg.starts_with('/') || arg.starts_with('\\') {
        return false;
    }
    if arg.len() >= 2 && arg.as_bytes()[1] == b':' {
        return false;
    }
    true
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
