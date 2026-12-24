use super::*;

/// Opens a URL in a new tab/window. Natively this shells out to the OS's
/// "open" handler; in the browser it's just `window.open`.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn open_external_url(url: &str) -> Result<(), std::io::Error> {
    open::that(url)
}

#[cfg(target_family = "wasm")]
pub(crate) fn open_external_url(url: &str) -> Result<(), std::io::Error> {
    let opened = web_sys::window().and_then(|window| window.open_with_url(url).ok().flatten());
    if opened.is_some() {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "the browser blocked opening a new tab",
        ))
    }
}

/// The canonical repository URL. Every other project link is derived from it
/// so a moved repository only needs one edit.
pub(crate) const LOOM_REPOSITORY_URL: &str = "https://github.com/bearmuckle/loom";

/// One external link row in the About pane. The absolute URL is derived from
/// [`LOOM_REPOSITORY_URL`] plus a relative `path`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AboutLink {
    /// Stable test-support id for the row's "Open" control.
    pub(crate) id: &'static str,
    /// The visible label.
    pub(crate) label: &'static str,
    /// Repository-relative path, empty for the repository root.
    path: &'static str,
}

impl AboutLink {
    /// The absolute URL, derived from [`LOOM_REPOSITORY_URL`].
    pub(crate) fn url(&self) -> String {
        format!("{LOOM_REPOSITORY_URL}{}", self.path)
    }
}

/// The external links shown in the About pane, in display order.
pub(crate) fn about_links() -> [AboutLink; 4] {
    [
        AboutLink {
            id: "about-link-docs",
            label: "Documentation",
            path: "/tree/main/docs",
        },
        AboutLink {
            id: "about-link-source",
            label: "Source",
            path: "",
        },
        AboutLink {
            id: "about-link-releases",
            label: "Releases",
            path: "/releases",
        },
        AboutLink {
            id: "about-link-security",
            label: "Report a security issue",
            path: "/security/advisories/new",
        },
    ]
}

/// Where the client routes requests, derived from the same state the rest of
/// the view uses so the About subtitle never asserts "local" for a remote or
/// demo backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AboutBackend {
    /// Native in-process backend, no network endpoint.
    Local,
    /// Deterministic demo provider.
    Demo,
    /// Native `--remote` WebSocket backend.
    Remote,
    /// Browser client, which always talks to a remote worker.
    Browser,
}

pub(crate) fn about_backend(demo: bool, browser: bool, endpoint: Option<&str>) -> AboutBackend {
    if demo {
        AboutBackend::Demo
    } else if browser {
        AboutBackend::Browser
    } else if endpoint.is_some() {
        AboutBackend::Remote
    } else {
        AboutBackend::Local
    }
}

/// The one-line About subtitle describing where requests are routed.
pub(crate) fn about_backend_label(demo: bool, browser: bool, endpoint: Option<&str>) -> String {
    let target = || {
        endpoint
            .map(endpoint_label)
            .unwrap_or_else(|| "not connected".to_owned())
    };
    match about_backend(demo, browser, endpoint) {
        AboutBackend::Local => "Local · in-process backend".to_owned(),
        AboutBackend::Demo => "Demo · deterministic provider".to_owned(),
        AboutBackend::Remote => format!("Remote · {}", target()),
        AboutBackend::Browser => format!("Browser · {}", target()),
    }
}

/// The endpoint's host and port with the scheme, any userinfo, the path, the
/// query, and the fragment stripped, so credentials or tokens are never shown.
pub(crate) fn endpoint_host(url: &str) -> String {
    let trimmed = url.trim();
    let authority = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        return trimmed.to_owned();
    }
    host.to_owned()
}

/// The endpoint's scheme, host, and port, with userinfo, path, and query
/// removed. This is the form shown in the About subtitle.
pub(crate) fn endpoint_label(url: &str) -> String {
    let trimmed = url.trim();
    let host = endpoint_host(trimmed);
    match trimmed.split_once("://") {
        Some((scheme, _)) if !scheme.is_empty() && !host.is_empty() => {
            format!("{scheme}://{host}")
        }
        _ => host,
    }
}

/// The revision stamped by `build.rs`, or the literal `unknown` when none was
/// available at build time.
pub(crate) fn about_git_revision() -> &'static str {
    option_env!("LOOM_GIT_REVISION").unwrap_or("unknown")
}

/// The release version stamped by `build.rs`, or the crate version when the
/// build did not stamp one. Releases are tagged `v0.8.x` while the workspace
/// version is `0.1.0`, so the stamped value is what a released binary reports.
pub(crate) fn about_build_version() -> &'static str {
    option_env!("LOOM_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The Version row: the crate version, plus the revision when one was stamped.
pub(crate) fn about_version_label(version: &str, revision: &str) -> String {
    let revision = revision.trim();
    if revision.is_empty() || revision == "unknown" {
        version.to_owned()
    } else {
        format!("{version} · {revision}")
    }
}

/// The Platform row: the target OS and architecture, plus the runtime kind.
pub(crate) fn about_platform_label(os: &str, arch: &str, browser: bool) -> String {
    let runtime = if browser { "browser" } else { "native" };
    format!("{os} {arch} · {runtime}")
}

/// The rendered Protocol row: the client and server versions, plus whether
/// they differ.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AboutProtocol {
    pub(crate) text: String,
    pub(crate) mismatch: bool,
}

/// Formats the client and (optionally negotiated) server protocol versions.
pub(crate) fn about_protocol(
    client: ProtocolVersion,
    server: Option<ProtocolVersion>,
) -> AboutProtocol {
    match server {
        Some(server) => AboutProtocol {
            text: format!(
                "client {}.{} · server {}.{}",
                client.major, client.minor, server.major, server.minor
            ),
            mismatch: server != client,
        },
        None => AboutProtocol {
            text: format!("client {}.{} · server unknown", client.major, client.minor),
            mismatch: false,
        },
    }
}

pub(crate) fn format_duration(elapsed_ms: u64) -> String {
    if elapsed_ms < 1_000 {
        format!("{elapsed_ms}ms")
    } else if elapsed_ms < 60_000 {
        format!("{:.1}s", elapsed_ms as f64 / 1_000.0)
    } else {
        format!(
            "{}m {}s",
            elapsed_ms / 60_000,
            (elapsed_ms % 60_000) / 1_000
        )
    }
}

pub(crate) fn run_state_label(state: Option<AgentRunState>) -> &'static str {
    match state {
        None => "Ready",
        Some(AgentRunState::Planning) => "Planning",
        Some(AgentRunState::Executing) => "Working",
        Some(AgentRunState::AwaitingApproval) => "Needs approval",
        Some(AgentRunState::Paused) => "Paused",
        Some(AgentRunState::NeedsInput) => "Needs your input",
        Some(AgentRunState::Evaluating) => "Reviewing",
        Some(AgentRunState::Completed) => "Complete",
        Some(AgentRunState::Failed) => "Something went wrong",
        Some(AgentRunState::Cancelled) => "Cancelled",
    }
}

/// The longest failure reason shown in the run status row. The row is one line,
/// so a longer reason is cut off instead of wrapping it.
pub(crate) const MAX_RUN_FAILURE_REASON_CHARS: usize = 200;

/// Appended to a failure reason that was cut off at
/// [`MAX_RUN_FAILURE_REASON_CHARS`].
const RUN_FAILURE_REASON_ELLIPSIS: char = '…';

/// The reason a failed run recorded, as the status row can show it.
///
/// Returns `None` when the summary is absent, is not a failure summary, or has
/// no reason after the prefix. The reason is collapsed onto a single line and
/// bounded, because it shares a line with the run state label.
pub(crate) fn run_failure_reason(summary: Option<&str>) -> Option<String> {
    let reason = summary?.strip_prefix(loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX)?;
    let normalized = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    let mut reason = normalized
        .chars()
        .take(MAX_RUN_FAILURE_REASON_CHARS)
        .collect::<String>();
    if normalized.chars().count() > MAX_RUN_FAILURE_REASON_CHARS {
        reason.push(RUN_FAILURE_REASON_ELLIPSIS);
    }
    Some(reason)
}

/// Appended to an approval-settings status text when the backend reports that
/// the change only reaches the next run while a run is executing.
const APPROVAL_POLICY_NEXT_RUN_NOTE: &str =
    " · the change applies from the next run; the running run keeps the policy it started with";

/// The status text a session approval-settings change reports.
///
/// The backend decides which steps a change reaches and reports it as
/// `applies_from`: a run evaluates the approval policy it pinned when it was
/// created, so a change made while a run executes is stored for the session and
/// reaches the next run. The note therefore comes from the reported scope rather
/// than from local state; `run_is_active` only decides whether a note is needed
/// at all, so a change with no run executing keeps the plain wording.
pub(crate) fn approval_policy_status_text(
    base: &str,
    applies_from: loom_protocol::ApprovalPolicyApplyScope,
    run_is_active: bool,
) -> String {
    if run_is_active && applies_from == loom_protocol::ApprovalPolicyApplyScope::NextRun {
        format!("{base}{APPROVAL_POLICY_NEXT_RUN_NOTE}")
    } else {
        base.to_owned()
    }
}

pub(crate) fn change_kind_label(kind: loom_protocol::WorkspaceChangeKind) -> &'static str {
    match kind {
        loom_protocol::WorkspaceChangeKind::Created => "New",
        loom_protocol::WorkspaceChangeKind::Deleted => "Removed",
        loom_protocol::WorkspaceChangeKind::Modified => "Updated",
    }
}

pub(crate) fn belongs_to_repository(path: &str, repositories: &[SessionRepository]) -> bool {
    repositories.iter().any(|repository| {
        path == repository.path || path.starts_with(&format!("{}/", repository.path))
    })
}

/// A readable, filesystem-safe mount path for an attached source, so workspace
/// listings show `sources/my-repo/...` instead of an opaque id. A numeric
/// suffix is added when the name is already mounted.
pub(crate) fn source_mount_path(prefix: &str, source: &str, existing: &[String]) -> String {
    let name = source
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(".git");
    let mut slug = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(['-', '.'])
        .to_ascii_lowercase();
    if slug.is_empty() {
        slug = "source".to_owned();
    }
    let base = format!("{prefix}/{slug}");
    if !existing.iter().any(|path| path == &base) {
        return base;
    }
    let mut counter = 2;
    loop {
        let candidate = format!("{base}-{counter}");
        if !existing.iter().any(|path| path == &candidate) {
            return candidate;
        }
        counter += 1;
    }
}
