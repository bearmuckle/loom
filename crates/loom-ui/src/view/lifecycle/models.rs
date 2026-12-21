use super::*;

/// How long a discovered model catalog is considered fresh. On-demand
/// discovery is skipped until this interval elapses so opening the model
/// selection does not contact provider APIs on every interaction.
const MODEL_CATALOG_STALENESS_MILLIS: u64 = 5 * 60 * 1000;

impl LoomView {
    /// Loads the model catalog cached with the backend during the startup
    /// bootstrap. Provider model discovery is deliberately not run here so the
    /// window can open without waiting on provider APIs; discovery happens
    /// asynchronously on demand via [`Self::refresh_models_on_demand`].
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn refresh_models(&mut self) {
        let catalog = match list_models(&self.connection) {
            Ok(catalog) => catalog,
            Err(error) => {
                self.record_status(format!("Could not load available models: {error}"));
                return;
            }
        };
        self.node_model_provider_names
            .insert(self.default_backend_node_id.clone(), catalog.provider_names);
        self.apply_models(catalog.models);
    }

    /// Refreshes the active node's model catalog when the cached catalog is
    /// stale. Discovery runs off the UI thread, so callers such as opening the
    /// model selection never block on network access.
    pub(crate) fn refresh_models_on_demand(&mut self, cx: &mut Context<Self>) {
        let node_id = self
            .session_node_ids
            .get(&self.active_session.id)
            .cloned()
            .unwrap_or_else(|| self.default_backend_node_id.clone());
        let now = Timestamp::now();
        if let Some(last) = self.model_catalog_refreshed_at.get(&node_id)
            && now.as_unix_millis().saturating_sub(last.as_unix_millis())
                < MODEL_CATALOG_STALENESS_MILLIS
        {
            return;
        }
        self.refresh_models_for_node_async_with(node_id, false, cx);
    }

    pub(crate) fn refresh_models_for_node_async(
        &mut self,
        node_id: String,
        cx: &mut Context<Self>,
    ) {
        self.refresh_models_for_node_async_with(node_id, true, cx);
    }

    /// Shared discovery path. Explicit refreshes (for example a newly connected
    /// node) clear the active catalog first; a stale on-demand refresh keeps the
    /// cached list visible until the fresh catalog arrives.
    fn refresh_models_for_node_async_with(
        &mut self,
        node_id: String,
        clear_active_models: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.node_backends.get(&node_id).cloned() else {
            self.record_backend_error(
                "model refresh",
                LoomError::new(
                    ErrorCode::NotFound,
                    format!("worker node {node_id} is not connected"),
                    false,
                ),
            );
            cx.notify();
            return;
        };
        if !self.model_refreshes_in_flight.insert(node_id.clone()) {
            return;
        }
        let active_node_id = self
            .session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str);
        if clear_active_models && active_node_id == Some(node_id.as_str()) {
            self.models.clear();
            self.model_catalog_node_id = None;
            cx.notify();
        }
        cx.spawn(async move |view, cx| {
            let result = list_models_from_backend(&backend).await;
            let provider_response = backend
                .submit(RequestEnvelope::new(ClientRequest::Provider(
                    ProviderRequest::ListProviders,
                )))
                .wait()
                .await;
            view.update(cx, |view, cx| {
                view.model_refreshes_in_flight.remove(&node_id);
                let is_active_node = view
                    .session_node_ids
                    .get(&view.active_session.id)
                    .map(String::as_str)
                    .unwrap_or(&view.default_backend_node_id)
                    == node_id.as_str();
                match provider_response.result {
                    Ok(ServerResponse::Provider(ProviderResponse::Providers { providers })) => {
                        view.review.usage.adopt_stored_limits_for_node(
                            &node_id,
                            &providers,
                            is_active_node,
                        );
                        if view.providers_node_id.as_deref() == Some(node_id.as_str()) {
                            view.providers = providers;
                        }
                    }
                    Err(error) if view.providers_node_id.as_deref() == Some(node_id.as_str()) => {
                        view.record_backend_error("list providers", error);
                    }
                    Ok(response) if view.providers_node_id.as_deref() == Some(node_id.as_str()) => {
                        view.record_backend_error(
                            "list providers",
                            unexpected_response("provider list", response),
                        );
                    }
                    _ => {}
                }
                match result {
                    Ok(catalog) => {
                        // Only a delivered catalog is fresh. Recording the
                        // attempt instead would let one failed discovery
                        // suppress the next on-demand retry for the staleness
                        // window while the stale catalog stays authoritative.
                        view.model_catalog_refreshed_at
                            .insert(node_id.clone(), Timestamp::now());
                        view.record_model_discovery_errors(catalog.discovery_errors);
                        view.node_model_provider_names
                            .insert(node_id.clone(), catalog.provider_names);
                        let models = catalog.models;
                        view.node_model_catalogs
                            .insert(node_id.clone(), models.clone());
                        if view.default_backend_node_id == node_id {
                            view.default_models = models.clone();
                            #[cfg(target_family = "wasm")]
                            {
                                let preferred =
                                    view.browser_model.as_ref().unwrap_or(&view.default_model);
                                view.default_model = preferred_model_choice(&models, preferred);
                            }
                            #[cfg(not(target_family = "wasm"))]
                            {
                                view.default_model =
                                    preferred_model_choice(&models, &view.default_model);
                            }
                        }
                        let active_node_id = view
                            .session_node_ids
                            .get(&view.active_session.id)
                            .map(String::as_str);
                        if active_node_id == Some(node_id.as_str()) {
                            view.models = models;
                            view.model_catalog_node_id = Some(node_id.clone());
                        }
                    }
                    Err(error) => {
                        view.record_backend_error("model refresh", error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn record_model_discovery_errors(
        &mut self,
        errors: Vec<crate::connection::ModelDiscoveryError>,
    ) {
        for discovery_error in errors {
            self.record_status(format!(
                "Model discovery unavailable for {}: {}",
                discovery_error.provider_id, discovery_error.error.message
            ));
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn apply_models(&mut self, models: Vec<ModelId>) {
        let node_id = self.default_backend_node_id.clone();
        self.node_model_catalogs
            .insert(node_id.clone(), models.clone());
        self.default_models = models.clone();
        let active_node_id = self
            .session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str);
        if active_node_id == Some(node_id.as_str()) {
            self.models = models;
            self.model_catalog_node_id = Some(node_id);
        }
    }
}
