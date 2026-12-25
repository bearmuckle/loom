use super::*;

impl LoomView {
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

    /// Installs the browser `popstate` back-button guard once and keeps its
    /// history sentinel aligned with whether any dismissible overlay is open.
    #[cfg(target_family = "wasm")]
    pub(crate) fn sync_browser_back_guard(
        &mut self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) {
        if self.browser_back_guard.is_none() {
            let view = cx.entity().downgrade();
            let app = cx.to_async();
            self.browser_back_guard = crate::browser::BrowserBackGuard::install(move || {
                let view = view.clone();
                let app = app.clone();
                let _ = app.update(|cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.dismiss_open_surface(cx);
                    });
                });
            });
        }
        if let Some(guard) = self.browser_back_guard.as_ref() {
            guard.sync(self.has_dismissible_surface(layout));
        }
    }
}
