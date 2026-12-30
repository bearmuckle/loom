use super::*;

impl LoomView {
    /// Draws one settings control from the view's current state.
    pub(super) fn settings_control(
        &self,
        control: SettingsControl,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let connected = self.is_connected();
        // The worker-side values belong to the scoped worker; until its config
        // has loaded they are shown from the home worker and not editable.
        let scoped_config = self.scoped_workspace_config();
        let worker_ready = connected && scoped_config.is_some();
        let worker_config = scoped_config.unwrap_or(&self.workspace_config);
        match control {
            SettingsControl::AutoApprove => Switch::new("session-auto-approve-toggle")
                .checked(self.auto_approve_actions)
                .disabled(!connected || self.session.approval_settings_request_in_flight)
                .accessibility_label("Auto-approve non-destructive actions")
                .on_change(cx.listener(|view, _: &bool, _, cx| {
                    view.toggle_auto_approve_actions(cx);
                }))
                .into_any_element(),
            SettingsControl::AskBeforeDestructive => {
                Switch::new("session-ask-before-destructive-toggle")
                    .checked(self.ask_before_destructive_actions)
                    .disabled(!connected || self.session.approval_settings_request_in_flight)
                    .accessibility_label("Ask before destructive actions")
                    .on_change(cx.listener(|view, _: &bool, _, cx| {
                        view.toggle_ask_before_destructive_actions(cx);
                    }))
                    .into_any_element()
            }
            SettingsControl::DefaultModel => {
                let select = self.model_selects.default.select.as_ref().map_or_else(
                    || div().into_any_element(),
                    |state| {
                        Select::new(state)
                            .id("default-model-select")
                            .w_full()
                            .small()
                            .accessibility_label("Default model for new sessions")
                            .placeholder("No configured models are available")
                            .search_placeholder("Search models")
                            .into_any_element()
                    },
                );
                div()
                    .w_full()
                    .max_w(px(420.))
                    .child(select)
                    .into_any_element()
            }
            SettingsControl::CpuPulseThreshold => {
                let threshold = self.workspace_config.cpu_pulse_threshold_percent;
                settings_stepper(
                    "cpu-pulse-threshold-value",
                    Button::new("cpu-pulse-threshold-decrease")
                        .label("-")
                        .accessibility_label("Decrease session indicator pulse threshold")
                        .small()
                        .disabled(!connected || threshold == 0)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_cpu_pulse_threshold(-1, cx);
                        })),
                    format!("{}%", threshold.min(100)),
                    Button::new("cpu-pulse-threshold-increase")
                        .label("+")
                        .accessibility_label("Increase session indicator pulse threshold")
                        .small()
                        .disabled(!connected || threshold >= 100)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_cpu_pulse_threshold(1, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::AgentConcurrency => {
                let concurrency = worker_config.project_agent_concurrency;
                settings_stepper(
                    "project-agent-concurrency-value",
                    Button::new("project-agent-concurrency-decrease")
                        .label("-")
                        .accessibility_label("Decrease parallel project agents")
                        .small()
                        .disabled(
                            !worker_ready
                                || concurrency <= loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_project_agent_concurrency(-1, cx);
                        })),
                    concurrency.to_string(),
                    Button::new("project-agent-concurrency-increase")
                        .label("+")
                        .accessibility_label("Increase parallel project agents")
                        .small()
                        .disabled(
                            !worker_ready
                                || concurrency >= loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_project_agent_concurrency(1, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::RunQueueTimeout => {
                let timeout = worker_config.run_admission_timeout_secs;
                settings_stepper(
                    "run-admission-timeout-value",
                    Button::new("run-admission-timeout-decrease")
                        .label("-")
                        .accessibility_label("Decrease run queue timeout")
                        .small()
                        .disabled(
                            !worker_ready
                                || timeout <= loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_run_admission_timeout(-5, cx);
                        })),
                    format!("{} min", timeout / 60),
                    Button::new("run-admission-timeout-increase")
                        .label("+")
                        .accessibility_label("Increase run queue timeout")
                        .small()
                        .disabled(
                            !worker_ready
                                || timeout >= loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_run_admission_timeout(5, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::AutoArchiveAgents => {
                Switch::new("auto-archive-completed-agents-toggle")
                    .checked(worker_config.auto_archive_completed_agents)
                    .disabled(!worker_ready)
                    .accessibility_label("Auto-archive completed sub agents")
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.set_auto_archive_completed_agents(*checked, cx);
                    }))
                    .into_any_element()
            }
            SettingsControl::AutoTitleProjects => Switch::new("auto-title-projects-toggle")
                .checked(worker_config.auto_title_projects)
                .disabled(!worker_ready)
                .accessibility_label("Automatic project titles")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_auto_title_projects(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::ShowReasoning => Switch::new("show-reasoning-toggle")
                .checked(self.show_reasoning)
                .accessibility_label("Show model reasoning")
                .on_change(cx.listener(|view, _: &bool, _, cx| {
                    view.toggle_show_reasoning(cx);
                }))
                .into_any_element(),
            SettingsControl::IssueLinks => Switch::new("show-issue-references-toggle")
                .checked(self.show_issue_references)
                .accessibility_label("Session issue links")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_show_issue_references(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::PullRequestLinks => Switch::new("show-pull-request-references-toggle")
                .checked(self.show_pull_request_references)
                .accessibility_label("Session pull request links")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_show_pull_request_references(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::OutputDetail => settings_choice_container(
                OutputDetail::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, detail)| {
                        settings_choice_chip(
                            ("output-detail", index),
                            detail.label(),
                            detail == self.output_detail,
                            cx.listener(move |view, _, _, cx| {
                                view.set_output_detail(detail, cx);
                            }),
                        )
                        .into_any_element()
                    })
                    .collect(),
            )
            .into_any_element(),
            SettingsControl::Notifications => Switch::new("notifications-toggle")
                .checked(self.notifications)
                .accessibility_label("Notifications")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_notifications(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::ClearTranscriptCache => Button::new("clear-transcript-cache")
                .label("Clear cache")
                .small()
                .on_click(cx.listener(|view, _, _, cx| view.clear_transcript_cache(cx)))
                .into_any_element(),
            SettingsControl::Theme => settings_choice_container(
                ThemeChoice::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        settings_choice_chip(
                            ("theme-choice", index),
                            choice.label(),
                            choice == self.theme_choice,
                            cx.listener(move |view, _, window, cx| {
                                view.select_theme(choice, window, cx);
                            }),
                        )
                        .into_any_element()
                    })
                    .collect(),
            )
            .into_any_element(),
            SettingsControl::FontScale => {
                let value = format!("{}%", self.font_scale_percent);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("font-scale-decrease")
                            .label("-")
                            .accessibility_label("Decrease font size")
                            .small()
                            .disabled(self.font_scale_percent <= MIN_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.adjust_font_scale(-FONT_SCALE_STEP_PERCENT, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("font-scale-value")
                            .test_support()
                            .role(Role::Label)
                            .aria_value(value.clone())
                            .w(px(52.))
                            .text_center()
                            .text_sm()
                            .child(value),
                    )
                    .child(
                        Button::new("font-scale-increase")
                            .label("+")
                            .accessibility_label("Increase font size")
                            .small()
                            .disabled(self.font_scale_percent >= MAX_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.adjust_font_scale(FONT_SCALE_STEP_PERCENT, window, cx);
                            })),
                    )
                    .child(
                        Button::new("font-scale-reset")
                            .label("Reset")
                            .accessibility_label("Reset font size")
                            .ghost()
                            .small()
                            .disabled(self.font_scale_percent == DEFAULT_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.set_font_scale_percent(DEFAULT_FONT_SCALE_PERCENT, window, cx);
                            })),
                    )
                    .into_any_element()
            }
            SettingsControl::Copilot => div()
                .id("settings-github-copilot-title")
                .test_support()
                .aria_label("GitHub Copilot")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(settings_status_pill(
                    if self.github_connected {
                        "connected"
                    } else {
                        "not connected"
                    },
                    self.github_connected,
                ))
                .when(self.login_enabled, |element| {
                    element.child(
                        Button::new("connect-github-account")
                            .label(if self.github_connected {
                                "Reconnect Copilot"
                            } else {
                                "Sign in to Copilot"
                            })
                            .small()
                            .on_click(cx.listener(Self::toggle_github_login)),
                    )
                })
                .into_any_element(),
            SettingsControl::RepositoryAccess => div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(settings_status_pill(
                    if self.github_repository_connected {
                        "authorized"
                    } else {
                        "not authorized"
                    },
                    self.github_repository_connected,
                ))
                .when(self.login_enabled, |element| {
                    element.child(
                        Button::new("connect-github-repository")
                            .label(if self.github_repository_connected {
                                "Re-authorize repository"
                            } else {
                                "Authorize repository"
                            })
                            .small()
                            .on_click(cx.listener(Self::authorize_github_repository)),
                    )
                })
                .into_any_element(),
            SettingsControl::GitHubWrites => Switch::new("github-write-access-toggle")
                .checked(self.github_write_access)
                .disabled(!self.github_repository_connected)
                .accessibility_label("Allow GitHub writes and pull requests")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.toggle_github_write_access(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::WorkerScope => {
                // GitHub access, providers and the worker's own settings are
                // configured on one worker at a
                // time, so every connected worker is offered here and the one in
                // scope is marked, instead of only the default being reachable.
                let scoped = self
                    .providers_node_id
                    .clone()
                    .unwrap_or_else(|| self.default_backend_node_id.clone());
                let choices = self.settings_scope_choices();
                let node_name = self
                    .node_names
                    .get(&scoped)
                    .map_or("this worker", String::as_str);
                div()
                    .id("settings-providers-worker")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(format!("Configured on {node_name}")),
                    )
                    .when(choices.len() > 1, |element| {
                        element.child(div().flex().flex_wrap().gap_2().children(
                            choices.into_iter().map(|(id, node_id, name)| {
                                let selected = node_id == scoped;
                                Button::new(format!("settings-worker-{id}"))
                                    .label(name.clone())
                                    .accessibility_label(format!("Configure {name}"))
                                    .small()
                                    .when(selected, |button| button.primary())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.select_settings_node(node_id.clone(), cx)
                                    }))
                            }),
                        ))
                    })
                    .into_any_element()
            }
            SettingsControl::ProviderList => self.render_providers(cx),
            SettingsControl::WorkerList => self.render_settings_worker_list(cx),
            SettingsControl::FleetActions => self.render_settings_fleet_actions(cx),
            SettingsControl::FleetDevices => self.render_settings_fleet_devices(cx),
            SettingsControl::WorkerConnect => self.render_settings_worker_connect(cx),
            SettingsControl::WorkerSignIn => self.render_worker_sign_in_row(cx).into_any_element(),
            SettingsControl::AboutHeader => {
                let subtitle = about_backend_label(
                    self.demo_workspace,
                    self.browser_client,
                    self.backend_endpoint.as_deref(),
                );
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_4()
                    .child(
                        div()
                            .text_lg()
                            .text_color(theme::foreground())
                            .child("Loom"),
                    )
                    .child(
                        div()
                            .id("about-subtitle")
                            .test_support()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(subtitle),
                    )
                    .into_any_element()
            }
            SettingsControl::AboutVersion => about_value(
                "about-version",
                about_version_label(about_build_version(), about_git_revision()),
                theme::muted(),
            )
            .into_any_element(),
            SettingsControl::AboutPlatform => about_value(
                "about-platform",
                about_platform_label(
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    self.browser_client,
                ),
                theme::muted(),
            )
            .into_any_element(),
            SettingsControl::AboutProtocol => {
                let protocol =
                    about_protocol(CURRENT_PROTOCOL_VERSION, self.server_protocol_version);
                let color = if protocol.mismatch {
                    theme::warning()
                } else {
                    theme::muted()
                };
                about_value("about-protocol", protocol.text, color).into_any_element()
            }
            SettingsControl::AboutLink(index) => {
                let Some(link) = about_links().into_iter().nth(index) else {
                    return div().into_any_element();
                };
                let url = link.url();
                let label = link.label;
                Button::new(link.id)
                    .label("Open")
                    .ghost()
                    .small()
                    .accessibility_label(format!("Open {label}"))
                    .tooltip(format!("Open {label}"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Err(error) = open_external_url(&url) {
                            view.record_status(format!(
                                "Could not open {label} ({url}): {error}. The URL is shown above and can be copied."
                            ));
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }
}
