use super::*;

pub(crate) struct ReconnectedStartupTransport {
    pub(crate) connection: ClientConnection,
    pub(crate) node_status: WorkerNodeStatus,
    pub(crate) protocol_version: ProtocolVersion,
    pub(crate) endpoint_url: Option<String>,
    pub(crate) offers_sign_in: bool,
    pub(crate) unsigned: bool,
    pub(crate) remembered: Option<loom_core::ParticipantIdentity>,
    pub(crate) silent: bool,
}

const CONNECTION_RESTORED_BANNER: &str = "Worker connection restored";
const RESTORED_BANNER_DISMISS_MILLIS: u64 = 4_000;

/// Adds lightweight ±15% jitter to a reconnect timer so multiple clients
/// recovering from a worker restart or Tailscale blip do not retry in lockstep,
/// while keeping [`RetrySchedule`] itself deterministic.
pub(crate) fn jittered_reconnect_delay_millis(base_delay: u64, attempt: u32) -> u64 {
    if base_delay == 0 {
        return 0;
    }
    let spread = (base_delay * 15) / 100;
    if spread == 0 {
        return base_delay;
    }
    let seed = Timestamp::now()
        .as_unix_millis()
        .wrapping_add(u64::from(attempt).wrapping_mul(2_654_435_761));
    let span = spread.saturating_mul(2).saturating_add(1);
    let offset = seed % span;
    base_delay
        .saturating_sub(spread)
        .saturating_add(offset)
        .clamp(100, connectivity::RECONNECT_MAX_MILLIS)
}

fn remap_node_key<V>(map: &mut BTreeMap<String, V>, old_key: &str, new_key: &str) {
    if old_key != new_key
        && let Some(value) = map.remove(old_key)
    {
        map.insert(new_key.to_owned(), value);
    }
}

fn remap_node_set_key(set: &mut BTreeSet<String>, old_key: &str, new_key: &str) {
    if old_key != new_key && set.remove(old_key) {
        set.insert(new_key.to_owned());
    }
}

#[cfg(not(target_family = "wasm"))]
struct ReconnectedStartup {
    connection: ClientConnection,
    node_status: WorkerNodeStatus,
    protocol_version: ProtocolVersion,
    offers_sign_in: bool,
    pre_login: bool,
    unsigned: bool,
    remembered: Option<loom_core::ParticipantIdentity>,
}

impl LoomView {
    pub(crate) fn record_status(&mut self, status: impl Into<String>) {
        let status = status.into();
        // Never let an unrelated status message clear an active reconnect
        // schedule or overwrite the reconnecting notice while offline; recovery
        // clears `self.connectivity.reconnecting` first in `note_worker_answered`.
        if self.connectivity.reconnecting.is_some() {
            log::debug!("[loom-ui] suppressing status while reconnecting: {status}");
            return;
        }
        self.status_banner = Some(SystemNote::status(status));
    }

    /// Records an operational failure.
    ///
    /// A connectivity failure is not an operation error: the worker never
    /// answered, so naming the operation and the internal code tells the user
    /// nothing they can act on. Those failures are folded into the client's
    /// single reconnecting state, described in plain language, with the raw
    /// code and message kept as details and in the log. Every other failure
    /// keeps the `{operation} · {code}` banner, which is right when the worker
    /// answered about the operation.
    pub(crate) fn record_backend_error(&mut self, operation: &str, error: LoomError) {
        if let Some(failure) = classify_connectivity_failure(&error) {
            self.record_connectivity_failure(operation, failure, &error);
            return;
        }
        self.status_details_open = false;
        self.status_banner = Some(SystemNote {
            tone: SystemTone::Error,
            heading: Some(format!("{operation} · {}", error.code)),
            text: match crate::collaboration::provider_auth_recovery(&error) {
                Some(hint) => format!("{} {hint}", error.message),
                None => error.message.clone(),
            },
            details: Some(error_details(&error)),
            progress: None,
            // Nothing here can re-run the failed call, and a retry sentence
            // with no control behind it is the bug this replaces.
            retryable: false,
        });
    }

    /// Folds a connectivity failure into the one reconnecting state.
    ///
    /// Repeated failures update that state instead of replacing the banner, so
    /// a worker that stays down produces one plain-language state with a
    /// moving attempt indicator rather than a series of coded messages.
    pub(crate) fn record_connectivity_failure(
        &mut self,
        operation: &str,
        failure: ConnectivityFailure,
        error: &LoomError,
    ) {
        if self.connectivity.silent_reconnect_in_flight && self.connectivity.reconnecting.is_none()
        {
            log::debug!(
                "[loom-ui] deferring connectivity failure during {operation} while a silent \
                 reconnect is in flight: {}: {}",
                error.code,
                error.message
            );
            return;
        }
        if let Some(state) = self.connectivity.reconnecting.as_mut() {
            if state.failure() == failure {
                // The state and its attempt counter are already showing; the
                // failure is expected while the worker is unreachable, so only
                // the copy and the raw details follow it.
                log::debug!("[loom-ui] worker is still unreachable during {operation}");
            } else {
                log::warn!(
                    "[loom-ui] worker connectivity failure during {operation}: {}: {}",
                    error.code,
                    error.message
                );
            }
            state.update(failure, error);
        } else {
            log::warn!(
                "[loom-ui] worker connectivity failure during {operation}: {}: {}",
                error.code,
                error.message
            );
            self.connectivity.reconnecting = Some(Reconnecting::new(failure, error));
        }
        self.show_reconnecting_notice();
    }

    /// Shows, or refreshes, the banner for the reconnecting state.
    ///
    /// The raw code and message stay in `details`, one disclosure away, so the
    /// headline carries no internal code and no nested transport text while
    /// the failure stays debuggable.
    fn show_reconnecting_notice(&mut self) {
        let Some(state) = self.connectivity.reconnecting.as_ref() else {
            return;
        };
        self.status_banner = Some(SystemNote {
            tone: SystemTone::Error,
            heading: Some(state.failure().headline().to_owned()),
            text: state.text().to_owned(),
            details: Some(state.details().to_owned()),
            progress: Some(state.progress()),
            retryable: true,
        });
    }

    /// Schedules the next automatic reconnect attempt.
    ///
    /// Called after every request that could have failed and once per attempt,
    /// so a lost connection is retried with backoff and recovers without a
    /// click. One attempt is in flight at a time.
    pub(crate) fn schedule_connectivity_retry(&mut self, cx: &mut Context<Self>) {
        if self.connectivity.attempt_in_flight {
            return;
        }
        let Some((delay, attempt)) = self
            .connectivity
            .reconnecting
            .as_mut()
            .map(|state| (state.take_attempt(), state.schedule().attempts()))
        else {
            return;
        };
        let wait_millis = jittered_reconnect_delay_millis(delay, attempt);
        self.connectivity.attempt_in_flight = true;
        self.connectivity.retry_generation = self.connectivity.retry_generation.wrapping_add(1);
        let generation = self.connectivity.retry_generation;
        self.show_reconnecting_notice();
        cx.spawn(async move |view, cx| {
            #[cfg(target_family = "wasm")]
            {
                let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                    if let Some(window) = web_sys::window() {
                        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                            &resolve,
                            wait_millis as i32,
                        );
                    }
                });
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
            }
            #[cfg(not(target_family = "wasm"))]
            cx.background_executor()
                .timer(Duration::from_millis(wait_millis))
                .await;
            view.update(cx, |view, cx| {
                if view.connectivity.retry_generation != generation {
                    return;
                }
                view.connectivity.attempt_in_flight = false;
                if view.connectivity.reconnecting.is_some() {
                    view.run_connectivity_attempt(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Runs one reconnect attempt now.
    ///
    /// The scheduled timer and the banner's Retry control both come through
    /// here, so a retry the user asks for behaves exactly like an automatic
    /// one, and a successful attempt shows the normal workspace again.
    pub(crate) fn run_connectivity_attempt(&mut self, cx: &mut Context<Self>) {
        if self.connectivity.reconnecting.is_none() {
            return;
        }
        log::info!("[loom-ui] attempting to restore the worker connection");
        self.restore_worker_connection(cx);
        self.show_reconnecting_notice();
        self.schedule_connectivity_retry(cx);
        cx.notify();
    }

    /// Re-establishes the transport this platform can restore on its own.
    #[cfg(target_family = "wasm")]
    fn restore_worker_connection(&mut self, cx: &mut Context<Self>) {
        // Re-runs the browser bootstrap, which reloads projects, sessions, and
        // models from the worker instead of from client state that may be
        // stale.
        self.reconnect_browser(cx);
    }

    #[cfg(not(target_family = "wasm"))]
    fn restore_worker_connection(&mut self, cx: &mut Context<Self>) {
        // A native client restores the connection it started with: the worker
        // installed on this machine, or the `--remote` endpoint. Without this,
        // losing that connection left only a client restart, which then asked
        // to install a worker that was already there.
        if let Some(startup) = self.startup.clone() {
            self.reach_startup_worker(startup, cx);
            return;
        }
        // The native client re-establishes its saved worker-node connections;
        // the in-process backend needs no reconnect.
        self.reconnect_configured_worker_nodes(cx);
        self.reload_sessions(cx);
    }

    /// Whether this view already has an active workspace on screen whose
    /// primary worker transport can be swapped in place without discarding the
    /// composer draft, transcript scroll position, review panel, or dialogs.
    pub(crate) fn can_reconnect_in_place(&self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        if self.setup.is_some() {
            return false;
        }
        !self.awaits_sign_in() && !self.sessions.is_empty()
    }

    /// Replaces the primary worker transport in place after a reconnect while
    /// keeping the active transcript, composer draft, scroll position, review
    /// inspector, and open dialogs intact.
    ///
    /// If the worker restarted with a new process `node_id`, every map keyed by
    /// the previous primary node id is remapped so follow-up polls, pushes, and
    /// prompts keep targeting the same sessions.
    pub(crate) fn apply_reconnected_startup_transport(
        &mut self,
        transport: ReconnectedStartupTransport,
        cx: &mut Context<Self>,
    ) {
        let ReconnectedStartupTransport {
            connection,
            node_status,
            protocol_version,
            endpoint_url,
            offers_sign_in,
            unsigned,
            remembered,
            silent,
        } = transport;
        let old_connection = std::mem::replace(&mut self.connection, connection.clone());
        #[cfg(not(target_family = "wasm"))]
        cx.background_spawn(async move {
            let _ = old_connection.close();
        })
        .detach();
        #[cfg(target_family = "wasm")]
        let _ = old_connection.close();

        let old_node_id = self.default_backend_node_id.clone();
        let new_node_id = node_status.node_id.clone();
        let worker_restarted = !old_node_id.is_empty() && old_node_id != new_node_id;
        let new_backend = BackendWorker::spawn(connection.clone());

        self.backend = new_backend.clone();
        self.server_protocol_version = Some(protocol_version);
        if let Some(url) = endpoint_url.as_ref() {
            self.backend_endpoint = Some(url.clone());
        }
        self.github.sign_in_available |= offers_sign_in;

        self.unsigned_nodes.remove(&old_node_id);
        self.awaiting_sign_in_nodes.remove(&old_node_id);
        if unsigned {
            self.mark_node_unsigned(new_node_id.clone());
        }
        if let Some(identity) = remembered {
            self.remember_identity(new_node_id.clone(), identity);
        } else if worker_restarted {
            remap_node_key(&mut self.remembered_identities, &old_node_id, &new_node_id);
        }

        self.default_backend_node_id = new_node_id.clone();
        if worker_restarted {
            self.node_backends.remove(&old_node_id);
            for node_id in self.session_node_ids.values_mut() {
                if *node_id == old_node_id {
                    *node_id = new_node_id.clone();
                }
            }
            remap_node_key(&mut self.node_workspaces, &old_node_id, &new_node_id);
            remap_node_key(&mut self.node_model_catalogs, &old_node_id, &new_node_id);
            remap_node_key(
                &mut self.node_model_provider_names,
                &old_node_id,
                &new_node_id,
            );
            remap_node_key(
                &mut self.model_catalog_refreshed_at,
                &old_node_id,
                &new_node_id,
            );
            remap_node_key(&mut self.node_workspace_configs, &old_node_id, &new_node_id);
            remap_node_key(
                &mut self.node_session_load_errors,
                &old_node_id,
                &new_node_id,
            );
            remap_node_set_key(
                &mut self.model_refreshes_in_flight,
                &old_node_id,
                &new_node_id,
            );
            if self.model_catalog_node_id.as_deref() == Some(old_node_id.as_str()) {
                self.model_catalog_node_id = Some(new_node_id.clone());
            }
            if self.providers_node_id.as_deref() == Some(old_node_id.as_str()) {
                self.providers_node_id = Some(new_node_id.clone());
            }
        }
        self.node_backends.insert(new_node_id.clone(), new_backend);

        if let Some(node) = self
            .workers
            .entries
            .iter_mut()
            .find(|node| node.id == ACTIVE_BACKEND_NODE_ENTRY_ID)
        {
            node.status = node_status;
            node.connection = Some(connection);
            node.connection_state = WorkerConnectionState::Connected;
            node.connection_detail = None;
            node.severe_load_streak = 0;
            if let Some(url) = endpoint_url {
                node.url = Some(url);
            }
            let display_name = worker_node_display_name(node);
            self.node_names.insert(new_node_id.clone(), display_name);
        } else {
            self.node_names
                .insert(new_node_id.clone(), node_status.name);
        }

        #[cfg(target_family = "wasm")]
        {
            self.connected = true;
            self.browser_resume_in_flight = false;
        }
        self.browser_connection_lost = None;
        self.browser_starting = false;
        self.connectivity.silent_reconnect_in_flight = false;
        self.connectivity.attempt_in_flight = false;

        // Re-arm server push subscriptions and polls on the fresh socket
        // without clearing the transcript or resetting event cursors; if the
        // worker restarted with a new stream epoch the next answer resyncs cleanly.
        self.event_push.end_all();
        self.event_push.session_broken = false;
        self.event_push.workspace_broken = false;
        self.run_poll_scheduled = false;
        self.workspace_feed_poll_scheduled = false;
        self.workers.polls_scheduled.clear();
        self.wake_session_poll();
        self.wake_workspace_feed_poll();
        #[cfg(target_family = "wasm")]
        self.watch_browser_connection_close(cx);
        self.schedule_run_poll(cx);
        self.schedule_workspace_feed_poll(cx);
        self.schedule_worker_node_poll(cx);

        self.reload_sessions(cx);
        self.refresh_fleet_state(cx);
        self.reconnect_configured_worker_nodes(cx);
        if worker_restarted {
            // Let the next model-picker open refresh against the restarted
            // worker without firing external provider discovery in the background.
            self.model_catalog_refreshed_at.remove(&new_node_id);
        }

        if silent && self.connectivity.reconnecting.is_none() {
            log::info!("[loom-ui] worker connection seamlessly restored in place");
            self.flush_offline_queue(cx);
        } else {
            self.note_worker_answered(cx);
        }
        cx.notify();
    }

    /// Starts an immediate silent in-place reconnect on native builds when the
    /// primary WebSocket closes while a live workspace is on screen, so brief
    /// Tailscale or network blips recover without flashing an error banner.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn maybe_silent_native_reconnect(&mut self, cx: &mut Context<Self>) -> bool {
        if self.connectivity.reconnecting.is_some()
            || self.connectivity.silent_reconnect_in_flight
            || self.connectivity.attempt_in_flight
            || !self.can_reconnect_in_place()
        {
            return false;
        }
        if self.backend.connection_closed_reason().is_none() {
            return false;
        }
        let Some(startup) = self.startup.clone() else {
            return false;
        };
        log::debug!(
            "[loom-ui] primary worker socket closed; attempting seamless in-place reconnect"
        );
        self.connectivity.silent_reconnect_in_flight = true;
        self.event_push.end_all();
        self.reach_startup_worker_with(startup, true, cx);
        true
    }

    /// Reconnects to the startup worker off the UI thread and swaps the fresh
    /// transport in place so the window never freezes and in-progress drafts,
    /// transcript scroll, and open panels survive the reconnect.
    #[cfg(not(target_family = "wasm"))]
    fn reach_startup_worker(
        &mut self,
        startup: crate::worker_setup::StartupConnection,
        cx: &mut Context<Self>,
    ) {
        self.reach_startup_worker_with(startup, false, cx);
    }

    #[cfg(not(target_family = "wasm"))]
    fn reach_startup_worker_with(
        &mut self,
        startup: crate::worker_setup::StartupConnection,
        silent: bool,
        cx: &mut Context<Self>,
    ) {
        self.connectivity.attempt_in_flight = true;
        let remote_options = self.remote_options.clone();
        cx.spawn(async move |view, cx| {
            let target = startup.clone();
            let reached = cx
                .background_spawn(async move {
                    if target.local
                        && let Err(error) = loom_local::local::ensure_running()
                    {
                        log::warn!(
                            "[loom-ui] could not start the installed local worker: {}",
                            error.message
                        );
                    }
                    let key = crate::identity_store::worker_key(Some(target.url.as_str()));
                    let connection = crate::connection::connect_remote(
                        &target.url,
                        &target.token,
                        &remote_options,
                        &key,
                    )?;
                    let mut guard = ConnectionCleanupGuard::new(connection.clone());
                    let negotiation = negotiate(&connection)?;
                    let node_status = worker_node_status(&connection, None)?;
                    let unsigned = target.token.trim().is_empty();
                    let participant = current_participant(&connection)?;
                    let mut remembered = None;
                    if participant.is_none()
                        && let Some(saved) = crate::identity_store::load(&key)
                    {
                        if unsigned {
                            remembered = Some(saved);
                        } else {
                            match crate::connection::resume_github_identity(&connection, saved.id) {
                                Ok(Some(_)) => {}
                                Ok(None) => crate::identity_store::clear(&key),
                                Err(error) => log::debug!(
                                    "[loom-ui] could not resume the GitHub identity for worker \
                                     '{}': {}",
                                    key,
                                    error.message
                                ),
                            }
                        }
                    }
                    let pre_login = unsigned && participant.is_none();
                    guard.disarm();
                    Ok::<_, LoomError>(ReconnectedStartup {
                        connection,
                        node_status,
                        protocol_version: negotiation.protocol_version,
                        offers_sign_in: negotiation
                            .capabilities
                            .contains(loom_core::Capability::GitHubSignIn),
                        pre_login,
                        unsigned,
                        remembered,
                    })
                })
                .await;
            view.update(cx, |view, cx| {
                view.connectivity.attempt_in_flight = false;
                view.connectivity.silent_reconnect_in_flight = false;
                if !silent && view.connectivity.reconnecting.is_none() {
                    if let Ok(reconnected) = reached {
                        cx.background_spawn(async move {
                            let _ = reconnected.connection.close();
                        })
                        .detach();
                    }
                    return;
                }
                match reached {
                    Ok(reconnected) if !reconnected.pre_login && view.can_reconnect_in_place() => {
                        view.apply_reconnected_startup_transport(
                            ReconnectedStartupTransport {
                                connection: reconnected.connection,
                                node_status: reconnected.node_status,
                                protocol_version: reconnected.protocol_version,
                                endpoint_url: Some(startup.url),
                                offers_sign_in: reconnected.offers_sign_in,
                                unsigned: reconnected.unsigned,
                                remembered: reconnected.remembered,
                                silent,
                            },
                            cx,
                        );
                    }
                    Ok(reconnected) => {
                        cx.background_spawn(async move {
                            let _ = reconnected.connection.close();
                        })
                        .detach();
                        view.rebuild_from_startup(startup);
                        if view.connectivity.reconnecting.is_none() {
                            view.reconnect_configured_worker_nodes(cx);
                        }
                    }
                    Err(error) => view.record_reconnect_failure(error),
                }
                view.schedule_connectivity_retry(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[cfg(not(target_family = "wasm"))]
    fn rebuild_from_startup(&mut self, startup: crate::worker_setup::StartupConnection) {
        match LoomView::bootstrap(
            &startup.options,
            &startup.url,
            &startup.token,
            startup.local,
            self.composer_focus_handle.clone(),
        ) {
            Ok(mut rebuilt) => {
                rebuilt.startup = Some(startup);
                // What belongs to the client rather than to the connection.
                rebuilt.client_update = self.client_update.take();
                std::mem::swap(self, &mut rebuilt);
            }
            Err(error) => self.record_reconnect_failure(error),
        }
    }

    /// Records the failure of a reconnect attempt.
    ///
    /// Unlike an ordinary in-session RPC (where `DeadlineExceeded` means a slow
    /// response over an open socket), a timeout while opening or negotiating a
    /// new connection means the worker is still unreachable and automatic
    /// retries must continue.
    pub(crate) fn record_reconnect_attempt_failure(&mut self, error: LoomError) {
        if let Some(failure) = classify_connectivity_failure(&error) {
            self.record_connectivity_failure("reconnect", failure, &error);
        } else if error.code == ErrorCode::DeadlineExceeded {
            self.record_connectivity_failure("reconnect", ConnectivityFailure::Unreachable, &error);
        } else {
            log::warn!("[loom-ui] could not reconnect: {}", error.message);
            // A non-connectivity failure (for example, an invalid token or
            // unsupported protocol) will not heal on a timer; stop reconnecting
            // so the user sees the error instead of looping forever.
            self.clear_connectivity_state();
            self.record_backend_error("Reconnect", error);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn record_reconnect_failure(&mut self, error: LoomError) {
        self.record_reconnect_attempt_failure(error);
    }

    /// Runs the retry control of the reconnecting notice and the reconnect
    /// card.
    ///
    /// Both surfaces show the same state, so a retry restarts the schedule and
    /// attempts immediately instead of waiting out its backoff.
    pub(crate) fn retry_status_action(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.connectivity.reconnecting.as_mut() else {
            return;
        };
        state.reset_schedule();
        self.connectivity.attempt_in_flight = false;
        self.connectivity.retry_generation = self.connectivity.retry_generation.wrapping_add(1);
        #[cfg(target_family = "wasm")]
        {
            self.browser_resume_in_flight = false;
            self.connectivity.silent_reconnect_in_flight = false;
        }
        self.run_connectivity_attempt(cx);
    }

    /// Folds a worker answer into the reconnecting state.
    ///
    /// The first answer after the connection was lost ends the state and says
    /// so, so a recovery the client performed on its own is visible rather
    /// than silent.
    pub(crate) fn note_worker_answered(&mut self, cx: &mut Context<Self>) {
        self.connectivity.attempt_in_flight = false;
        self.connectivity.silent_reconnect_in_flight = false;
        self.connectivity.retry_generation = self.connectivity.retry_generation.wrapping_add(1);
        if self.connectivity.reconnecting.take().is_some() {
            self.browser_connection_lost = None;
            log::info!("[loom-ui] worker connection restored");
            self.record_status(CONNECTION_RESTORED_BANNER);
            self.schedule_restored_banner_dismiss(cx);
            cx.notify();
        }
        // Any answer may be the one that makes a queued prompt sendable: the
        // reconnect itself, the reloaded models, or the previous send's reply.
        self.flush_offline_queue(cx);
        self.schedule_worker_node_poll(cx);
    }

    /// Clears the transient "Worker connection restored" confirmation banner
    /// after a few seconds so it does not linger until manually dismissed.
    fn schedule_restored_banner_dismiss(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            #[cfg(target_family = "wasm")]
            {
                let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                    if let Some(window) = web_sys::window() {
                        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                            &resolve,
                            RESTORED_BANNER_DISMISS_MILLIS as i32,
                        );
                    }
                });
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
            }
            #[cfg(not(target_family = "wasm"))]
            cx.background_executor()
                .timer(Duration::from_millis(RESTORED_BANNER_DISMISS_MILLIS))
                .await;
            view.update(cx, |view, cx| {
                let is_restored_note = view.status_banner.as_ref().is_some_and(|note| {
                    note.tone == SystemTone::Neutral && note.text == CONNECTION_RESTORED_BANNER
                });
                if is_restored_note {
                    view.status_banner = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Forgets the reconnecting state, which stops the automatic attempts.
    pub(crate) fn clear_connectivity_state(&mut self) {
        self.connectivity.reconnecting = None;
        self.connectivity.attempt_in_flight = false;
        self.connectivity.silent_reconnect_in_flight = false;
        self.connectivity.retry_generation = self.connectivity.retry_generation.wrapping_add(1);
    }

    /// The attempt indicator the disconnected screen shows while the client is
    /// reconnecting on its own.
    #[cfg(any(target_family = "wasm", test))]
    pub(crate) fn reconnect_progress(&self) -> Option<String> {
        self.connectivity
            .reconnecting
            .as_ref()
            .map(Reconnecting::progress)
    }

    pub(crate) fn dismiss_status_banner(&mut self, cx: &mut Context<Self>) {
        self.status_banner = None;
        self.status_details_open = false;
        // Taking the notice off screen also stops the automatic attempts; the
        // next failed request starts a fresh state.
        self.clear_connectivity_state();
        cx.notify();
    }

    /// Expands or collapses the status banner's raw details.
    pub(crate) fn toggle_status_details(&mut self, cx: &mut Context<Self>) {
        self.status_details_open = !self.status_details_open;
        cx.notify();
    }
}
