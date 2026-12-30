use std::{
    collections::BTreeMap,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use loom_core::{AgentSessionId, ErrorCode, LoomError, Result, Timestamp, ToolCallId};
pub use loom_model::{
    ANTIGRAVITY_PROVIDER_ID, CLAUDE_CODE_PROVIDER_ID, CredentialRef, CredentialReference,
    DECIDER_DISPLAY_NAME, DECIDER_PROVIDER_ID, DEEPSEEK_API_ENDPOINT, DEEPSEEK_DEFAULT_MODEL,
    DEEPSEEK_MAX_OUTPUT_TOKENS, DEEPSEEK_PROVIDER_ID, DeciderSource, GITHUB_COPILOT_API_ENDPOINT,
    GITHUB_COPILOT_CREDENTIAL_REF, GITHUB_COPILOT_DEFAULT_MODEL, GITHUB_COPILOT_PROVIDER_ID,
    GITHUB_REPOSITORY_CREDENTIAL_REF, ModelProvider, OPENAI_API_ENDPOINT,
    OPENAI_COMPATIBLE_CREDENTIAL_REF, OPENAI_COMPATIBLE_PROVIDER_ID, OPENAI_DEFAULT_MODEL,
    OPENAI_PROVIDER_ID, OPENCODE_DECIDER_ENDPOINT, OPENCODE_DECIDER_MODEL, ProviderConfig,
    ProviderDescriptor, ProviderHealth, ProviderHealthState, ProviderKind, ProviderSummary,
    ProviderUsageKey, ProviderUsageRecord, ProviderUsageSummary, TYPESAFE_DECIDER_ENDPOINT,
    TYPESAFE_DECIDER_MODEL, UnavailableProvider, UsageLedger, UsageLimits, declared_context_window,
    deterministic_descriptor, estimate_tokens, github_copilot_descriptor,
};
use loom_model::{
    CancellationToken, DecisionProvider, FinishReason, MessageRole, ModelCapabilities,
    ModelDescriptor, ModelId, ModelMessage, ModelRequest, ModelStreamEvent, ModelStreamSink,
    ProviderId, StreamFlow, TokenUsage, ToolCall,
};
use serde::Deserialize;

mod antigravity;
mod claude_code;
mod credential;
mod decider;
mod deterministic;
mod errors;
mod github;
mod http;
mod openai;
mod registry;
mod response;
mod retry;
mod tool_arguments;

/// Optional environment variable overriding the per-provider cap on warm
/// harness subprocesses (`agy acp`, `claude`) retained between turns.
pub const MAX_KEPT_HARNESS_PROCESSES_ENV: &str = "LOOM_MAX_KEPT_HARNESS_PROCESSES";

pub(crate) fn parse_max_kept_harness_processes(raw: &str, default: usize) -> usize {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value >= 1)
        .map(|value| value.min(32))
        .unwrap_or(default)
}

pub(crate) fn max_kept_harness_processes(default: usize) -> usize {
    std::env::var(MAX_KEPT_HARNESS_PROCESSES_ENV)
        .ok()
        .map(|raw| parse_max_kept_harness_processes(&raw, default))
        .unwrap_or(default)
}

pub(crate) fn path_matches_session_id(path: &Path, session_id_text: &str) -> bool {
    path.components()
        .any(|component| component.as_os_str() == session_id_text)
}

/// Evicts idle or expired Claude Code and Antigravity subprocesses from the
/// process-wide harness pools. Passing `Duration::ZERO` reclaims every
/// non-pending idle subprocess immediately (used under host memory pressure).
pub fn evict_idle_harness_processes(min_idle: Duration) -> usize {
    claude_code::live::evict_idle(min_idle) + antigravity::live::evict_idle(min_idle)
}

/// Terminates any kept Claude Code or Antigravity subprocess associated with
/// `session_id` (called when a session is archived or deleted).
pub fn evict_harness_processes_for_session(session_id: AgentSessionId) -> usize {
    claude_code::live::evict_for_session(session_id)
        + antigravity::live::evict_for_session(session_id)
}

/// Terminates and drains every kept Claude Code and Antigravity subprocess in
/// the process-wide harness pools. Call during worker process exit.
pub fn shutdown_live_harness_pools() {
    claude_code::live::shutdown_all();
    antigravity::live::shutdown_all();
}

pub use antigravity::AntigravityProvider;
pub use claude_code::ClaudeCodeProvider;
pub use credential::*;
pub use decider::*;
pub use deterministic::*;
pub use errors::*;
pub use github::*;
pub use http::*;
pub use openai::*;
pub use registry::*;
pub use response::*;
pub use retry::*;
pub use tool_arguments::*;

const GITHUB_OAUTH_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
/// The Copilot login only performs Copilot model calls, so it asks for no
/// scope that would let the resulting credential write to a repository.
const GITHUB_COPILOT_OAUTH_SCOPE: &str = "read:user repo";
/// The GitHub CLI OAuth app's public client id. A device flow against it
/// yields a repository-scoped user token for clone, push, and pull requests,
/// unlike the Copilot app token, which is limited to Copilot model access.
///
/// It is also the default client id of a worker's GitHub sign-in, which asks
/// only for `read:user`, so a deployment without its own OAuth app works.
pub const GITHUB_REPOSITORY_OAUTH_CLIENT_ID: &str = "178c6fc778ccc68e1d6a";
/// `workflow` is a separate grant from `repo`: GitHub refuses to create or
/// update anything under `.github/workflows/` unless the pushed credential
/// carries it, so a credential without it can push every other file in a
/// change and still be rejected wholesale for the workflow file. Requesting it
/// here is what makes a CI change pushable; an already stored credential has to
/// be renewed by repeating the device login.
const GITHUB_REPOSITORY_OAUTH_SCOPE: &str = "read:user repo workflow";
const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// The only scope an identity sign-in asks for: enough to read the numeric
/// account id and login, and nothing that could touch a repository.
pub const GITHUB_IDENTITY_OAUTH_SCOPE: &str = "read:user";
const GITHUB_COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";
const GITHUB_COPILOT_EDITOR_VERSION: &str = "vscode/1.96.2";
const GITHUB_COPILOT_PLUGIN_VERSION: &str = "copilot-chat/0.26.7";
const GITHUB_COPILOT_USER_AGENT: &str = "GitHubCopilotChat/0.26.7";
const GITHUB_API_VERSION: &str = "2025-04-01";
/// Total deadline for a short, buffered provider request (health checks, token
/// exchanges, model discovery). Never applied to a streamed completion: a long
/// reply can legitimately stream for many minutes.
const PROVIDER_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long opening a TCP/TLS connection to a provider may take.
const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn internal_lock_error(resource: &str) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("{resource} lock was poisoned"),
        true,
    )
}

#[cfg(test)]
mod tests;
