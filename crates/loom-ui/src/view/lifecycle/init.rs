use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::connection::resume_github_identity;
#[cfg(target_family = "wasm")]
use crate::connection::resume_github_identity_async;
use crate::preferences::UiPreferences;

/// Resolves the workspace to open for a connection of the given kind.
///
/// A worker installed on this machine adopts the directory the client was
/// started in, as the backend the client used to embed did. A worker elsewhere
/// only adopts an explicit `--project`.
#[cfg(not(target_family = "wasm"))]
fn workspace_root_for(options: &UiOptions, local_worker: bool) -> Result<PathBuf, LoomError> {
    if local_worker {
        return prepare_workspace(options);
    }
    options
        .project
        .clone()
        .map(fs::canonicalize)
        .transpose()
        .map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not open repository source: {error}"),
                false,
            )
        })
        .map(|root| root.unwrap_or_default())
}

impl LoomView {
    /// Opens the client: to `--remote`, to the worker the setup chose last
    /// time, or on the first-run setup screen when there is neither.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn try_new(
        options: &UiOptions,
        focus_handle: FocusHandle,
    ) -> Result<Self, LoomError> {
        info!("bootstrapping backend connection");
        // A named workspace must exist whether or not a worker is connected
        // yet, so the setup screen does not hide a typo in `--project`.
        if let Some(project) = &options.project {
            fs::canonicalize(project).map_err(|error| {
                LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not open repository source: {error}"),
                    false,
                )
            })?;
        }
        if let Some(remote_url) = &options.remote {
            let token = options.token.clone().unwrap_or_default();
            return Self::bootstrap(options, remote_url, &token, false, focus_handle);
        }
        // Try the enrolled fleet profile first (multi-seed failover with a
        // single device token) before falling back to a legacy single-worker
        // setup file.
        let fleet_path = loom_local::fleet_store::default_fleet_profile_path();
        if let Ok(Some(profile)) = loom_local::fleet_store::load_fleet_profile(&fleet_path) {
            let local_host = std::env::var("HOSTNAME").ok();
            let urls = profile.candidate_urls(local_host.as_deref());
            let mut last_error: Option<(String, LoomError)> = None;
            for url in urls {
                info!("connecting to fleet worker '{url}'");
                match Self::bootstrap(
                    options,
                    &url,
                    &profile.device_token,
                    false,
                    focus_handle.clone(),
                ) {
                    Ok(view) => return Ok(view),
                    Err(error) => {
                        log::warn!(
                            "[loom-ui] could not reach fleet worker '{url}': {}",
                            error.message
                        );
                        last_error = Some((url, error));
                    }
                }
            }
            if let Some((url, error)) = last_error
                && crate::worker_setup::load_initial_worker().is_none()
            {
                return Ok(Self::new_setup(
                    options,
                    None,
                    Some(worker_connection_failure_detail(
                        transport_failure_stage(&url),
                        &error,
                        Some(&profile.device_token),
                    )),
                    focus_handle,
                ));
            }
        }
        if let Some(initial) = crate::worker_setup::load_initial_worker() {
            // Saved by an older client, which reached the worker through an SSH
            // tunnel. Retrying deploys it again with its own address.
            if crate::ssh_worker::is_ssh_url(&initial.url) {
                return Ok(Self::new_setup(
                    options,
                    Some(initial),
                    Some(
                        "Workers deployed over SSH are now reached through Tailscale. \
                         Retry to update this one; its sessions are kept."
                            .to_owned(),
                    ),
                    focus_handle,
                ));
            }
            info!("connecting to the initial worker '{}'", initial.url);
            if initial.local
                && let Err(error) = loom_local::local::ensure_running()
            {
                log::warn!(
                    "[loom-ui] could not start the installed local worker: {}",
                    error.message
                );
            }
            let token = crate::worker_setup::initial_worker_token(&initial);
            match Self::bootstrap(
                options,
                &initial.url,
                &token,
                initial.local,
                focus_handle.clone(),
            ) {
                Ok(view) => return Ok(view),
                Err(error) => {
                    log::warn!(
                        "[loom-ui] could not reconnect to the initial worker '{}': {}",
                        initial.url,
                        error.message
                    );
                    return Ok(Self::new_setup(
                        options,
                        Some(initial.clone()),
                        Some(worker_connection_failure_detail(
                            transport_failure_stage(&initial.url),
                            &error,
                            Some(&token),
                        )),
                        focus_handle,
                    ));
                }
            }
        }
        Ok(Self::new_setup(options, None, None, focus_handle))
    }

    /// Connects to `url`, negotiates, and builds the connected view.
    ///
    /// `local_worker` marks a worker installed on this machine, which adopts
    /// the current directory and serves local folders; a worker elsewhere only
    /// attaches an explicit `--project`.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn bootstrap(
        options: &UiOptions,
        url: &str,
        token: &str,
        local_worker: bool,
        focus_handle: FocusHandle,
    ) -> Result<Self, LoomError> {
        if worker_url_embeds_credential(url) {
            return Err(LoomError::invalid_request(
                "remote URL must not contain credentials; provide the access token separately",
            ));
        }
        // A worker without a token is an unsigned connection: it is accepted as
        // pre-login and signs in with GitHub instead.
        let unsigned = token.trim().is_empty();
        // The identity is remembered under the worker's durable identity, not
        // `node_status.node_id`, which names this worker process only.
        let identity_key = crate::identity_store::worker_key(Some(url));
        let workspace_root = workspace_root_for(options, local_worker)?;
        let remote_options = remote_connection_options(options);
        info!("connecting to worker '{url}'");
        let connection = connect_remote(url, token, &remote_options, &identity_key)?;
        let mut remote_cleanup_guard = Some(ConnectionCleanupGuard::new(connection.clone()));
        info!("worker transport connected; negotiating protocol");
        let negotiation = negotiate(&connection)?;
        let server_protocol_version = Some(negotiation.protocol_version);
        let backend_endpoint = Some(url.to_owned());
        let offers_sign_in = negotiation
            .capabilities
            .contains(loom_core::Capability::GitHubSignIn);
        let node_status = worker_node_status(&connection, None)?;
        let participant = current_participant(&connection)?;
        // A connection accepted without a credential cannot resume a person, so
        // the stored participant is kept as a hint for the sign-in prompt
        // instead; a signed connection resumes it as before.
        let mut remembered = None;
        if participant.is_none()
            && let Some(saved) = crate::identity_store::load(&identity_key)
        {
            if unsigned {
                remembered = Some(saved);
            } else {
                match resume_github_identity(&connection, saved.id) {
                    Ok(Some(_)) => {}
                    // The worker no longer knows this person; ask again on the
                    // next explicit sign-in instead of retrying forever.
                    Ok(None) => crate::identity_store::clear(&identity_key),
                    Err(error) => log::debug!(
                        "[loom-ui] could not resume the GitHub identity for worker '{}': {}",
                        identity_key,
                        error.message
                    ),
                }
            }
        }
        let pre_login = unsigned && participant.is_none();
        let node_id = node_status.node_id.clone();
        let mut view = if pre_login {
            info!(
                "worker accepted the connection without a credential; waiting for a GitHub \
                 sign-in"
            );
            Self::new_pre_login(
                connection.clone(),
                node_status,
                WorkspaceConfig::default(),
                server_protocol_version,
                backend_endpoint,
                offers_sign_in,
                local_worker,
                false,
                focus_handle,
            )
        } else {
            Self::initialize_from_connection(
                options,
                connection,
                workspace_root,
                false,
                remote_cleanup_guard.take(),
                focus_handle,
                true,
                server_protocol_version,
                backend_endpoint,
                local_worker,
            )?
        };
        if unsigned {
            // Opened without an operator token. A replayed sign-in may already
            // have bound a person, but the connection still holds no operator
            // token, so it stays governed by the worker's session roles.
            view.mark_node_unsigned(node_id.clone());
        }
        if let Some(identity) = remembered {
            view.remember_identity(node_id, identity);
        }
        if let Some(guard) = &mut remote_cleanup_guard {
            guard.disarm();
        }
        view.remote_options = remote_options;
        view.github_sign_in_available = offers_sign_in;
        // The link is honoured once: a reconnect returns to the session that was
        // open rather than pulling the workspace back to the linked one.
        view.startup = Some(crate::worker_setup::StartupConnection {
            url: url.to_owned(),
            token: token.to_owned(),
            local: local_worker,
            options: UiOptions {
                session: None,
                ..options.clone()
            },
        });
        Ok(view)
    }

    /// Installs the latest released worker on this machine and connects to it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn install_local_worker(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else {
            return;
        };
        if setup.busy {
            return;
        }
        setup.busy = true;
        setup.error = None;
        setup.progress = Some("Installing the loom-server worker…".to_owned());
        let options = setup.options.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let install_options = loom_local::local::LocalInstallOptions {
                explicit_binary: options.server_binary.clone(),
                reset_state: options.reset_state,
                port: loom_local::local::DEFAULT_PORT,
            };
            let result = cx
                .background_spawn(async move {
                    let source = loom_local::worker::GitHubReleases::default();
                    loom_local::local::install_and_start(&source, &install_options, &mut |step| {
                        log::info!("[loom-ui] {}", step.label());
                    })
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                match result {
                    Ok(worker) => {
                        if let Some(setup) = view.setup.as_mut() {
                            // The connect below owns the rest of the progress.
                            setup.busy = false;
                            setup.progress =
                                Some(format!("Installed loom-server {}. Connecting…", worker.tag));
                        }
                        view.connect_setup_target(worker.url, worker.token, true, cx);
                    }
                    Err(error) => {
                        view.fail_setup(WorkerConnectionStage::LocalProvision, &error, None, cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Connects to the worker named by the setup form.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn connect_setup_worker(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_ref() else {
            return;
        };
        let value = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let url = value(&setup.url_input);
        let token = value(&setup.token_input);
        if let Err(message) = validate_worker_connect_url(&url, true) {
            if let Some(setup) = self.setup.as_mut() {
                setup.error = Some(message);
            }
            cx.notify();
            return;
        }
        self.connect_setup_target(url, token, false, cx);
    }

    /// Retries the worker this client was set up with.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn retry_initial_worker(&mut self, cx: &mut Context<Self>) {
        let Some(existing) = self.setup.as_ref().and_then(|setup| setup.existing.clone()) else {
            return;
        };
        if existing.local
            && let Err(error) = loom_local::local::ensure_running()
        {
            log::warn!(
                "[loom-ui] could not start the installed local worker: {}",
                error.message
            );
        }
        let token = crate::worker_setup::initial_worker_token(&existing);
        self.connect_setup_target(existing.url, token, existing.local, cx);
    }

    /// Connects to `url` from the setup screen and replaces the view with the
    /// connected one when that succeeds.
    #[cfg(not(target_family = "wasm"))]
    fn connect_setup_target(
        &mut self,
        url: String,
        token: String,
        local: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(setup) = self.setup.as_mut() else {
            return;
        };
        if setup.busy {
            return;
        }
        setup.busy = true;
        setup.error = None;
        setup.progress = Some("Connecting to the worker…".to_owned());
        let options = setup.options.clone();
        let focus_handle = self.composer_focus_handle.clone();
        let stage = transport_failure_stage(&url);
        cx.notify();
        cx.spawn(async move |view, cx| {
            let connect_url = url.clone();
            let connect_token = token.clone();
            let background_token = connect_token.clone();
            let remote_options = remote_connection_options(&options);
            let result = cx
                .background_spawn(async move {
                    let (connect_url, background_token) =
                        crate::ssh_worker::resolve(connect_url, background_token)?;
                    let identity_key =
                        crate::identity_store::worker_key(Some(connect_url.as_str()));
                    let unsigned =
                        crate::credential_store::connects_unsigned(&connect_url, &background_token);
                    let connection = connect_remote(
                        &connect_url,
                        &background_token,
                        &remote_options,
                        &identity_key,
                    )?;
                    let negotiation = match negotiate(&connection) {
                        Ok(negotiation) => negotiation,
                        Err(error) => {
                            let _ = connection.close();
                            return Err(error);
                        }
                    };
                    let node_status = match worker_node_status(&connection, None) {
                        Ok(status) => status,
                        Err(error) => {
                            let _ = connection.close();
                            return Err(error);
                        }
                    };
                    let pre_login = unsigned
                        && current_participant(&connection)
                            .map(|participant| participant.is_none())
                            .unwrap_or(false);
                    Ok::<_, LoomError>((
                        connection,
                        negotiation,
                        node_status,
                        pre_login,
                        connect_url,
                        background_token,
                    ))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let Some(setup) = view.setup.as_ref() else {
                    return;
                };
                let options = setup.options.clone();
                match result {
                    Ok((connection, negotiation, node_status, pre_login, url, connect_token)) => {
                        let offers_sign_in = negotiation
                            .capabilities
                            .contains(loom_core::Capability::GitHubSignIn);
                        let node_id = node_status.node_id.clone();
                        let mut built = if pre_login {
                            Ok(LoomView::new_pre_login(
                                connection,
                                node_status,
                                WorkspaceConfig::default(),
                                Some(negotiation.protocol_version),
                                Some(url.clone()),
                                offers_sign_in,
                                local,
                                false,
                                focus_handle.clone(),
                            ))
                        } else {
                            workspace_root_for(&options, local).and_then(|workspace_root| {
                                let guard = ConnectionCleanupGuard::new(connection.clone());
                                let mut initialized = LoomView::initialize_from_connection(
                                    &options,
                                    connection,
                                    workspace_root,
                                    false,
                                    Some(guard),
                                    focus_handle.clone(),
                                    true,
                                    Some(negotiation.protocol_version),
                                    Some(url.clone()),
                                    local,
                                )?;
                                initialized.github_sign_in_available = offers_sign_in;
                                Ok(initialized)
                            })
                        };
                        match built.as_mut() {
                            Ok(initialized) => {
                                if connect_token.trim().is_empty() {
                                    initialized.mark_node_unsigned(node_id);
                                }
                                crate::worker_setup::save_initial_worker(
                                    &crate::worker_setup::InitialWorker {
                                        url: url.clone(),
                                        local,
                                    },
                                );
                                if !local {
                                    crate::worker_setup::save_initial_worker_token(&connect_token);
                                }
                                initialized.startup =
                                    Some(crate::worker_setup::StartupConnection {
                                        url: url.clone(),
                                        token: connect_token.clone(),
                                        local,
                                        // Honoured once; see `bootstrap`.
                                        options: UiOptions {
                                            session: None,
                                            ..options.clone()
                                        },
                                    });
                                std::mem::swap(view, initialized);
                            }
                            Err(error) => view.fail_setup(stage, error, Some(&connect_token), cx),
                        }
                    }
                    Err(error) => view.fail_setup(stage, &error, Some(&connect_token), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows why the setup screen could not reach or install a worker.
    #[cfg(not(target_family = "wasm"))]
    fn fail_setup(
        &mut self,
        stage: WorkerConnectionStage,
        error: &LoomError,
        secret: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(setup) = self.setup.as_mut() {
            setup.busy = false;
            setup.progress = None;
            setup.error = Some(worker_connection_failure_detail(stage, error, secret));
        }
        cx.notify();
    }

    /// The bootstrap constructor threads the negotiated backend metadata into
    /// the view alongside the transport details, so it takes one argument per
    /// startup concern rather than a bag struct.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn initialize_from_connection(
        options: &UiOptions,
        connection: ClientConnection,
        workspace_root: PathBuf,
        demo_workspace: bool,
        mut remote_cleanup_guard: Option<ConnectionCleanupGuard>,
        focus_handle: FocusHandle,
        discover_models: bool,
        server_protocol_version: Option<ProtocolVersion>,
        backend_endpoint: Option<String>,
        local_worker: bool,
    ) -> Result<Self, LoomError> {
        let node_status = worker_node_status(&connection, None)?;
        let default_backend_node_id = node_status.node_id.clone();
        let mut workspaces = list_workspaces(&connection)?;
        let workspace = match workspaces.first() {
            Some(workspace) => workspace.clone(),
            None => {
                let workspace = create_workspace(&connection, "Default")?;
                workspaces.push(workspace.clone());
                workspace
            }
        };
        let workspace_id = workspace.id;
        let workspace_config = workspace_config(&connection, workspace_id)?;
        let worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            backend_endpoint.as_deref(),
        );
        let sessions = list_workspace_sessions(&connection, workspace_id)?;
        info!("loaded {} session(s)", sessions.len());
        let had_sessions = !sessions.is_empty();
        // `--session` or a `loom://` link names one session, and it wins over
        // the session the client would have resumed. An id this worker does not
        // list (unknown, archived, or another worker's) is reported and the
        // usual session opens instead of an empty workspace.
        let requested_session = options.session.map(|session| session.to_string());
        let (linked, session_notice) = linked_session(&sessions, requested_session.as_deref());
        let (session, new_session) = match linked {
            Some(session) => {
                info!("opening the linked session {}", session.id);
                (session, false)
            }
            None => match sessions.into_iter().next() {
                Some(session) => {
                    info!("resuming session {}", session.id);
                    (session, false)
                }
                None => {
                    if workspace_root.as_os_str().is_empty() {
                        (empty_session_snapshot(workspace_id), false)
                    } else {
                        info!("creating a session for the requested workspace");
                        (
                            create_session_in_workspace(
                                &connection,
                                workspace_id,
                                session_name_for_path(&workspace_root)
                                    .as_deref()
                                    .unwrap_or("New session"),
                            )?,
                            true,
                        )
                    }
                }
            },
        };
        let has_session = had_sessions || new_session;
        if new_session && !workspace_root.as_os_str().is_empty() {
            if local_worker {
                let response = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
                    FilesystemRequest::AttachSessionDirectory {
                        session_id: session.id,
                        source: workspace_root.display().to_string(),
                        path: "sources/local".to_owned(),
                    },
                )));
                match response.result? {
                    ServerResponse::Filesystem(FilesystemResponse::SessionDirectoryAttached {
                        ..
                    }) => {}
                    response => {
                        return Err(unexpected_response("directory attachment", response));
                    }
                }
            } else if workspace_root.join(".git").exists() {
                attach_session_repository(
                    &connection,
                    session.id,
                    &workspace_root.display().to_string(),
                    "repo",
                )?;
            }
        }
        let model_catalog = list_models(&connection)?;
        let models = model_catalog.models;
        let model_provider_names = model_catalog.provider_names;
        let model = preferred_model_choice(&models, &options.model);
        let node_model_catalogs =
            BTreeMap::from([(default_backend_node_id.clone(), models.clone())]);
        info!(
            "loaded {} model(s); selected '{}'",
            models.len(),
            model.as_str()
        );
        let run = if demo_workspace {
            info!("starting demo agent run");
            Some(start_run(&connection, &session, &model, &options.task)?)
        } else {
            None
        };
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let session_node_ids = if has_session {
            BTreeMap::from([(session.id, default_backend_node_id.clone())])
        } else {
            BTreeMap::new()
        };
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();
        let preferences = UiPreferences::load();
        let mut view = Self {
            backend,
            connection: connection.clone(),
            #[cfg(not(target_family = "wasm"))]
            setup: None,
            #[cfg(not(target_family = "wasm"))]
            startup: None,
            #[cfg(all(test, not(target_family = "wasm")))]
            owned_backend: None,
            server_protocol_version,
            backend_endpoint,
            remote_options: remote_connection_options(options),
            browser_client: false,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids,
            workspace_id,
            workspaces,
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: local_worker,
            unsigned_nodes: BTreeSet::new(),
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available: false,
            github_login_node_id: None,
            local_current_directory: (local_worker
                && !demo_workspace
                && !workspace_root.as_os_str().is_empty())
            .then(|| workspace_root.clone()),
            sessions: if has_session {
                vec![session.clone()]
            } else {
                Vec::new()
            },
            project_snapshot: None,
            project_tree_snapshots: Vec::new(),
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources: BTreeMap::new(),
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session: session.clone(),
            active_run: run.clone(),
            active_run_id: run.as_ref().map(|run| run.id),
            context_inspection: None,
            provider_add_form: ProviderAddForm::default(),
            default_model: model.clone(),
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model,
            models: models.clone(),
            default_models: models,
            node_model_catalogs,
            node_model_provider_names: BTreeMap::from([(
                default_backend_node_id.clone(),
                model_provider_names,
            )]),
            model_catalog_node_id: Some(default_backend_node_id.clone()),
            archived_sessions: ArchivedSessionsState::default(),
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            covering_surface: None,
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: Vec::new(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: session.state,
            run_state: run.as_ref().map(|run| run.state),
            review: ReviewState::default(),
            session_repositories: Vec::new(),
            session_directories: Vec::new(),
            selected_repository_id: None,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace,
            login_enabled: true,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: worker_nodes.len() as u64,
            worker_nodes,
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config,
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        };
        // The link's notice belongs on the workspace it fell back to, not on
        // the setup or startup screen that comes before it.
        view.status_banner = session_notice.map(SystemNote::status);
        if discover_models {
            view.refresh_models();
        }
        view.refresh_sessions()?;
        let active_session = view.active_session.clone();
        if has_session {
            view.load_session(active_session);
        }
        // Cover every project so delegated sub-tasks nest in the sidebar tree
        // from the first frame, not just the active project's.
        view.refresh_project_snapshots();
        info!("initial session state loaded");
        if let Some(guard) = &mut remote_cleanup_guard {
            guard.disarm();
        }
        Ok(view)
    }

    /// The canned multi-user state the browser demo shows without a worker.
    ///
    /// A demo page has no backend, so nothing answers the roster request and
    /// nothing records a shared history. This builds the projection a shared
    /// session would have: the person viewing the demo as its owner, one other
    /// person on the roster, a direction the other person gave the agent, and
    /// peer chat between the two of them.
    #[cfg(target_family = "wasm")]
    fn demo_multi_user_state(
        session_id: AgentSessionId,
        timestamp: loom_core::Timestamp,
    ) -> (crate::collaboration::CollaborationState, Vec<TimelineItem>) {
        use loom_core::{
            Author, CollaborationEntry, CollaborationEntryKind, ParticipantIdentity, Recipient,
            RosterEntry, SessionRole, github_participant_id,
        };

        let me = ParticipantIdentity {
            id: github_participant_id(141_030),
            display_name: "mara-voss".to_owned(),
        };
        let sam = ParticipantIdentity {
            id: github_participant_id(141_031),
            display_name: "sam-rivera".to_owned(),
        };
        let direction = "Add cursor pagination to the sessions list.";
        let collaboration = crate::collaboration::CollaborationState {
            identity_loaded: true,
            identity: Some(me.clone()),
            support: crate::collaboration::CollaborationSupport::Supported,
            roster_session: Some(session_id),
            roster: vec![
                RosterEntry {
                    participant: me.clone(),
                    role: SessionRole::Owner,
                    presence: loom_protocol::PresenceStatus::Online,
                    connections: 2,
                    last_active_at: None,
                },
                RosterEntry {
                    participant: sam.clone(),
                    role: SessionRole::Participant,
                    presence: loom_protocol::PresenceStatus::Online,
                    connections: 1,
                    last_active_at: None,
                },
            ],
            // The agent-directed direction below is a `User` row; the author
            // is what names its sender instead of "You".
            message_authors: vec![(
                direction.to_owned(),
                Author::Participant {
                    participant: me.clone(),
                    role: SessionRole::Owner,
                },
            )],
            ..Default::default()
        };
        let timeline = vec![
            TimelineItem::User(direction.to_owned()),
            TimelineItem::Assistant(AssistantTurn::text(
                "Added cursor pagination to the sessions list. The list keeps its place while a \
                 run streams.",
            )),
            TimelineItem::Collaboration(Box::new(CollaborationEntry {
                session_id,
                run_id: None,
                author: Author::Participant {
                    participant: me,
                    role: SessionRole::Owner,
                },
                recipient: Recipient::People,
                kind: CollaborationEntryKind::PeerMessage {
                    text: "@sam-rivera can you take the reconnect test?".to_owned(),
                },
                revision: None,
                created_at: timestamp,
            })),
            TimelineItem::Collaboration(Box::new(CollaborationEntry {
                session_id,
                run_id: None,
                author: Author::Participant {
                    participant: sam,
                    role: SessionRole::Participant,
                },
                recipient: Recipient::People,
                kind: CollaborationEntryKind::PeerMessage {
                    text: "@mara-voss sure, running it on the cursor branch now.".to_owned(),
                },
                revision: None,
                created_at: timestamp,
            })),
        ];
        (collaboration, timeline)
    }

    /// The worker section the browser demo shows in the sidebar.
    ///
    /// A session with no worker reads as one whose worker was removed, which is
    /// what a demo page would otherwise look like. This gives the canned
    /// session a worker to belong to, named for what it is. It carries no
    /// connection, so nothing polls it and nothing can fail on it.
    #[cfg(target_family = "wasm")]
    fn demo_worker_node() -> WorkerNodeEntry {
        WorkerNodeEntry {
            id: 0,
            status: loom_protocol::WorkerNodeStatus {
                node_id: String::new(),
                name: "loom-demo".to_owned(),
                online: true,
                capabilities: loom_core::CapabilitySet::default(),
                resources: loom_protocol::WorkerNodeResources {
                    cpu_count: 12,
                    cpu_usage_percent: Some(23),
                    memory_usage_percent: Some(41),
                    memory_total_bytes: Some(32 * 1024 * 1024 * 1024),
                    memory_available_bytes: Some(19 * 1024 * 1024 * 1024),
                    disk_total_bytes: Some(512 * 1024 * 1024 * 1024),
                    disk_available_bytes: Some(128 * 1024 * 1024 * 1024),
                },
            },
            is_local: false,
            remote_startup: false,
            url: None,
            connection: None,
            connection_state: WorkerConnectionState::Connected,
            connection_detail: None,
            severe_load_streak: 0,
        }
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn new_browser_disconnected(
        options: &BrowserOptions,
        startup_error: Option<String>,
        focus_handle: FocusHandle,
    ) -> Self {
        let connection = ClientConnection::Disconnected;
        let backend = BackendWorker::spawn(connection.clone());
        let workspace_id = WorkspaceId::new();
        let timestamp = loom_core::Timestamp::from_unix_millis(0);
        let demo_mode = options.demo();
        // A demo session is not a worker's session, so it has no history to age
        // from. These ages read as a session that was opened a few minutes ago
        // and touched since, instead of the epoch a placeholder carries.
        let demo_age = |millis: u64| {
            loom_core::Timestamp::from_unix_millis(
                loom_core::Timestamp::now()
                    .as_unix_millis()
                    .saturating_sub(millis),
            )
        };
        let active_session = AgentSessionSnapshot {
            id: AgentSessionId::new(),
            workspace_id,
            name: if demo_mode {
                "Demo conversation"
            } else {
                "No worker connected"
            }
            .to_owned(),
            goal: None,
            state: AgentSessionState::Idle,
            created_at: if demo_mode {
                demo_age(9 * 60_000)
            } else {
                timestamp
            },
            updated_at: if demo_mode {
                demo_age(2 * 60_000)
            } else {
                timestamp
            },
            // The placeholder is not a worker's session, so nothing chose its
            // name; it reads like any session written before titles existed.
            title_source: loom_core::SessionTitleSource::Auto,
            backend: None,
        };
        let node_input_initial = options.remote().trim().to_owned();
        let node_token_initial = options.token().trim().to_owned();
        let preferences = UiPreferences::load();
        let demo_session =
            demo_mode.then(|| Self::demo_multi_user_state(active_session.id, timestamp));
        // The demo's timeline is set below with the session fields; its
        // collaboration state is assigned after the literal so the shared
        // defaults stay in one place.
        let (demo_collaboration, demo_timeline) = demo_session.unzip();

        let mut view = Self {
            connected: demo_mode,
            unsigned_nodes: BTreeSet::new(),
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available: false,
            github_login_node_id: None,
            browser_demo_mode: demo_mode,
            backend,
            connection,
            server_protocol_version: None,
            backend_endpoint: (!options.remote().is_empty()).then(|| options.remote().to_owned()),
            browser_client: true,
            default_backend_node_id: String::new(),
            node_backends: BTreeMap::new(),
            node_names: if demo_mode {
                BTreeMap::from([(String::new(), "loom-demo".to_owned())])
            } else {
                BTreeMap::new()
            },
            session_node_ids: BTreeMap::new(),
            workspace_id,
            workspaces: Vec::new(),
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: false,
            local_current_directory: None,
            sessions: if demo_mode {
                vec![active_session.clone()]
            } else {
                Vec::new()
            },
            project_snapshot: None,
            project_tree_snapshots: Vec::new(),
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources: BTreeMap::new(),
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session,
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            default_model: if demo_mode {
                ModelId::new("deterministic/demo")
            } else {
                ModelId::new("default")
            },
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model: if demo_mode {
                ModelId::new("deterministic/demo")
            } else {
                ModelId::new("default")
            },
            models: if demo_mode {
                vec![ModelId::new("deterministic/demo")]
            } else {
                Vec::new()
            },
            default_models: if demo_mode {
                vec![ModelId::new("deterministic/demo")]
            } else {
                Vec::new()
            },
            node_model_catalogs: BTreeMap::new(),
            node_model_provider_names: BTreeMap::new(),
            model_catalog_node_id: None,
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            // A configured page bootstraps at once and shows only the startup
            // screen; an unconfigured page is onboarded by the welcome dialog,
            // whose button opens Settings. Neither first frame starts on the
            // settings dialog, which would cover the startup screen.
            covering_surface: browser_startup_covering_surface(),
            archived_sessions: ArchivedSessionsState::default(),
            provider_add_form: ProviderAddForm::default(),
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: demo_timeline.unwrap_or_default(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: AgentSessionState::Idle,
            run_state: None,
            review: ReviewState::default(),
            session_repositories: Vec::new(),
            session_directories: Vec::new(),
            selected_repository_id: None,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: demo_mode,
            login_enabled: false,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: 0,
            worker_nodes: demo_mode.then(Self::demo_worker_node).into_iter().collect(),
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config: WorkspaceConfig::default(),
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            browser_failover_urls: options.failover_urls().to_vec(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            node_input_initial,
            node_token_initial,
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_workspace: options.workspace().map(str::to_owned),
            browser_model: options.model().cloned(),
            browser_session: options.session().map(str::to_owned),
            browser_window_initialized: true,
            browser_resume_in_flight: false,
            browser_startup_error: startup_error,
            browser_starting: options.is_configured() && !options.demo(),
            browser_connection_lost: None,
        };
        view.collaboration = demo_collaboration.unwrap_or_default();
        view
    }

    /// Builds the view for a worker that accepted the connection without a
    /// credential.
    ///
    /// Such a connection is pre-login: the worker refuses the workspace,
    /// session, provider, and collaboration reads until a person signs in, so
    /// the view starts with no workspace state and shows the sign-in prompt in
    /// place of the composer. Signing in then runs the same load path a
    /// successful connect uses.
    #[allow(clippy::too_many_arguments)]
    fn new_pre_login(
        connection: ClientConnection,
        node_status: WorkerNodeStatus,
        workspace_config: WorkspaceConfig,
        server_protocol_version: Option<ProtocolVersion>,
        backend_endpoint: Option<String>,
        github_sign_in_available: bool,
        local_directory_sources_available: bool,
        browser_client: bool,
        focus_handle: FocusHandle,
    ) -> Self {
        let default_backend_node_id = node_status.node_id.clone();
        let worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            backend_endpoint.as_deref(),
        );
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();
        let workspace_id = WorkspaceId::new();
        let active_session = empty_session_snapshot(workspace_id);
        let model = ModelId::new("default");
        let preferences = UiPreferences::load();
        let mut unsigned_nodes = BTreeSet::new();
        unsigned_nodes.insert(default_backend_node_id.clone());
        let mut awaiting_sign_in_nodes = BTreeSet::new();
        awaiting_sign_in_nodes.insert(default_backend_node_id.clone());
        let mut collaboration = crate::collaboration::CollaborationState::default();
        // The identity answer is known to be "no person": the worker accepted
        // the upgrade without a credential and refuses everything else.
        collaboration.identity_loaded = true;
        collaboration.support = crate::collaboration::CollaborationSupport::Supported;
        Self {
            #[cfg(target_family = "wasm")]
            connected: true,
            #[cfg(target_family = "wasm")]
            browser_demo_mode: false,
            connection: connection.clone(),
            #[cfg(not(target_family = "wasm"))]
            setup: None,
            #[cfg(not(target_family = "wasm"))]
            startup: None,
            #[cfg(all(test, not(target_family = "wasm")))]
            owned_backend: None,
            server_protocol_version,
            backend_endpoint,
            #[cfg(not(target_family = "wasm"))]
            remote_options: RemoteConnectionOptions::default(),
            browser_client,
            backend,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids: BTreeMap::new(),
            workspace_id,
            workspaces: Vec::new(),
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available,
            local_current_directory: None,
            sessions: Vec::new(),
            project_snapshot: None,
            project_tree_snapshots: Vec::new(),
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources: BTreeMap::new(),
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session: active_session.clone(),
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            provider_add_form: ProviderAddForm::default(),
            default_model: model.clone(),
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model: model.clone(),
            models: vec![model.clone()],
            default_models: vec![model.clone()],
            node_model_catalogs: BTreeMap::from([(default_backend_node_id.clone(), vec![model])]),
            node_model_provider_names: BTreeMap::new(),
            model_catalog_node_id: Some(default_backend_node_id.clone()),
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            covering_surface: None,
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: Vec::new(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            archived_sessions: ArchivedSessionsState::default(),
            pending_approval: None,
            pending_input: None,
            collaboration,
            unsigned_nodes,
            awaiting_sign_in_nodes,
            remembered_identities: BTreeMap::new(),
            github_sign_in_available,
            github_login_node_id: None,
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: active_session.state,
            run_state: None,
            review: ReviewState::default(),
            session_repositories: Vec::new(),
            session_directories: Vec::new(),
            selected_repository_id: None,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: false,
            login_enabled: true,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: worker_nodes.len() as u64,
            worker_nodes,
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config,
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            #[cfg(target_family = "wasm")]
            browser_failover_urls: Vec::new(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            #[cfg(target_family = "wasm")]
            browser_workspace: None,
            #[cfg(target_family = "wasm")]
            browser_model: None,
            // A page that waits for a sign-in carries no link: the workspace
            // loads after the sign-in and the reload picks its landing session
            // the way it always does.
            #[cfg(target_family = "wasm")]
            browser_session: None,
            #[cfg(target_family = "wasm")]
            browser_window_initialized: false,
            #[cfg(target_family = "wasm")]
            browser_resume_in_flight: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        }
    }

    /// Builds the view for the browser client: connects to a remote backend
    /// over the in-page WebSocket transport and resolves the same project /
    /// session / model state that native's remote-mode bootstrap resolves,
    /// using the `_async` request helpers since nothing may block the page's
    /// single JS thread.
    ///
    /// Everything the first workspace frame shows is resolved here, including
    /// every workspace's sessions, the project snapshots that group them, and
    /// the sources of the project the client lands on. The caller still opens
    /// that session once the view is mounted, because the conversation load
    /// needs a `Context`, but the view it mounts already describes the
    /// workspace it is about to show.
    #[cfg(target_family = "wasm")]
    pub(crate) async fn try_new_browser(
        options: &BrowserOptions,
        focus_handle: FocusHandle,
    ) -> Result<Self, LoomError> {
        if worker_url_embeds_credential(options.remote()) {
            return Err(LoomError::invalid_request(
                "remote URL must not contain credentials; provide the access token separately",
            ));
        }
        let remote = options.remote().trim();
        // The durable key of the worker this page reaches: the kept sign-in and
        // the remembered identity are stored under it.
        let identity_key =
            crate::identity_store::worker_key((!remote.is_empty()).then_some(remote));
        // A page with no operator token replays the GitHub sign-in the client
        // kept for this worker. The browser reports a refused credential only as
        // a closed socket, so the connect itself retries once without it.
        let (connection, negotiation) =
            connect_browser(options.remote(), options.token(), &identity_key)
                .await
                .map_err(BrowserConnectFailure::into_error)?;
        let mut cleanup_guard = ConnectionCleanupGuard::new(connection.clone());
        let node_status = worker_node_status_async(&connection, None).await?;
        let github_sign_in_available = negotiation
            .capabilities
            .contains(loom_core::Capability::GitHubSignIn);
        // A page that names a worker but no token connects unsigned: the worker
        // accepts it as pre-login, so there is no workspace to load until the
        // person signs in.
        let unsigned = options.token().trim().is_empty();
        let participant = current_participant_async(&connection).await?;
        // A connection accepted without a credential cannot resume a person, so
        // the stored participant is kept as a hint for the sign-in prompt
        // instead; a signed connection resumes it as before.
        let mut remembered = None;
        if participant.is_none()
            && let Some(saved) = crate::identity_store::load(&identity_key)
        {
            if unsigned {
                remembered = Some(saved);
            } else {
                match resume_github_identity_async(&connection, saved.id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => crate::identity_store::clear(&identity_key),
                    Err(error) => log::debug!(
                        "[loom-ui] could not resume the GitHub identity for worker '{}': {}",
                        identity_key,
                        error.message
                    ),
                }
            }
        }
        let default_backend_node_id = node_status.node_id.clone();
        let pre_login = unsigned && participant.is_none();
        if pre_login {
            if let Err(error) = options.persist_connection() {
                log::warn!("[loom-ui] could not save the bootstrap worker config: {error}");
            }
            cleanup_guard.disarm();
            let mut view = Self::new_pre_login(
                connection,
                node_status,
                WorkspaceConfig::default(),
                Some(negotiation.protocol_version),
                (!options.remote().is_empty()).then(|| options.remote().to_owned()),
                github_sign_in_available,
                false,
                true,
                focus_handle,
            );
            if let Some(identity) = remembered {
                view.remember_identity(default_backend_node_id, identity);
            }
            return Ok(view);
        }
        let mut workspaces = list_workspaces_async(&connection).await?;
        let workspace = match active_workspace(&workspaces) {
            Some(workspace) => workspace.clone(),
            None => {
                let workspace = create_workspace_async(&connection, "Default").await?;
                workspaces.push(workspace.clone());
                workspace
            }
        };
        let workspace_id = workspace.id;
        let workspace_config = workspace_config_async(&connection, workspace_id).await?;
        let mut worker_nodes = initial_worker_nodes(
            node_status,
            connection.clone(),
            &workspace_config,
            Some(options.remote()),
        );
        if let Err(error) = options.persist_connection() {
            worker_nodes[0].connection_detail = Some(worker_connection_failure_detail(
                WorkerConnectionStage::BootstrapSave,
                &error,
                Some(options.token()),
            ));
        }
        // A worker keeps its projects under its own workspaces, so the list is
        // read from all of them: reading only the home workspace made the rest
        // of the sidebar appear a moment after the workspace did.
        let mut sessions = Vec::new();
        for workspace in &workspaces {
            sessions.extend(list_workspace_sessions_async(&connection, workspace.id).await?);
        }
        // Newest activity first, which is the order the landing project is
        // chosen from; the sidebar orders its own rows.
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let workspace_root = options.workspace().map(PathBuf::from).unwrap_or_default();
        // A project is created only for a page that named a source, and only
        // when the worker has none at all; otherwise the client opens what is
        // already there.
        if sessions.is_empty() && options.workspace().is_some() {
            let created = create_session_in_workspace_async(
                &connection,
                workspace_id,
                session_name_for_path(&workspace_root)
                    .as_deref()
                    .unwrap_or("New session"),
            )
            .await?;
            if !workspace_root.as_os_str().is_empty() {
                attach_session_repository_async(
                    &connection,
                    created.id,
                    &workspace_root.display().to_string(),
                    "repo",
                )
                .await?;
            }
            sessions.push(created);
        }
        // One request per project covers its root and every delegated agent, so
        // loading these before the first frame keeps a sub-agent session from
        // painting as a project of its own and then moving under its project.
        let projects = load_project_snapshots(&connection, &sessions).await;
        // A link names one session and wins over the landing choice, including
        // a delegated sub-agent's transcript. An id the worker does not list
        // (unknown, archived, or another worker's) leaves the landing session
        // in place and is reported instead of opening an empty workspace.
        let (linked, session_notice) = linked_session(&sessions, options.session());
        // The most recently active session is often a delegated sub-agent, so
        // the client opens the project that owns it rather than its transcript.
        let session = linked
            .or_else(|| landing_session(&sessions, &projects))
            .unwrap_or_else(|| empty_session_snapshot(workspace_id));
        let project_snapshot = projects
            .iter()
            .find(|project| {
                project.root_session_id == session.id
                    || project
                        .agents
                        .iter()
                        .any(|agent| agent.session_id == session.id)
            })
            .cloned();
        // The header and the landing project's row show the session's sources,
        // so they are read with the rest of the startup state instead of
        // appearing after the first frame.
        let (session_repositories, session_directories) =
            load_session_sources(&connection, session.id).await;
        let selected_repository_id = session_repositories.first().map(|repository| repository.id);
        let session_sources = session_source_label(&session_repositories, &session_directories)
            .map(|label| BTreeMap::from([(session.id, label)]))
            .unwrap_or_default();
        let model_catalog = list_models_async(&connection).await?;
        let models = model_catalog.models;
        let model_provider_names = model_catalog.provider_names;
        let model = options
            .model()
            .map(|model| preferred_model_choice(&models, model))
            .or_else(|| models.first().cloned())
            .unwrap_or_else(|| ModelId::new("default"));
        let node_model_catalogs =
            BTreeMap::from([(default_backend_node_id.clone(), models.clone())]);
        let backend = BackendWorker::spawn(connection.clone());
        let node_backends = BTreeMap::from([(default_backend_node_id.clone(), backend.clone())]);
        let session_node_ids = sessions
            .iter()
            .map(|session| (session.id, default_backend_node_id.clone()))
            .collect();
        let node_names = worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect();

        let preferences = UiPreferences::load();
        // A page opened without an operator token stays unsigned even when a
        // replayed sign-in already bound a person: it is governed by the
        // worker's session roles, never by operator authority.
        let unsigned_nodes = if unsigned {
            BTreeSet::from([default_backend_node_id.clone()])
        } else {
            BTreeSet::new()
        };
        let mut view = Self {
            connected: true,
            unsigned_nodes,
            awaiting_sign_in_nodes: BTreeSet::new(),
            remembered_identities: BTreeMap::new(),
            github_sign_in_available,
            github_login_node_id: None,
            browser_demo_mode: false,
            backend,
            connection: connection.clone(),
            server_protocol_version: Some(negotiation.protocol_version),
            backend_endpoint: (!options.remote().is_empty()).then(|| options.remote().to_owned()),
            browser_client: true,
            default_backend_node_id: default_backend_node_id.clone(),
            node_backends,
            node_names,
            session_node_ids,
            workspace_id,
            workspaces,
            node_workspaces: BTreeMap::new(),
            local_directory_sources_available: false,
            local_current_directory: None,
            sessions,
            project_snapshot,
            project_tree_snapshots: projects,
            project_child_review: None,
            project_snapshot_stale: false,
            stale_project_snapshots: BTreeSet::new(),
            stale_project_snapshots_refreshing: false,
            project_snapshot_refreshing: None,
            missing_project_snapshots_refreshing: false,
            workspace_feed_after_sequence: None,
            workspace_feed_epoch: None,
            workspace_feed_poll_scheduled: false,
            workspace_feed_poll: Default::default(),
            session_poll: Default::default(),
            event_push: Default::default(),
            page_hidden: false,
            visibility_subscription: None,
            activation_subscription: None,
            window_active: true,
            notifications: preferences.notifications,
            workspace_feed_live: false,
            project_list: None,
            project_list_subscription: None,
            project_list_view: None,
            project_list_active: None,
            session_sources,
            session_source_lookups: BTreeMap::new(),
            session_source_request_in_flight: false,
            session_pending_work: BTreeMap::new(),
            node_session_load_errors: BTreeMap::new(),
            active_session: session.clone(),
            active_run: None,
            active_run_id: None,
            context_inspection: None,
            provider_add_form: ProviderAddForm::default(),
            default_model: model.clone(),
            session_models: BTreeMap::new(),
            auto_approve_actions: true,
            session_auto_approve_actions: BTreeMap::new(),
            ask_before_destructive_actions: false,
            session_ask_before_destructive_actions: BTreeMap::new(),
            session_task_cache: BTreeMap::new(),
            optimistic_messages: Vec::new(),
            queued_directions: Vec::new(),
            forced_directions: None,
            sending_message: false,
            status_banner: None,
            reconnecting: None,
            offline_queue: Default::default(),
            connectivity_attempt_in_flight: false,
            status_details_open: false,
            model,
            models: models.clone(),
            default_models: models,
            node_model_catalogs,
            node_model_provider_names: BTreeMap::from([(
                default_backend_node_id.clone(),
                model_provider_names,
            )]),
            model_catalog_node_id: Some(default_backend_node_id.clone()),
            model_refreshes_in_flight: BTreeSet::new(),
            model_catalog_refreshed_at: BTreeMap::new(),
            model_select: None,
            default_model_select: None,
            model_select_subscription: None,
            default_model_select_subscription: None,
            model_select_items: Vec::new(),
            default_model_select_items: Vec::new(),
            model_select_value: None,
            default_model_select_value: None,
            model_select_choices: BTreeMap::new(),
            default_model_select_choices: BTreeMap::new(),
            covering_surface: None,
            providers: Vec::new(),
            providers_node_id: None,
            node_workspace_configs: BTreeMap::new(),
            provider_api_key_inputs: BTreeMap::new(),
            provider_setup_status: BTreeMap::new(),
            theme_choice: preferences.theme_choice,
            font_scale_percent: preferences.font_scale_percent,
            show_reasoning: preferences.show_reasoning,
            output_detail: preferences.output_detail,
            show_issue_references: preferences.show_issue_references,
            show_pull_request_references: preferences.show_pull_request_references,
            latest_write_reference: None,
            latest_read_reference: None,
            pending_reference_calls: BTreeMap::new(),
            appearance_subscription: None,
            shortcut_interceptor: None,
            after_sequence: None,
            event_stream_epoch: None,
            timeline: Vec::new(),
            transcript_before_ordinal: None,
            transcript_loaded_ordinals: BTreeSet::new(),
            transcript_messages: BTreeMap::new(),
            transcript_has_older: false,
            transcript_loading: false,
            conversation_opening: false,
            opening: Default::default(),
            transcript_generation: 0,
            transcript_cache: TranscriptPageCache::load(),
            transcript_prepend_count: 0,
            timeline_view: None,
            plan: None,
            plan_collapsed: false,
            activity_records: BTreeMap::new(),
            expanded_tools: BTreeMap::new(),
            tool_details: BTreeMap::new(),
            session_cache: SessionCache::default(),
            early_session_reads: None,
            session_source_requests_outstanding: 0,
            missing_project_snapshots_outstanding: 0,
            missing_project_snapshot_attempts: BTreeSet::new(),
            older_activities_before: None,
            pending_page_activities: Vec::new(),
            expanded_tool_groups: BTreeMap::new(),
            expanded_tool_usage: BTreeMap::new(),
            expanded_reasoning: BTreeMap::new(),
            approval_request_in_flight: false,
            approval_settings_request_in_flight: false,
            archive_request_in_flight: false,
            pending_approval: None,
            pending_input: None,
            collaboration: crate::collaboration::CollaborationState::default(),
            composer_input: None,
            composer_placeholder: None,
            composer_completion: None,
            pending_completion_accept: false,
            suppress_completion_once: false,
            command_palette_open: false,
            command_palette_input: None,
            command_palette_selection: 0,
            session_filter_input: None,
            review_filter_input: None,
            input_subscriptions: Vec::new(),
            clear_composer_on_render: false,
            clear_node_on_render: false,
            access_note_input: None,
            access_deny_inputs: BTreeMap::new(),
            clear_access_note: false,
            clear_access_deny_reason: None,
            rename_input_state: None,
            sub_project_dialog: None,
            migration_dialog: None,
            sub_project_input_state: None,
            source_path_input: None,
            repository_filter_input: None,
            cloned_repositories: Vec::new(),
            cloned_repositories_loading: false,
            repository_search_generation: 0,
            repository_search_query: String::new(),
            pending_source_path: None,
            composer_focus_handle: focus_handle,
            session_state: session.state,
            run_state: None,
            review: ReviewState::default(),
            session_repositories,
            session_directories,
            selected_repository_id,
            session_drawer_open: false,
            client_update: None,
            rename_dialog: None,
            project_delete_dialog: None,
            phone_pairing: None,
            source_dialog: None,
            demo_workspace: false,
            archived_sessions: ArchivedSessionsState::default(),
            login_enabled: true,
            github_connected: false,
            github_repository_connected: false,
            github_write_access: false,
            github_login: None,
            github_login_kind: GitHubLoginKind::Copilot,
            next_worker_node_id: worker_nodes.len() as u64,
            worker_nodes,
            worker_node_polls_scheduled: BTreeSet::new(),
            workspace_config,
            fleet_state: None,
            fleet_local_worker_id: None,
            fleet_vault_summaries: Vec::new(),
            fleet_devices: Vec::new(),
            fleet_join_command: None,
            fleet_retire_notice: None,
            browser_failover_urls: Vec::new(),
            settings_state: None,
            settings_state_subscription: None,
            settings_synced_section: std::cell::Cell::new(None),
            node_input_initial: String::new(),
            node_token_initial: String::new(),
            node_input_state: None,
            node_token_input_state: None,
            worker_connect_error: None,
            run_poll_scheduled: false,
            replaying_events: false,
            browser_workspace: options.workspace().map(str::to_owned),
            browser_model: options.model().cloned(),
            browser_session: options.session().map(str::to_owned),
            browser_window_initialized: false,
            browser_resume_in_flight: false,
            browser_startup_error: None,
            browser_starting: false,
            browser_connection_lost: None,
        };
        // The link's notice belongs on the workspace it fell back to, not on the
        // startup screen that comes before it.
        view.status_banner = session_notice.map(SystemNote::status);
        cleanup_guard.disarm();
        Ok(view)
    }

    /// Submits a backend request without blocking the UI thread and applies the
    /// answer on the UI thread once it arrives.
    pub(crate) fn dispatch(
        &self,
        cx: &mut Context<Self>,
        request: ClientRequest,
        apply: impl FnOnce(&mut Self, ResponseEnvelope, &mut Context<Self>) + 'static,
    ) {
        let request_envelope = RequestEnvelope::new(request);
        let request_id = request_envelope.request_id;
        let pending = self
            .backend_for_request(&request_envelope.request)
            .map(|backend| backend.submit(request_envelope));
        cx.spawn(async move |view, cx| {
            let response = match pending {
                Ok(pending) => {
                    cx.background_spawn(async move { pending.wait().await })
                        .await
                }
                Err(error) => ResponseEnvelope::failure(request_id, error),
            };
            let answered = response.result.is_ok();
            if let Err(error) = view.update(cx, |view, cx| {
                apply(view, response, cx);
                // The reconnecting state follows the answers rather than the
                // requests: an answer ends it, and a failure that did not come
                // back starts or advances the automatic reconnect.
                if answered {
                    view.note_worker_answered(cx);
                }
                #[cfg(target_family = "wasm")]
                view.detect_browser_connection_loss(cx);
                view.schedule_connectivity_retry(cx);
                cx.notify();
            }) {
                log::warn!("[loom-ui] applying a backend response failed: {error}");
            }
        })
        .detach();
    }

    pub(crate) fn dispatch_to_node(
        &self,
        cx: &mut Context<Self>,
        node_id: String,
        request: ClientRequest,
        apply: impl FnOnce(&mut Self, ResponseEnvelope, &mut Context<Self>) + 'static,
    ) {
        let request_envelope = RequestEnvelope::new(request);
        let request_id = request_envelope.request_id;
        let pending = self
            .node_backends
            .get(&node_id)
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::NotFound,
                    format!("worker node {node_id} is not connected"),
                    false,
                )
            })
            .map(|backend| backend.submit(request_envelope));
        cx.spawn(async move |view, cx| {
            let response = match pending {
                Ok(pending) => {
                    cx.background_spawn(async move { pending.wait().await })
                        .await
                }
                Err(error) => ResponseEnvelope::failure(request_id, error),
            };
            let answered = response.result.is_ok();
            if let Err(error) = view.update(cx, |view, cx| {
                apply(view, response, cx);
                if answered {
                    view.note_worker_answered(cx);
                }
                #[cfg(target_family = "wasm")]
                view.detect_browser_connection_loss(cx);
                view.schedule_connectivity_retry(cx);
                cx.notify();
            }) {
                log::warn!("[loom-ui] applying a backend response failed: {error}");
            }
        })
        .detach();
    }

    pub(crate) fn backend_for_request(
        &self,
        request: &ClientRequest,
    ) -> Result<BackendWorker, LoomError> {
        let Some(session_id) = session_id_for_request(request, self.active_session.id) else {
            return Ok(self.backend.clone());
        };
        self.backend_for_session(session_id)
    }

    pub(crate) fn backend_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<BackendWorker, LoomError> {
        let node_id = assigned_node_id(&self.session_node_ids, session_id)?;
        self.node_backends.get(node_id).cloned().ok_or_else(|| {
            LoomError::new(
                ErrorCode::NotFound,
                format!("assigned worker node {node_id} for session {session_id} is unavailable"),
                false,
            )
        })
    }

    /// Brings the worker connect form, with its error and the newest worker
    /// row above it, into view on the Workers settings page.
    pub(crate) fn reveal_worker_connect_form(&self, cx: &mut App) {
        if self.settings_section() != Some(SettingsSection::Workers) {
            return;
        }
        if let Some(state) = self.settings_state.clone() {
            state.update(cx, |state, cx| {
                state.reveal_item(WORKER_CONNECT_SETTING_ID, cx);
            });
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn connect_worker_node(&mut self, cx: &mut Context<Self>) {
        let url = self
            .node_input_state
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| self.node_input_initial.clone())
            .trim()
            .to_owned();
        let token = self
            .node_token_input_state
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| self.node_token_initial.clone())
            .trim()
            .to_owned();
        self.worker_connect_error = None;
        if let Err(message) = validate_worker_connect_url(&url, true) {
            self.worker_connect_error = Some(message);
            self.reveal_worker_connect_form(cx);
            cx.notify();
            return;
        }
        let id = match self.begin_worker_node_connection(&url) {
            Ok(id) => id,
            Err(message) => {
                self.worker_connect_error = Some(message);
                self.reveal_worker_connect_form(cx);
                cx.notify();
                return;
            }
        };
        // Keep the new in-progress row and its Remove button on screen even
        // when earlier workers fill the 1280x800 Settings viewport.
        self.reveal_worker_connect_form(cx);
        // The token is optional: without one the client connects unsigned and
        // signs in with GitHub, and with one it is an operator connection that
        // works exactly as before.
        let workspace_id = self.workspace_id;
        let remote_options = self.remote_options.clone();
        let submitted_url = url.clone();
        let submitted_token = token.clone();
        let connect_url = url.clone();
        let sponsor_connection = self.is_connected().then(|| self.connection.clone());
        let sponsor_fallback_url = self.backend_endpoint.clone();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    // An ssh:// address is deployed to first; when this client
                    // is already connected to a fleet worker, mint a one-time
                    // worker enrollment so the deployed host joins the fleet
                    // automatically and inherits all defaults and vault secrets.
                    let fleet_join = if crate::ssh_worker::is_ssh_url(&connect_url)
                        && let Some(conn) = sponsor_connection.as_ref()
                    {
                        match conn
                            .request(RequestEnvelope::new(ClientRequest::Fleet(
                                loom_protocol::FleetRequest::CreateWorkerEnrollment {
                                    ttl_secs: 900,
                                    label: None,
                                },
                            )))
                            .result
                        {
                            Ok(ServerResponse::Fleet(
                                loom_protocol::FleetResponse::WorkerEnrollment {
                                    enroll_code,
                                    sponsor_urls,
                                    ..
                                },
                            )) => sponsor_urls
                                .into_iter()
                                .next()
                                .or(sponsor_fallback_url)
                                .filter(|u| !u.trim().is_empty())
                                .map(|sponsor_url| loom_local::ssh::FleetJoinConfig {
                                    sponsor_url,
                                    enroll_code,
                                }),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let (connect_url, token) = crate::ssh_worker::resolve_with_fleet_join(
                        connect_url.clone(),
                        token,
                        fleet_join.as_ref(),
                    )
                    .map_err(|error| (WorkerConnectionStage::SshProvision, error, false))?;
                    let node_url = connect_url.clone();
                    let unsigned = crate::credential_store::connects_unsigned(&connect_url, &token);
                    // The GitHub sign-in the client kept for this worker, if
                    // any: a connection opened without an operator token replays
                    // it, so the node comes up signed in as that person.
                    let identity_key =
                        crate::identity_store::worker_key(Some(node_url.as_str()));
                    let connection = connect_remote(
                        &connect_url,
                        &token,
                        &remote_options,
                        &identity_key,
                    )
                    .map_err(|error| {
                        (
                            transport_failure_stage(&connect_url),
                            error,
                            false,
                        )
                    })?;
                    let negotiation = match negotiate(&connection) {
                        Ok(negotiation) => negotiation,
                        Err(error) => {
                            let cleanup_failed = connection.close().is_err();
                            return Err((
                                WorkerConnectionStage::Negotiation,
                                error,
                                cleanup_failed,
                            ));
                        }
                    };
                    let status = match worker_node_status(&connection, None) {
                        Ok(status) => status,
                        Err(error) => {
                            let cleanup_failed = connection.close().is_err();
                            return Err((
                                WorkerConnectionStage::Status,
                                error,
                                cleanup_failed,
                            ));
                        }
                    };
                    // A worker that accepted the upgrade without a credential
                    // is pre-login: it reports no person and refuses the rest
                    // until someone signs in.
                    let pre_login = unsigned
                        && current_participant(&connection)
                            .map(|participant| participant.is_none())
                            .unwrap_or(false);
                    // A connection accepted without a credential cannot resume
                    // a person, so the stored participant is kept as a hint for
                    // the sign-in prompt instead.
                    let saved = crate::identity_store::load(&identity_key);
                    let mut remembered = None;
                    if unsigned {
                        remembered = saved;
                    } else if let Some(saved) = saved {
                        match resume_github_identity(&connection, saved.id) {
                            Ok(Some(_)) => {}
                            Ok(None) => crate::identity_store::clear(&identity_key),
                            Err(error) => log::debug!(
                                "[loom-ui] could not resume the GitHub identity for worker \
                                 '{}': {}",
                                identity_key,
                                error.message
                            ),
                        }
                    }
                    let credentials = PeerCredentialStore::new();
                    let credential_result = if token.is_empty() {
                        credentials.delete(workspace_id, &node_url)
                    } else {
                        credentials.set(workspace_id, &node_url, &token)
                    };
                    let credential_detail = credential_result.err().map(|error| {
                        worker_connection_failure_detail(
                            WorkerConnectionStage::CredentialSave,
                            &error,
                            Some(&token),
                        )
                    });
                    Ok::<_, (WorkerConnectionStage, LoomError, bool)>((
                        connection,
                        status,
                        node_url,
                        credential_detail,
                        pre_login,
                        unsigned,
                        remembered,
                        negotiation
                            .capabilities
                            .contains(loom_core::Capability::GitHubSignIn),
                    ))
                })
                .await;
            view.update(cx, |view, cx| {
                let is_pending = view.worker_nodes.iter().any(|node| {
                    node.id == id
                        && !node.is_local
                        && node.url.as_deref() == Some(url.as_str())
                        && node.connection_state == WorkerConnectionState::Connecting
                });
                match result {
                    Ok((
                        connection,
                        status,
                        connected_url,
                        credential_detail,
                        pre_login,
                        unsigned,
                        remembered,
                        offers_sign_in,
                    )) if is_pending => {
                        view.github_sign_in_available |= offers_sign_in;
                        // Marked before the node is added, because adding it
                        // reloads every connected worker's sessions and a
                        // pre-login connection is refused that read.
                        if pre_login {
                            view.mark_node_pre_login(status.node_id.clone());
                        } else if unsigned {
                            view.mark_node_unsigned(status.node_id.clone());
                        }
                        if let Some(identity) = remembered {
                            view.remember_identity(status.node_id.clone(), identity);
                        }
                        view.rename_pending_worker_node(id, &connected_url);
                        view.add_worker_node(
                            connection,
                            status,
                            connected_url,
                            credential_detail,
                            cx,
                        );
                        let url_matches = view.node_input_state.as_ref().is_some_and(|input| {
                            input.read(cx).value().trim() == submitted_url
                        });
                        let token_matches =
                            view.node_token_input_state.as_ref().is_none_or(|input| {
                                input.read(cx).value().trim() == submitted_token
                            });
                        if url_matches && token_matches {
                            view.clear_node_on_render = true;
                        }
                    }
                    Ok((connection, _, _, _, _, _, _, _)) => {
                        if let Err(error) = connection.close() {
                            view.record_status(format!(
                                "A completed worker connection was discarded, but the transport could not be closed: {}",
                                worker_connection_failure_detail(
                                    WorkerConnectionStage::Transport,
                                    &error,
                                    None,
                                )
                            ));
                        }
                    }
                    Err((stage, error, cleanup_failed)) if is_pending => {
                        view.fail_worker_node_connection(
                            id,
                            &url,
                            stage,
                            &error,
                            Some(&submitted_token),
                            cleanup_failed,
                        );
                        view.reveal_worker_connect_form(cx);
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
        })
        .detach();
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn connect_worker_node(&mut self, cx: &mut Context<Self>) {
        let url = self
            .node_input_state
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| self.node_input_initial.clone())
            .trim()
            .to_owned();
        let token = self
            .node_token_input_state
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| self.node_token_initial.clone())
            .trim()
            .to_owned();
        // Only a bootstrap this call actually starts may hold the startup
        // screen; a validation refusal below must leave the client on the
        // settings screen instead of a connecting screen that never connects.
        self.browser_starting = false;
        self.worker_connect_error = None;
        if let Err(message) = validate_worker_connect_url(&url, false) {
            self.worker_connect_error = Some(message);
            self.reveal_worker_connect_form(cx);
            cx.notify();
            return;
        }
        let id = match self.begin_worker_node_connection(&url) {
            Ok(id) => id,
            Err(message) => {
                self.worker_connect_error = Some(message);
                self.reveal_worker_connect_form(cx);
                cx.notify();
                return;
            }
        };
        self.reveal_worker_connect_form(cx);
        // Without a token the browser connects unsigned and signs in with
        // GitHub; with one it is an operator connection as before.
        let submitted_url = url.clone();
        let submitted_token = token.clone();
        if !self.connected {
            self.browser_startup_error = None;
            self.connect_browser_bootstrap(id, url, token, submitted_url, submitted_token, cx);
            return;
        }
        let node_url = url.clone();
        cx.notify();
        let view = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = async {
                let unsigned = token.trim().is_empty();
                // The GitHub sign-in the client kept for this worker, if any: a
                // connection opened without an operator token replays it, and a
                // worker that refuses it closes the socket, which the connect
                // retries once without.
                let identity_key = crate::identity_store::worker_key(Some(node_url.as_str()));
                let (connection, negotiation) = match connect_browser(&url, &token, &identity_key)
                    .await
                {
                    Ok(connected) => connected,
                    Err(BrowserConnectFailure::Transport(error)) => {
                        return Err((WorkerConnectionStage::Transport, error, false));
                    }
                    Err(BrowserConnectFailure::Negotiation(error)) => {
                        return Err((WorkerConnectionStage::Negotiation, error, false));
                    }
                };
                let status = match worker_node_status_async(&connection, None).await {
                    Ok(status) => status,
                    Err(error) => {
                        let cleanup_failed = connection.close().is_err();
                        return Err((
                            WorkerConnectionStage::Status,
                            error,
                            cleanup_failed,
                        ));
                    }
                };
                let pre_login = unsigned
                    && current_participant_async(&connection)
                        .await
                        .map(|participant| participant.is_none())
                        .unwrap_or(false);
                // A connection accepted without a credential cannot resume a
                // person, so the stored participant is kept as a hint for the
                // sign-in prompt instead.
                let saved = crate::identity_store::load(&identity_key);
                let mut remembered = None;
                if unsigned {
                    remembered = saved;
                } else if let Some(saved) = saved {
                    match resume_github_identity_async(&connection, saved.id).await {
                        Ok(Some(_)) => {}
                        Ok(None) => crate::identity_store::clear(&identity_key),
                        Err(error) => log::debug!(
                            "[loom-ui] could not resume the GitHub identity for worker '{}': {}",
                            identity_key,
                            error.message
                        ),
                    }
                }
                Ok::<_, (WorkerConnectionStage, LoomError, bool)>((
                    connection,
                    status,
                    node_url,
                    pre_login,
                    unsigned,
                    remembered,
                    negotiation
                        .capabilities
                        .contains(loom_core::Capability::GitHubSignIn),
                ))
            }
            .await;
            view.update(cx, |view, cx| {
                let is_pending = view.worker_nodes.iter().any(|node| {
                    node.id == id
                        && !node.is_local
                        && node.url.as_deref() == Some(url.as_str())
                        && node.connection_state == WorkerConnectionState::Connecting
                });
                match result {
                    Ok((
                        connection,
                        status,
                        connected_url,
                        pre_login,
                        unsigned,
                        remembered,
                        offers_sign_in,
                    )) if is_pending => {
                        view.github_sign_in_available |= offers_sign_in;
                        // Marked before the node is added, because adding it
                        // reloads every connected worker's sessions and a
                        // pre-login connection is refused that read.
                        if pre_login {
                            view.mark_node_pre_login(status.node_id.clone());
                        } else if unsigned {
                            view.mark_node_unsigned(status.node_id.clone());
                        }
                        if let Some(identity) = remembered {
                            view.remember_identity(status.node_id.clone(), identity);
                        }
                        view.add_worker_node(connection, status, connected_url, None, cx);
                        let url_matches = view.node_input_state.as_ref().is_some_and(|input| {
                            input.read(cx).value().trim() == submitted_url
                        });
                        let token_matches =
                            view.node_token_input_state.as_ref().is_none_or(|input| {
                                input.read(cx).value().trim() == submitted_token
                            });
                        if url_matches && token_matches {
                            view.clear_node_on_render = true;
                        }
                    }
                    Ok((connection, _, _, _, _, _, _)) => {
                        if let Err(error) = connection.close() {
                            view.record_status(format!(
                                "A completed worker connection was discarded, but the transport could not be closed: {}",
                                worker_connection_failure_detail(
                                    WorkerConnectionStage::Transport,
                                    &error,
                                    None,
                                )
                            ));
                        }
                    }
                    Err((stage, error, cleanup_failed)) if is_pending => {
                        view.fail_worker_node_connection(
                            id,
                            &url,
                            stage,
                            &error,
                            Some(&token),
                            cleanup_failed,
                        );
                        view.reveal_worker_connect_form(cx);
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
        })
        .detach();
    }

    #[cfg(target_family = "wasm")]
    pub(crate) fn connect_browser_bootstrap(
        &mut self,
        id: u64,
        url: String,
        token: String,
        submitted_url: String,
        submitted_token: String,
        cx: &mut Context<Self>,
    ) {
        // The startup screen covers the bootstrap until the landing project is
        // on screen, whether it was started automatically or from Settings.
        self.browser_starting = true;
        let options = BrowserOptions::from_connection(
            url.clone(),
            token.clone(),
            self.browser_workspace.clone(),
            self.browser_model.clone(),
            self.browser_session.clone(),
        );
        let focus_handle = self.composer_focus_handle.clone();
        let view = cx.entity();
        cx.notify();
        cx.spawn(async move |_, cx| {
            let result = LoomView::try_new_browser(&options, focus_handle).await;
            view.update(cx, |view, cx| {
                let is_pending = view.worker_nodes.iter().any(|node| {
                    node.id == id
                        && node.url.as_deref() == Some(url.as_str())
                        && node.connection_state == WorkerConnectionState::Connecting
                });
                match result {
                    Ok(mut initialized) if is_pending => {
                        let active_session = initialized.active_session.clone();
                        initialized.covering_surface = None;
                        initialized.browser_window_initialized = false;
                        // The page's link is honoured once: a later connect from
                        // Settings must not pull another worker to the session
                        // this one named.
                        initialized.browser_session = None;
                        // Keep the startup screen until the landing project's
                        // conversation is applied, so the workspace is revealed
                        // in one paint instead of growing row by row.
                        initialized.browser_starting = !initialized.sessions.is_empty();
                        *view = initialized;
                        if !view.sessions.is_empty() {
                            view.open_browser_landing_session(active_session, cx);
                        }
                        // Refresh the replicated fleet roster so every active
                        // fleet worker connects automatically using the single
                        // enrolled device token.
                        view.refresh_fleet_state(cx);
                        view.reconnect_configured_worker_nodes(cx);
                        let url_matches = view
                            .node_input_state
                            .as_ref()
                            .is_some_and(|input| input.read(cx).value().trim() == submitted_url);
                        let token_matches = view
                            .node_token_input_state
                            .as_ref()
                            .is_none_or(|input| input.read(cx).value().trim() == submitted_token);
                        if url_matches && token_matches {
                            view.clear_node_on_render = true;
                        }
                    }
                    Ok(initialized) => {
                        if let Err(error) = initialized.connection.close() {
                            log::error!("could not close a stale bootstrap connection: {error}");
                        }
                    }
                    Err(error) if is_pending => {
                        // Fail over seamlessly to the next cached fleet worker
                        // URL if one is available.
                        if !view.browser_failover_urls.is_empty() {
                            let next_url = view.browser_failover_urls.remove(0);
                            view.worker_nodes.retain(|node| node.id != id);
                            view.node_input_initial = next_url;
                            view.node_token_initial = token.clone();
                            view.connect_worker_node(cx);
                            return;
                        }
                        // The bootstrap is over, so the startup screen gives way
                        // to the disconnected screen and its worker settings.
                        view.browser_starting = false;
                        view.fail_worker_node_connection(
                            id,
                            &url,
                            WorkerConnectionStage::Bootstrap,
                            &error,
                            Some(&token),
                            false,
                        );
                        view.reveal_worker_connect_form(cx);
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
        })
        .detach();
    }

    /// Detects a closed browser transport and swaps the live workspace for a
    /// reconnect screen. Safe to call after any request and on each poll, so a
    /// dropped socket is never mistaken for a working connection.
    ///
    /// The demo page has no transport at all: its connection is the canned
    /// state it starts with, so there is no socket whose close could be
    /// reported and nothing to reconnect to.
    #[cfg(target_family = "wasm")]
    pub(crate) fn detect_browser_connection_loss(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.browser_demo_mode {
            return;
        }
        if let Some(reason) = self.backend.connection_closed_reason() {
            self.on_browser_connection_lost(reason, cx);
        }
    }

    /// Registers the observer that stops polling while the window is hidden
    /// and, in the browser, resumes the worker connection once the tab is
    /// visible again. A no-op once registered.
    pub(crate) fn observe_page_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility_subscription.is_some() {
            return;
        }
        self.observe_notifications(window, cx);
        let view = cx.entity().downgrade();
        self.visibility_subscription = Some(window.observe_window_visibility(
            move |visibility, _window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.set_page_hidden(!visibility.is_visible(), cx);
                    #[cfg(target_family = "wasm")]
                    if visibility.is_visible() {
                        view.resume_browser_connection(cx);
                    }
                });
            },
        ));
    }

    /// Restores the browser connection after the page became visible again.
    ///
    /// A close the browser reported while the tab was hidden is folded in
    /// first, because nothing observed it at the time, and then the recorded
    /// state decides between reconnecting, confirming a socket that still
    /// looks open, and doing nothing.
    #[cfg(target_family = "wasm")]
    fn resume_browser_connection(&mut self, cx: &mut Context<Self>) {
        self.detect_browser_connection_loss(cx);
        let configured = match BrowserOptions::from_location() {
            Ok(options) => options.is_configured(),
            Err(error) => {
                log::warn!("[loom-ui] could not read saved worker settings: {error}");
                false
            }
        };
        match browser_resumption(
            self.browser_demo_mode,
            self.connected,
            self.browser_connection_lost.is_some(),
            configured,
        ) {
            BrowserResumption::Ignore => {}
            BrowserResumption::Reconnect => self.reconnect_browser(cx),
            BrowserResumption::Verify => self.verify_browser_connection(cx),
        }
    }

    /// Probes a connection the view still believes is open, and reconnects when
    /// the probe fails. A socket that died while the tab was hidden reports no
    /// close, so without the probe every later request would wait out its
    /// timeout before the view noticed.
    #[cfg(target_family = "wasm")]
    fn verify_browser_connection(&mut self, cx: &mut Context<Self>) {
        if self.browser_resume_in_flight {
            return;
        }
        self.browser_resume_in_flight = true;
        let connection = self.connection.clone();
        let view = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = probe_worker_connection(&connection).await;
            view.update(cx, |view, cx| {
                view.browser_resume_in_flight = false;
                match result {
                    Ok(()) => log::debug!("[loom-ui] the worker answered the resume probe"),
                    Err(error) => {
                        log::warn!("[loom-ui] the worker did not answer the resume probe: {error}");
                        view.record_status("Worker did not answer; reconnecting");
                        view.on_browser_connection_lost(error.to_string(), cx);
                        view.reconnect_browser(cx);
                    }
                }
            });
        })
        .detach();
    }

    #[cfg(target_family = "wasm")]
    fn on_browser_connection_lost(&mut self, reason: String, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.connected = false;
        // The reason is a transport string: it is logged here and then kept for
        // the reconnect screen's details, so the log does not need a copy.
        log::warn!(
            "[loom-ui] worker connection lost ({reason}); showing the reconnect screen and reconnecting automatically"
        );
        self.browser_connection_lost = Some(reason);
        self.event_push.end_all();
        self.wake_session_poll();
        self.wake_workspace_feed_poll();
        self.run_poll_scheduled = false;
        self.workspace_feed_poll_scheduled = false;
        self.worker_node_polls_scheduled.clear();
        cx.notify();
    }

    /// Reconnects the browser client to the saved worker by re-running the same
    /// bootstrap as a first connect, so projects, sessions, and models reload
    /// from the backend instead of from client state that may be stale. Refuses
    /// to start a second bootstrap while one is already in flight.
    #[cfg(target_family = "wasm")]
    pub(crate) fn reconnect_browser(&mut self, cx: &mut Context<Self>) {
        if self.browser_resume_in_flight {
            log::debug!("[loom-ui] a browser reconnect attempt is already in flight");
            return;
        }
        let options = match BrowserOptions::from_location() {
            Ok(options) if options.is_configured() && !options.demo() => options,
            Ok(_) => {
                self.browser_connection_lost = None;
                self.open_settings_from_menu(cx);
                self.record_status("Enter a worker URL to reconnect");
                cx.notify();
                return;
            }
            Err(error) => {
                self.record_status(format!("Could not read saved worker settings: {error}"));
                cx.notify();
                return;
            }
        };
        let focus_handle = self.composer_focus_handle.clone();
        self.browser_resume_in_flight = true;
        let view = cx.entity();
        cx.spawn(async move |_, cx| {
            let result = LoomView::try_new_browser(&options, focus_handle).await;
            view.update(cx, |view, cx| match result {
                Ok(mut initialized) => {
                    // A reconnect returns to the session that was open, when
                    // the worker still has it, rather than the landing one.
                    let active_session = initialized
                        .sessions
                        .iter()
                        .find(|session| session.id == view.active_session.id)
                        .cloned()
                        .unwrap_or_else(|| initialized.active_session.clone());
                    initialized.covering_surface = None;
                    initialized.browser_window_initialized = false;
                    // A workspace that stayed on screen through the outage is
                    // reloaded in place; only a client with nothing on screen
                    // holds the startup screen, like the first connect.
                    let had_workspace = !view.sessions.is_empty();
                    initialized.browser_starting =
                        !had_workspace && !initialized.sessions.is_empty();
                    // Prompts queued while offline survive the rebuild and go
                    // out once the reloaded session can take them.
                    initialized.offline_queue = std::mem::take(&mut view.offline_queue);
                    *view = initialized;
                    view.refresh_fleet_state(cx);
                    if !view.sessions.is_empty() {
                        view.open_browser_landing_session(active_session, cx);
                    }
                }
                Err(error) => {
                    view.browser_resume_in_flight = false;
                    view.connected = false;
                    view.browser_starting = false;
                    // The raw reason stays as the reconnect screen's details;
                    // the notice itself is plain language and keeps the
                    // automatic attempts running.
                    view.browser_connection_lost = Some(error.to_string());
                    if let Some(failure) = classify_connectivity_failure(&error) {
                        view.record_connectivity_failure(
                            "reconnect to the worker",
                            failure,
                            &error,
                        );
                    } else {
                        view.record_backend_error("reconnect to the worker", error);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The reconnect card's primary control.
    ///
    /// A running schedule already retries on its own, so the control asks for
    /// the same attempt immediately instead of waiting out the backoff. Without
    /// a schedule (a bootstrap that failed before any request recorded a
    /// connectivity failure) it reopens the browser transport instead.
    #[cfg(any(target_family = "wasm", test))]
    pub(crate) fn retry_worker_connection(&mut self, cx: &mut Context<Self>) {
        if self.reconnecting.is_some() {
            self.retry_status_action(cx);
            return;
        }
        #[cfg(target_family = "wasm")]
        self.reconnect_browser(cx);
        #[cfg(not(target_family = "wasm"))]
        let _ = cx;
    }

    /// Ends the browser startup screen once the landing project is on screen.
    ///
    /// The screen stays up from the first connect until the landing session's
    /// conversation is applied, so the workspace is never revealed with a
    /// half-loaded project list or an empty transcript. Native builds never set
    /// the state; the hook is shared so the load paths that end it need no cfg.
    pub(crate) fn finish_browser_startup(&mut self) {
        self.browser_starting = false;
    }
}

/// Loads the project snapshots no loaded one covers in one read.
///
/// A returned snapshot covers its root and every delegated agent, and the
/// worker answers one entry per project, so the whole page costs one request
/// however many sessions it lists.
#[cfg(target_family = "wasm")]
async fn load_project_snapshots(
    connection: &ClientConnection,
    sessions: &[AgentSessionSnapshot],
) -> Vec<loom_core::ProjectSnapshot> {
    let uncovered = uncovered_session_ids(sessions, &[]);
    if uncovered.is_empty() {
        return Vec::new();
    }
    let response = connection
        .request(RequestEnvelope::new(ClientRequest::Project(
            ProjectRequest::GetProjectSnapshotsForSessions {
                session_ids: uncovered,
            },
        )))
        .await;
    match response.result {
        Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshots { snapshots })) => snapshots,
        _ => Vec::new(),
    }
}

/// The landing session's repositories and directories, read with the rest of
/// the startup state so the header and the project row are complete on the
/// first frame.
#[cfg(target_family = "wasm")]
async fn load_session_sources(
    connection: &ClientConnection,
    session_id: AgentSessionId,
) -> (Vec<SessionRepository>, Vec<SessionDirectory>) {
    let repositories = connection
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::ListSessionRepositories { session_id },
        )))
        .await;
    let repositories = match repositories.result {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositories {
            repositories,
        })) => repositories,
        Err(error) => {
            log::warn!("[loom-ui] could not load the landing session repositories: {error}");
            Vec::new()
        }
        Ok(response) => {
            log::warn!("[loom-ui] unexpected landing session repository response: {response:?}");
            Vec::new()
        }
    };
    let directories = connection
        .request(RequestEnvelope::new(ClientRequest::Filesystem(
            FilesystemRequest::ListSessionDirectories { session_id },
        )))
        .await;
    let directories = match directories.result {
        Ok(ServerResponse::Filesystem(FilesystemResponse::SessionDirectories { directories })) => {
            directories
        }
        Err(error) => {
            log::warn!("[loom-ui] could not load the landing session directories: {error}");
            Vec::new()
        }
        Ok(response) => {
            log::warn!("[loom-ui] unexpected landing session directory response: {response:?}");
            Vec::new()
        }
    };
    (repositories, directories)
}

/// The project row's source label from a session's repositories or, when it has
/// none, its folders. A repository outranks a folder, matching the interactive
/// source discovery.
#[cfg(any(target_family = "wasm", test))]
fn session_source_label(
    repositories: &[SessionRepository],
    directories: &[SessionDirectory],
) -> Option<String> {
    repositories
        .first()
        .map(|repository| source_context_label(&repository.source))
        .or_else(|| {
            directories
                .first()
                .map(|directory| source_context_label(&directory.source))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The landing project's row reads a repository when it has one, because a
    /// checkout outranks the folder that holds it.
    #[test]
    fn the_session_source_label_prefers_a_repository_over_a_folder() {
        let repository = SessionRepository {
            id: RepositoryId::new(),
            source: "https://github.com/bearmuckle/loom.git".to_owned(),
            path: "sources/repo".to_owned(),
            revision: None,
            attached_at: Timestamp::from_unix_millis(1),
        };
        let directory = SessionDirectory {
            source: "/home/user/project".to_owned(),
            path: "sources/project".to_owned(),
        };

        assert_eq!(
            session_source_label(
                std::slice::from_ref(&repository),
                std::slice::from_ref(&directory),
            ),
            Some("bearmuckle/loom".to_owned())
        );
        assert_eq!(
            session_source_label(&[], std::slice::from_ref(&directory)),
            Some("user/project".to_owned())
        );
        assert_eq!(session_source_label(&[], &[]), None);
    }
}
