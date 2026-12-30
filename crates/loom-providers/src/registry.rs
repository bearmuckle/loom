use super::*;

/// Non-secret credential-store entry recording whether the connected GitHub
/// account may be used for writes and pull requests.
const GITHUB_WRITE_ACCESS_CREDENTIAL_REF: &str = "github-write-access";

/// Endpoint of an OpenAI-compatible gateway an operator supplies for a worker
/// that has no UI to configure one.
const OPENAI_COMPATIBLE_ENDPOINT_ENV: &str = "LOOM_OPENAI_ENDPOINT";
/// The gateway's API key. It is stored in the credential store and never kept in
/// a provider configuration, a display name, a log line, or a client response.
const OPENAI_COMPATIBLE_API_KEY_ENV: &str = "LOOM_API_KEY";
/// The single model the gateway advertises; `OPENAI_DEFAULT_MODEL` when unset.
const OPENAI_COMPATIBLE_MODEL_ENV: &str = "LOOM_MODEL";

/// Names the `claude` executable a worker drives. Setting it is how an operator
/// turns the Claude Code provider on; the CLI keeps its own login.
pub const CLAUDE_CODE_BINARY_ENV: &str = "LOOM_CLAUDE_CODE_BINARY";
/// Names the `agy` binary a worker drives as the Antigravity provider.
pub const ANTIGRAVITY_BINARY_ENV: &str = "LOOM_ANTIGRAVITY_BINARY";

#[derive(Clone)]
pub struct ProviderRegistry {
    pub configurations: Arc<Mutex<BTreeMap<ProviderId, ProviderConfig>>>,
    pub credentials: Arc<dyn CredentialStore>,
    pub api_key_credentials: Arc<Mutex<Option<Arc<dyn CredentialStore>>>>,
    pub health: Arc<Mutex<BTreeMap<ProviderId, ProviderHealth>>>,
    pub usage: Arc<Mutex<UsageLedger>>,
    /// The account usage limits each provider last reported.
    pub usage_limits: Arc<Mutex<BTreeMap<ProviderId, UsageLimits>>>,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderRegistry")
            .field(
                "provider_count",
                &self.list_providers().map(|items| items.len()).unwrap_or(0),
            )
            .finish()
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::demo()
    }
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::with_credentials(Arc::new(InMemoryCredentialStore::default()))
    }

    pub fn with_credentials(credentials: Arc<dyn CredentialStore>) -> Self {
        Self {
            configurations: Arc::new(Mutex::new(BTreeMap::new())),
            credentials,
            api_key_credentials: Arc::new(Mutex::new(None)),
            health: Arc::new(Mutex::new(BTreeMap::new())),
            usage_limits: Arc::new(Mutex::new(BTreeMap::new())),
            usage: Arc::new(Mutex::new(UsageLedger::default())),
        }
    }

    /// Scope newly entered API keys to one backend installation while keeping
    /// legacy and provider-specific credentials in their existing store.
    pub fn scope_api_key_credentials(&self, credentials: Arc<dyn CredentialStore>) -> Result<()> {
        *self
            .api_key_credentials
            .lock()
            .map_err(|_| internal_lock_error("API-key credential store"))? = Some(credentials);
        Ok(())
    }

    pub fn resolve_credential(&self, reference: &CredentialRef) -> Result<String> {
        if reference.as_str().starts_with("api-key:")
            && let Some(credentials) = self
                .api_key_credentials
                .lock()
                .map_err(|_| internal_lock_error("API-key credential store"))?
                .as_ref()
        {
            return credentials.resolve(reference);
        }
        self.credentials.resolve(reference)
    }

    /// The credential store private to this backend installation: the scoped
    /// API-key store when one is configured, otherwise the main store.
    pub fn instance_credentials(&self) -> Result<Arc<dyn CredentialStore>> {
        Ok(self
            .api_key_credentials
            .lock()
            .map_err(|_| internal_lock_error("API-key credential store"))?
            .clone()
            .unwrap_or_else(|| Arc::clone(&self.credentials)))
    }

    /// Migrate resolvable legacy OpenAI-compatible credentials into this
    /// backend's scoped store. The legacy entry remains in place so another
    /// backend that has not been opened yet can migrate its own saved config.
    pub fn migrate_api_key_credentials(&self, configs: &mut [ProviderConfig]) -> Result<bool> {
        let Some(scoped_store) = self
            .api_key_credentials
            .lock()
            .map_err(|_| internal_lock_error("API-key credential store"))?
            .clone()
        else {
            return Ok(false);
        };
        let mut migrated = false;
        for config in configs {
            if !matches!(
                config.kind,
                ProviderKind::OpenAi | ProviderKind::OpenAiCompatible | ProviderKind::DeepSeek
            ) {
                continue;
            }
            let Some(reference) = config.credential.as_ref() else {
                continue;
            };
            if reference.as_str().starts_with("api-key:") {
                continue;
            }
            let Ok(secret) = self.credentials.resolve(reference) else {
                continue;
            };
            let scoped_reference = CredentialRef::new(format!(
                "api-key:{}:{}",
                config.id.as_str(),
                loom_core::RequestId::new()
            ));
            scoped_store.store(&scoped_reference, secret)?;
            config.credential = Some(scoped_reference);
            migrated = true;
        }
        Ok(migrated)
    }

    pub fn demo() -> Self {
        Self::build_demo(Arc::new(InMemoryCredentialStore::default()), false)
    }

    pub fn demo_with_credentials(credentials: Arc<dyn CredentialStore>) -> Self {
        Self::build_demo(credentials, true)
    }

    pub fn configured(credentials: Arc<dyn CredentialStore>) -> Result<Self> {
        Self::configured_from(credentials, |name| std::env::var(name).ok())
    }

    /// [`ProviderRegistry::configured`] with the environment lookup injected, so
    /// the variable combinations can be exercised without touching the process
    /// environment. `lookup` returns the value of a variable, `None` when it is
    /// unset.
    ///
    /// A set `LOOM_OPENAI_ENDPOINT` registers one OpenAI-compatible gateway
    /// whose key is read from `LOOM_API_KEY` and whose model comes from
    /// `LOOM_MODEL`. A keyless gateway is deliberately unsupported: the request
    /// would be sent without an `Authorization` header, so a set endpoint with a
    /// missing or blank key refuses the start before anything is stored or
    /// registered.
    pub fn configured_from(
        credentials: Arc<dyn CredentialStore>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let registry = Self::with_credentials(Arc::clone(&credentials));
        let model = lookup("LOOM_OPENAI_MODEL").unwrap_or_else(|| OPENAI_DEFAULT_MODEL.to_owned());
        registry.register(ProviderConfig::openai(model))?;
        let deepseek_model =
            lookup("LOOM_DEEPSEEK_MODEL").unwrap_or_else(|| DEEPSEEK_DEFAULT_MODEL.to_owned());
        registry.register(ProviderConfig::deepseek(deepseek_model))?;
        registry.register(ProviderConfig::github_copilot(CredentialRef::new(
            GITHUB_COPILOT_CREDENTIAL_REF,
        )))?;
        if let Some(endpoint) = lookup("LOOM_OLLAMA_ENDPOINT")
            && !endpoint.trim().is_empty()
        {
            let model = lookup("LOOM_OLLAMA_MODEL").unwrap_or_else(|| "llama3.2".to_owned());
            registry.register(ProviderConfig::ollama(endpoint, model))?;
        }
        if let Some(binary) = harness_binary(&lookup, CLAUDE_CODE_BINARY_ENV, "claude") {
            registry.register(ProviderConfig::claude_code(binary))?;
        }
        if let Some(binary) = antigravity_command(&lookup) {
            registry.register(ProviderConfig::antigravity(binary))?;
        }
        registry.register_configured_gateway(&lookup)?;
        Ok(registry)
    }

    /// Registers the OpenAI-compatible gateway the environment describes, or
    /// registers nothing when `LOOM_OPENAI_ENDPOINT` is unset or blank. The key
    /// is stored in the credential store under one stable reference, so the
    /// provider configuration holds only that reference.
    fn register_configured_gateway(&self, lookup: &impl Fn(&str) -> Option<String>) -> Result<()> {
        let Some(endpoint) = lookup(OPENAI_COMPATIBLE_ENDPOINT_ENV) else {
            return Ok(());
        };
        let endpoint = endpoint.trim().to_owned();
        if endpoint.is_empty() {
            return Ok(());
        }
        // A keyless gateway is deliberately unsupported: the provider would send
        // its requests without an `Authorization` header. Refuse before storing
        // a credential or registering a provider, so a set endpoint can never
        // produce a half-configured gateway.
        let api_key = lookup(OPENAI_COMPATIBLE_API_KEY_ENV)
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                LoomError::invalid_request(format!(
                    "{OPENAI_COMPATIBLE_API_KEY_ENV} is required when \
                     {OPENAI_COMPATIBLE_ENDPOINT_ENV} is set"
                ))
            })?;
        let model = lookup(OPENAI_COMPATIBLE_MODEL_ENV)
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| OPENAI_DEFAULT_MODEL.to_owned());
        let credential = CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF);
        self.credentials.store(&credential, api_key)?;
        self.register(ProviderConfig::openai_compatible(
            OPENAI_COMPATIBLE_PROVIDER_ID,
            configured_gateway_display_name(),
            endpoint,
            configured_gateway_descriptor(&model),
            Some(credential),
        ))
    }

    /// Offers the Jev decision model beside the chat providers.
    ///
    /// The entry is offered keyless so an operator can store a key for it; until
    /// that key resolves the decider is unusable, absent from the model catalog,
    /// and every Jev surface stays absent, so a keyless decider is refused at
    /// every point of use rather than at registration.
    pub fn register_decider(&self, source: DeciderSource) -> Result<()> {
        self.register(ProviderConfig::decider(source))
    }

    pub fn build_demo(credentials: Arc<dyn CredentialStore>, include_github_copilot: bool) -> Self {
        let registry = Self::with_credentials(credentials);
        registry
            .register(ProviderConfig::deterministic())
            .expect("valid deterministic provider");
        registry
            .register(ProviderConfig::ollama(
                "http://127.0.0.1:11434",
                ModelId::new("llama3.2"),
            ))
            .expect("valid Ollama provider");
        registry
            .register(ProviderConfig::openai_compatible(
                "openai-compatible",
                "OpenAI-compatible gateway",
                "http://127.0.0.1:8000/v1/chat/completions",
                ModelDescriptor {
                    id: ModelId::new("openai-compatible/demo"),
                    provider: ProviderId::new("openai-compatible"),
                    display_name: "OpenAI-compatible demo model".to_owned(),
                    context_window: Some(16_384),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    capabilities: ModelCapabilities {
                        streaming: false,
                        tool_calling: true,
                        vision: false,
                        json_mode: true,
                    },
                },
                None,
            ))
            .expect("valid OpenAI-compatible provider");
        if include_github_copilot {
            registry
                .register(ProviderConfig::github_copilot(CredentialRef::new(
                    GITHUB_COPILOT_CREDENTIAL_REF,
                )))
                .expect("valid GitHub Copilot provider");
        }
        registry
    }

    pub fn register(&self, config: ProviderConfig) -> Result<()> {
        if config.id.as_str().trim().is_empty() {
            return Err(LoomError::invalid_request("provider id must not be empty"));
        }
        if config.models.is_empty() {
            return Err(LoomError::invalid_request(format!(
                "provider '{}' must expose at least one model",
                config.id.as_str()
            )));
        }
        if config
            .credential
            .as_ref()
            .is_some_and(|reference| reference.as_str().trim().is_empty())
        {
            return Err(LoomError::invalid_request(
                "provider credential reference must not be empty",
            ));
        }
        for model in &config.models {
            if model.id.as_str().trim().is_empty() || model.provider.as_str().trim().is_empty() {
                return Err(LoomError::invalid_request(
                    "provider models must have non-empty ids",
                ));
            }
            if config.kind == ProviderKind::Deterministic
                && model.id.as_str() != "deterministic/demo"
            {
                return Err(LoomError::invalid_request(
                    "the deterministic provider only supports model 'deterministic/demo'",
                ));
            }
        }
        self.configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .insert(config.id.clone(), config);
        Ok(())
    }

    pub fn register_openai_compatible(
        &self,
        id: impl Into<ProviderId>,
        display_name: impl Into<String>,
        endpoint: impl Into<String>,
        model: ModelDescriptor,
        credential: Option<CredentialRef>,
    ) -> Result<()> {
        self.register(ProviderConfig::openai_compatible(
            id,
            display_name,
            endpoint,
            model,
            credential,
        ))
    }

    pub fn register_ollama(
        &self,
        endpoint: impl Into<String>,
        model: impl Into<ModelId>,
    ) -> Result<()> {
        self.register(ProviderConfig::ollama(endpoint, model))
    }

    /// Registers an operator-supplied OpenAI-compatible provider, such as an
    /// OpenCode Go or OpenCode Zen gateway.
    ///
    /// The models keep the order they are given in, so the first one is the
    /// provider's default. Re-registering the same id keeps the credential
    /// reference, so changing an endpoint does not drop the stored key; the
    /// key itself is attached by [`ProviderRegistry::configure_api_key_provider`]
    /// and lives in the instance credential store.
    pub fn configure_openai_compatible_provider(
        &self,
        provider_id: ProviderId,
        endpoint: impl Into<String>,
        requested: Vec<ModelId>,
    ) -> Result<()> {
        if provider_id.as_str().trim().is_empty() {
            return Err(LoomError::invalid_request("provider id must not be empty"));
        }
        let endpoint = endpoint.into().trim().to_owned();
        if endpoint.is_empty() {
            return Err(LoomError::invalid_request(
                "provider endpoint must not be empty",
            ));
        }
        let mut models = Vec::new();
        for model in requested {
            let raw = model.as_str().trim();
            if raw.is_empty()
                || models
                    .iter()
                    .any(|existing: &ModelDescriptor| existing.id.as_str() == raw)
            {
                continue;
            }
            let mut descriptor = configured_gateway_descriptor(raw);
            descriptor.provider = provider_id.clone();
            models.push(descriptor);
        }
        let Some(default_model) = models.first().cloned() else {
            return Err(LoomError::invalid_request(
                "an OpenAI-compatible provider needs at least one model",
            ));
        };
        let existing = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get(&provider_id)
            .cloned();
        if let Some(existing) = &existing
            && existing.kind != ProviderKind::OpenAiCompatible
        {
            return Err(LoomError::invalid_request(format!(
                "provider '{}' is a built-in {} provider and cannot be redefined",
                provider_id.as_str(),
                provider_kind_name(existing.kind)
            )));
        }
        let mut config = ProviderConfig::openai_compatible(
            provider_id.clone(),
            provider_id.as_str(),
            endpoint,
            default_model,
            existing
                .as_ref()
                .and_then(|config| config.credential.clone()),
        );
        config.models = models;
        self.register(config)
    }

    /// Removes an operator-supplied OpenAI-compatible provider and the API key
    /// stored for it.
    ///
    /// A built-in provider is never removed: its configuration is part of the
    /// worker, and dropping it would also drop the models Loom seeds for it.
    pub fn remove_provider(&self, provider_id: &ProviderId) -> Result<()> {
        let config = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get(provider_id)
            .cloned()
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
        if config.kind != ProviderKind::OpenAiCompatible {
            return Err(LoomError::invalid_request(format!(
                "provider '{}' is a built-in {} provider and cannot be removed",
                provider_id.as_str(),
                provider_kind_name(config.kind)
            )));
        }
        if let Some(reference) = &config.credential
            && reference.as_str().starts_with("api-key:")
        {
            self.instance_credentials()?.remove(reference)?;
        }
        self.configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .remove(provider_id);
        self.health
            .lock()
            .map_err(|_| internal_lock_error("provider health"))?
            .remove(provider_id);
        Ok(())
    }

    pub fn register_github_copilot(&self, credential: impl Into<CredentialRef>) -> Result<()> {
        self.register(ProviderConfig::github_copilot(credential))
    }

    /// Stores the GitHub Copilot access token, registers the provider, and asks
    /// Copilot which models the account may call.
    ///
    /// The provider is registered with the `gpt-6-luna` placeholder first so a
    /// login always leaves a usable provider behind. Discovery replaces that
    /// catalog; a failure keeps the placeholder and is logged, because the
    /// sign-in itself succeeded and an account without a catalog is not a login
    /// error.
    pub fn configure_github_copilot(&self, access_token: String) -> Result<()> {
        self.configure_github_copilot_at(
            access_token,
            GITHUB_COPILOT_API_ENDPOINT,
            GITHUB_COPILOT_TOKEN_URL,
        )
    }

    /// [`ProviderRegistry::configure_github_copilot`] with the Copilot endpoints
    /// injected, so a test can serve discovery from a local fixture instead of
    /// reaching the real service.
    pub fn configure_github_copilot_at(
        &self,
        access_token: String,
        api_endpoint: impl Into<String>,
        token_endpoint: impl Into<String>,
    ) -> Result<()> {
        if access_token.trim().is_empty() {
            return Err(LoomError::invalid_request(
                "GitHub Copilot access token must not be empty",
            ));
        }
        let credential = CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF);
        self.credentials.store(&credential, access_token)?;
        let mut config = ProviderConfig::github_copilot(credential);
        config.endpoint = Some(api_endpoint.into());
        self.register(config)?;
        self.refresh_github_copilot_models_at(token_endpoint)
    }

    /// Replaces the registered GitHub Copilot catalog with the models Copilot
    /// reports for the stored credential.
    ///
    /// This is the start-up half of the login-time discovery: a worker that
    /// comes back holding a Copilot credential asks for the catalog again, so a
    /// model the account gained or lost since the last run is picked up. A
    /// failure is logged and leaves the catalog the registry already holds in
    /// place.
    pub fn refresh_github_copilot_models(&self) -> Result<()> {
        self.refresh_github_copilot_models_at(GITHUB_COPILOT_TOKEN_URL)
    }

    /// [`ProviderRegistry::refresh_github_copilot_models`] with the token
    /// endpoint injected, so a start-up test can serve discovery from a local
    /// fixture instead of reaching the real service.
    pub fn refresh_github_copilot_models_at(
        &self,
        token_endpoint: impl Into<String>,
    ) -> Result<()> {
        let token_endpoint = token_endpoint.into();
        self.refresh_github_copilot_catalog(&token_endpoint)
    }

    fn refresh_github_copilot_catalog(&self, token_endpoint: &str) -> Result<()> {
        let provider_id = ProviderId::new(GITHUB_COPILOT_PROVIDER_ID);
        let config = match self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get(&provider_id)
        {
            Some(config) => config.clone(),
            None => return Ok(()),
        };
        let Some(reference) = config.credential.as_ref() else {
            return Ok(());
        };
        // A worker that has never signed in still holds the provider entry so a
        // person can configure it, so an unresolvable credential is the normal
        // signed-out state rather than a discovery failure.
        let Ok(github_token) = self.resolve_credential(reference) else {
            return Ok(());
        };
        let provider = GitHubCopilotProvider::with_endpoints(
            config
                .endpoint
                .as_deref()
                .unwrap_or(GITHUB_COPILOT_API_ENDPOINT),
            token_endpoint,
            github_token,
            config
                .models
                .first()
                .cloned()
                .unwrap_or_else(github_copilot_descriptor),
        );
        let models = match provider.discover_models() {
            Ok(models) => models,
            Err(error) => {
                log::warn!(
                    "[loom-providers] GitHub Copilot model discovery failed, keeping the {} \
                     registered model(s): {}",
                    config.models.len(),
                    error.message
                );
                return Ok(());
            }
        };
        log::info!(
            "[loom-providers] discovered {} GitHub Copilot model(s)",
            models.len()
        );
        if let Some(config) = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get_mut(&provider_id)
        {
            config.models = models;
        }
        Ok(())
    }

    /// Attach a user supplied API key to an already registered API-key provider.
    /// Each setup gets a new opaque credential reference, so separate backend
    /// registries never share ownership through a predictable global key name.
    pub fn configure_api_key_provider(
        &self,
        provider_id: &ProviderId,
        api_key: String,
    ) -> Result<()> {
        if api_key.trim().is_empty() {
            return Err(LoomError::invalid_request(
                "provider API key must not be empty",
            ));
        }
        let credentials = self.instance_credentials()?;
        let reference = CredentialRef::new(format!(
            "api-key:{}:{}",
            provider_id.as_str(),
            loom_core::RequestId::new()
        ));
        let mut configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        let config = configurations
            .get_mut(provider_id)
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
        if !matches!(
            config.kind,
            ProviderKind::OpenAi | ProviderKind::OpenAiCompatible | ProviderKind::DeepSeek
        ) {
            return Err(LoomError::invalid_request(
                "API keys can only be configured for API-key providers",
            ));
        }
        credentials.store(&reference, api_key)?;
        let previous = config.credential.replace(reference);
        drop(configurations);
        // A replaced installation-scoped key is dead weight; drop it so
        // rotating a key does not leave the old secret behind.
        if let Some(previous) = previous
            && previous.as_str().starts_with("api-key:")
            && let Err(error) = credentials.remove(&previous)
        {
            // The new key is stored and selected; a leftover old secret is not
            // worth failing the rotation the user asked for.
            log::warn!(
                "[loom-providers] rotated API key for '{}' but could not remove the previous \
                 credential: {}",
                provider_id.as_str(),
                error.message
            );
        }
        Ok(())
    }

    /// Ensures `provider_id` is configured with `api_key`, keeping the
    /// existing `CredentialRef` unchanged when the stored secret already
    /// matches (so restarts and fleet syncs do not churn credential IDs).
    pub fn ensure_api_key_provider(&self, provider_id: &ProviderId, api_key: String) -> Result<()> {
        if let Ok(credentials) = self.instance_credentials()
            && let Ok(configurations) = self.configurations.lock()
            && let Some(existing_ref) = configurations
                .get(provider_id)
                .and_then(|config| config.credential.as_ref())
            && credentials
                .resolve(existing_ref)
                .is_ok_and(|stored| stored == api_key)
        {
            return Ok(());
        }
        self.configure_api_key_provider(provider_id, api_key)
    }

    /// Drops the API key configured for `provider_id`, leaving the provider in
    /// the catalog so it can be configured again. Returns whether a key was
    /// present. Only API-key providers may be cleared.
    pub fn remove_api_key_provider(&self, provider_id: &ProviderId) -> Result<bool> {
        let reference = {
            let configurations = self
                .configurations
                .lock()
                .map_err(|_| internal_lock_error("provider configuration"))?;
            let config = configurations
                .get(provider_id)
                .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
            if !matches!(
                config.kind,
                ProviderKind::OpenAi | ProviderKind::OpenAiCompatible | ProviderKind::DeepSeek
            ) {
                return Err(LoomError::invalid_request(
                    "API keys can only be removed from API-key providers",
                ));
            }
            config.credential.clone()
        };
        let Some(reference) = reference else {
            return Ok(false);
        };
        // Only installation-scoped keys are safe to erase: a legacy reference
        // may be shared by another backend that has not migrated it yet.
        if reference.as_str().starts_with("api-key:") {
            self.instance_credentials()?.remove(&reference)?;
        }
        let mut configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        if let Some(config) = configurations.get_mut(provider_id) {
            config.credential = None;
        }
        Ok(true)
    }

    /// Resolves the GitHub token used for repository operations (clone, browse,
    /// push, and pull requests). Prefers the repository-scoped credential
    /// obtained from the GitHub CLI OAuth app and falls back to the Copilot
    /// token, which can only browse public repositories. Callers must keep this
    /// token backend-only.
    pub fn github_account_token(&self) -> Result<String> {
        self.github_repository_token().or_else(|_| {
            self.credentials
                .resolve(&CredentialRef::new(GITHUB_COPILOT_CREDENTIAL_REF))
        })
    }

    /// Resolves the repository-scoped GitHub credential, if one is configured.
    pub fn github_repository_token(&self) -> Result<String> {
        self.credentials
            .resolve(&CredentialRef::new(GITHUB_REPOSITORY_CREDENTIAL_REF))
    }

    /// Stores a repository-scoped GitHub token obtained from the GitHub CLI
    /// OAuth app device flow. This token authorizes clone, push, and pull
    /// requests on the worker, which has no ambient Git credentials. The device
    /// login requests the `workflow` scope alongside `repo`, because GitHub
    /// rejects a push that creates or updates `.github/workflows/**` from a
    /// credential that lacks it.
    pub fn configure_github_repository(&self, access_token: String) -> Result<()> {
        if access_token.trim().is_empty() {
            return Err(LoomError::invalid_request(
                "GitHub repository access token must not be empty",
            ));
        }
        self.credentials.store(
            &CredentialRef::new(GITHUB_REPOSITORY_CREDENTIAL_REF),
            access_token,
        )
    }

    /// Whether the connected GitHub account is authorized for writes and pull
    /// requests. Disabled until the user opts in. Stored next to the GitHub
    /// credential so the grant survives restarts.
    pub fn github_write_access(&self) -> bool {
        self.credentials
            .resolve(&CredentialRef::new(GITHUB_WRITE_ACCESS_CREDENTIAL_REF))
            .map(|value| value == "true")
            .unwrap_or(false)
    }

    pub fn set_github_write_access(&self, enabled: bool) -> Result<()> {
        self.credentials.store(
            &CredentialRef::new(GITHUB_WRITE_ACCESS_CREDENTIAL_REF),
            if enabled { "true" } else { "false" }.to_owned(),
        )
    }

    pub fn add_model(&self, provider_id: &ProviderId, model: ModelDescriptor) -> Result<()> {
        if model.id.as_str().trim().is_empty() || model.provider.as_str().trim().is_empty() {
            return Err(LoomError::invalid_request(
                "provider model must have a non-empty id",
            ));
        }
        let mut configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        let config = configurations
            .get_mut(provider_id)
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
        if config.models.iter().any(|existing| existing.id == model.id) {
            return Err(LoomError::conflict(format!(
                "provider '{}' already exposes model '{}'",
                provider_id.as_str(),
                model.id.as_str()
            )));
        }
        config.models.push(model);
        Ok(())
    }

    pub fn list_providers(&self) -> Result<Vec<ProviderSummary>> {
        let configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        let health = self
            .health
            .lock()
            .map_err(|_| internal_lock_error("provider health"))?;
        let usage_limits = self
            .usage_limits
            .lock()
            .map_err(|_| internal_lock_error("provider usage limits"))?;
        Ok(configurations
            .values()
            .filter(|config| self.is_configured(config))
            .map(|config| ProviderSummary {
                id: config.id.clone(),
                kind: config.kind,
                display_name: config.display_name.clone(),
                models: config.models.clone(),
                credential_id: config
                    .credential
                    .as_ref()
                    .map(|reference| reference.as_str().to_owned()),
                api_key_configurable: matches!(
                    config.kind,
                    ProviderKind::OpenAi | ProviderKind::OpenAiCompatible | ProviderKind::DeepSeek
                ),
                health: health.get(&config.id).cloned().unwrap_or_default(),
                usage_limits: usage_limits.get(&config.id).cloned(),
            })
            .collect())
    }

    pub fn list_models(&self) -> Result<Vec<ModelDescriptor>> {
        let configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        Ok(configurations
            .values()
            .filter(|config| self.is_usable(config))
            // The decider answers one decision request, never a chat request, so
            // its descriptor stays out of the catalog a run selects a model from.
            .filter(|config| !config.is_decider())
            .flat_map(|config| config.models.iter().cloned())
            .collect())
    }

    pub fn is_configured(&self, config: &ProviderConfig) -> bool {
        config
            .credential
            .as_ref()
            .is_none_or(|reference| self.resolve_credential(reference).is_ok())
    }

    /// Whether a provider can serve model requests. Official API providers
    /// still appear in `list_providers` for setup, but their seeded models are
    /// only catalogued once a credential is stored.
    fn is_usable(&self, config: &ProviderConfig) -> bool {
        if config.is_decider() {
            // The enablement gate for every Jev surface: without a stored key no
            // call can succeed, so the decider is unusable and Jev is absent.
            return config.credential.is_some() && self.is_configured(config);
        }
        self.is_configured(config)
            && (!config.kind.requires_credential() || config.credential.is_some())
    }

    /// Whether the decider can answer on this worker, which is the gate the Jev
    /// switches are ANDed with before any of them takes effect.
    pub fn decider_available(&self) -> Result<bool> {
        Ok(self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .values()
            .any(|config| config.is_decider() && self.is_usable(config)))
    }

    /// The decision client for the configured decider entry, or `None` when no
    /// key resolves.
    ///
    /// The key is resolved here, at use, and only held by the returned client:
    /// a replaced key is picked up by the next call and nothing exposes it. A
    /// keyless entry returns `None` instead of a client that cannot answer.
    pub fn decider(&self) -> Result<Option<Arc<dyn DecisionProvider>>> {
        let config = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .values()
            .find(|config| config.is_decider() && self.is_usable(config))
            .cloned();
        let Some(config) = config else {
            return Ok(None);
        };
        let Some(reference) = config.credential.as_ref() else {
            return Ok(None);
        };
        let api_key = self.resolve_credential(reference)?;
        decider_from_config(&config, api_key).map(Some)
    }

    pub fn models(&self) -> Result<Vec<ModelDescriptor>> {
        self.list_models()
    }

    pub fn discover_models(&self, provider_id: &ProviderId) -> Result<Vec<ModelDescriptor>> {
        let config = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get(provider_id)
            .cloned()
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
        if config.kind == ProviderKind::Deterministic {
            return Ok(config.models);
        }
        if config.kind == ProviderKind::ClaudeCode {
            // The CLI takes a fixed set of `--model` aliases and has no
            // endpoint to ask.
            return Ok(config.models);
        }
        if config.kind == ProviderKind::Antigravity {
            // `agy` lists its models once it is signed in; until then the
            // default model is the one to offer.
            let binary = PathBuf::from(config.endpoint.as_deref().unwrap_or("agy"));
            let models = match crate::antigravity::discover(&binary) {
                Ok(models) => models,
                Err(error) => {
                    log::warn!("could not ask agy for its models: {}", error.message);
                    return Ok(config.models);
                }
            };
            self.configurations
                .lock()
                .map_err(|_| internal_lock_error("provider configuration"))?
                .get_mut(provider_id)
                .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?
                .models = models.clone();
            if let Some(limits) = crate::antigravity::query_usage(&binary, false) {
                let _ = self.record_usage_limits(provider_id.clone(), limits);
            }
            return Ok(models);
        }
        if config.is_decider() {
            // The decision endpoint publishes no model catalog, and the entry
            // declares the model it answers under, so discovery never calls it.
            return Ok(config.models);
        }
        if config.kind == ProviderKind::GitHubCopilot {
            let provider = self.create_github_copilot_provider(&config)?;
            let models = provider.discover_models()?;
            self.configurations
                .lock()
                .map_err(|_| internal_lock_error("provider configuration"))?
                .get_mut(provider_id)
                .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?
                .models = models.clone();
            return Ok(models);
        }
        let endpoint = config.endpoint.as_deref().ok_or_else(|| {
            LoomError::invalid_request(format!(
                "provider '{}' has no endpoint",
                provider_id.as_str()
            ))
        })?;
        let credential = config
            .credential
            .as_ref()
            .map(|reference| self.resolve_credential(reference))
            .transpose()?
            .unwrap_or_default();
        // Credentials are attached only to the backend request.
        let mut headers = Vec::new();
        if !credential.is_empty() {
            headers.push(("Authorization", format!("Bearer {credential}")));
        }
        let (status, body) = run_async(request_json(
            reqwest::Method::GET,
            &health_endpoint(endpoint),
            &headers,
            None,
        ))?;
        if status >= 400 {
            return Err(normalize_provider_error(provider_id.as_str(), status));
        }
        let models = body
            .get("data")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::ProviderInvalidResponse,
                    format!(
                        "{} model discovery did not contain a data array",
                        provider_id.as_str()
                    ),
                    false,
                )
            })?
            .iter()
            .filter(|model| {
                config.kind != ProviderKind::OpenAi
                    || model
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(openai_model_supported)
            })
            .map(|model| {
                let id = model
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        LoomError::new(
                            ErrorCode::ProviderInvalidResponse,
                            "provider model discovery returned a model without an id",
                            false,
                        )
                    })?;
                Ok(ModelDescriptor {
                    id: ModelId::new(id),
                    provider: provider_id.clone(),
                    display_name: id.to_owned(),
                    context_window: discovered_context_window(model)
                        .or_else(|| {
                            config
                                .models
                                .iter()
                                .find(|configured| configured.id.as_str() == id)
                                .and_then(|configured| configured.context_window)
                        })
                        // The official OpenAI API publishes no window, so fall back
                        // to the declared family table there. A gateway or local
                        // runtime may serve the same name with a different real
                        // window, so the table does not apply to those kinds.
                        .or_else(|| {
                            (config.kind == ProviderKind::OpenAi)
                                .then_some(id)
                                .and_then(declared_context_window)
                        })
                        // The official DeepSeek API publishes no window either;
                        // without one the run falls back to 8,192 tokens, which
                        // a project child's instructions and tools exceed.
                        .or_else(|| {
                            (config.kind == ProviderKind::DeepSeek)
                                .then_some(loom_model::DEEPSEEK_CONTEXT_WINDOW)
                        }),
                    max_input_tokens: discovered_input_tokens(model).or_else(|| {
                        config
                            .models
                            .iter()
                            .find(|configured| configured.id.as_str() == id)
                            .and_then(|configured| configured.max_input_tokens)
                    }),
                    max_output_tokens: discovered_output_tokens(model).or_else(|| {
                        config
                            .models
                            .iter()
                            .find(|configured| configured.id.as_str() == id)
                            .and_then(|configured| configured.max_output_tokens)
                    }),
                    capabilities: config
                        .models
                        .first()
                        .map_or_else(ModelCapabilities::default, |model| {
                            model.capabilities.clone()
                        }),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if models.is_empty() {
            return Err(LoomError::new(
                ErrorCode::ProviderInvalidResponse,
                format!(
                    "{} model discovery returned no models",
                    provider_id.as_str()
                ),
                false,
            ));
        }
        self.configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get_mut(provider_id)
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?
            .models = models.clone();
        Ok(models)
    }

    /// Resolve once against configured providers, including unavailable ones:
    /// a missing credential must never silently reroute an explicit selection.
    ///
    /// A model id is read three ways, in this order:
    ///
    /// 1. The versioned `loom:model:v1:` selector pins one provider.
    /// 2. A raw id a provider offers is used as it is, so an id that contains a
    ///    slash (`deterministic/demo`) keeps its meaning and a raw id two
    ///    providers offer stays the ambiguity it always was.
    /// 3. Only when no provider offers the whole value, `provider/model` names
    ///    that provider's own model, which is how a person types a selection
    ///    (`loom-cli run --model opencode-go/gpt-6-luna`).
    fn resolve_model(&self, model: &ModelId) -> Result<(ProviderConfig, ModelDescriptor)> {
        let configurations = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?;
        let selection = model.provider_model();
        let raw = selection.as_ref().map_or(model, |(_, raw)| raw);
        let mut matches = configurations
            .values()
            .filter(|config| selection.as_ref().is_none_or(|(id, _)| &config.id == id))
            .filter_map(|config| {
                config
                    .models
                    .iter()
                    .find(|item| &item.id == raw)
                    .map(|descriptor| (config, descriptor))
            });
        let mut chosen = matches.next();
        if chosen.is_none()
            && selection.is_none()
            && let Some((config, descriptor)) = qualified_selection(&configurations, model.as_str())
        {
            chosen = Some((config, descriptor));
        }
        let Some((config, descriptor)) = chosen else {
            return Err(LoomError::new(
                ErrorCode::ProviderUnavailable,
                not_configured_message(&configurations, model),
                false,
            ));
        };
        if matches.next().is_some() {
            let providers = configurations
                .values()
                .filter(|config| config.models.iter().any(|item| &item.id == raw))
                .map(|config| ModelId::for_provider(&config.id, raw).as_str().to_owned())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(LoomError::invalid_request(format!(
                "model '{}' is ambiguous; select an explicit provider-qualified model: {providers}",
                model.as_str()
            )));
        }
        let mut descriptor = descriptor.clone();
        descriptor.provider = config.id.clone();
        Ok((config.clone(), descriptor))
    }

    pub fn describe_model(&self, model: &ModelId) -> Result<ModelDescriptor> {
        let (_, mut descriptor) = self.resolve_model(model)?;
        descriptor.id = model.clone();
        Ok(descriptor)
    }

    pub fn negotiate_capabilities(
        &self,
        model: &ModelId,
        requested: ModelCapabilities,
    ) -> Result<ModelCapabilities> {
        Ok(self
            .describe_model(model)?
            .capabilities
            .intersect(requested))
    }

    pub fn create_provider(&self, model: &ModelId) -> Result<Box<dyn ModelProvider>> {
        self.create_provider_at(model, 0)
    }

    pub fn provider(&self, model: &ModelId) -> Result<Box<dyn ModelProvider>> {
        self.create_provider(model)
    }

    pub fn create_provider_at(
        &self,
        model: &ModelId,
        deterministic_cursor: usize,
    ) -> Result<Box<dyn ModelProvider>> {
        self.create_provider_with_credential(model, deterministic_cursor, None, None)
    }

    /// Creates the provider that serves `model` for `session`.
    ///
    /// The session id is carried into the adapter, so a gateway that keeps an
    /// upstream conversation per session can be told which one a request
    /// belongs to. A provider that has no use for it behaves exactly as
    /// [`ProviderRegistry::create_provider`].
    pub fn create_provider_for_session(
        &self,
        session: AgentSessionId,
        model: &ModelId,
        deterministic_cursor: usize,
        pinned_secret: Option<String>,
    ) -> Result<Box<dyn ModelProvider>> {
        self.create_provider_with_credential(
            model,
            deterministic_cursor,
            pinned_secret,
            Some(session),
        )
    }

    /// The provider id that serves `model`.
    pub fn provider_id_for_model(&self, model: &ModelId) -> Result<ProviderId> {
        Ok(self.resolve_model(model)?.0.id)
    }

    /// Creates a provider for `model`, authenticating with `secret` instead of
    /// the provider's configured credential when one is given.
    ///
    /// The caller resolves a pinned secret itself, so a pinned credential that
    /// is missing fails before this call and never falls back to the
    /// configured credential.
    pub fn create_provider_with_secret(
        &self,
        model: &ModelId,
        deterministic_cursor: usize,
        secret: Option<String>,
    ) -> Result<Box<dyn ModelProvider>> {
        self.create_provider_with_credential(model, deterministic_cursor, secret, None)
    }

    fn create_provider_with_credential(
        &self,
        model: &ModelId,
        deterministic_cursor: usize,
        pinned_secret: Option<String>,
        session: Option<AgentSessionId>,
    ) -> Result<Box<dyn ModelProvider>> {
        let (config, descriptor) = self.resolve_model(model)?;
        let resolve_secret = |config: &ProviderConfig| -> Result<String> {
            if let Some(secret) = &pinned_secret {
                return Ok(secret.clone());
            }
            Ok(config
                .credential
                .as_ref()
                .map(|reference| self.resolve_credential(reference))
                .transpose()?
                .unwrap_or_default())
        };
        let mut selector_descriptor = descriptor.clone();
        selector_descriptor.id = model.clone();
        let provider: Box<dyn ModelProvider> = match config.kind {
            ProviderKind::Deterministic => {
                Box::new(DeterministicProvider::demo().with_cursor(deterministic_cursor))
            }
            ProviderKind::OpenAiCompatible => {
                let endpoint = config.endpoint.as_deref().ok_or_else(|| {
                    LoomError::invalid_request(format!(
                        "provider '{}' has no endpoint",
                        config.id.as_str()
                    ))
                })?;
                let secret = resolve_secret(&config)?;
                let mut provider =
                    OpenAiCompatibleProvider::with_descriptor(endpoint, secret, descriptor);
                // A gateway is the one provider kind that may keep one
                // upstream conversation per Loom session.
                if let Some(session) = session {
                    provider = provider.with_session(session.to_string());
                }
                Box::new(provider)
            }

            ProviderKind::OpenAi => {
                let endpoint = config.endpoint.as_deref().unwrap_or(OPENAI_API_ENDPOINT);
                let secret = resolve_secret(&config)?;
                Box::new(OpenAiCompatibleProvider::with_descriptor(
                    endpoint, secret, descriptor,
                ))
            }

            ProviderKind::Ollama => {
                let endpoint = config.endpoint.as_deref().ok_or_else(|| {
                    LoomError::invalid_request(format!(
                        "provider '{}' has no endpoint",
                        config.id.as_str()
                    ))
                })?;
                Box::new(OllamaProvider::with_descriptor(endpoint, descriptor))
            }
            ProviderKind::DeepSeek => {
                let endpoint = config.endpoint.as_deref().unwrap_or(DEEPSEEK_API_ENDPOINT);
                let secret = resolve_secret(&config)?;
                Box::new(OpenAiCompatibleProvider::with_descriptor(
                    endpoint, secret, descriptor,
                ))
            }
            ProviderKind::ClaudeCode => Box::new(ClaudeCodeProvider::new(
                descriptor,
                config.endpoint.as_deref().unwrap_or("claude"),
            )),
            ProviderKind::Antigravity => Box::new(AntigravityProvider::new(
                descriptor,
                config.endpoint.as_deref().unwrap_or("agy"),
            )),
            ProviderKind::GitHubCopilot => Box::new(
                match pinned_secret.clone() {
                    Some(secret) => self.github_copilot_provider_with_token(&config, secret),
                    None => self.create_github_copilot_provider(&config)?,
                }
                .with_model_descriptor(descriptor),
            ),
        };
        Ok(Box::new(SelectedModelProvider {
            descriptor: selector_descriptor,
            inner: Box::new(AccountingProvider {
                inner: provider,
                ledger: Arc::clone(&self.usage),
                input_cost_micros_per_1k: config.input_cost_micros_per_1k,
                output_cost_micros_per_1k: config.output_cost_micros_per_1k,
            }),
        }))
    }

    pub fn create_github_copilot_provider(
        &self,
        config: &ProviderConfig,
    ) -> Result<GitHubCopilotProvider> {
        let credential = config.credential.as_ref().ok_or_else(|| {
            LoomError::new(
                ErrorCode::ProviderAuthentication,
                format!(
                    "provider '{}' has no configured credential",
                    config.id.as_str()
                ),
                false,
            )
        })?;
        let github_token = self.resolve_credential(credential)?;
        Ok(self.github_copilot_provider_with_token(config, github_token))
    }

    fn github_copilot_provider_with_token(
        &self,
        config: &ProviderConfig,
        github_token: String,
    ) -> GitHubCopilotProvider {
        let endpoint = config
            .endpoint
            .as_deref()
            .unwrap_or(GITHUB_COPILOT_API_ENDPOINT);
        GitHubCopilotProvider::with_descriptor(
            endpoint,
            github_token,
            config
                .models
                .first()
                .cloned()
                .unwrap_or_else(github_copilot_descriptor),
        )
    }

    pub fn pricing(&self, model: &ModelId) -> Result<(u64, u64)> {
        let (config, _) = self.resolve_model(model)?;
        Ok((
            config.input_cost_micros_per_1k,
            config.output_cost_micros_per_1k,
        ))
    }

    pub fn export_configs(&self) -> Result<Vec<ProviderConfig>> {
        Ok(self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .values()
            .cloned()
            .collect())
    }

    pub fn restore_configs(&self, configs: Vec<ProviderConfig>) -> Result<()> {
        let existing = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .clone();
        for mut config in configs {
            if let Some(current) = existing.get(&config.id) {
                if config.kind == ProviderKind::GitHubCopilot
                    && config.models.len() <= 1
                    && config
                        .models
                        .first()
                        .is_none_or(|model| model.id.as_str() == GITHUB_COPILOT_DEFAULT_MODEL)
                {
                    // The saved catalog is only the placeholder, so a catalog
                    // this process already discovered is the fresher one.
                    continue;
                }
                if config.kind != current.kind {
                    continue;
                }
                let restores_catalog = matches!(
                    config.kind,
                    ProviderKind::GitHubCopilot | ProviderKind::Antigravity
                );
                if !restores_catalog
                    && (!matches!(
                        config.kind,
                        ProviderKind::OpenAi
                            | ProviderKind::OpenAiCompatible
                            | ProviderKind::DeepSeek
                    ) || config.credential.is_none())
                {
                    continue;
                }
                if config.kind == ProviderKind::GitHubCopilot
                    && current.credential != config.credential
                {
                    continue;
                }
                if config
                    .credential
                    .as_ref()
                    .is_some_and(|reference| self.resolve_credential(reference).is_err())
                {
                    continue;
                }
            } else if config
                .credential
                .as_ref()
                .is_none_or(|reference| self.resolve_credential(reference).is_err())
            {
                continue;
            }
            if config.kind == ProviderKind::GitHubCopilot {
                config.models = restored_github_copilot_catalog(&config.models);
            } else if config.kind == ProviderKind::Antigravity
                && let Some(current) = existing.get(&config.id)
            {
                // The freshly resolved harness binary is authoritative; the
                // persisted configuration only contributes the model catalog
                // `agy` listed before the restart.
                config.models = restored_antigravity_catalog(&config.models, &current.models);
                config.endpoint = current.endpoint.clone();
            } else if let Some(current) = existing.get(&config.id)
                && current.kind == config.kind
            {
                // Persisted configurations can predate a built-in descriptor
                // gaining a limit (for example a provider's maximum output
                // tokens). Fill only the missing values so an existing install
                // picks up the corrected cap without discarding user choices.
                fill_missing_model_limits(&mut config, current);
            }
            self.register(config)?;
        }
        Ok(())
    }

    pub fn export_health(&self) -> Result<BTreeMap<ProviderId, ProviderHealth>> {
        Ok(self
            .health
            .lock()
            .map_err(|_| internal_lock_error("provider health"))?
            .clone())
    }

    pub fn restore_health(&self, health: BTreeMap<ProviderId, ProviderHealth>) -> Result<()> {
        *self
            .health
            .lock()
            .map_err(|_| internal_lock_error("provider health"))? = health;
        Ok(())
    }

    /// Keeps the limits `provider_id` just reported, replacing older ones.
    pub fn record_usage_limits(&self, provider_id: ProviderId, limits: UsageLimits) -> Result<()> {
        self.usage_limits
            .lock()
            .map_err(|_| internal_lock_error("provider usage limits"))?
            .insert(provider_id, limits);
        Ok(())
    }

    pub fn export_usage_limits(&self) -> Result<BTreeMap<ProviderId, UsageLimits>> {
        Ok(self
            .usage_limits
            .lock()
            .map_err(|_| internal_lock_error("provider usage limits"))?
            .clone())
    }

    pub fn restore_usage_limits(&self, limits: BTreeMap<ProviderId, UsageLimits>) -> Result<()> {
        *self
            .usage_limits
            .lock()
            .map_err(|_| internal_lock_error("provider usage limits"))? = limits;
        Ok(())
    }

    pub fn usage(&self) -> Result<UsageLedger> {
        Ok(self
            .usage
            .lock()
            .map_err(|_| internal_lock_error("provider usage"))?
            .clone())
    }

    pub fn restore_usage(&self, ledger: UsageLedger) -> Result<()> {
        *self
            .usage
            .lock()
            .map_err(|_| internal_lock_error("provider usage"))? = ledger;
        Ok(())
    }

    pub fn health(&self, provider_id: &ProviderId) -> Result<ProviderHealth> {
        Ok(self
            .health
            .lock()
            .map_err(|_| internal_lock_error("provider health"))?
            .get(provider_id)
            .cloned()
            .unwrap_or_default())
    }

    pub fn check_health(&self, provider_id: &ProviderId) -> Result<ProviderHealth> {
        let config = self
            .configurations
            .lock()
            .map_err(|_| internal_lock_error("provider configuration"))?
            .get(provider_id)
            .cloned()
            .ok_or_else(|| LoomError::not_found("provider", provider_id.as_str()))?;
        let model = config.models.first().ok_or_else(|| {
            LoomError::new(
                ErrorCode::ProviderUnavailable,
                format!("provider '{}' has no models", provider_id.as_str()),
                false,
            )
        })?;
        let result = self
            .create_provider(&ModelId::for_provider(provider_id, &model.id))
            .and_then(|mut provider| provider.health_check());
        let ok = result.is_ok();
        let summary = {
            let mut health = self
                .health
                .lock()
                .map_err(|_| internal_lock_error("provider health"))?;
            let current = health.entry(provider_id.clone()).or_default();
            current.checked_at = Some(Timestamp::now());
            match result {
                Ok(()) => {
                    current.state = ProviderHealthState::Healthy;
                    current.consecutive_failures = 0;
                    current.last_error = None;
                }
                Err(error) => {
                    current.consecutive_failures = current.consecutive_failures.saturating_add(1);
                    current.state = if error.retryable {
                        ProviderHealthState::Degraded
                    } else {
                        ProviderHealthState::Unavailable
                    };
                    current.last_error = Some(error);
                }
            }
            current.clone()
        };
        if ok && config.kind == ProviderKind::Antigravity {
            let binary = PathBuf::from(config.endpoint.as_deref().unwrap_or("agy"));
            // `health_check()` already refreshed the usage cache from `agy usage`.
            if let Some(limits) = crate::antigravity::query_usage(&binary, false) {
                let _ = self.record_usage_limits(provider_id.clone(), limits);
            }
        }
        Ok(summary)
    }

    pub fn health_check(&self, provider_id: &ProviderId) -> Result<ProviderHealth> {
        self.check_health(provider_id)
    }
}

/// The catalog a persisted GitHub Copilot configuration restores.
///
/// A successful discovery persists the models Copilot reported, so a restart
/// keeps them instead of reverting to the `gpt-6-luna` placeholder. The saved
/// list is only trusted while every entry claims the Copilot provider and
/// carries an id: a mangled list falls back to the placeholder rather than
/// cataloguing a model that cannot be called.
fn restored_github_copilot_catalog(models: &[ModelDescriptor]) -> Vec<ModelDescriptor> {
    let trusted = !models.is_empty()
        && models.iter().all(|model| {
            model.provider.as_str() == GITHUB_COPILOT_PROVIDER_ID
                && !model.id.as_str().trim().is_empty()
        });
    if trusted {
        models.to_vec()
    } else {
        vec![github_copilot_descriptor()]
    }
}

/// The catalog a persisted Antigravity configuration restores.
///
/// A successful discovery persists the models `agy` listed, so a restart keeps
/// them instead of reverting to the `antigravity:default` placeholder. The saved
/// list is trusted only while it still starts with the default model and every
/// entry claims the Antigravity provider with a non-empty id: a mangled list
/// falls back to the configured models.
fn restored_antigravity_catalog(
    models: &[ModelDescriptor],
    configured: &[ModelDescriptor],
) -> Vec<ModelDescriptor> {
    let trusted = models
        .first()
        .is_some_and(|model| model.id.as_str() == loom_model::ANTIGRAVITY_DEFAULT_MODEL)
        && models.iter().all(|model| {
            model.provider.as_str() == ANTIGRAVITY_PROVIDER_ID
                && !model.id.as_str().trim().is_empty()
        });
    if trusted {
        models.to_vec()
    } else {
        configured.to_vec()
    }
}

mod accounting;
pub use accounting::AccountingProvider;
use accounting::*;

#[cfg(test)]
mod tests;
