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

mod live;

use std::process::{Command, Stdio};

use loom_core::AcpModelCatalogEntry;
use loom_harness::acp::{
    AcpClient, AcpCommandSpec, AcpEvent, AcpInitializeResult, AcpNext, AcpOptions,
    AcpPermissionOutcome, AcpPermissionRequest, AcpSessionInfo, AcpUsageUpdate,
};
use loom_model::{ANTIGRAVITY_DEFAULT_MODEL, CLAUDE_CODE_PERMISSION_TOOL, antigravity_descriptor};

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
/// The sign-in `agy` is asked for when it is not signed in yet: the Google
/// account of the person who runs the worker.
const AUTH_METHOD: &str = "oauth-personal";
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
    /// switches happen in place via `session/set_model`.
    fn launch(&self, cwd: &Path) -> String {
        format!(
            "{}|{}|{:?}|{:?}",
            self.binary.display(),
            cwd.display(),
            self.additional_dirs,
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
        let mut args = vec!["acp".to_owned()];
        for dir in &self.additional_dirs {
            args.push("--add-dir".to_owned());
            args.push(dir.to_string_lossy().into_owned());
        }
        AcpCommandSpec {
            program: self.binary.clone(),
            args,
            display: format!("{} acp", self.binary.display()),
            supports_agy_profile_flags: false,
        }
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
        let loaded = if let Some(id) = self.acp_session.clone() {
            let mut resumed = None;
            if init.capabilities.load_session {
                match signed_in(&mut client, &init, |client| {
                    client.session_load(&id, cwd, SETUP_TIMEOUT)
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
                    client.session_resume(&id, cwd, SETUP_TIMEOUT)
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
                    client.session_new(cwd, SETUP_TIMEOUT)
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

/// Runs `open`, signing `agy` in first when it says it needs it.
fn signed_in<T>(
    client: &mut AcpClient,
    init: &AcpInitializeResult,
    mut open: impl FnMut(&mut AcpClient) -> Result<T>,
) -> Result<T> {
    match open(client) {
        Err(error) if error.message.contains("Authentication required") => {
            client
                .authenticate(
                    Some(AUTH_METHOD),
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
    let mut child = Command::new(binary)
        .arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + MODELS_CLI_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let output = child.wait_with_output().ok()?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                let entries = parse_models_cli_output(&stdout);
                return (!entries.is_empty()).then_some(entries);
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
                            let tool = tool_name(&asked);
                            if approved
                                .iter()
                                .any(|(name, input)| *name == tool && *input == asked.raw_input)
                            {
                                let outcome = asked.allow_option_id().map_or(
                                    AcpPermissionOutcome::Cancelled,
                                    |option_id| AcpPermissionOutcome::Selected {
                                        option_id: option_id.to_owned(),
                                    },
                                );
                                kept.client
                                    .respond_permission(&asked.request_id, &outcome)?;
                                emit(
                                    sink,
                                    ModelStreamEvent::ReasoningDelta {
                                        text: format!("  ✓ {tool} approved\n"),
                                    },
                                )?;
                            } else {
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
        let mut usage = TokenUsage::default();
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
                    let label = if call.title.is_empty() {
                        call_label(call.kind.as_deref().unwrap_or("tool"), &call.raw_input)
                    } else {
                        shorten(&call.title)
                    };
                    emit(sink, reasoning(format!("→ {label}\n")))?;
                }
                AcpEvent::ToolCallUpdate(update) => {
                    if update.status.as_deref() == Some("failed") {
                        let detail = update.raw_output.as_deref().unwrap_or("failed");
                        emit(sink, reasoning(format!("  ✗ {}\n", shorten(detail))))?;
                    }
                }
                AcpEvent::UsageUpdate(update) => add_usage(&mut usage, &update),
                AcpEvent::PermissionRequest(asked) => {
                    let tool = tool_name(&asked);
                    if approved
                        .iter()
                        .any(|(name, input)| *name == tool && *input == asked.raw_input)
                    {
                        let outcome = asked.allow_option_id().map_or(
                            AcpPermissionOutcome::Cancelled,
                            |option_id| AcpPermissionOutcome::Selected {
                                option_id: option_id.to_owned(),
                            },
                        );
                        kept.client
                            .respond_permission(&asked.request_id, &outcome)?;
                        emit(sink, reasoning(format!("  ✓ {tool} approved\n")))?;
                        continue;
                    }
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
                        add_usage(&mut usage, update);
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
                    emit(sink, ModelStreamEvent::Usage { usage })?;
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
                    self.keep(key, kept, request);
                    return Err(turn_error(&loom_harness::acp::redact_acp_text(&message)));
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
                AcpEvent::Plan(_) | AcpEvent::Other { .. } => {}
            }
        }
    }

    fn health_check(&mut self) -> Result<()> {
        let output = Command::new(&self.binary)
            .arg("--version")
            .output()
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::ProviderUnavailable,
                    format!("could not run '{}': {error}", self.binary.display()),
                    false,
                )
            })?;
        if output.status.success() {
            Ok(())
        } else {
            Err(LoomError::new(
                ErrorCode::ProviderUnavailable,
                format!("'{} --version' failed", self.binary.display()),
                false,
            ))
        }
    }

    fn reset(&mut self) {
        self.acp_session = None;
        self.delivered = 0;
    }
}

#[cfg(test)]
mod tests;
