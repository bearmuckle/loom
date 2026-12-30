//! Fleet Mesh client state, 1-scan device pairing, worker enrollment,
//! retirement, and live roster synchronization on [`LoomView`].

use loom_core::{
    DeviceId, DeviceRecord, DeviceRole, FleetPairingLink, FleetState, VaultSecretSummary, WorkerId,
};
use loom_protocol::{ClientRequest, FleetRequest, FleetResponse, ServerResponse};

use super::{pairing, *};

impl LoomView {
    /// Fetches (or gossips, when this client holds a newer cached `FleetState`)
    /// the fleet roster, devices, and vault summaries from the connected worker.
    pub(crate) fn refresh_fleet_state(&mut self, cx: &mut Context<Self>) {
        if self.demo_workspace {
            return;
        }
        let connection = self.connection.clone();
        let cached_state = self.fleet.state.clone();
        cx.spawn(async move |view, cx| {
            let request = match cached_state {
                Some(state) => ClientRequest::Fleet(FleetRequest::SyncFleetState {
                    state: Box::new(state),
                }),
                None => ClientRequest::Fleet(FleetRequest::GetFleetState { since_clock: None }),
            };
            #[cfg(not(target_family = "wasm"))]
            let result = cx
                .background_spawn(async move {
                    connection.request(RequestEnvelope::new(request)).result
                })
                .await;
            #[cfg(target_family = "wasm")]
            let result = connection
                .request(RequestEnvelope::new(request))
                .await
                .result;

            view.update(cx, |view, cx| {
                if let Ok(ServerResponse::Fleet(FleetResponse::FleetState {
                    state,
                    vault_summaries,
                    local_worker_id,
                })) = result
                {
                    view.apply_fleet_state(*state, vault_summaries, local_worker_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Applies an updated [`FleetState`] to the view, reconciles worker rows
    /// (adding newly joined peers and removing retired ones), and persists the
    /// updated failover roster.
    pub(crate) fn apply_fleet_state(
        &mut self,
        state: FleetState,
        vault_summaries: Vec<VaultSecretSummary>,
        local_worker_id: WorkerId,
        cx: &mut Context<Self>,
    ) {
        self.fleet.local_worker_id = Some(local_worker_id);
        self.fleet.vault_summaries = vault_summaries;
        self.fleet.devices = state
            .devices
            .values()
            .map(|entry| entry.value.clone())
            .collect::<Vec<DeviceRecord>>();

        // Remove any disconnected/connected worker rows whose URL belongs to a
        // retired fleet worker.
        let retired_urls: Vec<String> = state
            .workers
            .values()
            .filter(|entry| entry.value.retired_at.is_some())
            .flat_map(|entry| entry.value.endpoints.iter().map(|ep| ep.url.clone()))
            .collect();
        if !retired_urls.is_empty() {
            self.workers.entries.retain(|node| {
                node.is_local
                    || node
                        .url
                        .as_deref()
                        .is_none_or(|url| !retired_urls.iter().any(|r| r == url))
            });
        }

        // Add placeholder rows for active fleet peers not yet in `worker_nodes`
        // so the client automatically connects to newly joined workers.
        let local_host = self.local_hostname();
        let active_peer_urls: Vec<String> = state
            .active_workers()
            .filter(|w| w.worker_id != local_worker_id)
            .filter_map(|w| w.preferred_url(local_host.as_deref()).map(str::to_owned))
            .collect();
        let mut added_any = false;
        for url in active_peer_urls {
            if self.backend_endpoint.as_deref() == Some(url.as_str()) {
                continue;
            }
            if self
                .workers
                .entries
                .iter()
                .any(|node| node.url.as_deref() == Some(url.as_str()))
            {
                continue;
            }
            let id = self.workers.next_id;
            self.workers.next_id += 1;
            self.workers.entries.push(connection_placeholder(
                id,
                url,
                WorkerConnectionState::Disconnected,
                None,
            ));
            added_any = true;
        }

        // Persist updated cached fleet workers for failover across restarts.
        self.persist_fleet_profile_from_state(&state);
        self.fleet.state = Some(state);
        if added_any {
            self.reconnect_configured_worker_nodes(cx);
        }
        cx.notify();
    }

    fn local_hostname(&self) -> Option<String> {
        #[cfg(not(target_family = "wasm"))]
        {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|h| !h.trim().is_empty())
        }
        #[cfg(target_family = "wasm")]
        {
            None
        }
    }

    fn persist_fleet_profile_from_state(&self, state: &FleetState) {
        #[cfg(target_family = "wasm")]
        {
            if let Some(mut profile) = crate::browser::load_fleet_profile()
                && profile.fleet_id == state.fleet_id
            {
                profile.update_from_fleet_state(state);
                crate::browser::save_fleet_profile(&profile);
            }
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let path = loom_local::fleet_store::default_fleet_profile_path();
            if let Ok(Some(mut profile)) = loom_local::fleet_store::load_fleet_profile(&path)
                && profile.fleet_id == state.fleet_id
            {
                profile.update_from_fleet_state(state);
                let _ = loom_local::fleet_store::save_fleet_profile(&path, &profile);
            }
        }
    }

    /// Mints a single-use fleet device pairing code and opens the QR dialog
    /// with a `#join=<seeds>&enroll=loom_pair_<code>` link (never `?token=`).
    pub(crate) fn open_fleet_device_pairing(&mut self, cx: &mut Context<Self>) {
        if self.demo_workspace {
            self.dialogs.phone_pairing = Some(pairing::PhonePairing {
                worker_name: "Fleet".to_owned(),
                outcome: pairing::PhonePairingOutcome::Unavailable(
                    "Device pairing is unavailable in demo mode.".to_owned(),
                ),
            });
            cx.notify();
            return;
        }
        let connection = self.connection.clone();
        let fallback_url = self.backend_endpoint.clone();
        cx.spawn(async move |view, cx| {
            let request = ClientRequest::Fleet(FleetRequest::CreateDeviceEnrollment {
                ttl_secs: 600,
                role: DeviceRole::Operator,
            });
            #[cfg(not(target_family = "wasm"))]
            let result = cx
                .background_spawn(async move {
                    connection.request(RequestEnvelope::new(request)).result
                })
                .await;
            #[cfg(target_family = "wasm")]
            let result = connection
                .request(RequestEnvelope::new(request))
                .await
                .result;

            view.update(cx, |view, cx| {
                match result {
                    Ok(ServerResponse::Fleet(FleetResponse::DeviceEnrollment {
                        enroll_code,
                        mut seed_urls,
                        ..
                    })) => {
                        if seed_urls.is_empty()
                            && let Some(url) =
                                fallback_url.filter(|u| pairing::pairable_worker_url(u))
                        {
                            seed_urls.push(url);
                        }
                        view.dialogs.phone_pairing = Some(pairing::PhonePairing {
                            worker_name: "Fleet".to_owned(),
                            outcome: pairing::fleet_pairing_outcome(&seed_urls, &enroll_code),
                        });
                    }
                    Ok(_) => {
                        view.dialogs.phone_pairing = Some(pairing::PhonePairing {
                            worker_name: "Fleet".to_owned(),
                            outcome: pairing::PhonePairingOutcome::Unavailable(
                                "Unexpected response while creating device pairing code."
                                    .to_owned(),
                            ),
                        });
                    }
                    Err(error) => {
                        view.dialogs.phone_pairing = Some(pairing::PhonePairing {
                            worker_name: "Fleet".to_owned(),
                            outcome: pairing::PhonePairingOutcome::Unavailable(error.message),
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Mints a single-use worker join code and displays the copyable
    /// `install.sh --service --tailscale --join ... --enroll ...` command.
    pub(crate) fn generate_worker_join_command(&mut self, cx: &mut Context<Self>) {
        if self.demo_workspace {
            return;
        }
        let connection = self.connection.clone();
        let fallback_url = self.backend_endpoint.clone();
        cx.spawn(async move |view, cx| {
            let request = ClientRequest::Fleet(FleetRequest::CreateWorkerEnrollment {
                ttl_secs: 900,
                label: None,
            });
            #[cfg(not(target_family = "wasm"))]
            let result = cx
                .background_spawn(async move {
                    connection.request(RequestEnvelope::new(request)).result
                })
                .await;
            #[cfg(target_family = "wasm")]
            let result = connection
                .request(RequestEnvelope::new(request))
                .await
                .result;

            view.update(cx, |view, cx| {
                match result {
                    Ok(ServerResponse::Fleet(FleetResponse::WorkerEnrollment {
                        enroll_code,
                        sponsor_urls,
                        ..
                    })) => {
                        let sponsor = sponsor_urls
                            .into_iter()
                            .next()
                            .or(fallback_url)
                            .unwrap_or_else(|| "wss://<sponsor-worker>/ws".to_owned());
                        let command = format!(
                            "curl -fsSL https://github.com/bearmuckle/loom/releases/latest/download/install.sh \
                             | sh -s -- --service --tailscale --join {sponsor} --enroll {enroll_code}"
                        );
                        view.fleet.join_command = Some(command);
                        view.record_status("Generated one-time worker join command (valid 15m)");
                    }
                    Ok(_) => {
                        view.record_status("Unexpected response creating worker join command");
                    }
                    Err(error) => {
                        view.record_backend_error("generate worker join command", error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn copy_worker_join_command(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = &self.fleet.join_command {
            cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
            self.record_status("Copied worker join command to clipboard");
            cx.notify();
        }
    }

    /// Retires a worker from the fleet, re-keying `FleetVault` without it and
    /// surfacing any shared external secret labels to rotate.
    pub(crate) fn retire_fleet_worker(&mut self, worker_id: WorkerId, cx: &mut Context<Self>) {
        let connection = self.connection.clone();
        cx.spawn(async move |view, cx| {
            let request = ClientRequest::Fleet(FleetRequest::RetireWorker { worker_id });
            #[cfg(not(target_family = "wasm"))]
            let result = cx
                .background_spawn(async move {
                    connection.request(RequestEnvelope::new(request)).result
                })
                .await;
            #[cfg(target_family = "wasm")]
            let result = connection
                .request(RequestEnvelope::new(request))
                .await
                .result;

            view.update(cx, |view, cx| {
                match result {
                    Ok(ServerResponse::Fleet(FleetResponse::WorkerRetired {
                        state,
                        shared_secret_labels,
                    })) => {
                        let local_id = view.fleet.local_worker_id.unwrap_or(worker_id);
                        let summaries = view.fleet.vault_summaries.clone();
                        view.apply_fleet_state(*state, summaries, local_id, cx);
                        if !shared_secret_labels.is_empty() {
                            view.fleet.retire_notice = Some(format!(
                                "Worker retired. If the host was lost or compromised, rotate: {}",
                                shared_secret_labels.join(", ")
                            ));
                        } else {
                            view.fleet.retire_notice = None;
                        }
                        view.record_status("Retired worker from fleet");
                    }
                    Ok(_) => {
                        view.record_status("Unexpected response retiring worker");
                    }
                    Err(error) => {
                        view.record_backend_error("retire worker", error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Revokes an enrolled device across the entire fleet.
    pub(crate) fn revoke_fleet_device(&mut self, device_id: DeviceId, cx: &mut Context<Self>) {
        let connection = self.connection.clone();
        cx.spawn(async move |view, cx| {
            let request = ClientRequest::Fleet(FleetRequest::RevokeDevice { device_id });
            #[cfg(not(target_family = "wasm"))]
            let result = cx
                .background_spawn(async move {
                    connection.request(RequestEnvelope::new(request)).result
                })
                .await;
            #[cfg(target_family = "wasm")]
            let result = connection
                .request(RequestEnvelope::new(request))
                .await
                .result;

            view.update(cx, |view, cx| {
                match result {
                    Ok(ServerResponse::Fleet(FleetResponse::DeviceRevoked { .. })) => {
                        view.record_status("Revoked device across fleet");
                        view.refresh_fleet_state(cx);
                    }
                    Ok(_) => {
                        view.record_status("Unexpected response revoking device");
                    }
                    Err(error) => {
                        view.record_backend_error("revoke device", error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Redeems a `#join=<seeds>&enroll=loom_pair_<code>` link in the browser,
    /// stores the resulting single-device fleet profile in `localStorage`, and
    /// boots directly into the fleet.
    #[cfg(target_family = "wasm")]
    pub(crate) fn redeem_browser_fleet_pairing(
        &mut self,
        link: FleetPairingLink,
        cx: &mut Context<Self>,
    ) {
        self.record_status("Pairing browser with fleet…");
        cx.notify();
        cx.spawn(async move |view, cx| {
            let mut last_error = None;
            let mut enrolled = None;
            for seed_url in &link.seed_urls {
                let identity_key = crate::identity_store::worker_key(Some(seed_url.as_str()));
                let Ok((conn, _)) =
                    crate::connection::connect_browser(seed_url, "", &identity_key).await
                else {
                    last_error = Some(format!("could not reach seed worker {seed_url}"));
                    continue;
                };
                let res = conn
                    .request(RequestEnvelope::new(ClientRequest::Fleet(
                        FleetRequest::RedeemDeviceEnrollment {
                            enroll_code: link.enroll_code.clone(),
                            device_name: "Browser".to_owned(),
                        },
                    )))
                    .await
                    .result;
                match res {
                    Ok(ServerResponse::Fleet(FleetResponse::DeviceEnrolled {
                        fleet_id,
                        device_id,
                        device_token,
                        state,
                    })) => {
                        enrolled =
                            Some((seed_url.clone(), fleet_id, device_id, device_token, *state));
                        break;
                    }
                    Ok(_) => {
                        last_error = Some("unexpected response from seed worker".to_owned());
                    }
                    Err(error) => {
                        last_error = Some(error.message);
                    }
                }
            }
            view.update(cx, |view, cx| {
                if let Some((seed_url, fleet_id, device_id, device_token, state)) = enrolled {
                    let profile = crate::fleet_profile::ClientFleetProfile::from_enrolled(
                        fleet_id,
                        device_id,
                        device_token.clone(),
                        &state,
                    );
                    crate::browser::save_fleet_profile(&profile);
                    let connect_url = profile
                        .candidate_urls(None)
                        .into_iter()
                        .next()
                        .unwrap_or(seed_url);
                    view.node_input_initial = connect_url;
                    view.node_token_initial = device_token;
                    view.browser_startup_error = None;
                    view.record_status("Paired with fleet; connecting…");
                    view.connect_worker_node(cx);
                } else {
                    view.browser_startup_error = Some(last_error.unwrap_or_else(|| {
                        "Could not pair with any worker in the link; pair again.".to_owned()
                    }));
                    view.record_status("Fleet pairing failed");
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[allow(dead_code)]
    pub(crate) fn fleet_pairing_link_for_test(seed_urls: &[String], enroll_code: &str) -> String {
        FleetPairingLink::format(pairing::PHONE_CLIENT_URL, seed_urls, enroll_code)
    }
}
