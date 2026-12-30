use super::*;

/// Keep selector identity outside the adapter and raw identity at its boundary.
/// Accounting remains inside this wrapper so persisted usage stays provider/raw.
pub(super) struct SelectedModelProvider {
    pub(super) inner: Box<dyn ModelProvider>,
    pub(super) descriptor: ModelDescriptor,
}

impl SelectedModelProvider {
    fn raw_request(&self, request: &ModelRequest) -> ModelRequest {
        let mut request = request.clone();
        request.model = self.inner.descriptor().id.clone();
        request
    }
}

impl ModelProvider for SelectedModelProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        if request.model != self.descriptor.id {
            return Err(LoomError::invalid_request(format!(
                "request model '{}' does not match provider model '{}'",
                request.model.as_str(),
                self.descriptor.id.as_str()
            )));
        }
        self.inner.stream(&self.raw_request(request), cancel, sink)
    }

    fn count_tokens(&self, request: &ModelRequest) -> u64 {
        self.inner.count_tokens(&self.raw_request(request))
    }

    fn health_check(&mut self) -> Result<()> {
        self.inner.health_check()
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn bind_workspace(&mut self, root: &Path) {
        self.inner.bind_workspace(root);
    }

    fn bind_build_cache(&mut self, dir: Option<&Path>) {
        self.inner.bind_build_cache(dir);
    }

    fn bind_additional_directories(&mut self, dirs: &[PathBuf]) {
        self.inner.bind_additional_directories(dirs);
    }

    fn bind_approval_policy(&mut self, policy: &loom_core::ApprovalPolicy) {
        self.inner.bind_approval_policy(policy);
    }

    fn supports_mcp_project_tools(&self) -> bool {
        self.inner.supports_mcp_project_tools()
    }

    fn bind_mcp_servers(&mut self, servers: &[loom_core::McpHttpServerConfig]) {
        self.inner.bind_mcp_servers(servers);
    }
}

pub struct AccountingProvider {
    pub inner: Box<dyn ModelProvider>,
    pub ledger: Arc<Mutex<UsageLedger>>,
    pub input_cost_micros_per_1k: u64,
    pub output_cost_micros_per_1k: u64,
}

impl ModelProvider for AccountingProvider {
    fn descriptor(&self) -> &ModelDescriptor {
        self.inner.descriptor()
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn ModelStreamSink,
    ) -> Result<()> {
        let mut usage = TokenUsage::default();
        let result = {
            let usage = &mut usage;
            // Retry at the pre-body boundary: a transient failure before the
            // provider emits its first event is retried without the caller
            // observing (or the ledger counting) the discarded attempt.
            stream_with_retry(
                self.inner.as_mut(),
                request,
                cancel,
                &mut |event| {
                    if let ModelStreamEvent::Usage { usage: event_usage } = &event {
                        usage.input_tokens =
                            usage.input_tokens.saturating_add(event_usage.input_tokens);
                        usage.output_tokens = usage
                            .output_tokens
                            .saturating_add(event_usage.output_tokens);
                        usage.cached_input_tokens = usage
                            .cached_input_tokens
                            .saturating_add(event_usage.cached_input_tokens);
                    }
                    sink.emit(event)
                },
                RetryPolicy::default(),
            )
        };
        let cost_micros = cost_for_usage(
            &usage,
            self.input_cost_micros_per_1k,
            self.output_cost_micros_per_1k,
        );
        self.ledger
            .lock()
            .map_err(|_| internal_lock_error("provider usage"))?
            .record(
                self.inner.descriptor().provider.clone(),
                self.inner.descriptor().id.clone(),
                usage,
                cost_micros,
            );
        result
    }

    fn count_tokens(&self, request: &ModelRequest) -> u64 {
        self.inner.count_tokens(request)
    }

    fn health_check(&mut self) -> Result<()> {
        self.inner.health_check()
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn bind_workspace(&mut self, root: &Path) {
        self.inner.bind_workspace(root);
    }

    fn bind_build_cache(&mut self, dir: Option<&Path>) {
        self.inner.bind_build_cache(dir);
    }

    fn bind_additional_directories(&mut self, dirs: &[PathBuf]) {
        self.inner.bind_additional_directories(dirs);
    }

    fn bind_approval_policy(&mut self, policy: &loom_core::ApprovalPolicy) {
        self.inner.bind_approval_policy(policy);
    }

    fn supports_mcp_project_tools(&self) -> bool {
        self.inner.supports_mcp_project_tools()
    }

    fn bind_mcp_servers(&mut self, servers: &[loom_core::McpHttpServerConfig]) {
        self.inner.bind_mcp_servers(servers);
    }
}

/// Display name of the gateway registered from the environment. It is a fixed
/// string, so nothing an operator exports can reach a provider summary.
pub(super) fn configured_gateway_display_name() -> &'static str {
    "OpenAI-compatible gateway"
}

/// The single model a configured gateway advertises. It declares no limits and
/// matches the capabilities of [`OpenAiCompatibleProvider::new`], because a
/// gateway can serve any model name with any real window.
pub(super) fn configured_gateway_descriptor(model: &str) -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new(model),
        provider: ProviderId::new(OPENAI_COMPATIBLE_PROVIDER_ID),
        display_name: model.to_owned(),
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: true,
        },
    }
}

/// The provider and model a `provider/model` spelling names, when no provider
/// offers the whole value as one model id. A model a provider lists keeps its
/// raw spelling, so the reading only applies to a value nothing claims.
pub(super) fn qualified_selection<'a>(
    configurations: &'a BTreeMap<ProviderId, ProviderConfig>,
    value: &str,
) -> Option<(&'a ProviderConfig, &'a ModelDescriptor)> {
    let (provider, raw) = value.split_once('/')?;
    let config = configurations.get(&ProviderId::new(provider))?;
    config
        .models
        .iter()
        .find(|item| item.id.as_str() == raw)
        .map(|descriptor| (config, descriptor))
}

/// Why `model` matched no provider, naming the half a `provider/model`
/// spelling got wrong so a typo is not reported as one unknown model id.
pub(super) fn not_configured_message(
    configurations: &BTreeMap<ProviderId, ProviderConfig>,
    model: &ModelId,
) -> String {
    let value = model.as_str();
    let qualified = model
        .provider_model()
        .is_none()
        .then(|| value.split_once('/'))
        .flatten()
        .filter(|(provider, _)| !provider.is_empty());
    match qualified {
        Some((provider, raw)) if configurations.contains_key(&ProviderId::new(provider)) => {
            format!("provider '{provider}' has no model '{raw}'")
        }
        Some((provider, _)) => {
            format!("model '{value}' is not configured; no provider '{provider}' is configured")
        }
        None => format!("model '{value}' is not configured"),
    }
}

/// The agent CLI a worker drives for a harness provider, or `None` to offer
/// none.
///
/// The variable `env` names the binary when set. Unset, the CLI is looked up as
/// `name` on the worker's `PATH`, so an installed CLI needs no setting. Set to
/// a blank value, it turns the provider off even when the CLI is installed.
pub(super) fn harness_binary(
    lookup: &impl Fn(&str) -> Option<String>,
    env: &str,
    name: &str,
) -> Option<String> {
    if let Some(binary) = lookup(env) {
        let binary = binary.trim();
        return (!binary.is_empty()).then(|| binary.to_owned());
    }
    let path = lookup("PATH")?;
    let found = std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))?;
    log::info!(
        "found {name} at {}; set {env} to choose another, or blank to turn it off",
        found.display()
    );
    Some(found.to_string_lossy().into_owned())
}

/// Resolves the Antigravity harness command from `LOOM_ANTIGRAVITY_BINARY`,
/// `LOOM_ANTIGRAVITY_ACP_COMMAND`, or `agy` / `antigravity-acp` on `PATH`.
/// An explicitly blank env variable disables the provider.
pub(super) fn antigravity_command(lookup: &impl Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(binary) = lookup(ANTIGRAVITY_BINARY_ENV) {
        let binary = binary.trim();
        return (!binary.is_empty()).then(|| binary.to_owned());
    }
    if let Some(command) = lookup(loom_harness::acp::ANTIGRAVITY_COMMAND_ENV) {
        let command = command.trim();
        return (!command.is_empty()).then(|| command.to_owned());
    }
    harness_binary(lookup, ANTIGRAVITY_BINARY_ENV, "agy")
        .or_else(|| harness_binary(lookup, ANTIGRAVITY_BINARY_ENV, "antigravity-acp"))
}

pub(super) fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The name a provider kind is reported under, for an error that names the
/// provider a command refused to redefine or remove.
pub(super) fn provider_kind_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Deterministic => "deterministic",
        ProviderKind::OpenAi => "openai",
        ProviderKind::OpenAiCompatible => "openai-compatible",
        ProviderKind::DeepSeek => "deepseek",
        ProviderKind::Ollama => "ollama",
        ProviderKind::GitHubCopilot => "github-copilot",
        ProviderKind::ClaudeCode => "claude-code",
        ProviderKind::Antigravity => "antigravity",
    }
}

/// Fill limits the persisted configuration never recorded from the built-in
/// provider descriptor. Only `None` values are replaced, so an existing install
/// picks up newly advertised caps (such as a provider's maximum output tokens)
/// without discarding explicit user choices.
pub(super) fn fill_missing_model_limits(config: &mut ProviderConfig, known: &ProviderConfig) {
    for model in &mut config.models {
        // A discovered official DeepSeek model was stored without a window.
        if config.kind == ProviderKind::DeepSeek {
            model.context_window = model
                .context_window
                .or(Some(loom_model::DEEPSEEK_CONTEXT_WINDOW));
        }
        let Some(descriptor) = known
            .models
            .iter()
            .find(|candidate| candidate.id == model.id)
        else {
            continue;
        };
        model.context_window = model.context_window.or(descriptor.context_window);
        model.max_input_tokens = model.max_input_tokens.or(descriptor.max_input_tokens);
        model.max_output_tokens = model.max_output_tokens.or(descriptor.max_output_tokens);
    }
}
