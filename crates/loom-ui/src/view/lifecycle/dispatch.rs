use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::connection::resume_github_identity;
#[cfg(target_family = "wasm")]
use crate::connection::resume_github_identity_async;

impl LoomView {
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
                #[cfg(not(target_family = "wasm"))]
                if !answered {
                    let _ = view.maybe_silent_native_reconnect(cx);
                }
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
                #[cfg(not(target_family = "wasm"))]
                if !answered {
                    let _ = view.maybe_silent_native_reconnect(cx);
                }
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
        // In the single-column phone Settings layout, scroll only as far as
        // needed to bring the Add a worker group (index 1) into view, keeping
        // the newest worker row above it visible instead of scrolling past it.
        let viewport = self.phone_settings_scroll.bounds();
        if let Some(connect) = self.phone_settings_scroll.bounds_for_item(1) {
            let overflow = connect.bottom() - viewport.bottom();
            if overflow > px(0.) {
                let mut offset = self.phone_settings_scroll.offset();
                offset.y -= overflow;
                self.phone_settings_scroll.set_offset(offset);
            }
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
                let is_pending = view.workers.entries.iter().any(|node| {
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
                        view.github.sign_in_available |= offers_sign_in;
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
                let is_pending = view.workers.entries.iter().any(|node| {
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
                        view.github.sign_in_available |= offers_sign_in;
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
}
