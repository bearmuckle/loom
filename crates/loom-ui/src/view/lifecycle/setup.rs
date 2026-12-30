use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::connection::resume_github_identity;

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
                focus_handle,
                super::init::PreLoginInit {
                    node_status,
                    workspace_config: WorkspaceConfig::default(),
                    server_protocol_version,
                    backend_endpoint,
                    github_sign_in_available: offers_sign_in,
                    local_directory_sources_available: local_worker,
                    browser_client: false,
                },
            )
        } else {
            Self::initialize_from_connection(
                options,
                connection,
                focus_handle,
                super::init::ConnectionInitOptions {
                    workspace_root,
                    demo_workspace: false,
                    remote_cleanup_guard: remote_cleanup_guard.take(),
                    discover_models: true,
                    server_protocol_version,
                    backend_endpoint,
                    local_worker,
                },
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
        view.github.sign_in_available = offers_sign_in;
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
                                focus_handle.clone(),
                                super::init::PreLoginInit {
                                    node_status,
                                    workspace_config: WorkspaceConfig::default(),
                                    server_protocol_version: Some(negotiation.protocol_version),
                                    backend_endpoint: Some(url.clone()),
                                    github_sign_in_available: offers_sign_in,
                                    local_directory_sources_available: local,
                                    browser_client: false,
                                },
                            ))
                        } else {
                            workspace_root_for(&options, local).and_then(|workspace_root| {
                                let guard = ConnectionCleanupGuard::new(connection.clone());
                                let mut initialized = LoomView::initialize_from_connection(
                                    &options,
                                    connection,
                                    focus_handle.clone(),
                                    super::init::ConnectionInitOptions {
                                        workspace_root,
                                        demo_workspace: false,
                                        remote_cleanup_guard: Some(guard),
                                        discover_models: true,
                                        server_protocol_version: Some(negotiation.protocol_version),
                                        backend_endpoint: Some(url.clone()),
                                        local_worker: local,
                                    },
                                )?;
                                initialized.github.sign_in_available = offers_sign_in;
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
}
