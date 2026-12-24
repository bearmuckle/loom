//! The Antigravity `agy` CLI as a model provider, driven over ACP.
//!
//! Like Claude Code, Antigravity is an agent, not a model: it keeps its own
//! conversation and runs its own tools, so one [`ModelProvider::stream`] call
//! plays one whole `agy` turn. Its text streams out as the assistant message and
//! what it does on the way streams as reasoning.
//!
//! `agy acp` runs in the session's working directory, signed in as the account
//! that runs the worker. Nothing here reads that sign-in.
//!
//! The process outlives the turn: it waits in a per-session pool for the next
//! run, so its conversation, and any command it left running, are kept. A tool
//! `agy` wants approved ends the turn with a [`CLAUDE_CODE_PERMISSION_TOOL`]
//! call, which Loom's policy and approval prompt judge like a Claude Code one.
//! The request stays open in the kept process and the next run answers it there.
//! When the process is gone, as after a worker restart, the next turn loads the
//! `agy` conversation the parked call recorded and tells it the decision; a
//! decision lives in the transcript.

pub(crate) mod live;

use std::{
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
};

use loom_core::{
    ANTIGRAVITY_AUTH_GEMINI_API_KEY, ANTIGRAVITY_AUTH_OAUTH_PERSONAL, AcpModelCatalogEntry,
    ActionKind, ApprovalPolicy, McpHttpServerConfig, PolicyDecision,
};
use loom_harness::acp::{
    AcpClient, AcpCommandSpec, AcpEvent, AcpInitializeResult, AcpNext, AcpOptions,
    AcpPermissionOutcome, AcpPermissionRequest, AcpPlanEntry, AcpSessionInfo, AcpUsageUpdate,
    discover_antigravity_command,
};
use loom_model::{
    ANTIGRAVITY_DEFAULT_MODEL, AgentPlan, AgentPlanStep, CLAUDE_CODE_PERMISSION_TOOL,
    UsageLimitWindow, UsageLimits, antigravity_descriptor,
};

use super::claude_code::{
    INTERRUPT_GRACE, POLL, ReplyText, approved_inputs, call_label, decided_at, emit, pending,
    pending_prompt, recap_line, shorten, unseen_at,
};
use super::*;

/// The prefix of an Antigravity model id, before the `agy` model id.
const MODEL_PREFIX: &str = "antigravity:";
/// How long `agy` gets to answer a setup request such as `initialize`.
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `agy models` gets to print the available model catalog.
const MODELS_CLI_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `agy usage` gets to report account quota windows.
const USAGE_CLI_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum interval between routine `agy usage` polls per binary (bypassed on
/// rate-limit errors).
const USAGE_POLL_COOLDOWN: Duration = Duration::from_secs(60);
/// Environment variable selecting an explicit ACP auth method (`oauth-personal`
/// or `gemini-api-key`).
const AUTH_METHOD_ENV: &str = "LOOM_ANTIGRAVITY_AUTH_METHOD";
/// The permission call argument that keeps `agy`'s conversation id.
const ACP_SESSION_ARGUMENT: &str = "acp_session";
/// What an `agy` conversation id is prefixed with in
/// [`ModelMessage::provider_session`], so another harness never resumes it.
const SESSION_TAG: &str = "antigravity:";

pub struct AntigravityProvider {
    descriptor: ModelDescriptor,
    binary: PathBuf,
    cwd: Option<PathBuf>,
    /// Where this session's build output belongs, when the instance keeps one.
    build_cache: Option<PathBuf>,
    /// Extra host directories attached to the session, passed via `--add-dir`.
    additional_dirs: Vec<PathBuf>,
    /// Approval policy pinned to the run, so allowed or denied ACP permission
    /// prompts can be answered in place without terminating the turn.
    approval_policy: Option<ApprovalPolicy>,
    /// Worker-hosted loopback HTTP MCP servers attached to this session (for
    /// example Loom's session-scoped project sub-agent tools).
    mcp_servers: Vec<McpHttpServerConfig>,
    /// `agy`'s own id for the conversation, so later turns continue it.
    acp_session: Option<String>,
    /// How many messages of the request `agy` has already seen, counting the
    /// reply it gave.
    delivered: usize,
}

/// What a turn first tells the process.
enum Opening {
    /// A new user turn.
    Prompt(String),
    /// The answer to the permission request the kept process waits on.
    Answer(serde_json::Value, AcpPermissionOutcome, bool),
}

impl AntigravityProvider {
    pub fn new(descriptor: ModelDescriptor, binary: impl Into<PathBuf>) -> Self {
        Self {
            descriptor,
            binary: binary.into(),
            cwd: None,
            build_cache: None,
            additional_dirs: Vec::new(),
            approval_policy: None,
            mcp_servers: Vec::new(),
            acp_session: None,
            delivered: 0,
        }
    }

    pub fn with_workspace(mut self, root: impl Into<PathBuf>) -> Self {
        self.cwd = Some(root.into());
        self
    }

    /// The `agy` model id, or `None` to leave the choice to `agy`.
    fn model(&self) -> Option<String> {
        model_of(self.descriptor.id.as_str())
    }

    /// The prompt for the next turn.
    ///
    /// A continued conversation needs only what `agy` has not seen. A fresh one
    /// carries what came before as a labelled recap, because Loom's journal, not
    /// `agy`'s memory, is the record of the session.
    fn next_prompt(&mut self, request: &ModelRequest) -> String {
        let messages = &request.messages;
        if messages.len() < self.delivered {
            self.acp_session = None;
        }
        if self.acp_session.is_some() {
            let (notes, unanswered) = pending(messages, self.delivered.min(messages.len()), None);
            if let Some(prompt) = pending_prompt(&notes, &unanswered) {
                return prompt;
            }
            self.acp_session = None;
        }
        let system = messages
            .iter()
            .filter(|message| message.role == MessageRole::System)
            .map(|message| message.content.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let start = messages
            .iter()
            .rposition(|message| message.role == MessageRole::Assistant)
            .map_or(0, |index| index + 1);
        let (notes, unanswered) = pending(messages, start, None);
        let latest = pending_prompt(&notes, &unanswered);
        let recap = messages[..start]
            .iter()
            .filter_map(recap_line)
            .collect::<Vec<_>>()
            .join("\n\n");
        const INTRO: &str = "This conversation has earlier messages, kept here as a transcript.";
        let body = match (recap.is_empty(), latest) {
            (true, None) => String::new(),
            (false, None) => {
                format!("{INTRO} Treat it as history and continue from where it stops.\n\n{recap}")
            }
            (true, Some(latest)) => latest,
            (false, Some(latest)) => format!(
                "{INTRO} Treat it as history and carry on with the latest messages.\n\n{recap}\n\n\
                 {latest}"
            ),
        };
        if system.is_empty() || body.is_empty() {
            body
        } else {
            format!("[Loom session instructions]\n{system}\n\n{body}")
        }
    }

    /// Picks up the `agy` conversation the last reply left behind, recorded
    /// as its [`ModelMessage::provider_session`] or in a parked approval, so a
    /// new process loads it and is told only what came after. A reply from
    /// another provider records none, so `agy` never misses turns it did not
    /// see.
    fn restore_parked_session(&mut self, messages: &[ModelMessage]) {
        let Some(index) = messages
            .iter()
            .rposition(|message| message.role == MessageRole::Assistant)
        else {
            return;
        };
        if let Some(id) = messages[index]
            .provider_session
            .as_deref()
            .and_then(|tagged| tagged.strip_prefix(SESSION_TAG))
            .filter(|id| !id.is_empty())
        {
            self.acp_session = Some(id.to_owned());
            self.delivered = index + 1;
        }
        let parked = messages[index]
            .tool_calls
            .iter()
            .filter(|call| call.name == CLAUDE_CODE_PERMISSION_TOOL)
            .find_map(|call| call.arguments.get(ACP_SESSION_ARGUMENT)?.as_str());
        if let Some(id) = parked {
            self.acp_session = Some(id.to_owned());
            self.delivered = index + 1;
        }
    }

    /// Where this session's kept process waits.
    fn pool_key(&self, cwd: &Path) -> PathBuf {
        self.build_cache
            .clone()
            .unwrap_or_else(|| cwd.to_path_buf())
    }

    /// What a process is started with; a kept process started differently is
    /// not reused. The selected model is deliberately excluded so model
    /// switches happen in place via `session/set_model`. MCP server URLs (never
    /// tokens) are included so adding/removing project tools respawns cleanly.
    fn launch(&self, cwd: &Path) -> String {
        let mcp_urls: Vec<&str> = self
            .mcp_servers
            .iter()
            .map(|server| server.url.as_str())
            .collect();
        format!(
            "{}|{}|{:?}|{:?}|{:?}",
            self.binary.display(),
            cwd.display(),
            self.additional_dirs,
            mcp_urls,
            self.build_env()
        )
    }

    /// The environment `agy` runs builds with; see Claude Code's.
    fn build_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("CARGO_INCREMENTAL".to_owned(), "0".to_owned()),
            ("CARGO_PROFILE_DEV_DEBUG".to_owned(), "0".to_owned()),
        ];
        if let Some(dir) = &self.build_cache {
            env.push((
                "CARGO_TARGET_DIR".to_owned(),
                dir.to_string_lossy().into_owned(),
            ));
        }
        env
    }

    fn command(&self) -> AcpCommandSpec {
        let mut spec = resolve_command_spec(&self.binary);
        if spec.supports_agy_profile_flags {
            for dir in &self.additional_dirs {
                spec.args.push("--add-dir".to_owned());
                spec.args.push(dir.to_string_lossy().into_owned());
            }
        }
        spec
    }

    /// Starts `agy acp` and opens its conversation: loading or resuming the
    /// one a parked call or previous reply recorded when `agy` supports it,
    /// else starting a new one.
    fn open(&mut self, cwd: &Path) -> Result<(AcpClient, AcpSessionInfo)> {
        let mut client = AcpClient::spawn(&AcpOptions {
            command: self.command(),
            cwd: cwd.to_path_buf(),
            profile_dir: None,
            env: self.build_env(),
        })?;
        let init = client.initialize(SETUP_TIMEOUT)?;
        let mcp_servers: &[McpHttpServerConfig] = if init.capabilities.mcp_http {
            &self.mcp_servers
        } else {
            if !self.mcp_servers.is_empty() {
                log::warn!(
                    "[antigravity] ACP agent did not advertise mcpCapabilities.http; skipping {} MCP server(s)",
                    self.mcp_servers.len()
                );
            }
            &[]
        };
        let loaded = if let Some(id) = self.acp_session.clone() {
            let mut resumed = None;
            if init.capabilities.load_session {
                match signed_in(&mut client, &init, |client| {
                    client.session_load_with_mcp(&id, cwd, mcp_servers, SETUP_TIMEOUT)
                }) {
                    Ok(info) => resumed = Some(info),
                    Err(error) if error.code == ErrorCode::ProviderAuthentication => {
                        return Err(error);
                    }
                    Err(error) => {
                        log::warn!(
                            "[antigravity] could not load conversation '{id}': {}",
                            error.message
                        );
                    }
                }
            }
            if resumed.is_none() && init.capabilities.resume_session {
                match signed_in(&mut client, &init, |client| {
                    client.session_resume_with_mcp(&id, cwd, mcp_servers, SETUP_TIMEOUT)
                }) {
                    Ok(info) => resumed = Some(info),
                    Err(error) if error.code == ErrorCode::ProviderAuthentication => {
                        return Err(error);
                    }
                    Err(error) => {
                        log::warn!(
                            "[antigravity] could not resume conversation '{id}': {}",
                            error.message
                        );
                    }
                }
            }
            if resumed.is_none()
                && (init.capabilities.load_session || init.capabilities.resume_session)
            {
                log::warn!("[antigravity] continuing conversation '{id}' from a transcript recap");
            }
            resumed
        } else {
            None
        };
        let mut info = match loaded {
            Some(info) => info,
            None => {
                self.acp_session = None;
                signed_in(&mut client, &init, |client| {
                    client.session_new_with_mcp(cwd, mcp_servers, SETUP_TIMEOUT)
                })?
            }
        };
        if let Some(model) = self.model()
            && info.current_model_id.as_deref() != Some(model.as_str())
        {
            client.set_model(
                &info.session_id,
                &model,
                info.model_config_option_id.as_deref(),
                SETUP_TIMEOUT,
            )?;
            info.current_model_id = Some(model);
        }
        Ok((client, info))
    }

    /// Ends the turn with the call that asks the person to approve a request.
    fn ask_for_approval(
        &mut self,
        request: &ModelRequest,
        sink: &mut dyn ModelStreamSink,
        asked: &AcpPermissionRequest,
        session_id: &str,
    ) -> Result<()> {
        let tool = tool_name(asked);
        let arguments = serde_json::json!({
            "tool": tool,
            "input": asked.raw_input,
            "summary": asked.title,
            ACP_SESSION_ARGUMENT: session_id,
        });
        emit(
            sink,
            ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: ToolCallId::new(),
                    name: CLAUDE_CODE_PERMISSION_TOOL.to_owned(),
                    arguments,
                },
            },
        )?;
        emit(
            sink,
            ModelStreamEvent::Completed {
                reason: FinishReason::ToolCall,
            },
        )?;
        self.delivered = request.messages.len() + 1;
        Ok(())
    }

    /// The answer to the request the kept process waits on, and the user
    /// messages to send once its turn ends. A person who wrote instead of
    /// deciding is not taken to have approved.
    fn answer(
        &self,
        waiting: &live::Pending,
        messages: &[ModelMessage],
    ) -> (AcpPermissionOutcome, bool, Vec<String>) {
        let mut decision = None;
        let mut rest = Vec::new();
        for index in self.delivered.min(messages.len())..messages.len() {
            if let Some(decided) = decided_at(messages, index).filter(|decided| {
                decision.is_none() && decided.tool == waiting.tool && decided.input == waiting.input
            }) {
                decision = Some(decided.approved);
            } else if let Some(text) = unseen_at(messages, index, None) {
                rest.push(text);
            }
        }
        let approved = decision == Some(true);
        let option = if approved {
            waiting.allow.clone()
        } else {
            waiting.reject.clone()
        };
        let outcome = option.map_or(AcpPermissionOutcome::Cancelled, |option_id| {
            AcpPermissionOutcome::Selected { option_id }
        });
        (outcome, approved, rest)
    }

    fn keep(&self, key: PathBuf, mut kept: live::Live, request: &ModelRequest) {
        kept.anchor = super::claude_code::live::Anchor::of(&request.messages, self.delivered);
        live::put(key, kept);
    }

    /// Evaluates an ACP permission request against prior transcript approvals
    /// and the run's pinned [`ApprovalPolicy`], returning an immediate in-place
    /// response plus reasoning note when the turn does not need to park for
    /// user confirmation.
    fn decide_permission_in_place(
        &self,
        asked: &AcpPermissionRequest,
        approved: &[(String, serde_json::Value)],
    ) -> Option<(AcpPermissionOutcome, String)> {
        let tool = tool_name(asked);
        if approved
            .iter()
            .any(|(name, input)| *name == tool && *input == asked.raw_input)
        {
            let outcome =
                asked
                    .allow_option_id()
                    .map_or(AcpPermissionOutcome::Cancelled, |option_id| {
                        AcpPermissionOutcome::Selected {
                            option_id: option_id.to_owned(),
                        }
                    });
            return Some((outcome, format!("  ✓ {tool} approved\n")));
        }
        let policy = self.approval_policy.as_ref()?;
        match evaluate_acp_permission(policy, asked) {
            PolicyDecision::Allow => {
                // Only answer in place when `agy` offers a single-action allow
                // option (`allow_once`/`allow`), never `allow_always`, so
                // future policy changes remain enforceable.
                let option_id = asked.allow_option_id()?;
                Some((
                    AcpPermissionOutcome::Selected {
                        option_id: option_id.to_owned(),
                    },
                    format!("  ✓ {tool} auto-approved by policy\n"),
                ))
            }
            PolicyDecision::Deny => {
                let outcome =
                    asked
                        .reject_option_id()
                        .map_or(AcpPermissionOutcome::Cancelled, |option_id| {
                            AcpPermissionOutcome::Selected {
                                option_id: option_id.to_owned(),
                            }
                        });
                Some((outcome, format!("  ✗ {tool} denied by policy\n")))
            }
            PolicyDecision::RequireApproval => None,
        }
    }
}

/// Evaluates an ACP permission request against Loom's [`ApprovalPolicy`].
///
/// Mirrors `loom_tools::claude_code_action_kind`, and additionally routes
/// `"delete"` and clearly destructive shell commands through
/// `ActionKind::Destructive` whenever the operator gated destructive actions.
pub(crate) fn evaluate_acp_permission(
    policy: &ApprovalPolicy,
    asked: &AcpPermissionRequest,
) -> PolicyDecision {
    let tool = tool_name(asked);
    let destructive_gated = policy.destructive != PolicyDecision::Allow;
    let action = if let Some(project_action) = loom_project_mcp_action_kind(&asked.title, &tool) {
        project_action
    } else {
        match tool.as_str() {
            "read" | "search" | "think" => ActionKind::Read,
            "edit" | "move" => ActionKind::Write,
            "delete" => {
                if destructive_gated {
                    ActionKind::Destructive
                } else {
                    ActionKind::Write
                }
            }
            "fetch" => ActionKind::Network,
            _ => {
                if destructive_gated && command_looks_destructive(&asked.raw_input) {
                    ActionKind::Destructive
                } else {
                    ActionKind::Command
                }
            }
        }
    };
    policy.decision(action)
}

/// Classifies Loom's own project MCP tools (exposed through the worker's
/// `loom-project` HTTP MCP bridge) with the exact same [`ActionKind`] tiers
/// that `ProjectAgentTools::action_kind` enforces in native tool-calling runs.
fn loom_project_mcp_action_kind(title: &str, tool: &str) -> Option<ActionKind> {
    let haystacks = [title, tool];
    let has_any = |needles: &[&str]| {
        haystacks
            .iter()
            .any(|text| needles.iter().any(|needle| text.contains(needle)))
    };
    if has_any(&[
        "list_project_children",
        "list_project_message_recipients",
        "wait_for_project_children",
        "review_project_child",
        "read_child_file",
        "send_project_agent_message",
    ]) {
        return Some(ActionKind::Read);
    }
    if has_any(&[
        "delegate_project_task",
        "delegate_project_code_task",
        "control_project_child",
        "integrate_project_child",
    ]) {
        return Some(ActionKind::Write);
    }
    None
}

/// Conservative detector for hard-to-reverse shell commands inside an ACP
/// `execute` permission payload when the operator enabled the destructive gate.
fn command_looks_destructive(raw_input: &serde_json::Value) -> bool {
    let Some(command) = raw_input
        .get("command")
        .or_else(|| raw_input.get("CommandLine"))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let lower = command.to_ascii_lowercase();
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let needles = [
        "rm -",
        "rm ",
        "rmdir ",
        "git push",
        "git reset --hard",
        "git clean -f",
        "git branch -d",
        "git checkout --",
        "drop table",
        "drop database",
        "truncate ",
        "mkfs",
        "dd if=",
    ];
    needles.iter().any(|needle| {
        normalized.starts_with(needle)
            || normalized.contains(&format!("&& {needle}"))
            || normalized.contains(&format!("; {needle}"))
            || normalized.contains(&format!("| {needle}"))
    })
}

/// The `agy` model id in a Loom model id, or `None` for the default.
fn model_of(id: &str) -> Option<String> {
    id.strip_prefix(MODEL_PREFIX)
        .filter(|model| *model != "default")
        .map(str::to_owned)
}

/// The name a permission request is judged and matched under: its ACP kind,
/// such as `execute` or `edit`, or its title when it has none.
fn tool_name(asked: &AcpPermissionRequest) -> String {
    asked.kind.clone().unwrap_or_else(|| asked.title.clone())
}

/// Builds the [`AcpCommandSpec`] for `binary`, supporting plain `agy` paths,
/// `antigravity-acp` binaries, and multi-token `LOOM_ANTIGRAVITY_ACP_COMMAND`
/// overrides while preserving `["acp"]` for plain `agy`.
fn resolve_command_spec(binary: &Path) -> AcpCommandSpec {
    let raw = binary.to_string_lossy();
    let trimmed = raw.trim();
    let is_multi_token = !binary.exists() && trimmed.contains(char::is_whitespace);
    if is_multi_token && let Ok(spec) = discover_antigravity_command(Some(trimmed), None, None) {
        return spec;
    }
    let stem = binary
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default();
    if stem == "antigravity-acp" {
        return AcpCommandSpec {
            program: binary.to_path_buf(),
            args: vec!["--stdio".to_owned()],
            display: "antigravity-acp".to_owned(),
            supports_agy_profile_flags: false,
        };
    }
    AcpCommandSpec {
        program: binary.to_path_buf(),
        args: vec!["acp".to_owned()],
        display: format!("{} acp", binary.display()),
        supports_agy_profile_flags: true,
    }
}

/// Chooses the ACP `authenticate` method: explicit `LOOM_ANTIGRAVITY_AUTH_METHOD`
/// first, then `oauth-personal` when advertised, else `gemini-api-key` when
/// advertised and `GEMINI_API_KEY` is present in the worker environment.
fn choose_auth_method(init: &AcpInitializeResult) -> String {
    if let Ok(explicit) = std::env::var(AUTH_METHOD_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let advertises = |id: &str| init.auth_methods.iter().any(|method| method.id == id);
    if advertises(ANTIGRAVITY_AUTH_OAUTH_PERSONAL) {
        return ANTIGRAVITY_AUTH_OAUTH_PERSONAL.to_owned();
    }
    let has_gemini_key = std::env::var_os("GEMINI_API_KEY").is_some_and(|v| !v.is_empty());
    if has_gemini_key && advertises(ANTIGRAVITY_AUTH_GEMINI_API_KEY) {
        return ANTIGRAVITY_AUTH_GEMINI_API_KEY.to_owned();
    }
    ANTIGRAVITY_AUTH_OAUTH_PERSONAL.to_owned()
}

/// Runs `open`, signing `agy` in first when it says it needs it.
fn signed_in<T>(
    client: &mut AcpClient,
    init: &AcpInitializeResult,
    mut open: impl FnMut(&mut AcpClient) -> Result<T>,
) -> Result<T> {
    match open(client) {
        Err(error) if error.message.contains("Authentication required") => {
            let method = choose_auth_method(init);
            client
                .authenticate(
                    Some(&method),
                    &init.auth_methods,
                    SETUP_TIMEOUT,
                    None,
                    &mut |_| {},
                )
                .map_err(|error| not_signed_in(&error.message))?;
            open(client)
        }
        other => other,
    }
}

fn not_signed_in(detail: &str) -> LoomError {
    LoomError::new(
        ErrorCode::ProviderAuthentication,
        format!(
            "Antigravity is not signed in on this worker. Run `agy acp --login` in a terminal on \
             the worker, then try again. ({detail})"
        ),
        false,
    )
}

/// What a failed `agy` turn is reported as: a used-up plan as a rate limit,
/// a lost sign-in as an authentication error.
fn turn_error(message: &str) -> LoomError {
    let lower = message.to_ascii_lowercase();
    if [
        "quota",
        "rate limit",
        "resource_exhausted",
        "usage limit",
        "429",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return LoomError::new(
            ErrorCode::ProviderRateLimited,
            format!("Antigravity usage limit reached: {message}"),
            false,
        );
    }
    if lower.contains("authentication") || lower.contains("sign in") || lower.contains("log in") {
        return not_signed_in(message);
    }
    LoomError::new(
        ErrorCode::ProviderUnavailable,
        format!("Antigravity failed: {message}"),
        false,
    )
}

/// Running usage totals accumulated across one Antigravity turn.
#[derive(Default)]
struct TurnUsage {
    tokens: TokenUsage,
    context_used: Option<u64>,
    context_size: Option<u64>,
    cost_micros: Option<u64>,
}

/// Adds what one usage report says to the turn's usage. ACP reports running
/// totals, so the larger value wins.
fn add_usage(usage: &mut TokenUsage, update: &AcpUsageUpdate) {
    if let Some(input) = update.input_tokens {
        usage.input_tokens = usage.input_tokens.max(input);
    }
    if let Some(output) = update.output_tokens {
        usage.output_tokens = usage.output_tokens.max(output);
    }
    if let Some(cached) = update.cached_input_tokens {
        usage.cached_input_tokens = usage.cached_input_tokens.max(cached);
    }
}

fn record_usage_update(turn: &mut TurnUsage, update: &AcpUsageUpdate) {
    add_usage(&mut turn.tokens, update);
    if let Some(used) = update.context_used {
        turn.context_used = Some(turn.context_used.map_or(used, |prev| prev.max(used)));
    }
    if let Some(size) = update.context_size
        && size > 0
    {
        turn.context_size = Some(size);
    }
    if let Some(cost_usd) = update.cost_usd
        && cost_usd.is_finite()
        && cost_usd > 0.0
    {
        let micros = (cost_usd * 1_000_000.0).round() as u64;
        turn.cost_micros = Some(turn.cost_micros.map_or(micros, |prev| prev.max(micros)));
    }
}

/// Parses an RFC3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ` or fractional
/// seconds) into Unix epoch seconds.
pub(crate) fn parse_rfc3339_utc_secs(raw: &str) -> Option<u64> {
    let s = raw.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_whole = time.split('.').next()?;
    let mut t = time_whole.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let minute: u64 = t.next()?.parse().ok()?;
    let second: u64 = t.next()?.parse().ok()?;
    if t.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Parses `agy usage` TSV output (`<group>\t<metric>\t<pct>%\t<reset_iso>`)
/// into Loom's [`UsageLimits`]. Keeps every reported quota pool (e.g. Gemini
/// Models and Claude & GPT models) with pool-qualified window names so the user
/// sees all Antigravity pools at once, with the pool governing `selected_model`
/// ordered first and driving the overall warning/rejected status when specified.
pub(crate) fn parse_usage_cli_output(
    stdout: &str,
    selected_model: Option<&str>,
    now_secs: u64,
) -> Option<UsageLimits> {
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Pool {
        Gemini,
        ClaudeGpt,
        Other,
    }
    struct Row {
        pool: Pool,
        window_name: String,
        window_order: u8,
        used_percent: u32,
        resets_at: Option<u64>,
    }
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let group = cols[0].trim();
        let metric = cols[1].trim();
        let pct_str = cols[2].trim().trim_end_matches('%');
        let Ok(pct) = pct_str.parse::<u32>() else {
            continue;
        };
        if group.is_empty() || pct > 100 {
            continue;
        }
        let group_lower = group.to_ascii_lowercase();
        let pool = if group_lower.contains("claude") || group_lower.contains("gpt") {
            Pool::ClaudeGpt
        } else if group_lower.contains("gemini") {
            Pool::Gemini
        } else {
            Pool::Other
        };
        let metric_lower = metric.to_ascii_lowercase();
        let used_percent = if metric_lower.contains("remaining") {
            100u32.saturating_sub(pct)
        } else {
            pct
        };
        let (base_window, window_order) =
            if metric_lower.contains("five hour") || metric_lower.contains("5 hour") {
                ("five_hour".to_owned(), 0u8)
            } else if metric_lower.contains("weekly") || metric_lower.contains("seven day") {
                ("seven_day".to_owned(), 1u8)
            } else {
                (metric_lower.replace(' ', "_"), 2u8)
            };
        let window_name = match pool {
            Pool::Gemini => format!("gemini_{base_window}"),
            Pool::ClaudeGpt => format!("claude_gpt_{base_window}"),
            Pool::Other => base_window,
        };
        let resets_at = cols.get(3).and_then(|ts| parse_rfc3339_utc_secs(ts));
        rows.push(Row {
            pool,
            window_name,
            window_order,
            used_percent,
            resets_at,
        });
    }
    if rows.is_empty() {
        return None;
    }
    let preferred_pool = selected_model.map(|model| {
        let lower = model.to_ascii_lowercase();
        if lower.starts_with("claude") || lower.starts_with("gpt") {
            Pool::ClaudeGpt
        } else {
            Pool::Gemini
        }
    });
    rows.sort_by_key(|row| {
        let pool_order = match (preferred_pool, row.pool) {
            (Some(pref), pool) if pref == pool => 0u8,
            (_, Pool::Gemini) => 1u8,
            (_, Pool::ClaudeGpt) => 2u8,
            (_, Pool::Other) => 3u8,
        };
        (pool_order, row.window_order)
    });
    let has_preferred_rows = preferred_pool.is_some_and(|pref| rows.iter().any(|r| r.pool == pref));
    let mut overall = "allowed";
    let mut windows = Vec::with_capacity(rows.len());
    for row in rows {
        let win_status = if row.used_percent >= 100 {
            "rejected"
        } else if row.used_percent >= 85 {
            "allowed_warning"
        } else {
            "allowed"
        };
        let counts_for_overall = !has_preferred_rows || preferred_pool == Some(row.pool);
        if counts_for_overall {
            if win_status == "rejected" {
                overall = "rejected";
            } else if win_status == "allowed_warning" && overall == "allowed" {
                overall = "allowed_warning";
            }
        }
        windows.push(UsageLimitWindow {
            name: row.window_name,
            used_percent: Some(row.used_percent),
            resets_at: row.resets_at,
            status: Some(win_status.to_owned()),
        });
    }
    Some(UsageLimits {
        status: overall.to_owned(),
        windows,
        using_overage: false,
        reported_at: Some(now_secs),
    })
}

/// Runs a short-lived CLI subcommand (`agy models`, `agy usage`) with a hard
/// timeout, returning `(success, stdout, stderr)`.
fn run_cli_subcommand(
    program: &Path,
    arg: &str,
    timeout: Duration,
) -> Option<(bool, String, String)> {
    let mut child = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().ok()?;
                return Some((
                    status.success(),
                    String::from_utf8_lossy(&output.stdout).into_owned(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn usage_output_cache() -> &'static Mutex<std::collections::HashMap<PathBuf, (Instant, String)>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<PathBuf, (Instant, String)>>> =
        OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// Queries `agy usage` for the account's current quota limits, using a short
/// per-binary cache unless `force` is set.
pub(crate) fn query_usage(binary: &Path, force: bool) -> Option<UsageLimits> {
    query_usage_limits(binary, None, force)
}

fn query_usage_limits(
    binary: &Path,
    selected_model: Option<&str>,
    force: bool,
) -> Option<UsageLimits> {
    let spec = resolve_command_spec(binary);
    if !spec.supports_agy_profile_flags {
        return None;
    }
    let cache = usage_output_cache();
    let now_instant = Instant::now();
    let raw_output = if !force
        && let Ok(guard) = cache.lock()
        && let Some((fetched_at, cached)) = guard.get(&spec.program)
        && now_instant.duration_since(*fetched_at) < USAGE_POLL_COOLDOWN
    {
        cached.clone()
    } else {
        let (ok, stdout, _) = run_cli_subcommand(&spec.program, "usage", USAGE_CLI_TIMEOUT)?;
        if !ok {
            return None;
        }
        if let Ok(mut guard) = cache.lock() {
            guard.insert(spec.program.clone(), (now_instant, stdout.clone()));
        }
        stdout
    };
    let now_secs = loom_core::Timestamp::now().as_unix_millis() / 1_000;
    parse_usage_cli_output(&raw_output, selected_model, now_secs)
}

fn acp_plan_to_loom_plan(entries: &[AcpPlanEntry]) -> Option<AgentPlan> {
    let steps: Vec<AgentPlanStep> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let content = entry.content.trim();
            if content.is_empty() {
                return None;
            }
            let prefix = match entry.status.as_deref() {
                Some("completed") => "[done] ",
                Some("in_progress") => "[active] ",
                _ => "",
            };
            Some(AgentPlanStep {
                id: format!("step-{}", index + 1),
                description: format!("{prefix}{content}"),
            })
        })
        .collect();
    (!steps.is_empty()).then_some(AgentPlan { steps, title: None })
}

fn format_tool_call_line(call: &loom_harness::acp::AcpToolCall) -> String {
    let base = if call.title.is_empty() {
        call_label(call.kind.as_deref().unwrap_or("tool"), &call.raw_input)
    } else {
        shorten(&call.title)
    };
    let Some(first_loc) = call.locations.first() else {
        return format!("→ {base}\n");
    };
    if base.contains(first_loc.as_str()) {
        return format!("→ {base}\n");
    }
    let extra = call.locations.len().saturating_sub(1);
    if extra > 0 {
        format!("→ {base} ({} +{extra} more)\n", shorten(first_loc))
    } else {
        format!("→ {base} ({})\n", shorten(first_loc))
    }
}

/// The models `agy` offers, as Loom models, with the default first.
pub(crate) fn catalog(models: &[AcpModelCatalogEntry]) -> Vec<ModelDescriptor> {
    std::iter::once(antigravity_descriptor(
        ANTIGRAVITY_DEFAULT_MODEL,
        "Antigravity (default model)",
    ))
    .chain(models.iter().map(|model| {
        antigravity_descriptor(
            &format!("{MODEL_PREFIX}{}", model.id),
            &format!("Antigravity · {}", model.display_name),
        )
    }))
    .collect()
}

/// Parses the tab-separated output of `agy models` (`<id>\t<display name>`),
/// skipping status lines such as `"Fetching available models..."`.
pub(crate) fn parse_models_cli_output(stdout: &str) -> Vec<AcpModelCatalogEntry> {
    stdout
        .lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            let id = id.trim();
            let name = name.trim();
            if id.is_empty() || id.contains(char::is_whitespace) {
                return None;
            }
            let display_name = if name.is_empty() { id } else { name };
            Some(AcpModelCatalogEntry {
                id: id.to_owned(),
                display_name: display_name.to_owned(),
                description: None,
            })
        })
        .collect()
}

/// Runs `agy models` with a bounded timeout so discovery reads the model
/// catalog directly without spawning a throwaway `agy acp` session in `/tmp`.
fn discover_via_cli(binary: &Path) -> Option<Vec<AcpModelCatalogEntry>> {
    let spec = resolve_command_spec(binary);
    if !spec.supports_agy_profile_flags {
        return None;
    }
    let (ok, stdout, _) = run_cli_subcommand(&spec.program, "models", MODELS_CLI_TIMEOUT)?;
    if !ok {
        return None;
    }
    let entries = parse_models_cli_output(&stdout);
    (!entries.is_empty()).then_some(entries)
}

/// Asks the `agy` at `binary` which models it offers.
///
/// Prefers `agy models` (fast and creates no throwaway conversation), falling
/// back to ACP `initialize` + `session/new` for custom ACP binaries that do
/// not implement the `models` subcommand.
pub(crate) fn discover(binary: &Path) -> Result<Vec<ModelDescriptor>> {
    if let Some(entries) = discover_via_cli(binary) {
        return Ok(catalog(&entries));
    }
    let cwd = std::env::temp_dir();
    let provider = AntigravityProvider::new(
        antigravity_descriptor(ANTIGRAVITY_DEFAULT_MODEL, "Antigravity"),
        binary,
    );
    let mut client = AcpClient::spawn(&AcpOptions {
        command: provider.command(),
        cwd: cwd.clone(),
        profile_dir: None,
        env: Vec::new(),
    })?;
    let init = client.initialize(SETUP_TIMEOUT)?;
    let info = signed_in(&mut client, &init, |client| {
        client.session_new(&cwd, SETUP_TIMEOUT)
    })?;
    Ok(catalog(&info.models))
}

impl ModelProvider for AntigravityProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn bind_workspace(&mut self, root: &Path) {
        self.cwd = Some(root.to_path_buf());
    }

    fn bind_build_cache(&mut self, dir: Option<&Path>) {
        self.build_cache = dir.map(Path::to_path_buf);
    }

    fn bind_additional_directories(&mut self, dirs: &[PathBuf]) {
        self.additional_dirs = dirs.to_vec();
    }

    fn bind_approval_policy(&mut self, policy: &ApprovalPolicy) {
        self.approval_policy = Some(policy.clone());
    }

    fn supports_mcp_project_tools(&self) -> bool {
        true
    }

    fn bind_mcp_servers(&mut self, servers: &[McpHttpServerConfig]) {
        self.mcp_servers = servers.to_vec();
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        let cwd = self.cwd.clone().ok_or_else(|| {
            LoomError::invalid_request("Antigravity needs the session's working directory")
        })?;
        if cancel.is_cancelled() {
            return Err(loom_model::cancelled_error());
        }
        let approved = approved_inputs(&request.messages);
        let key = self.pool_key(&cwd);
        let launch = self.launch(&cwd);
        let kept = live::take(&key).and_then(|kept| {
            let delivered = kept.fits(&launch, &request.messages);
            if delivered.is_none() {
                log::info!(
                    "[antigravity] the kept process does not match this transcript; starting a \
                     new one"
                );
            }
            Some((kept, delivered?))
        });
        let reused = kept.is_some();
        let prior = (self.acp_session.clone(), self.delivered);
        let (mut kept, opening, mut queued) = match kept {
            Some((mut kept, delivered)) => {
                self.acp_session = Some(kept.session_id.clone());
                self.delivered = delivered;
                let mut queued = std::mem::take(&mut kept.queued);
                match kept.pending.take() {
                    Some(waiting) => {
                        let (outcome, approved, rest) = self.answer(&waiting, &request.messages);
                        queued.extend(rest);
                        (
                            kept,
                            Opening::Answer(waiting.request_id, outcome, approved),
                            queued,
                        )
                    }
                    None => {
                        let stale = kept.drain();
                        // A background task or subagent inside `agy` may have
                        // requested permission between turns. Dropping it would
                        // deadlock the kept process, so answer or surface it
                        // before sending the new prompt.
                        if let Some(asked) = stale.into_iter().rev().find_map(|event| match event {
                            AcpEvent::PermissionRequest(asked) => Some(asked),
                            _ => None,
                        }) {
                            if let Some((outcome, note)) =
                                self.decide_permission_in_place(&asked, &approved)
                            {
                                kept.client
                                    .respond_permission(&asked.request_id, &outcome)?;
                                emit(sink, ModelStreamEvent::ReasoningDelta { text: note })?;
                            } else {
                                let tool = tool_name(&asked);
                                log::info!(
                                    "[antigravity] agy asked to run {tool} between turns; asking \
                                     for approval before sending the new messages"
                                );
                                let next = self.next_prompt(request);
                                if !next.trim().is_empty() {
                                    queued.insert(0, next);
                                }
                                let session_id = kept.session_id.clone();
                                emit(
                                    sink,
                                    ModelStreamEvent::ProviderSession {
                                        id: format!("{SESSION_TAG}{session_id}"),
                                    },
                                )?;
                                emit(
                                    sink,
                                    ModelStreamEvent::ReasoningDelta {
                                        text: format!(
                                            "  ? {tool} waits for approval, asked after the last \
                                             turn\n"
                                        ),
                                    },
                                )?;
                                self.ask_for_approval(request, sink, &asked, &session_id)?;
                                kept.queued = queued;
                                kept.pending = Some(live::Pending {
                                    request_id: asked.request_id.clone(),
                                    tool,
                                    input: asked.raw_input.clone(),
                                    allow: asked.allow_option_id().map(str::to_owned),
                                    reject: asked.reject_option_id().map(str::to_owned),
                                });
                                self.keep(key, kept, request);
                                return Ok(());
                            }
                        }
                        // Switch the model in place on the live process when
                        // the user picked a different Antigravity model.
                        if let Some(desired) = self.model()
                            && kept.current_model.as_deref() != Some(desired.as_str())
                        {
                            let sid = kept.session_id.clone();
                            let opt = kept.model_config_option_id.clone();
                            match kept.client.set_model(
                                &sid,
                                &desired,
                                opt.as_deref(),
                                SETUP_TIMEOUT,
                            ) {
                                Ok(()) => {
                                    kept.current_model = Some(desired);
                                }
                                Err(error) => {
                                    log::warn!(
                                        "[antigravity] in-place model switch failed ({}), \
                                         restarting process",
                                        error.message
                                    );
                                    drop(kept);
                                    (self.acp_session, self.delivered) = prior;
                                    return self.stream(request, cancel, sink);
                                }
                            }
                        }
                        queued.insert(0, self.next_prompt(request));
                        let prompt = queued.join("\n\n");
                        (kept, Opening::Prompt(prompt), Vec::new())
                    }
                }
            }
            None => {
                if self.acp_session.is_none() && self.delivered == 0 {
                    self.restore_parked_session(&request.messages);
                }
                // `open` forgets a conversation it could not load, so the
                // prompt is built before the new one is recorded: a new
                // conversation is given the recap, a loaded one only what is new.
                let (client, info) = self.open(&cwd)?;
                let prompt = self.next_prompt(request);
                let session_id = info.session_id.clone();
                self.acp_session = Some(session_id.clone());
                (
                    live::Live::new(
                        client,
                        launch,
                        session_id,
                        info.current_model_id,
                        info.model_config_option_id,
                    ),
                    Opening::Prompt(prompt),
                    Vec::new(),
                )
            }
        };
        if let Opening::Prompt(prompt) = &opening
            && prompt.trim().is_empty()
        {
            self.keep(key, kept, request);
            return Err(LoomError::invalid_request(
                "there is no new user message to send to Antigravity",
            ));
        }
        let session_id = kept.session_id.clone();
        emit(
            sink,
            ModelStreamEvent::ProviderSession {
                id: format!("{SESSION_TAG}{session_id}"),
            },
        )?;
        let opened = match &opening {
            Opening::Prompt(prompt) => kept.client.start_prompt(&session_id, prompt).map(drop),
            Opening::Answer(request_id, outcome, _) => {
                kept.client.respond_permission(request_id, outcome)
            }
        };
        if let Err(error) = opened {
            if reused {
                drop(kept);
                (self.acp_session, self.delivered) = prior;
                return self.stream(request, cancel, sink);
            }
            return Err(error);
        }
        if let Opening::Answer(_, _, approved) = &opening {
            let verdict = if *approved { "approved" } else { "declined" };
            emit(
                sink,
                ModelStreamEvent::ReasoningDelta {
                    text: format!("  ✓ answered in place: {verdict}\n"),
                },
            )?;
        }
        let mut started = false;
        let mut stopping = false;
        let mut stop_deadline = None;
        let mut reply = ReplyText::default();
        let mut turn_usage = TurnUsage::default();
        loop {
            if !stopping && cancel.is_cancelled() {
                stopping = true;
                stop_deadline = Some(Instant::now() + INTERRUPT_GRACE);
                let _ = kept.client.cancel_session(&session_id);
            }
            if stop_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(loom_model::cancelled_error());
            }
            let event = match kept.client.next_event(POLL) {
                AcpNext::Idle => continue,
                AcpNext::Exited { .. } if reused && !started && !stopping => {
                    log::info!("[antigravity] the kept process exited; starting a new one");
                    drop(kept);
                    (self.acp_session, self.delivered) = prior;
                    return self.stream(request, cancel, sink);
                }
                AcpNext::Exited { .. } if stopping => return Err(loom_model::cancelled_error()),
                AcpNext::Exited { stderr_tail, .. } => {
                    return Err(LoomError::new(
                        ErrorCode::ProviderUnavailable,
                        format!(
                            "agy exited before finishing the turn: {}",
                            loom_harness::acp::redact_acp_text(stderr_tail.trim())
                        ),
                        true,
                    ));
                }
                AcpNext::Event(event) => *event,
            };
            started = true;
            if stopping {
                if matches!(
                    event,
                    AcpEvent::PromptFinished(_) | AcpEvent::PromptFailed { .. }
                ) {
                    self.keep(key, kept, request);
                    return Err(loom_model::cancelled_error());
                }
                if let AcpEvent::PermissionRequest(asked) = event {
                    let _ = kept
                        .client
                        .respond_permission(&asked.request_id, &AcpPermissionOutcome::Cancelled);
                }
                continue;
            }
            let reasoning = |text: String| ModelStreamEvent::ReasoningDelta { text };
            match event {
                AcpEvent::MessageChunk(text) => {
                    emit(
                        sink,
                        ModelStreamEvent::TextDelta {
                            text: reply.delta(text),
                        },
                    )?;
                }
                AcpEvent::ThoughtChunk(text) => {
                    emit(sink, reasoning(text))?;
                }
                AcpEvent::ToolCall(call) => {
                    reply.tool_call();
                    emit(sink, reasoning(format_tool_call_line(&call)))?;
                }
                AcpEvent::ToolCallUpdate(update) => {
                    if update.status.as_deref() == Some("failed") {
                        let detail = update.raw_output.as_deref().unwrap_or("failed");
                        emit(sink, reasoning(format!("  ✗ {}\n", shorten(detail))))?;
                    } else if update.status.as_deref() == Some("completed")
                        && let Some(output) = update
                            .raw_output
                            .as_deref()
                            .map(str::trim)
                            .filter(|text| !text.is_empty())
                    {
                        emit(sink, reasoning(format!("  ✓ {}\n", shorten(output))))?;
                    }
                }
                AcpEvent::UsageUpdate(update) => {
                    record_usage_update(&mut turn_usage, &update);
                    if let (Some(used_tokens), Some(total_tokens)) =
                        (turn_usage.context_used, turn_usage.context_size)
                    {
                        emit(
                            sink,
                            ModelStreamEvent::ContextUsage {
                                used_tokens,
                                total_tokens,
                            },
                        )?;
                    }
                }
                AcpEvent::Plan(entries) => {
                    if let Some(plan) = acp_plan_to_loom_plan(&entries) {
                        emit(sink, ModelStreamEvent::Plan { plan })?;
                    }
                }
                AcpEvent::PermissionRequest(asked) => {
                    if let Some((outcome, note)) =
                        self.decide_permission_in_place(&asked, &approved)
                    {
                        kept.client
                            .respond_permission(&asked.request_id, &outcome)?;
                        emit(sink, reasoning(note))?;
                        continue;
                    }
                    let tool = tool_name(&asked);
                    emit(sink, reasoning(format!("  ? {tool} waits for approval\n")))?;
                    self.ask_for_approval(request, sink, &asked, &session_id)?;
                    kept.queued = queued;
                    kept.pending = Some(live::Pending {
                        request_id: asked.request_id.clone(),
                        tool,
                        input: asked.raw_input.clone(),
                        allow: asked.allow_option_id().map(str::to_owned),
                        reject: asked.reject_option_id().map(str::to_owned),
                    });
                    self.keep(key, kept, request);
                    return Ok(());
                }
                AcpEvent::PromptFinished(result) => {
                    if let Some(update) = &result.usage {
                        record_usage_update(&mut turn_usage, update);
                    }
                    if !queued.is_empty() {
                        let next = std::mem::take(&mut queued).join("\n\n");
                        kept.client.start_prompt(&session_id, &next)?;
                        reply.tool_call();
                        continue;
                    }
                    if reply.is_empty() {
                        self.keep(key, kept, request);
                        return Err(LoomError::new(
                            ErrorCode::ProviderUnavailable,
                            format!(
                                "Antigravity ended the turn without a reply (stop reason: {})",
                                result.stop_reason
                            ),
                            false,
                        ));
                    }
                    if let (Some(used_tokens), Some(total_tokens)) =
                        (turn_usage.context_used, turn_usage.context_size)
                    {
                        emit(
                            sink,
                            ModelStreamEvent::ContextUsage {
                                used_tokens,
                                total_tokens,
                            },
                        )?;
                    }
                    if let Some(cost_micros) = turn_usage.cost_micros {
                        emit(sink, ModelStreamEvent::ProviderCost { cost_micros })?;
                    }
                    emit(
                        sink,
                        ModelStreamEvent::Usage {
                            usage: turn_usage.tokens,
                        },
                    )?;
                    let selected_model = kept.current_model.clone().or_else(|| self.model());
                    if let Some(limits) =
                        query_usage_limits(&self.binary, selected_model.as_deref(), false)
                    {
                        emit(sink, ModelStreamEvent::Limits { limits })?;
                    }
                    emit(
                        sink,
                        ModelStreamEvent::Completed {
                            reason: FinishReason::Stop,
                        },
                    )?;
                    self.delivered = request.messages.len() + 1;
                    self.keep(key, kept, request);
                    return Ok(());
                }
                AcpEvent::PromptFailed { message, .. } => {
                    let error = turn_error(&loom_harness::acp::redact_acp_text(&message));
                    if error.code == ErrorCode::ProviderRateLimited {
                        let selected_model = kept.current_model.clone().or_else(|| self.model());
                        if let Some(limits) =
                            query_usage_limits(&self.binary, selected_model.as_deref(), true)
                        {
                            let _ = emit(sink, ModelStreamEvent::Limits { limits });
                        }
                    }
                    self.keep(key, kept, request);
                    return Err(error);
                }
                AcpEvent::StderrLine(line) => {
                    log::debug!(
                        "[antigravity] {}",
                        loom_harness::acp::redact_acp_text(&line)
                    );
                }
                AcpEvent::ModelsUpdated {
                    current_model_id,
                    model_config_option_id,
                    ..
                } => {
                    if let Some(model) = current_model_id {
                        kept.current_model = Some(model);
                    }
                    if let Some(opt) = model_config_option_id {
                        kept.model_config_option_id = Some(opt);
                    }
                }
                AcpEvent::Other { .. } => {}
            }
        }
    }

    fn health_check(&mut self) -> Result<()> {
        let spec = resolve_command_spec(&self.binary);
        let output = Command::new(&spec.program)
            .arg("--version")
            .output()
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::ProviderUnavailable,
                    format!("could not run '{}': {error}", spec.program.display()),
                    false,
                )
            })?;
        if !output.status.success() {
            return Err(LoomError::new(
                ErrorCode::ProviderUnavailable,
                format!("'{} --version' failed", spec.program.display()),
                false,
            ));
        }
        if spec.supports_agy_profile_flags
            && let Some((ok, stdout, stderr)) =
                run_cli_subcommand(&spec.program, "usage", USAGE_CLI_TIMEOUT)
        {
            if ok {
                if let Ok(mut guard) = usage_output_cache().lock() {
                    guard.insert(spec.program.clone(), (Instant::now(), stdout));
                }
            } else {
                let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
                if combined.contains("not signed in")
                    || combined.contains("not logged in")
                    || combined.contains("authentication required")
                    || combined.contains("please run `agy login`")
                {
                    let detail = loom_harness::acp::redact_acp_text(
                        stderr.trim().lines().next().unwrap_or(stdout.trim()),
                    );
                    return Err(not_signed_in(&detail));
                }
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.acp_session = None;
        self.delivered = 0;
    }
}

#[cfg(test)]
mod tests;
