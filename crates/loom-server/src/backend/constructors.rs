use super::*;

impl InProcessBackend {
    pub fn new() -> Arc<Self> {
        Self::with_provider_registry(ProviderRegistry::demo())
    }

    pub fn new_with_github_copilot() -> Result<Arc<Self>> {
        Self::new_with_github_copilot_named(None)
    }

    /// [`InProcessBackend::new_with_github_copilot`] with an operator-set node
    /// name, which replaces the derived `hostname · short-id` display name that
    /// clients show. Validation belongs to
    /// [`crate::resolve_node_name`], so `node_name` is used as given.
    pub fn new_with_github_copilot_named(node_name: Option<&str>) -> Result<Arc<Self>> {
        let credentials = github_copilot_credentials()?;
        Self::with_provider_registry_persistent_credentials_named(
            ProviderRegistry::configured(credentials)?,
            None,
            node_name,
        )
    }

    pub fn demo_with_github_copilot() -> Result<Arc<Self>> {
        let credentials = github_copilot_credentials()?;
        Self::with_provider_registry_persistent_credentials(
            ProviderRegistry::demo_with_credentials(credentials),
            None,
        )
    }

    /// The in-memory backend that serves the demo registry: `deterministic/demo`
    /// plus the local OpenAI-compatible demo model, with no GitHub Copilot entry
    /// so a headless worker's tests and local automation need no credential at
    /// all. `node_name` follows the same rule as
    /// [`InProcessBackend::new_with_github_copilot_named`].
    pub fn new_with_demo_named(node_name: Option<&str>) -> Result<Arc<Self>> {
        Self::with_provider_registry_and_persistence_named(
            ProviderRegistry::demo(),
            None,
            node_name,
        )
    }

    /// [`InProcessBackend::new_with_demo_named`] with durable state at `path`.
    pub fn new_persistent_with_demo_named(
        path: impl Into<PathBuf>,
        node_name: Option<&str>,
    ) -> Result<Arc<Self>> {
        Self::with_provider_registry_persistent_credentials_named(
            ProviderRegistry::demo(),
            Some(path.into()),
            node_name,
        )
    }

    pub fn with_models(models: Vec<ModelDescriptor>) -> Arc<Self> {
        let credentials = Arc::new(loom_providers::InMemoryCredentialStore::default());
        let providers = ProviderRegistry::with_credentials(credentials);
        for model in &models {
            let existing_provider = providers
                .list_models()
                .unwrap_or_else(|error| panic!("could not inspect provider models: {error}"))
                .iter()
                .any(|existing| existing.provider == model.provider);
            if existing_provider {
                if model.provider.as_str() == "deterministic" {
                    panic!(
                        "deterministic provider only supports model '{}'",
                        deterministic_descriptor().id.as_str()
                    );
                }
                providers
                    .add_model(&model.provider, model.clone())
                    .unwrap_or_else(|error| panic!("could not add provider model: {error}"));
                continue;
            }
            let result = if model.provider.as_str() == "deterministic" {
                providers.register(ProviderConfig::deterministic())
            } else if model.provider.as_str() == "ollama" {
                providers.register(ProviderConfig::ollama(
                    "http://127.0.0.1:11434",
                    model.id.clone(),
                ))
            } else {
                providers.register(ProviderConfig::openai_compatible(
                    model.provider.clone(),
                    "OpenAI-compatible model",
                    "http://127.0.0.1:8000/v1/chat/completions",
                    model.clone(),
                    None,
                ))
            };
            result.unwrap_or_else(|error| panic!("could not register provider model: {error}"));
        }
        Self::with_provider_registry_and_persistence(providers, None)
            .unwrap_or_else(|error| panic!("could not configure providers: {error}"))
    }

    pub fn with_openai_compatible(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<ModelId>,
    ) -> Arc<Self> {
        let descriptor = openai_compatible_descriptor(model.into());
        let credentials = Arc::new(loom_providers::InMemoryCredentialStore::default());
        credentials.insert(CredentialRef::new("legacy-openai"), api_key.into());
        let providers = ProviderRegistry::with_credentials(credentials);
        let config = ProviderConfig::openai_compatible(
            "openai-compatible",
            "OpenAI-compatible model",
            endpoint,
            descriptor,
            Some(CredentialRef::new("legacy-openai")),
        );
        providers
            .register(config)
            .expect("legacy OpenAI provider configuration is valid");
        Self::with_provider_registry(providers)
    }

    pub fn with_openai_compatible_persistent(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<ModelId>,
        path: impl Into<PathBuf>,
    ) -> Result<Arc<Self>> {
        let descriptor = openai_compatible_descriptor(model.into());
        let credentials = Arc::new(loom_providers::InMemoryCredentialStore::default());
        let api_key = api_key.into();
        let credential = if api_key.is_empty() {
            None
        } else {
            let reference = CredentialRef::new("ui-openai-compatible");
            credentials.insert(reference.clone(), api_key);
            Some(reference)
        };
        let providers = ProviderRegistry::with_credentials(credentials);
        providers.register(ProviderConfig::openai_compatible(
            "openai-compatible",
            "OpenAI-compatible model",
            endpoint,
            descriptor,
            credential,
        ))?;
        Self::with_provider_registry_persistent(providers, path)
    }

    pub fn with_openai_compatible_persistent_with_github_copilot(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<ModelId>,
        path: impl Into<PathBuf>,
    ) -> Result<Arc<Self>> {
        let descriptor = openai_compatible_descriptor(model.into());
        let credentials = github_copilot_credentials()?;
        let api_key = api_key.into();
        let credential = if api_key.trim().is_empty() {
            None
        } else {
            let reference = CredentialRef::new("ui-openai-compatible");
            credentials.insert(reference.clone(), api_key)?;
            Some(reference)
        };
        let providers = ProviderRegistry::with_credentials(credentials);
        providers.register(ProviderConfig::openai_compatible(
            "openai-compatible",
            "OpenAI-compatible model",
            endpoint,
            descriptor,
            credential,
        ))?;
        providers.register(ProviderConfig::github_copilot(CredentialRef::new(
            GITHUB_COPILOT_CREDENTIAL_REF,
        )))?;
        Self::with_provider_registry_persistent(providers, path)
    }

    pub fn with_provider_registry(providers: ProviderRegistry) -> Arc<Self> {
        Self::with_provider_registry_and_persistence(providers, None)
            .unwrap_or_else(|error| panic!("could not configure providers: {error}"))
    }

    pub fn new_persistent(path: impl Into<PathBuf>) -> Result<Arc<Self>> {
        let providers = ProviderRegistry::demo();
        Self::with_provider_registry_and_persistence(
            providers,
            Some(
                Arc::new(FilePersistence::open_exclusive_writer(path.into())?)
                    as Arc<dyn Persistence>,
            ),
        )
    }

    pub fn new_persistent_with_github_copilot(path: impl Into<PathBuf>) -> Result<Arc<Self>> {
        Self::new_persistent_with_github_copilot_named(path, None)
    }

    /// [`InProcessBackend::new_persistent_with_github_copilot`] with an
    /// operator-set node name; see
    /// [`InProcessBackend::new_with_github_copilot_named`].
    pub fn new_persistent_with_github_copilot_named(
        path: impl Into<PathBuf>,
        node_name: Option<&str>,
    ) -> Result<Arc<Self>> {
        let credentials = github_copilot_credentials()?;
        Self::with_provider_registry_persistent_credentials_named(
            ProviderRegistry::configured(credentials)?,
            Some(path.into()),
            node_name,
        )
    }

    pub fn open_persistent(path: impl Into<PathBuf>) -> Result<Arc<Self>> {
        Self::new_persistent(path)
    }

    pub fn with_persistence(path: impl Into<PathBuf>) -> Result<Arc<Self>> {
        Self::new_persistent(path)
    }

    pub fn with_provider_registry_persistent(
        providers: ProviderRegistry,
        path: impl Into<PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::with_provider_registry_and_persistence(
            providers,
            Some(
                Arc::new(FilePersistence::open_exclusive_writer(path.into())?)
                    as Arc<dyn Persistence>,
            ),
        )
    }

    pub(crate) fn with_provider_registry_persistent_credentials(
        providers: ProviderRegistry,
        path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::with_provider_registry_persistent_credentials_named(providers, path, None)
    }

    pub(crate) fn with_provider_registry_persistent_credentials_named(
        providers: ProviderRegistry,
        path: Option<PathBuf>,
        node_name: Option<&str>,
    ) -> Result<Arc<Self>> {
        Self::with_provider_registry_and_persistence_named(
            providers,
            path.map(|path| {
                FilePersistence::open_exclusive_writer(path)
                    .map(|store| Arc::new(store) as Arc<dyn Persistence>)
            })
            .transpose()?,
            node_name,
        )
    }

    pub(crate) fn with_provider_registry_and_persistence(
        providers: ProviderRegistry,
        persistence: Option<Arc<dyn Persistence>>,
    ) -> Result<Arc<Self>> {
        Self::with_provider_registry_and_persistence_named(providers, persistence, None)
    }

    pub(crate) fn with_provider_registry_and_persistence_named(
        providers: ProviderRegistry,
        persistence: Option<Arc<dyn Persistence>>,
        node_name: Option<&str>,
    ) -> Result<Arc<Self>> {
        if let Some(persistence) = &persistence {
            let credential_path = persistence.path().with_extension("credentials.json");
            providers
                .scope_api_key_credentials(Arc::new(FileCredentialStore::open(credential_path)?))?;
        }
        register_decider(&providers)?;
        let (node_id, node_name) = worker_node_identity(node_name);
        let session_root_base = persistence.as_ref().map_or_else(
            || {
                std::env::temp_dir().join(format!(
                    "loom-session-roots-{node_id}-{}",
                    WorkspaceId::new()
                ))
            },
            |persistence| persistence.path().with_extension("session-roots"),
        );
        // Repository mirrors cached on this node live next to the session roots
        // so they survive process restarts and can seed later session clones.
        let clone_cache_base = session_root_base.with_extension("clone-cache");
        // Agent build output lives beside the instance state rather than inside
        // the checkout, so archiving or deleting a session can reclaim it.
        let build_cache_base = persistence
            .as_ref()
            .map(|persistence| persistence.path().with_extension("build-cache"));
        // Build output is bounded rather than left to the person to reclaim.
        // An unusable value fails the start and names the input to fix.
        let build_cache_retention = crate::build_cache::resolve_build_cache_retention(
            std::env::var(crate::build_cache::BUILD_CACHE_MAX_BYTES_ENV)
                .ok()
                .as_deref(),
            std::env::var(crate::build_cache::BUILD_CACHE_MAX_IDLE_ENV)
                .ok()
                .as_deref(),
        )?;
        let mut supported_capabilities = vec![
            Capability::CreateAgentSession,
            Capability::ReadAgentSession,
            Capability::ControlAgentSession,
            Capability::SubscribeSessionEvents,
            Capability::SubscribeWorkspaceEvents,
            Capability::StartAgentRun,
            Capability::ReadAgentRun,
            Capability::ReadAgentRunMessages,
            Capability::ControlAgentRun,
            Capability::PauseAgentRun,
            Capability::ResumeAgentRun,
            Capability::ForkAgentSession,
            Capability::RetryFromCheckpoint,
            Capability::ApproveAgentAction,
            Capability::ListProviders,
            Capability::ConfigureProviders,
            Capability::ReadProviderHealth,
            Capability::ReadUsage,
            Capability::InspectContext,
            Capability::ReadWorkspaceConfig,
            Capability::OpenSessionTerminal,
            Capability::ControlSessionTerminal,
            Capability::ReadSessionTask,
            Capability::StartSessionTask,
            Capability::ControlSessionTask,
            Capability::ConfigureApprovalPolicy,
            Capability::ManageCheckpoints,
            Capability::ReadVcsStatus,
            Capability::ReadVcsDiff,
            Capability::ReadSessionTaskEvidence,
            Capability::ReadWorkerNodeStatus,
            Capability::JsonProtocol,
            Capability::ManageWorkspaces,
            Capability::ManageSessionRepositories,
            Capability::BrowseGitHubRepositories,
            Capability::ReadProject,
            Capability::ReadSessionFilesystem,
            Capability::WriteSessionFilesystem,
            Capability::ReadSessionRoster,
            Capability::ManageSessionAccess,
            Capability::SendPeerMessage,
            Capability::RequestSessionAccess,
            // Sign-in is negotiated by a connection that has no identity yet,
            // so it is supported whether or not a worker enables it; a worker
            // that does not reports the refusal when a sign-in is started.
            Capability::GitHubSignIn,
        ];
        if persistence.is_some() {
            supported_capabilities.extend([
                Capability::DeleteAgentSession,
                Capability::MigrateProject,
                Capability::ConfigureArchiveRetention,
                Capability::CreateProjectChild,
                Capability::ControlProjectChild,
                Capability::SendProjectAgentMessage,
                Capability::SendProjectBranchMessage,
                Capability::ReadProjectAgentMessages,
                Capability::CreateProjectWorktree,
                Capability::ReadProjectChildReview,
                Capability::IntegrateProjectChild,
                Capability::CleanupProjectChildWorktree,
                Capability::CreateNestedProjectChild,
            ]);
        }
        supported_capabilities.extend([Capability::ReadFleet, Capability::ManageFleet]);
        let fleet = FleetService::initialize(&node_name, persistence.as_ref())?;
        let backend = Arc::new(Self {
            node_id,
            node_name,
            session_service: SessionService::new(),
            workspace_service: WorkspaceService::new(),
            run_service: RunService::new(),
            journal: Mutex::new(EventJournal::default()),
            last_feed_pruned_sequence: AtomicU64::new(0),
            feed_bytes_since_prune: AtomicUsize::new(0),
            session_filesystem_service: SessionFilesystemService::new(),
            repository_service: RepositoryService::new(clone_cache_base),
            process_service: ProcessService::new(),
            terminals: TerminalManager::new(),
            resource_monitor: Mutex::new(ResourceMonitor::default()),
            supported_capabilities: CapabilitySet::new(supported_capabilities),
            providers,
            credentials: CredentialService::new(),
            provider_credentials: Arc::new(ProviderCredentialService::default()),
            persistence,
            run_executor: RunExecutor::with_defaults(),
            session_root_base,
            build_cache_base,
            build_cache_retention,
            archive_retention: Mutex::new(loom_protocol::ArchiveRetentionPolicy::default()),
            archive_retention_stored: AtomicBool::new(false),
            read_only_commands: AtomicBool::new(false),
            idempotency_store: IdempotencyStore::new(),
            admissions: AdmissionService::new(),
            fleet,
            access: Arc::new(AccessService::new()),
            identity: IdentityService::new(),
            person_tokens: Mutex::new(PersonTokenState::default()),
            collaboration: CollaborationService::new(),
            self_reference: Mutex::new(Weak::new()),
            request_lifecycle: RwLock::new(0),
            shutting_down: AtomicBool::new(false),
            persistence_failed: AtomicBool::new(false),
            state_persist_gate: RwLock::new(()),
            archive_gate: Mutex::new(()),
            project_transfers: Default::default(),
            acp_mcp: Default::default(),
            run_settled_signal: (Mutex::new(0), Condvar::new()),
            #[cfg(test)]
            fail_next_state_save: AtomicBool::new(false),
            #[cfg(test)]
            project_cancellation_failpoint: AtomicUsize::new(0),
            #[cfg(test)]
            project_child_rebase_check: Mutex::new(None),
        });
        *backend
            .self_reference
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&backend);
        // Connects and disconnects push the new roster to the session feeds.
        let weak = Arc::downgrade(&backend);
        backend
            .access
            .set_roster_listener(Arc::new(move |sessions: Vec<AgentSessionId>| {
                if let Some(backend) = weak.upgrade() {
                    for session_id in sessions {
                        backend.publish_roster(session_id);
                    }
                }
            }));
        // Access is restored first: restoring sessions can save state, and a
        // save rewrites the stored grants from memory.
        if let Some(persistence) = &backend.persistence {
            let (participants, grants) = persistence.load_session_access()?;
            backend.access.restore(participants, grants);
            backend
                .access
                .restore_requests(persistence.load_access_requests()?);
            backend
                .collaboration
                .restore(persistence.load_run_action_sequences()?);
        }
        backend
            .provider_credentials
            .restore(backend.providers.instance_credentials()?.as_ref())?;
        backend.restore_persisted()?;
        // The stored retention policy is loaded here rather than in the restore
        // path, so a start that was given an explicit flag can tell that it
        // overrides a stored policy instead of the built-in default.
        backend.restore_archive_retention()?;
        backend.hydrate_fleet_into_runtime()?;
        if let Some(build_cache) = backend.build_cache_root() {
            let retention = backend.build_cache_retention();
            log::info!(
                "[loom-server] session build cache: {} (cap {} MiB, idle {} day(s))",
                build_cache.display(),
                retention.max_bytes / (1024 * 1024),
                retention.max_idle.as_secs() / (24 * 60 * 60)
            );
        }
        backend.sweep_build_caches()?;
        Ok(backend)
    }
}

/// Selects which host serves the Jev decision model.
///
/// The two supported hosts answer the same request shape; only their endpoint,
/// model alias, and key differ. The entry is registered keyless, so the choice
/// is a deployment setting rather than a credential that has to exist first.
const DECIDER_SOURCE_ENV: &str = "LOOM_DECIDER_SOURCE";

/// Offers the Jev decision entry beside the chat providers.
///
/// An entry the caller already registered is kept: a test or an embedding may
/// supply its own decider, including one with a stored key. Otherwise the entry
/// is offered keyless, which every Jev surface refuses until an operator stores
/// a key for it.
fn register_decider(providers: &ProviderRegistry) -> Result<()> {
    if providers
        .export_configs()?
        .iter()
        .any(ProviderConfig::is_decider)
    {
        return Ok(());
    }
    let configured = std::env::var(DECIDER_SOURCE_ENV).ok();
    let source = match configured.as_deref().map(str::trim) {
        None | Some("") | Some("opencode") => DeciderSource::OpenCode,
        Some("typesafe") => DeciderSource::TypeSafe,
        Some(other) => {
            return Err(LoomError::invalid_request(format!(
                "{DECIDER_SOURCE_ENV} must be 'opencode' or 'typesafe', not '{other}'"
            )));
        }
    };
    providers.register_decider(source)
}
