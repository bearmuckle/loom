use super::*;

#[cfg(test)]
mod selection_tests {
    use super::*;
    use loom_model::CollectingSink;

    fn shared_registry() -> ProviderRegistry {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials.insert(CredentialRef::new("openai-key"), "test-openai");
        credentials.insert(CredentialRef::new("copilot-key"), "test-copilot");
        let registry = ProviderRegistry::with_credentials(credentials);
        let mut openai = ProviderConfig::openai("gpt-4o").with_pricing(100, 200);
        openai.credential = Some(CredentialRef::new("openai-key"));
        openai.models[0].context_window = Some(128_000);
        let mut copilot = ProviderConfig::github_copilot(CredentialRef::new("copilot-key"))
            .with_pricing(300, 400);
        copilot.models[0].id = ModelId::new("gpt-4o");
        copilot.models[0].context_window = Some(64_000);
        copilot.models[0].capabilities.vision = !openai.models[0].capabilities.vision;
        registry.register(openai).unwrap();
        registry.register(copilot).unwrap();
        registry
    }

    #[test]
    fn shared_real_model_ids_select_exact_provider_metadata_and_adapter() {
        let registry = shared_registry();
        let raw = ModelId::new("gpt-4o");
        for (id, window, pricing) in [
            (OPENAI_PROVIDER_ID, 128_000, (100, 200)),
            (GITHUB_COPILOT_PROVIDER_ID, 64_000, (300, 400)),
        ] {
            let provider_id = ProviderId::new(id);
            let selector = ModelId::for_provider(&provider_id, &raw);
            let descriptor = registry.describe_model(&selector).unwrap();
            assert_eq!(descriptor.id, selector);
            assert_eq!(descriptor.provider, provider_id);
            assert_eq!(descriptor.context_window, Some(window));
            assert_eq!(registry.pricing(&selector).unwrap(), pricing);
            let mut adapter = registry.create_provider(&selector).unwrap();
            assert_eq!(adapter.descriptor(), &descriptor);
            assert_eq!(adapter.list_models(), vec![descriptor.clone()]);
            assert_eq!(adapter.capabilities(), descriptor.capabilities);
            assert_eq!(
                registry
                    .negotiate_capabilities(
                        &selector,
                        ModelCapabilities {
                            streaming: true,
                            tool_calling: true,
                            vision: true,
                            json_mode: true,
                        }
                    )
                    .unwrap(),
                descriptor.capabilities
            );
            adapter.reset();
        }
        // The API/storage catalog stays raw for old clients and saved configs.
        assert!(
            registry
                .list_models()
                .unwrap()
                .iter()
                .all(|model| model.id == raw)
        );
        assert!(
            registry
                .list_providers()
                .unwrap()
                .iter()
                .all(|provider| provider.models[0].id == raw)
        );
        assert!(
            registry
                .export_configs()
                .unwrap()
                .iter()
                .all(|config| config.models[0].id == raw)
        );
    }

    #[test]
    fn raw_shared_ids_are_ambiguous_even_when_one_provider_is_unavailable() {
        let registry = shared_registry();
        let raw = ModelId::new("gpt-4o");
        for error in [
            registry.describe_model(&raw).unwrap_err(),
            registry.pricing(&raw).unwrap_err(),
            registry.create_provider(&raw).err().unwrap(),
        ] {
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains("ambiguous"));
            assert!(error.message.contains(OPENAI_PROVIDER_ID));
            assert!(error.message.contains(GITHUB_COPILOT_PROVIDER_ID));
        }
        let selector = ModelId::for_provider(&ProviderId::new(GITHUB_COPILOT_PROVIDER_ID), &raw);
        registry
            .configurations
            .lock()
            .unwrap()
            .get_mut(&ProviderId::new(GITHUB_COPILOT_PROVIDER_ID))
            .unwrap()
            .credential = Some(CredentialRef::new("missing-credential"));
        assert!(registry.create_provider(&selector).is_err());
        assert!(registry.create_provider(&raw).is_err());
        // Removing the provider (or the selected model) never selects OpenAI.
        registry
            .configurations
            .lock()
            .unwrap()
            .remove(&ProviderId::new(GITHUB_COPILOT_PROVIDER_ID));
        assert!(registry.describe_model(&selector).is_err());
        assert!(registry.pricing(&selector).is_err());
        assert!(registry.create_provider(&selector).is_err());
        assert_eq!(
            registry.describe_model(&raw).unwrap().provider.as_str(),
            OPENAI_PROVIDER_ID
        );
        assert!(registry.create_provider(&raw).is_ok());
        assert_eq!(registry.pricing(&raw).unwrap(), (100, 200));
        let missing = ModelId::for_provider(
            &ProviderId::new(OPENAI_PROVIDER_ID),
            &ModelId::new("missing"),
        );
        assert!(registry.create_provider(&missing).is_err());
    }

    /// A caller may spell an explicit selection as `provider/model`, which is
    /// what `loom-cli run --model opencode-go/gpt-6-luna` lets a person type.
    /// The prefix names the provider and the rest is that provider's own model
    /// id, so the selection reaches the provider the caller named instead of
    /// failing as one unknown raw model.
    #[test]
    fn a_slash_qualified_id_selects_the_provider_it_names() {
        let registry = shared_registry();
        let raw = ModelId::new("gpt-4o");
        for (id, window, pricing) in [
            (OPENAI_PROVIDER_ID, 128_000, (100, 200)),
            (GITHUB_COPILOT_PROVIDER_ID, 64_000, (300, 400)),
        ] {
            let provider_id = ProviderId::new(id);
            let typed = ModelId::new(format!("{id}/{}", raw.as_str()));
            let (config, descriptor) = registry.resolve_model(&typed).unwrap();
            assert_eq!(config.id, provider_id, "{}", typed.as_str());
            assert_eq!(descriptor.provider, provider_id, "{}", typed.as_str());
            assert_eq!(
                descriptor.context_window,
                Some(window),
                "{}",
                typed.as_str()
            );
            assert_eq!(
                registry.pricing(&typed).unwrap(),
                pricing,
                "{}",
                typed.as_str()
            );
            // The adapter serves the provider the caller named, exactly as the
            // versioned selector for the same pair does.
            let selector = ModelId::for_provider(&provider_id, &raw);
            let typed_adapter = registry.create_provider(&typed).unwrap();
            let selector_adapter = registry.create_provider(&selector).unwrap();
            // Both spellings reach the same provider and the same raw model;
            // only the id the caller wrote is echoed back.
            assert_eq!(typed_adapter.descriptor().provider, provider_id);
            assert_eq!(typed_adapter.descriptor().id.as_str(), typed.as_str());
            assert_eq!(
                typed_adapter.descriptor().context_window,
                selector_adapter.descriptor().context_window
            );
        }
        // A bare id offered by two providers stays ambiguous: the qualified
        // spelling is how a caller resolves that, and nothing is rerouted.
        let error = registry.describe_model(&raw).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains("ambiguous"), "{}", error.message);
    }

    /// A slash-qualified id that names a configured provider with no such
    /// model, or no configured provider at all, says which part is missing
    /// instead of reporting the whole spelling as one unknown model.
    #[test]
    fn a_slash_qualified_id_names_the_provider_or_model_that_is_missing() {
        let registry = shared_registry();
        let missing_model = registry
            .describe_model(&ModelId::new("openai/absent-model"))
            .unwrap_err();
        assert_eq!(missing_model.code, ErrorCode::ProviderUnavailable);
        assert_eq!(
            missing_model.message,
            "provider 'openai' has no model 'absent-model'"
        );
        let missing_provider = registry
            .describe_model(&ModelId::new("opencode-go/gpt-6-luna"))
            .unwrap_err();
        assert_eq!(missing_provider.code, ErrorCode::ProviderUnavailable);
        assert_eq!(
            missing_provider.message,
            "model 'opencode-go/gpt-6-luna' is not configured; \
             no provider 'opencode-go' is configured"
        );
        // The plain raw id keeps the plain report it always had.
        assert_eq!(
            registry
                .describe_model(&ModelId::new("absent"))
                .unwrap_err()
                .message,
            "model 'absent' is not configured"
        );
    }

    /// The demo catalog ships raw ids that contain a slash
    /// (`deterministic/demo`). A raw id a provider actually offers keeps its
    /// meaning, so the spelling is only read as `provider/model` when the whole
    /// value names no configured model.
    #[test]
    fn a_raw_id_a_provider_offers_is_never_read_as_a_provider_qualifier() {
        let registry = ProviderRegistry::demo();
        for raw in ["deterministic/demo", "openai-compatible/demo"] {
            let (config, descriptor) = registry.resolve_model(&ModelId::new(raw)).unwrap();
            assert_eq!(descriptor.id.as_str(), raw);
            assert_eq!(descriptor.provider, config.id);
        }
    }

    #[test]
    fn selected_provider_rejects_a_request_for_another_provider_before_dispatch() {
        let registry = shared_registry();
        let raw = ModelId::new("gpt-4o");
        let selected = ModelId::for_provider(&ProviderId::new(OPENAI_PROVIDER_ID), &raw);
        let other = ModelId::for_provider(&ProviderId::new(GITHUB_COPILOT_PROVIDER_ID), &raw);
        let mut adapter = registry.create_provider(&selected).unwrap();
        for model in [other, raw] {
            let request = ModelRequest {
                model,
                messages: vec![],
                tools: vec![],
                options: Default::default(),
            };
            let mut sink = CollectingSink::default();
            let error = adapter
                .stream(&request, &CancellationToken::new(), &mut sink)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains("does not match"));
            assert!(sink.events.is_empty());
        }
        assert_eq!(registry.usage().unwrap().summary(None, None).requests, 0);
    }

    struct RawBoundaryProvider {
        descriptor: ModelDescriptor,
    }

    impl ModelProvider for RawBoundaryProvider {
        fn descriptor(&self) -> &ModelDescriptor {
            &self.descriptor
        }
        fn stream(
            &mut self,
            request: &ModelRequest,
            _: &CancellationToken,
            sink: &mut dyn ModelStreamSink,
        ) -> Result<()> {
            assert_eq!(request.model, self.descriptor.id);
            assert_eq!(openai_request_payload(request)["model"], "gpt-4o");
            assert!(!uses_responses_endpoint(request.model.as_str()));
            sink.emit(ModelStreamEvent::Usage {
                usage: TokenUsage {
                    input_tokens: 1000,
                    output_tokens: 1000,
                    cached_input_tokens: 0,
                },
            })?;
            Ok(())
        }
        fn count_tokens(&self, request: &ModelRequest) -> u64 {
            assert_eq!(request.model, self.descriptor.id);
            42
        }
    }

    /// Records what a session binds, to check the adapters pass it through.
    struct BindingProvider {
        descriptor: ModelDescriptor,
        bound: Arc<Mutex<(Option<PathBuf>, Option<PathBuf>)>>,
    }

    impl ModelProvider for BindingProvider {
        fn descriptor(&self) -> &ModelDescriptor {
            &self.descriptor
        }
        fn stream(
            &mut self,
            _: &ModelRequest,
            _: &CancellationToken,
            _: &mut dyn ModelStreamSink,
        ) -> Result<()> {
            Ok(())
        }
        fn bind_workspace(&mut self, root: &Path) {
            self.bound.lock().unwrap().0 = Some(root.to_path_buf());
        }
        fn bind_build_cache(&mut self, dir: Option<&Path>) {
            self.bound.lock().unwrap().1 = dir.map(Path::to_path_buf);
        }
    }

    /// A harness reached through the selector and usage adapters still learns
    /// the session's build cache, so its builds land where retention reaches
    /// them instead of in the checkout.
    #[test]
    fn the_selector_and_accounting_adapters_pass_the_build_cache_through() {
        let registry = shared_registry();
        let selector = ModelId::for_provider(
            &ProviderId::new(OPENAI_PROVIDER_ID),
            &ModelId::new("gpt-4o"),
        );
        let descriptor = registry.describe_model(&selector).unwrap();
        let (_, raw_descriptor) = registry.resolve_model(&selector).unwrap();
        let bound = Arc::new(Mutex::new((None, None)));
        let mut adapter = SelectedModelProvider {
            descriptor,
            inner: Box::new(AccountingProvider {
                inner: Box::new(BindingProvider {
                    descriptor: raw_descriptor,
                    bound: Arc::clone(&bound),
                }),
                ledger: Arc::clone(&registry.usage),
                input_cost_micros_per_1k: 0,
                output_cost_micros_per_1k: 0,
            }),
        };
        adapter.bind_workspace(Path::new("/work"));
        adapter.bind_build_cache(Some(Path::new("/cache/session")));
        assert_eq!(
            *bound.lock().unwrap(),
            (
                Some(PathBuf::from("/work")),
                Some(PathBuf::from("/cache/session"))
            )
        );
    }

    #[test]
    fn selector_boundary_preserves_raw_requests_and_usage_keys() {
        let registry = shared_registry();
        let raw = ModelId::new("gpt-4o");
        let request = ModelRequest {
            model: raw.clone(),
            messages: vec![],
            tools: vec![],
            options: Default::default(),
        };
        for id in [OPENAI_PROVIDER_ID, GITHUB_COPILOT_PROVIDER_ID] {
            let provider_id = ProviderId::new(id);
            let selector = ModelId::for_provider(&provider_id, &raw);
            let descriptor = registry.describe_model(&selector).unwrap();
            let (_, raw_descriptor) = registry.resolve_model(&selector).unwrap();
            let mut adapter = SelectedModelProvider {
                descriptor,
                inner: Box::new(AccountingProvider {
                    inner: Box::new(RawBoundaryProvider {
                        descriptor: raw_descriptor,
                    }),
                    ledger: Arc::clone(&registry.usage),
                    input_cost_micros_per_1k: 100,
                    output_cost_micros_per_1k: 200,
                }),
            };
            let mut request = request.clone();
            request.model = selector.clone();
            assert_eq!(adapter.count_tokens(&request), 42);
            assert!(adapter.health_check().is_ok());
            adapter
                .stream(
                    &request,
                    &CancellationToken::new(),
                    &mut CollectingSink::default(),
                )
                .unwrap();
            assert_eq!(request.model, selector);
            let ledger = registry.usage().unwrap();
            assert_eq!(ledger.summary(None, Some(&selector)).requests, 1);
            assert_eq!(
                ledger.summary(Some(&provider_id), Some(&raw)).cost_micros,
                300
            );
            let other = ProviderId::new(if id == OPENAI_PROVIDER_ID {
                GITHUB_COPILOT_PROVIDER_ID
            } else {
                OPENAI_PROVIDER_ID
            });
            assert_eq!(ledger.summary(Some(&other), Some(&selector)).requests, 0);
            assert!(ledger.aggregates.keys().all(|key| key.model == raw));
        }
        assert_eq!(
            registry.usage().unwrap().summary(None, Some(&raw)).requests,
            2
        );
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::*;

    /// The gateway key the endpoint-and-key tests export. No provider summary may
    /// ever carry it back.
    const GATEWAY_KEY: &str = "gateway-secret-key-value";
    const GATEWAY_ENDPOINT: &str = "http://127.0.0.1:8000/v1/chat/completions";

    /// Runs [`ProviderRegistry::configured_from`] against exactly the variables
    /// in `variables`, so a test never touches the process environment.
    fn configured_with(
        variables: &[(&str, &str)],
    ) -> (Result<ProviderRegistry>, Arc<InMemoryCredentialStore>) {
        let credentials = Arc::new(InMemoryCredentialStore::default());
        let variables = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>();
        let store: Arc<dyn CredentialStore> = credentials.clone();
        let registry =
            ProviderRegistry::configured_from(store, move |name| variables.get(name).cloned());
        (registry, credentials)
    }

    fn registered_provider_ids(registry: &ProviderRegistry) -> Vec<String> {
        registry
            .export_configs()
            .unwrap()
            .into_iter()
            .map(|config| config.id.as_str().to_owned())
            .collect()
    }

    fn gateway(registry: &ProviderRegistry) -> ProviderSummary {
        registry
            .list_providers()
            .unwrap()
            .into_iter()
            .find(|provider| provider.id.as_str() == OPENAI_COMPATIBLE_PROVIDER_ID)
            .expect("the gateway should be registered")
    }

    #[test]
    fn nothing_set_registers_no_gateway_and_keeps_the_existing_providers() {
        let (registry, credentials) = configured_with(&[]);
        let registry = registry.unwrap();
        assert_eq!(
            registered_provider_ids(&registry),
            vec![
                DEEPSEEK_PROVIDER_ID.to_owned(),
                GITHUB_COPILOT_PROVIDER_ID.to_owned(),
                OPENAI_PROVIDER_ID.to_owned(),
            ]
        );
        assert_eq!(
            registry
                .export_configs()
                .unwrap()
                .into_iter()
                .find(|config| config.id.as_str() == OPENAI_PROVIDER_ID)
                .unwrap()
                .models[0]
                .id
                .as_str(),
            OPENAI_DEFAULT_MODEL
        );
        assert!(
            !registered_provider_ids(&registry).contains(&OPENAI_COMPATIBLE_PROVIDER_ID.to_owned())
        );
        assert!(
            credentials
                .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                .is_err(),
            "nothing set must store no gateway credential"
        );
    }

    #[test]
    fn a_blank_endpoint_registers_no_gateway() {
        let (registry, credentials) = configured_with(&[
            (OPENAI_COMPATIBLE_ENDPOINT_ENV, "   "),
            (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
        ]);
        let registry = registry.unwrap();
        assert!(
            !registered_provider_ids(&registry).contains(&OPENAI_COMPATIBLE_PROVIDER_ID.to_owned())
        );
        assert!(
            credentials
                .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                .is_err(),
            "a blank endpoint must not store the key"
        );
    }

    #[test]
    fn an_endpoint_without_a_key_is_refused_before_anything_is_stored() {
        for variables in [
            vec![(OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT)],
            vec![
                (OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT),
                (OPENAI_COMPATIBLE_API_KEY_ENV, "   "),
            ],
        ] {
            let (registry, credentials) = configured_with(&variables);
            let error = registry.expect_err("a keyless gateway must be refused");
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(!error.retryable);
            assert!(
                error.message.contains(OPENAI_COMPATIBLE_API_KEY_ENV),
                "{error}"
            );
            assert!(
                error.message.contains(OPENAI_COMPATIBLE_ENDPOINT_ENV),
                "{error}"
            );
            assert!(
                credentials
                    .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                    .is_err(),
                "a refused gateway must store no credential"
            );
        }
    }

    #[test]
    fn an_endpoint_and_key_register_the_gateway_with_the_default_model() {
        let (registry, credentials) = configured_with(&[
            (OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT),
            (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
        ]);
        let registry = registry.unwrap();
        let gateway = gateway(&registry);
        assert_eq!(gateway.kind, ProviderKind::OpenAiCompatible);
        assert_eq!(gateway.display_name, "OpenAI-compatible gateway");
        assert!(gateway.api_key_configurable);
        assert_eq!(gateway.models.len(), 1);
        assert_eq!(gateway.models[0].id.as_str(), OPENAI_DEFAULT_MODEL);
        assert_eq!(gateway.models[0].display_name, OPENAI_DEFAULT_MODEL);
        assert_eq!(gateway.models[0].context_window, None);
        assert_eq!(gateway.models[0].max_input_tokens, None);
        assert_eq!(gateway.models[0].max_output_tokens, None);
        assert_eq!(
            gateway.models[0].capabilities,
            ModelCapabilities {
                streaming: false,
                tool_calling: true,
                vision: false,
                json_mode: true,
            }
        );
        assert_eq!(
            gateway.credential_id.as_deref(),
            Some(OPENAI_COMPATIBLE_CREDENTIAL_REF)
        );
        assert_eq!(
            credentials
                .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                .unwrap(),
            GATEWAY_KEY
        );
        // The stored reference is the provider's only trace of the key.
        let config = registry
            .export_configs()
            .unwrap()
            .into_iter()
            .find(|config| config.id.as_str() == OPENAI_COMPATIBLE_PROVIDER_ID)
            .unwrap();
        assert_eq!(
            config
                .credential
                .map(|reference| reference.as_str().to_owned()),
            Some(OPENAI_COMPATIBLE_CREDENTIAL_REF.to_owned())
        );
        assert_eq!(config.endpoint.as_deref(), Some(GATEWAY_ENDPOINT));
        let serialized = serde_json::to_string(&registry.list_providers().unwrap()).unwrap();
        assert!(!serialized.contains(GATEWAY_KEY), "{serialized}");
        assert!(!serialized.contains("Bearer"), "{serialized}");
    }

    #[test]
    fn the_model_variable_selects_the_gateway_model_and_stays_out_of_listings() {
        let (registry, credentials) = configured_with(&[
            (OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT),
            (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
            (OPENAI_COMPATIBLE_MODEL_ENV, " qwen2.5-coder "),
        ]);
        let registry = registry.unwrap();
        let gateway = gateway(&registry);
        assert_eq!(gateway.models.len(), 1);
        assert_eq!(gateway.models[0].id.as_str(), "qwen2.5-coder");
        assert_eq!(
            gateway.models[0].provider.as_str(),
            OPENAI_COMPATIBLE_PROVIDER_ID
        );
        assert_eq!(
            gateway.credential_id.as_deref(),
            Some(OPENAI_COMPATIBLE_CREDENTIAL_REF)
        );
        assert!(
            registry
                .list_models()
                .unwrap()
                .iter()
                .any(|model| model.id.as_str() == "qwen2.5-coder")
        );
        assert_eq!(
            credentials
                .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                .unwrap(),
            GATEWAY_KEY
        );
        let serialized = serde_json::to_string(&registry.list_providers().unwrap()).unwrap();
        assert!(!serialized.contains(GATEWAY_KEY), "{serialized}");
        assert!(!serialized.contains("Bearer"), "{serialized}");
    }

    #[test]
    fn a_blank_model_variable_falls_back_to_the_default_model() {
        let (registry, _) = configured_with(&[
            (OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT),
            (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
            (OPENAI_COMPATIBLE_MODEL_ENV, "  "),
        ]);
        let registry = registry.unwrap();
        assert_eq!(
            gateway(&registry).models[0].id.as_str(),
            OPENAI_DEFAULT_MODEL
        );
    }

    #[test]
    fn a_key_or_a_model_alone_changes_nothing() {
        for variables in [
            vec![(OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY)],
            vec![(OPENAI_COMPATIBLE_MODEL_ENV, "qwen2.5-coder")],
            vec![
                (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
                (OPENAI_COMPATIBLE_MODEL_ENV, "qwen2.5-coder"),
            ],
        ] {
            let (registry, credentials) = configured_with(&variables);
            let registry = registry.unwrap();
            assert_eq!(
                registered_provider_ids(&registry),
                vec![
                    DEEPSEEK_PROVIDER_ID.to_owned(),
                    GITHUB_COPILOT_PROVIDER_ID.to_owned(),
                    OPENAI_PROVIDER_ID.to_owned(),
                ],
                "{variables:?} must register no gateway"
            );
            assert!(
                credentials
                    .resolve(&CredentialRef::new(OPENAI_COMPATIBLE_CREDENTIAL_REF))
                    .is_err(),
                "{variables:?} must store no credential"
            );
        }
    }

    #[test]
    fn gateway_variables_leave_the_ollama_registration_unchanged() {
        let (registry, _) = configured_with(&[
            (OPENAI_COMPATIBLE_ENDPOINT_ENV, GATEWAY_ENDPOINT),
            (OPENAI_COMPATIBLE_API_KEY_ENV, GATEWAY_KEY),
            ("LOOM_OLLAMA_ENDPOINT", "http://127.0.0.1:11435"),
        ]);
        let registry = registry.unwrap();
        let providers = registry.list_providers().unwrap();
        assert!(
            providers
                .iter()
                .any(|provider| provider.id.as_str() == OPENAI_COMPATIBLE_PROVIDER_ID)
        );
        let ollama = providers
            .iter()
            .find(|provider| provider.id.as_str() == "ollama")
            .expect("the Ollama provider should stay registered");
        assert_eq!(ollama.kind, ProviderKind::Ollama);
        assert_eq!(ollama.models[0].id.as_str(), "llama3.2");
        let config = registry
            .export_configs()
            .unwrap()
            .into_iter()
            .find(|config| config.id.as_str() == "ollama")
            .unwrap();
        assert_eq!(config.endpoint.as_deref(), Some("http://127.0.0.1:11435"));
    }
}
