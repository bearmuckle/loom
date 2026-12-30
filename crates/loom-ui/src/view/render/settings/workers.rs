use super::*;

impl LoomView {
    /// The workers this client is connected to, one row each.
    pub(super) fn render_settings_worker_list(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut list = div().w_full().flex().flex_col();
        if self.workers.entries.is_empty() {
            let empty_message = "No worker connected. Add one below to load your sessions.";
            list = list.child(
                div()
                    .id("worker-nodes-empty")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(empty_message)
                    .py_1()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(empty_message),
            );
        }
        list = list.children(
            self.workers
                .entries
                .iter()
                .enumerate()
                .map(|(index, node)| {
                    let id = node.id;
                    let status = &node.status;
                    let node_id = status.node_id.clone();
                    let display_name = worker_node_display_name(node);
                    let fleet_worker_id = self.fleet.state.as_ref().and_then(|fleet| {
                        let active_count = fleet.active_workers().count();
                        if active_count <= 1 {
                            return None;
                        }
                        if node.is_local {
                            return self.fleet.local_worker_id;
                        }
                        let node_url = node.url.as_deref()?;
                        fleet
                            .active_workers()
                            .find(|w| w.endpoints.iter().any(|ep| ep.url == node_url))
                            .map(|w| w.worker_id)
                    });
                    let online =
                        node.connection_state == WorkerConnectionState::Connected && status.online;
                    let connection_label = match node.connection_state {
                        WorkerConnectionState::Disconnected => "not connected",
                        WorkerConnectionState::Connecting => "connecting",
                        WorkerConnectionState::Connected if status.online => "connected · online",
                        WorkerConnectionState::Connected => "connected · offline",
                        WorkerConnectionState::Failed => "connection failed",
                    };
                    let status_heading = format!("{display_name} · {connection_label}");
                    let resource_summary = format_worker_node_resources(&status.resources);
                    let identity_summary = format!("Reported as {}", node.status.name);
                    let failed = node.connection_state == WorkerConnectionState::Failed;
                    div()
                        .id(format!("worker-node-row-{id}"))
                        .test_support()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .when(index > 0, |element| {
                            element.border_t_1().border_color(theme::border())
                        })
                        .child(div().w(px(8.)).h(px(8.)).flex_shrink_0().rounded_full().bg(
                            if online {
                                theme::success()
                            } else {
                                theme::muted()
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id(format!("worker-node-status-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(status_heading.clone())
                                        .text_sm()
                                        .text_color(theme::foreground())
                                        .child(status_heading),
                                )
                                .child(
                                    div()
                                        .id(format!("worker-node-resources-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(resource_summary.clone())
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child(resource_summary),
                                )
                                .child(
                                    div()
                                        .id(format!("worker-node-identity-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(identity_summary.clone())
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child(identity_summary),
                                )
                                .when_some(node.connection_detail.as_deref(), |element, detail| {
                                    element.child(
                                        div()
                                            .id(format!("worker-node-detail-{id}"))
                                            .test_support()
                                            .role(if failed { Role::Alert } else { Role::Status })
                                            .aria_label(detail.to_owned())
                                            .mt_1()
                                            .text_xs()
                                            .text_color(if failed {
                                                theme::danger()
                                            } else {
                                                theme::warning()
                                            })
                                            .child(detail.to_owned()),
                                    )
                                }),
                        )
                        .when(self.node_backends.contains_key(&node_id), |element| {
                            element.child(
                                Button::new(format!("worker-node-providers-{id}"))
                                    .label("Providers")
                                    .accessibility_label(format!("Providers for {display_name}"))
                                    .small()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.open_providers_for_node(node_id.clone(), cx)
                                    })),
                            )
                        })
                        .when(
                            self.node_backends.contains_key(&node.status.node_id)
                                && (!node.is_local || node.remote_startup),
                            |element| {
                                element.child(
                                    Button::new(format!("worker-node-phone-{id}"))
                                        .label("Phone")
                                        .accessibility_label(format!(
                                            "Connect a phone to {display_name}"
                                        ))
                                        .small()
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.open_phone_pairing(id, cx)
                                        })),
                                )
                            },
                        )
                        .when_some(fleet_worker_id, |element, worker_id| {
                            element.child(
                                Button::new(format!("retire-fleet-worker-{id}"))
                                    .label("Retire")
                                    .accessibility_label(format!(
                                        "Retire {display_name} from fleet"
                                    ))
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.retire_fleet_worker(worker_id, cx)
                                    })),
                            )
                        })
                        // The worker a browser page started with can be removed too:
                        // otherwise a page whose worker is gone has no way to forget it.
                        .when(
                            !node.is_local || self.startup_worker_removable(),
                            |element| {
                                element.child(
                                    Button::new(format!("remove-worker-node-{id}"))
                                        .label("Remove")
                                        .accessibility_label(format!("Remove {display_name}"))
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.remove_worker_node(id, cx)
                                        })),
                                )
                            },
                        )
                }),
        );
        list.into_any_element()
    }

    /// Fleet-wide actions: 1-scan QR device pairing, one-time worker join
    /// command generation, and any post-retirement secret rotation reminder.
    pub(super) fn render_settings_fleet_actions(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let connected = self.is_connected() && !self.demo_workspace;
        div()
            .id("fleet-actions-section")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("fleet-pair-device-btn")
                            .label("Pair a device (QR)")
                            .accessibility_label("Pair a device with a QR code")
                            .small()
                            .disabled(!connected)
                            .on_click(
                                cx.listener(|view, _, _, cx| view.open_fleet_device_pairing(cx)),
                            ),
                    )
                    .child(
                        Button::new("fleet-generate-join-btn")
                            .label("Generate worker join command")
                            .accessibility_label("Generate a one-time worker join command")
                            .small()
                            .disabled(!connected)
                            .on_click(
                                cx.listener(|view, _, _, cx| view.generate_worker_join_command(cx)),
                            ),
                    ),
            )
            .when_some(self.fleet.join_command.as_deref(), |element, command| {
                element.child(
                    div()
                        .id("fleet-join-command-box")
                        .test_support()
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(crate::theme::surface())
                        .border_1()
                        .border_color(crate::theme::border())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono_font())
                                .text_color(crate::theme::foreground())
                                .child(command.to_owned()),
                        )
                        .child(
                            div().flex().justify_end().child(
                                Button::new("fleet-copy-join-btn")
                                    .label("Copy command")
                                    .small()
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.copy_worker_join_command(cx)
                                    })),
                            ),
                        ),
                )
            })
            .when_some(self.fleet.retire_notice.as_deref(), |element, notice| {
                element.child(
                    div()
                        .id("fleet-retire-notice")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(notice.to_owned())
                        .p_2()
                        .rounded_md()
                        .bg(crate::theme::warning_surface())
                        .border_1()
                        .border_color(crate::theme::warning())
                        .text_xs()
                        .text_color(crate::theme::warning())
                        .child(notice.to_owned()),
                )
            })
            .into_any_element()
    }

    /// Enrolled fleet devices with one-click fleet-wide revocation.
    pub(super) fn render_settings_fleet_devices(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let active_devices: Vec<&loom_core::DeviceRecord> = self
            .fleet
            .devices
            .iter()
            .filter(|device| device.revoked_at.is_none())
            .collect();
        if active_devices.is_empty() {
            return div().id("fleet-devices-empty").into_any_element();
        }
        div()
            .id("fleet-devices-list")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("Enrolled devices"),
            )
            .children(active_devices.into_iter().map(|device| {
                let device_id = device.device_id;
                let name = device.name.clone();
                let role_label = match device.role {
                    loom_core::DeviceRole::Operator => "operator",
                    loom_core::DeviceRole::Participant { .. } => "participant",
                };
                div()
                    .id(format!("fleet-device-row-{device_id}"))
                    .test_support()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(format!("{name} ({role_label})")),
                    )
                    .child(
                        Button::new(format!("revoke-fleet-device-{device_id}"))
                            .label("Revoke")
                            .accessibility_label(format!("Revoke {name}"))
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.revoke_fleet_device(device_id, cx)
                            })),
                    )
            }))
            .into_any_element()
    }

    /// The form that reaches another worker by URL, or installs one over SSH.
    pub(super) fn render_settings_worker_connect(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let connect_hint = if cfg!(target_family = "wasm") {
            "Enter a ws:// or wss:// worker URL, or pair this browser via a QR link from \
             an existing fleet client. Leave the access token empty to sign in with GitHub."
        } else {
            "Enter a ws:// or wss:// worker URL, or ssh://user@host to deploy and join a \
             new worker into your fleet over SSH. Leave the access token empty to sign in \
             with GitHub."
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.browser_startup_error.as_deref(), |element, error| {
                element.child(
                    div()
                        .id("worker-browser-startup-error")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(error.to_owned())
                        .text_xs()
                        .text_color(theme::danger())
                        .child(error.to_owned()),
                )
            })
            .child(
                div()
                    .id("worker-connect-form")
                    .test_support()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(self.node_input_state.as_ref(), |form, url_input| {
                        form.child(focusable_input(
                            url_input,
                            KitInput::new(url_input)
                                .id("worker-node-url-input")
                                .aria_label("Worker URL")
                                .small(),
                        ))
                    })
                    .when_some(self.node_token_input_state.as_ref(), |form, token_input| {
                        form.child(focusable_input(
                            token_input,
                            KitInput::new(token_input)
                                .id("worker-node-token-input")
                                .aria_label("Access token (optional)")
                                .content_type(InputContentType::Password)
                                .small(),
                        ))
                    })
                    .child(
                        div().flex().justify_end().child(
                            Button::new("connect-worker-node")
                                .label("Connect")
                                .primary()
                                .small()
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.connect_worker_node(cx)),
                                ),
                        ),
                    )
                    .when_some(self.worker_connect_error.as_deref(), |form, error| {
                        form.child(
                            div()
                                .id("worker-connect-error")
                                .test_support()
                                .role(Role::Alert)
                                .aria_label(error.to_owned())
                                .text_xs()
                                .text_color(theme::danger())
                                .child(error.to_owned()),
                        )
                    }),
            )
            .child(
                div()
                    .id("worker-connect-hint")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(connect_hint)
                    .text_xs()
                    .text_color(theme::muted())
                    .child(connect_hint),
            )
            .into_any_element()
    }
}
