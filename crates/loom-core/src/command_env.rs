//! Deterministic `PATH` for the processes Loom spawns for an agent.
//!
//! A session's shell can have `git` installed at `/usr/bin/git` while its
//! `PATH` omits `/usr/bin`. `git --version` then fails with "No such file or
//! directory", which is indistinguishable from git being absent, and an agent
//! told that git does not exist may refuse to commit. Every command Loom spawns
//! for an agent therefore runs with a `PATH` that covers the documented system
//! directories, without discarding the entries the caller did provide.

use std::ffi::{OsStr, OsString};

/// The directories the baseline `PATH` provides, in search order.
#[cfg(unix)]
pub const BASELINE_PATH_DIRECTORIES: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

/// The `PATH` a child of this process must run with, or `None` when the
/// inherited value can be passed through unchanged.
///
/// The inherited value is kept only when it already covers every baseline
/// directory. Otherwise the baseline directories come first, in their
/// documented order, followed by the inherited entries that are not themselves
/// baseline directories, so a caller that relies on its own entries still finds
/// them and a missing baseline directory can no longer hide an installed
/// program.
pub fn child_path() -> Option<OsString> {
    let inherited = std::env::var_os("PATH");
    let path = baseline_path(inherited.as_deref());
    let effective = path.as_deref().or(inherited.as_deref());
    log::debug!(
        "spawning with PATH {}",
        effective.unwrap_or(OsStr::new("")).to_string_lossy()
    );
    path
}

/// [`child_path`] for an explicit inherited value, without reading the
/// environment or logging, so callers and tests can reason about it directly.
///
/// Only unix has a documented baseline; other platforms always keep the
/// inherited value and return `None`.
#[cfg(unix)]
pub fn baseline_path(inherited: Option<&OsStr>) -> Option<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let inherited = inherited.map(OsStrExt::as_bytes).unwrap_or_default();
    let mut covered = [false; BASELINE_PATH_DIRECTORIES.len()];
    let mut kept: Vec<&[u8]> = Vec::new();
    for entry in inherited.split(|byte| *byte == b':') {
        // An empty or blank entry names no directory; `PATH` commonly ends with
        // one or holds a whitespace placeholder.
        if entry.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match BASELINE_PATH_DIRECTORIES
            .iter()
            .position(|directory| directory.as_bytes() == entry)
        {
            Some(index) => covered[index] = true,
            None => kept.push(entry),
        }
    }
    if covered.iter().all(|covered| *covered) {
        return None;
    }
    let mut path = Vec::new();
    for directory in BASELINE_PATH_DIRECTORIES {
        if !path.is_empty() {
            path.push(b':');
        }
        path.extend_from_slice(directory.as_bytes());
    }
    for entry in kept {
        path.push(b':');
        path.extend_from_slice(entry);
    }
    Some(OsString::from_vec(path))
}

/// Non-unix platforms have no documented baseline, so the inherited `PATH` is
/// always passed through.
#[cfg(not(unix))]
pub fn baseline_path(_inherited: Option<&OsStr>) -> Option<OsString> {
    None
}

/// Linux `oom_score_adj` applied to spawned agent harnesses (`agy`, `claude`) so
/// the kernel OOM killer targets runaway harness or tool subtrees before
/// terminating `loom-server`.
#[cfg(not(target_family = "wasm"))]
pub const HARNESS_OOM_SCORE_ADJ: i16 = 500;

/// Linux `oom_score_adj` applied to spawned shell commands, background tasks,
/// and rebase checks so memory spikes in builds or tests are reaped before
/// both `loom-server` and agent harnesses.
#[cfg(not(target_family = "wasm"))]
pub const CHILD_TOOL_OOM_SCORE_ADJ: i16 = 700;

/// Optional environment variable specifying a per-command physical RAM ceiling
/// (for example `3G`, `2048M`, or `off`) enforced via `systemd-run --user --scope`
/// on Linux hosts with a user systemd instance.
#[cfg(not(target_family = "wasm"))]
pub const TOOL_MEMORY_MAX_ENV: &str = "LOOM_TOOL_MEMORY_MAX";

/// Parses a human-readable byte ceiling (`512M`, `3G`, `2048MiB`, or raw bytes).
/// Returns `None` for empty values, `0`, `off`, `none`, or malformed input.
#[cfg(not(target_family = "wasm"))]
pub fn parse_memory_limit_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("unlimited")
    {
        return None;
    }
    let split = trimmed
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let number = trimmed[..split].parse::<u64>().ok()?;
    if number == 0 {
        return None;
    }
    let suffix = trimmed[split..].trim().to_ascii_lowercase();
    let multiplier: u64 = match suffix.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

/// Reads the configured per-command memory ceiling from [`TOOL_MEMORY_MAX_ENV`].
#[cfg(not(target_family = "wasm"))]
pub fn tool_memory_limit_bytes() -> Option<u64> {
    let raw = std::env::var(TOOL_MEMORY_MAX_ENV).ok()?;
    parse_memory_limit_bytes(&raw)
}

#[cfg(target_os = "linux")]
fn user_systemd_run_available() -> bool {
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let has_systemd_run = Command::new("systemd-run")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !has_systemd_run {
            return false;
        }
        Command::new("systemctl")
            .args(["--user", "show-environment"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// Builds a `std::process::Command` for a tool subprocess, wrapping it in a
/// transient user systemd cgroup scope with `MemoryMax` when a byte limit is
/// configured and `systemd-run --user` is available on Linux.
#[cfg(not(target_family = "wasm"))]
pub fn build_tool_command(
    program: &str,
    args: &[String],
    memory_limit_bytes: Option<u64>,
) -> std::process::Command {
    #[cfg(target_os = "linux")]
    if let Some(limit) = memory_limit_bytes
        && user_systemd_run_available()
    {
        let mut command = std::process::Command::new("systemd-run");
        command
            .args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "-p",
                &format!("MemoryMax={limit}"),
                "--",
                program,
            ])
            .args(args);
        return command;
    }
    let _ = memory_limit_bytes;
    let mut command = std::process::Command::new(program);
    command.args(args);
    command
}

/// Formats a clamped non-negative Linux `oom_score_adj` (`0..=1000`) into a
/// stack buffer with no heap allocation so it is safe to call inside `pre_exec`.
#[cfg(any(target_os = "linux", test))]
#[cfg(not(target_family = "wasm"))]
fn format_oom_score_adj(score_adj: i16, buf: &mut [u8; 8]) -> usize {
    let mut value = score_adj.clamp(0, 1000) as u16;
    if value == 0 {
        buf[0] = b'0';
        return 1;
    }
    let mut digits = [0u8; 4];
    let mut len = 0;
    while value > 0 {
        digits[len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
    }
    for i in 0..len {
        buf[i] = digits[len - 1 - i];
    }
    len
}

/// Raises the current process's Linux `oom_score_adj` to `score_adj`
/// (`0..=1000`) using only async-signal-safe syscalls.
///
/// Raising `oom_score_adj` requires no elevated privileges on Linux; failures
/// (for example if the inherited score is already higher for an unprivileged
/// user, or `/proc` is unavailable) are ignored so spawning never fails.
#[cfg(target_os = "linux")]
pub fn apply_current_oom_score_adj(score_adj: i16) {
    let mut buf = [0u8; 8];
    let len = format_oom_score_adj(score_adj, &mut buf);
    // SAFETY: `open`, `write`, and `close` are async-signal-safe and operate
    // only on static / stack buffers.
    unsafe {
        let fd = libc::open(
            c"/proc/self/oom_score_adj".as_ptr(),
            libc::O_WRONLY | libc::O_CLOEXEC,
        );
        if fd >= 0 {
            let _ = libc::write(fd, buf.as_ptr().cast(), len);
            let _ = libc::close(fd);
        }
    }
}

/// No-op on non-Linux platforms.
#[cfg(all(not(target_os = "linux"), not(target_family = "wasm")))]
pub fn apply_current_oom_score_adj(_score_adj: i16) {}

/// Configures `command` so the spawned child tree is preferred over
/// `loom-server` by the Linux OOM killer.
#[cfg(target_os = "linux")]
pub fn prefer_child_oom_kill(command: &mut std::process::Command, score_adj: i16) {
    use std::os::unix::process::CommandExt;

    // SAFETY: `apply_current_oom_score_adj` uses only async-signal-safe
    // syscalls (`open`, `write`, `close`) with no heap allocation.
    unsafe {
        command.pre_exec(move || {
            apply_current_oom_score_adj(score_adj);
            Ok(())
        });
    }
}

/// No-op on non-Linux platforms.
#[cfg(all(not(target_os = "linux"), not(target_family = "wasm")))]
pub fn prefer_child_oom_kill(_command: &mut std::process::Command, _score_adj: i16) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(inherited: &str) -> Option<String> {
        baseline_path(Some(OsStr::new(inherited))).map(|path| path.to_string_lossy().into_owned())
    }

    #[cfg(unix)]
    #[test]
    fn an_unset_or_empty_path_is_replaced_by_the_baseline() {
        assert_eq!(
            baseline_path(None),
            Some(OsString::from("/usr/local/bin:/usr/bin:/bin"))
        );
        assert_eq!(path(""), Some("/usr/local/bin:/usr/bin:/bin".to_owned()));
        assert_eq!(path("   "), Some("/usr/local/bin:/usr/bin:/bin".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_without_the_system_directories_keeps_its_own_entries_after_the_baseline() {
        // The reported failure: `PATH` has the tool's own directories but not
        // the system ones, so an installed `git` looks absent.
        assert_eq!(
            path("/root/.cargo/bin"),
            Some("/usr/local/bin:/usr/bin:/bin:/root/.cargo/bin".to_owned())
        );
        // Baseline entries the caller already provided are not duplicated.
        assert_eq!(
            path("/usr/bin:/opt/tools"),
            Some("/usr/local/bin:/usr/bin:/bin:/opt/tools".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_usable_path_is_left_alone() {
        assert_eq!(
            path("/usr/local/bin:/usr/bin:/bin"),
            None,
            "a PATH that already covers the baseline must not be rewritten"
        );
        assert_eq!(
            path("/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/snap/bin"),
            None
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn other_platforms_keep_the_inherited_path() {
        assert_eq!(path("/usr/bin"), None);
    }

    #[test]
    fn child_path_matches_the_environment_it_reads() {
        let expected = baseline_path(std::env::var_os("PATH").as_deref());
        assert_eq!(child_path(), expected);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn oom_score_adj_formatting_clamps_to_valid_positive_range() {
        let fmt = |score: i16| {
            let mut buf = [0u8; 8];
            let len = format_oom_score_adj(score, &mut buf);
            std::str::from_utf8(&buf[..len]).unwrap().to_owned()
        };
        assert_eq!(fmt(-500), "0");
        assert_eq!(fmt(0), "0");
        assert_eq!(fmt(500), "500");
        assert_eq!(fmt(700), "700");
        assert_eq!(fmt(1000), "1000");
        assert_eq!(fmt(2500), "1000");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prefer_child_oom_kill_raises_child_score_without_changing_parent() {
        let parent_before = std::fs::read_to_string("/proc/self/oom_score_adj")
            .unwrap()
            .trim()
            .parse::<i16>()
            .unwrap();
        let mut command = std::process::Command::new("/bin/cat");
        command.arg("/proc/self/oom_score_adj");
        prefer_child_oom_kill(&mut command, CHILD_TOOL_OOM_SCORE_ADJ);
        let output = command.output().expect("child command runs");
        assert!(output.status.success());
        let child_score = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<i16>()
            .unwrap();
        assert!(
            child_score >= CHILD_TOOL_OOM_SCORE_ADJ.max(parent_before),
            "expected child oom_score_adj >= {}, got {child_score}",
            CHILD_TOOL_OOM_SCORE_ADJ.max(parent_before)
        );
        let parent_after = std::fs::read_to_string("/proc/self/oom_score_adj")
            .unwrap()
            .trim()
            .parse::<i16>()
            .unwrap();
        assert_eq!(parent_before, parent_after);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn memory_limit_parser_handles_units_and_disabling_values() {
        assert_eq!(parse_memory_limit_bytes(""), None);
        assert_eq!(parse_memory_limit_bytes("0"), None);
        assert_eq!(parse_memory_limit_bytes("off"), None);
        assert_eq!(parse_memory_limit_bytes("NONE"), None);
        assert_eq!(parse_memory_limit_bytes("bad"), None);
        assert_eq!(parse_memory_limit_bytes("1024"), Some(1024));
        assert_eq!(parse_memory_limit_bytes("512K"), Some(512 * 1024));
        assert_eq!(parse_memory_limit_bytes("256m"), Some(256 * 1024 * 1024));
        assert_eq!(
            parse_memory_limit_bytes("3GiB"),
            Some(3 * 1024 * 1024 * 1024)
        );
    }
}
