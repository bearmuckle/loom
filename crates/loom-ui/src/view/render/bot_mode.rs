//! Primary main surface for supervisor bot mode: away/live overview, open
//! proposals with inline Accept/Reject controls, policy quick settings, and the
//! live decision feed.

use loom_protocol::{
    SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorProposalRecord,
    format_preference_model_id,
};

use crate::view::supervisor::supervisor_action_summary;

use super::*;

impl LoomView {
    /// Renders the bot-mode main column: header bar plus the scrollable
    /// supervisor workspace (away overview, open proposals, policy quick
    /// settings, and decision feed).
    pub(super) fn render_bot_mode_main(
        &self,
        layout: ResponsiveLayout,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let connected = self.is_connected();
        let phone = layout.phone;
        let scope_label = match self.supervisor.scope_choice {
            SupervisorScopeChoice::Workspace => "Workspace",
            SupervisorScopeChoice::Project => "Project",
        };
        let status_label = if self.supervisor.stored {
            format!("Active (v{})", self.supervisor.version)
        } else {
            "Dormant".to_owned()
        };
        let header = div()
            .id("bot-mode-header")
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(rgb(0x14161a))
            .border_b_1()
            .border_color(rgb(0x30343f))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .gap_2()
                    .when(phone, |element| {
                        element.child(
                            Button::new("open-session-drawer")
                                .label("Supervisor")
                                .small()
                                .h(layout.control_size())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session_drawer_open = true;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Icon::new(AssetIconName::BotMessageSquare)
                            .size_4()
                            .text_color(rgb(0x93c5fd)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .id("bot-mode-header-title")
                                    .test_support()
                                    .role(Role::Heading)
                                    .aria_level(1)
                                    .aria_label("Supervisor bot")
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child("Supervisor bot"),
                            )
                            .when(!phone, |element| {
                                element.child(
                                    div().truncate().text_xs().text_color(rgb(0x8f98a6)).child(
                                        format!(
                                            "{scope_label} scope  ·  {status_label}  ·  {}",
                                            self.active_session.name
                                        ),
                                    ),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .when(self.supervisor.overview_since.is_some(), |element| {
                        element.child(
                            Button::new("bot-mode-show-all")
                                .label("Show all")
                                .ghost()
                                .small()
                                .accessibility_label("Show all supervisor decisions")
                                .disabled(!connected || self.supervisor.loading_decisions)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.refresh_supervisor_decisions_all(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("bot-mode-refresh")
                            .label(if self.supervisor.loading_decisions {
                                "Loading…"
                            } else {
                                "Refresh"
                            })
                            .ghost()
                            .small()
                            .accessibility_label("Refresh supervisor overview")
                            .disabled(!connected || self.supervisor.loading_decisions)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_supervisor_decisions_live(cx);
                            })),
                    )
                    .when(!phone, |element| {
                        element.child(
                            Button::new("bot-mode-open-settings")
                                .label("Full settings")
                                .ghost()
                                .small()
                                .accessibility_label("Open full supervisor settings")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.open_settings_section(SettingsSection::Supervisor, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("bot-mode-exit")
                            .label("Sessions")
                            .ghost()
                            .small()
                            .accessibility_label("Switch to session view")
                            .tooltip("Switch to session view")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.set_bot_mode(false, cx);
                            })),
                    ),
            );

        let body_column = div()
            .w_full()
            .max_w(px(920.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap_4()
            .when_some(self.supervisor.error.clone(), |element, error| {
                element.child(
                    div()
                        .id("bot-mode-error")
                        .test_support()
                        .w_full()
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(ERROR_CARD_SURFACE))
                        .border_1()
                        .border_color(rgb(ERROR_CARD_ACCENT))
                        .text_xs()
                        .text_color(rgb(ERROR_CARD_FOREGROUND))
                        .child(error),
                )
            })
            .child(self.render_bot_mode_away_overview(connected, cx))
            .child(self.render_bot_mode_proposals(connected, cx))
            .child(self.render_bot_mode_quick_settings(connected, phone, cx))
            .child(self.render_bot_mode_decisions())
            .child(self.render_supervisor_model_preferences_section(
                SupervisorSettingsSurface::BotMode,
                connected,
                cx,
            ))
            .child(self.render_supervisor_allowlists_section(
                SupervisorSettingsSurface::BotMode,
                connected,
                cx,
            ));

        let scroll_area = div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .w_full()
            .overflow_hidden()
            .child(
                div()
                    .id("bot-mode-view")
                    .test_support()
                    .role(Role::Region)
                    .aria_label("Supervisor bot view")
                    .size_full()
                    .p_4()
                    .when(!phone, |element| element.p_6().pr(px(28.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.bot_mode_scroll_handle)
                    .child(body_column),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&self.bot_mode_scroll_handle)
                        .id("bot-mode-scrollbar")
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout(),
                ),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(scroll_area)
            .into_any_element()
    }

    fn render_bot_mode_away_overview(
        &self,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let overview = self.supervisor.overview();
        let has_away_window =
            self.supervisor.overview_since.is_some() || self.supervisor.last_viewed_at.is_some();
        let heading = if has_away_window {
            "While you were away"
        } else {
            "Supervisor overview"
        };
        let subtitle = if self.supervisor.overview_since.is_some() {
            "Summary of what the supervisor handled since your last visit."
        } else if self.supervisor.last_viewed_at.is_some() {
            "Caught up with recorded supervisor activity for this workspace."
        } else {
            "Live overview of what the supervisor bot is handling for this workspace."
        };
        let badge_text = if self.supervisor.overview_since.is_some() {
            "Since last visit"
        } else if self.supervisor.last_viewed_at.is_some() {
            "Caught up"
        } else {
            "Live"
        };
        let summary_text = format!(
            "Approved: {} · Rejected: {} · Answered: {} · Hung notices: {} · Usage warnings: {} · Conflicts: {} · Open proposals: {}",
            overview.approved_count,
            overview.rejected_count,
            overview.answered_count,
            overview.hung_notices_count,
            overview.usage_warnings_count,
            overview.conflicts_count,
            overview.open_proposals_count,
        );

        let metrics = [
            ("Approved", overview.approved_count, rgb(0x34d399)),
            ("Rejected", overview.rejected_count, rgb(0xfca5a5)),
            ("Answered", overview.answered_count, rgb(0x93c5fd)),
            (
                "Open proposals",
                overview.open_proposals_count,
                rgb(0xfbbf24),
            ),
            ("Hung notices", overview.hung_notices_count, rgb(0xfcd34d)),
            (
                "Usage warnings",
                overview.usage_warnings_count,
                rgb(0xfbbf24),
            ),
            ("Conflicts", overview.conflicts_count, rgb(0xef4444)),
        ];

        div()
            .id("bot-mode-away-overview")
            .test_support()
            .role(Role::Region)
            .aria_label(heading)
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(if has_away_window {
                rgb(0x3b5d85)
            } else {
                rgb(0x293244)
            })
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("bot-mode-away-heading")
                                    .test_support()
                                    .role(Role::Heading)
                                    .aria_level(2)
                                    .aria_label(heading)
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child(heading),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(if has_away_window {
                                        rgb(0x202b3b)
                                    } else {
                                        rgb(0x20242c)
                                    })
                                    .text_xs()
                                    .text_color(if has_away_window {
                                        rgb(0x93c5fd)
                                    } else {
                                        rgb(0x94a3b8)
                                    })
                                    .child(badge_text),
                            ),
                    )
                    .when(self.supervisor.overview_since.is_some(), |element| {
                        element.child(
                            Button::new("bot-mode-away-show-all")
                                .label("Show all activity")
                                .ghost()
                                .small()
                                .accessibility_label("Show all supervisor activity")
                                .disabled(!connected || self.supervisor.loading_decisions)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.refresh_supervisor_decisions_all(cx);
                                })),
                        )
                    }),
            )
            .child(div().text_xs().text_color(rgb(0x94a3b8)).child(subtitle))
            .child(
                div()
                    .id("bot-mode-away-summary")
                    .test_support()
                    .role(Role::Label)
                    .aria_value(summary_text.clone())
                    .aria_label(summary_text.clone())
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(metrics.into_iter().map(|(label, count, accent)| {
                        div()
                            .min_w(px(108.))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x1b1d24))
                            .border_1()
                            .border_color(rgb(0x293244))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_xs().text_color(rgb(0x94a3b8)).child(label))
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if count > 0 { accent } else { rgb(0xe5e7eb) })
                                    .child(count.to_string()),
                            )
                    })),
            )
    }

    fn render_bot_mode_proposals(
        &self,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open_proposals = self.supervisor.open_proposals();
        let mut rows = Vec::with_capacity(open_proposals.len());
        for (idx, proposal) in open_proposals.iter().enumerate() {
            rows.push(self.render_bot_mode_proposal_row(idx, proposal, connected, cx));
        }

        div()
            .id("bot-mode-proposals")
            .test_support()
            .role(Role::Region)
            .aria_label("Open proposals")
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("bot-mode-proposals-heading")
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label("Open proposals")
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x94a3b8))
                    .child(format!("OPEN PROPOSALS ({})", open_proposals.len())),
            )
            .when(rows.is_empty(), |element| {
                element.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child("No pending proposals right now."),
                )
            })
            .children(rows)
    }

    fn render_bot_mode_proposal_row(
        &self,
        idx: usize,
        proposal: &SupervisorProposalRecord,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let proposal_id = proposal.id;
        let busy = self.supervisor.resolving_proposal.is_some();
        let summary = supervisor_action_summary(&proposal.action);
        let row_label = format!("{}: {summary}", proposal.action.tag());

        div()
            .id(("bot-mode-proposal-row", idx))
            .test_support()
            .role(Role::Group)
            .aria_label(row_label.clone())
            .w_full()
            .p_3()
            .rounded_md()
            .bg(rgb(0x1b1d24))
            .border_1()
            .border_color(rgb(0x30343f))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(0x202b3b))
                            .text_xs()
                            .text_color(rgb(0x93c5fd))
                            .child(proposal.action.tag()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_sm()
                            .text_color(rgb(0xf3f4f6))
                            .child(summary),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("bot-mode-proposal-accept", idx))
                            .label("Accept")
                            .primary()
                            .small()
                            .accessibility_label("Accept proposal")
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.resolve_supervisor_proposal(proposal_id, true, cx);
                            })),
                    )
                    .child(
                        Button::new(("bot-mode-proposal-reject", idx))
                            .label("Reject")
                            .ghost()
                            .small()
                            .accessibility_label("Reject proposal")
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.resolve_supervisor_proposal(proposal_id, false, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_bot_mode_quick_settings(
        &self,
        connected: bool,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let busy = self.supervisor.policy_busy();
        let policy = &self.supervisor.policy;
        let status_text = if self.supervisor.stored {
            format!("Active (v{})", self.supervisor.version)
        } else {
            "Dormant (no policy saved yet)".to_owned()
        };

        div()
            .id("bot-mode-quick-settings")
            .test_support()
            .role(Role::Region)
            .aria_label("Policy quick settings")
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("bot-mode-quick-settings-heading")
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label("Policy quick settings")
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x94a3b8))
                            .child("POLICY QUICK SETTINGS"),
                    )
                    .child(
                        Button::new("bot-mode-quick-settings-full")
                            .label("Full settings")
                            .ghost()
                            .small()
                            .accessibility_label("Open full supervisor settings")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.open_settings_section(SettingsSection::Supervisor, cx);
                            })),
                    ),
            )
            .child(
                settings_card()
                    .child(settings_row(
                        "Supervisor scope",
                        &status_text,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("bot-mode-scope-workspace")
                                    .label("Workspace")
                                    .small()
                                    .accessibility_label("Workspace supervisor scope")
                                    .disabled(busy)
                                    .when(
                                        self.supervisor.scope_choice
                                            == SupervisorScopeChoice::Workspace,
                                        Button::primary,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.select_supervisor_scope_choice(
                                            SupervisorScopeChoice::Workspace,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("bot-mode-scope-project")
                                    .label("Project")
                                    .small()
                                    .accessibility_label("Project supervisor scope")
                                    .disabled(busy)
                                    .when(
                                        self.supervisor.scope_choice
                                            == SupervisorScopeChoice::Project,
                                        Button::primary,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.select_supervisor_scope_choice(
                                            SupervisorScopeChoice::Project,
                                            cx,
                                        );
                                    })),
                            ),
                        true,
                        phone,
                    ))
                    .child(settings_row(
                        "AFK mode",
                        "Auto-approve allowlisted read-only calls and deny writes after timeout",
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(settings_stepper(
                                "bot-mode-deny-after-value",
                                Button::new("bot-mode-deny-after-decrease")
                                    .label("-")
                                    .small()
                                    .accessibility_label("Decrease AFK deny timeout")
                                    .disabled(!connected || busy || policy.afk.deny_after_secs <= 1)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_deny_after_secs(-30);
                                        cx.notify();
                                    })),
                                format!("{}s", policy.afk.deny_after_secs),
                                Button::new("bot-mode-deny-after-increase")
                                    .label("+")
                                    .small()
                                    .accessibility_label("Increase AFK deny timeout")
                                    .disabled(
                                        !connected || busy || policy.afk.deny_after_secs >= 3600,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_deny_after_secs(30);
                                        cx.notify();
                                    })),
                            ))
                            .child(
                                Switch::new("bot-mode-afk-toggle")
                                    .checked(policy.afk.enabled)
                                    .disabled(!connected || busy)
                                    .accessibility_label("AFK mode")
                                    .on_change({
                                        let view = cx.entity();
                                        move |_checked, _window, cx| {
                                            view.update(cx, |view, cx| {
                                                view.supervisor.toggle_afk();
                                                cx.notify();
                                            });
                                        }
                                    }),
                            ),
                        false,
                        phone,
                    ))
                    .child(settings_row(
                        "Hung-command watch",
                        "Emit an advisory notice when a running tool call crosses threshold",
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(settings_stepper(
                                "bot-mode-hung-threshold-value",
                                Button::new("bot-mode-hung-threshold-decrease")
                                    .label("-")
                                    .small()
                                    .accessibility_label("Decrease hung-command threshold")
                                    .disabled(
                                        !connected
                                            || busy
                                            || policy.hung_watch.threshold_secs <= 10,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_hung_threshold_secs(-30);
                                        cx.notify();
                                    })),
                                format!("{}s", policy.hung_watch.threshold_secs),
                                Button::new("bot-mode-hung-threshold-increase")
                                    .label("+")
                                    .small()
                                    .accessibility_label("Increase hung-command threshold")
                                    .disabled(
                                        !connected
                                            || busy
                                            || policy.hung_watch.threshold_secs >= 7200,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_hung_threshold_secs(30);
                                        cx.notify();
                                    })),
                            ))
                            .child(
                                Switch::new("bot-mode-hung-watch-toggle")
                                    .checked(policy.hung_watch.enabled)
                                    .disabled(!connected || busy)
                                    .accessibility_label("Hung-command watch")
                                    .on_change({
                                        let view = cx.entity();
                                        move |_checked, _window, cx| {
                                            view.update(cx, |view, cx| {
                                                view.supervisor.toggle_hung_watch();
                                                cx.notify();
                                            });
                                        }
                                    }),
                            ),
                        false,
                        phone,
                    ))
                    .child(settings_row(
                        "Usage guard",
                        "Warn when a provider usage window crosses the configured percent",
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(settings_stepper(
                                "bot-mode-usage-warn-value",
                                Button::new("bot-mode-usage-warn-decrease")
                                    .label("-")
                                    .small()
                                    .accessibility_label("Decrease usage warning threshold")
                                    .disabled(
                                        !connected || busy || policy.usage_guard.warn_at_pct <= 1,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_usage_warn_pct(-5);
                                        cx.notify();
                                    })),
                                format!("{}%", policy.usage_guard.warn_at_pct),
                                Button::new("bot-mode-usage-warn-increase")
                                    .label("+")
                                    .small()
                                    .accessibility_label("Increase usage warning threshold")
                                    .disabled(
                                        !connected || busy || policy.usage_guard.warn_at_pct >= 100,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.supervisor.adjust_usage_warn_pct(5);
                                        cx.notify();
                                    })),
                            ))
                            .child(
                                Switch::new("bot-mode-usage-guard-toggle")
                                    .checked(policy.usage_guard.enabled)
                                    .disabled(!connected || busy)
                                    .accessibility_label("Usage guard")
                                    .on_change({
                                        let view = cx.entity();
                                        move |_checked, _window, cx| {
                                            view.update(cx, |view, cx| {
                                                view.supervisor.toggle_usage_guard();
                                                cx.notify();
                                            });
                                        }
                                    }),
                            ),
                        false,
                        phone,
                    ))
                    .child(self.render_supervisor_carry_on_row(SupervisorSettingsSurface::BotMode)),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("bot-mode-policy-reload")
                            .label("Reload")
                            .ghost()
                            .small()
                            .accessibility_label("Reload supervisor policy")
                            .disabled(!connected || busy)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_supervisor_policy(cx);
                            })),
                    )
                    .child(
                        Button::new("bot-mode-policy-save")
                            .label(if self.supervisor.saving_policy {
                                "Saving…"
                            } else {
                                "Save policy"
                            })
                            .primary()
                            .small()
                            .accessibility_label("Save supervisor policy")
                            .disabled(!connected || busy)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.save_supervisor_policy_from(
                                    SupervisorSettingsSurface::BotMode,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    /// Renders the editable Carry-on message row inside either Settings ->
    /// Supervisor or bot-mode quick settings.
    pub(super) fn render_supervisor_carry_on_row(
        &self,
        surface: SupervisorSettingsSurface,
    ) -> impl IntoElement {
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let input_id = format!("{prefix}-carry-on-message-input");
        let input = self.supervisor_inputs(surface).carry_on_message.as_ref();
        div()
            .w_full()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xf3f4f6))
                            .child("Carry-on message"),
                    )
                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
                        "Message attached when AFK mode rejects a non-read-only approval after \
                         timeout",
                    )),
            )
            .when_some(input, |el, input| {
                el.child(focusable_input(
                    input,
                    KitInput::new(input)
                        .id(input_id)
                        .aria_label("Carry-on message")
                        .small(),
                ))
            })
    }

    /// Renders the Model preferences section (per-kind model mappings chosen
    /// from the worker's live model catalog, optional thinking level, and
    /// optional fallback model, merged on the server via SetModelPreference /
    /// UnsetModelPreference) for either Settings -> Supervisor or bot-mode.
    pub(super) fn render_supervisor_model_preferences_section(
        &self,
        surface: SupervisorSettingsSurface,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let busy = self.supervisor.policy_busy();
        let prefs = &self.supervisor.policy.model_preferences;
        let inputs = self.supervisor_inputs(surface);
        let kind_input = inputs.model_pref_kind.as_ref();
        let model_select = inputs.model_pref_model_select.as_ref();
        let fallback_select = inputs.model_pref_fallback_select.as_ref();
        let staged_fallbacks = inputs.model_pref_fallbacks.clone();
        let can_add_fallback = !busy
            && inputs.model_pref_selected_fallback.is_some()
            && staged_fallbacks.len() < loom_protocol::MAX_MODEL_PREFERENCE_FALLBACKS;
        let thinking_label = match inputs.model_pref_thinking {
            Some(level) => format!("Thinking: {level}"),
            None => "Thinking: none".to_owned(),
        };
        let has_live_models = !self.models.is_empty();

        let staged_fallbacks_summary = staged_fallbacks
            .iter()
            .map(|model| format_preference_model_id(model.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut staged_fallbacks_row = div()
            .id(format!("{prefix}-model-pref-fallback-list"))
            .test_support()
            .role(Role::Group)
            .aria_label("Staged fallback models")
            .aria_value(staged_fallbacks_summary)
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5();
        for (idx, fb_model) in staged_fallbacks.iter().enumerate() {
            let label = format_preference_model_id(fb_model.as_str());
            staged_fallbacks_row = staged_fallbacks_row.child(
                div()
                    .id(format!("{prefix}-model-pref-fallback-item-{idx}"))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(format!("Fallback {}: {label}", idx + 1))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(0x1e293b))
                    .border_1()
                    .border_color(rgb(0x334155))
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xcbd5e1))
                            .child(format!("{}. {label}", idx + 1)),
                    )
                    .child(
                        Button::new(format!("{prefix}-model-pref-fallback-remove-{idx}"))
                            .label("×")
                            .ghost()
                            .xsmall()
                            .accessibility_label(format!("Remove fallback {label}"))
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.remove_supervisor_model_pref_fallback(surface, idx, cx);
                            })),
                    ),
            );
        }

        let summary_value = prefs
            .iter()
            .map(|(kind, pref)| {
                let mut entry = format!("{kind}={}", format_preference_model_id(&pref.model));
                if let Some(level) = pref.thinking {
                    entry.push_str(&format!(" ({level})"));
                }
                entry
            })
            .collect::<Vec<_>>()
            .join(", ");

        let mut rows = div()
            .id(format!("{prefix}-model-prefs-list"))
            .test_support()
            .role(Role::Group)
            .aria_label("Configured model preferences")
            .aria_value(summary_value)
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5();

        if prefs.is_empty() {
            rows = rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("None configured. Add a free-text kind (e.g. plan, build, review, cheap, or default) below."),
            );
        } else {
            for (idx, (kind, pref)) in prefs.iter().enumerate() {
                let remove_kind = kind.clone();
                let item_id = format!("{prefix}-model-pref-item-{idx}");
                let remove_id = format!("{prefix}-model-pref-remove-{idx}");
                let model_display = format_preference_model_id(&pref.model);
                let fallbacks_display = pref
                    .fallbacks
                    .iter()
                    .map(|fb| format_preference_model_id(fb))
                    .collect::<Vec<_>>()
                    .join(", ");
                let aria = format!("{kind}: {model_display}");
                rows = rows.child(
                    div()
                        .id(item_id)
                        .test_support()
                        .role(Role::Group)
                        .aria_label(aria)
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(rgb(0x1f2937))
                        .border_1()
                        .border_color(rgb(0x374151))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(0x202b3b))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0x93c5fd))
                                        .child(kind.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xf3f4f6))
                                        .child(model_display),
                                )
                                .when_some(pref.thinking, |el, level| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(rgb(0x1e293b))
                                            .text_xs()
                                            .text_color(rgb(0xcbd5e1))
                                            .child(format!("thinking: {level}")),
                                    )
                                })
                                .when(!fallbacks_display.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x94a3b8))
                                            .child(format!("fallback: {fallbacks_display}")),
                                    )
                                }),
                        )
                        .child(
                            Button::new(remove_id)
                                .label("Remove")
                                .ghost()
                                .xsmall()
                                .accessibility_label(format!("Remove model preference {kind}"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_supervisor_model_preference(
                                        remove_kind.clone(),
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        }

        div()
            .id(format!("{prefix}-model-prefs"))
            .test_support()
            .role(Role::Region)
            .aria_label("Model preferences")
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .id(format!("{prefix}-model-prefs-heading"))
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(3)
                            .aria_label("Model preferences")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .child("Model preferences"),
                    )
                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
                        "Map free-text task kinds (e.g. plan, build, review, cheap, or default) \
                         to models from the worker's live catalog. Merges directly on the server \
                         and never overrides an explicitly chosen model.",
                    )),
            )
            .when_some(self.supervisor.model_pref_error.clone(), |el, error| {
                el.child(
                    div()
                        .id(format!("{prefix}-model-prefs-error"))
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(ERROR_CARD_SURFACE))
                        .border_1()
                        .border_color(rgb(ERROR_CARD_ACCENT))
                        .text_xs()
                        .text_color(rgb(ERROR_CARD_FOREGROUND))
                        .child(error),
                )
            })
            .child(rows)
            .child(
                div()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(0x293244))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when_some(kind_input, |el, input| {
                                el.child(
                                    focusable_input(
                                        input,
                                        KitInput::new(input)
                                            .id(format!("{prefix}-model-pref-kind-input"))
                                            .aria_label("Model preference kind")
                                            .small(),
                                    )
                                    .flex_1()
                                    .min_w(px(140.)),
                                )
                            })
                            .when_some(model_select, |el, state| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(180.))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                view.refresh_models_on_demand(cx);
                                            }),
                                        )
                                        .child(
                                            Select::new(state)
                                                .id(format!("{prefix}-model-pref-model-select"))
                                                .w_full()
                                                .menu_width(px(300.))
                                                .small()
                                                .disabled(busy)
                                                .accessibility_label("Preferred model")
                                                .placeholder(if has_live_models {
                                                    "Select preferred model…"
                                                } else {
                                                    "No live models available"
                                                })
                                                .search_placeholder("Search models"),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(
                                        Button::new(format!("{prefix}-model-pref-thinking"))
                                            .label(thinking_label)
                                            .ghost()
                                            .small()
                                            .accessibility_label(
                                                "Cycle model preference thinking level",
                                            )
                                            .disabled(busy)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.cycle_supervisor_model_pref_thinking(
                                                    surface, cx,
                                                );
                                            })),
                                    )
                                    .when_some(fallback_select, |el, state| {
                                        el.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(160.))
                                                .max_w(px(260.))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|view, _, _, cx| {
                                                        view.refresh_models_on_demand(cx);
                                                    }),
                                                )
                                                .child(
                                                    Select::new(state)
                                                        .id(format!(
                                                            "{prefix}-model-pref-fallback-select"
                                                        ))
                                                        .w_full()
                                                        .menu_width(px(280.))
                                                        .small()
                                                        .disabled(busy)
                                                        .accessibility_label(
                                                            "Optional fallback model",
                                                        )
                                                        .placeholder("Add fallback…")
                                                        .search_placeholder("Search fallback"),
                                                ),
                                        )
                                    })
                                    .child(
                                        Button::new(format!("{prefix}-model-pref-fallback-add"))
                                            .label(format!(
                                                "+ Fallback ({}/{})",
                                                staged_fallbacks.len(),
                                                loom_protocol::MAX_MODEL_PREFERENCE_FALLBACKS
                                            ))
                                            .ghost()
                                            .small()
                                            .accessibility_label("Add fallback model")
                                            .disabled(!can_add_fallback)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.add_supervisor_model_pref_fallback(
                                                    surface, cx,
                                                );
                                            })),
                                    ),
                            )
                            .child(
                                Button::new(format!("{prefix}-model-pref-add"))
                                    .label("Save kind")
                                    .primary()
                                    .small()
                                    .accessibility_label("Save model preference")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.save_supervisor_model_preference(surface, cx);
                                    })),
                            ),
                    )
                    .when(!staged_fallbacks.is_empty(), |el| {
                        el.child(staged_fallbacks_row)
                    }),
            )
    }

    /// Renders the Allowlists section (read-only built-in and never-allowed
    /// catalogs plus server-merged extra read-only tools and extra safe-shell
    /// programs) for either Settings -> Supervisor or bot-mode quick settings.
    pub(super) fn render_supervisor_allowlists_section(
        &self,
        surface: SupervisorSettingsSurface,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let busy = self.supervisor.policy_busy();
        let catalog = &self.supervisor.catalog;
        let extra_tools = &self.supervisor.policy.afk.extra_read_only_tools;
        let extra_commands = &self.supervisor.policy.afk.extra_read_only_commands;
        let tool_input = self.supervisor_inputs(surface).extra_tool.as_ref();
        let cmd_input = self.supervisor_inputs(surface).extra_command.as_ref();

        let render_readonly_catalog_group =
            |id: String, title: &'static str, items: &[String], tone_danger: bool| {
                let joined = items.join(", ");
                let (box_bg, box_border, box_text) = if tone_danger {
                    (rgb(0x2a181c), rgb(0x5b2330), rgb(0xfca5a5))
                } else {
                    (rgb(0x1f2533), rgb(0x303a4f), rgb(0xcbd5e1))
                };
                div()
                    .id(id)
                    .test_support()
                    .role(Role::Group)
                    .aria_label(title)
                    .aria_value(joined.clone())
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if tone_danger {
                                rgb(0xfca5a5)
                            } else {
                                rgb(0x94a3b8)
                            })
                            .child(format!("{title} ({})", items.len())),
                    )
                    .child(
                        div()
                            .w_full()
                            .px_2()
                            .py_1p5()
                            .rounded_sm()
                            .bg(box_bg)
                            .border_1()
                            .border_color(box_border)
                            .text_xs()
                            .text_color(box_text)
                            .child(joined),
                    )
            };

        let mut extra_tool_chips = div().w_full().flex().flex_wrap().gap_1p5();
        if extra_tools.is_empty() {
            extra_tool_chips = extra_tool_chips.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("None configured."),
            );
        } else {
            for (idx, tool) in extra_tools.iter().enumerate() {
                let remove_name = tool.clone();
                let item_id = format!("{prefix}-extra-tool-item-{idx}");
                let remove_id = format!("{prefix}-extra-tool-remove-{idx}");
                extra_tool_chips = extra_tool_chips.child(
                    div()
                        .id(item_id)
                        .test_support()
                        .role(Role::Group)
                        .aria_label(tool.clone())
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(0x1f2937))
                        .border_1()
                        .border_color(rgb(0x374151))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xf3f4f6))
                                .child(tool.clone()),
                        )
                        .child(
                            Button::new(remove_id)
                                .label("Remove")
                                .ghost()
                                .xsmall()
                                .accessibility_label(format!("Remove extra tool {tool}"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_supervisor_extra_tool(remove_name.clone(), cx);
                                })),
                        ),
                );
            }
        }

        let mut extra_command_chips = div().w_full().flex().flex_wrap().gap_1p5();
        if extra_commands.is_empty() {
            extra_command_chips = extra_command_chips.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("None configured."),
            );
        } else {
            for (idx, command) in extra_commands.iter().enumerate() {
                let remove_name = command.clone();
                let item_id = format!("{prefix}-extra-command-item-{idx}");
                let remove_id = format!("{prefix}-extra-command-remove-{idx}");
                extra_command_chips = extra_command_chips.child(
                    div()
                        .id(item_id)
                        .test_support()
                        .role(Role::Group)
                        .aria_label(command.clone())
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(rgb(0x1f2937))
                        .border_1()
                        .border_color(rgb(0x374151))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xf3f4f6))
                                .child(command.clone()),
                        )
                        .child(
                            Button::new(remove_id)
                                .label("Remove")
                                .ghost()
                                .xsmall()
                                .accessibility_label(format!("Remove extra command {command}"))
                                .disabled(!connected || busy)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_supervisor_extra_command(remove_name.clone(), cx);
                                })),
                        ),
                );
            }
        }

        div()
            .id(format!("{prefix}-allowlists"))
            .test_support()
            .role(Role::Region)
            .aria_label("Allowlists")
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .id(format!("{prefix}-allowlists-heading"))
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(3)
                            .aria_label("Allowlists")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .child("Allowlists"),
                    )
                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
                        "Extra tools and safe-shell programs merge directly on the server. Extra \
                         programs only allow safe operands plus -h/--help/--version/-V and never \
                         widen built-in commands such as git.",
                    )),
            )
            .when_some(self.supervisor.allowlist_error.clone(), |el, error| {
                el.child(
                    div()
                        .id(format!("{prefix}-allowlists-error"))
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(ERROR_CARD_SURFACE))
                        .border_1()
                        .border_color(rgb(ERROR_CARD_ACCENT))
                        .text_xs()
                        .text_color(rgb(ERROR_CARD_FOREGROUND))
                        .child(error),
                )
            })
            .child(
                div()
                    .id(format!("{prefix}-extra-tools"))
                    .test_support()
                    .role(Role::Group)
                    .aria_label("Extra read-only tools")
                    .aria_value(extra_tools.join(", "))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .child("Extra read-only tools"),
                    )
                    .child(extra_tool_chips)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(tool_input, |el, input| {
                                el.child(
                                    focusable_input(
                                        input,
                                        KitInput::new(input)
                                            .id(format!("{prefix}-extra-tool-input"))
                                            .aria_label("Extra read-only tools")
                                            .small(),
                                    )
                                    .flex_1()
                                    .min_w(px(140.)),
                                )
                            })
                            .child(
                                Button::new(format!("{prefix}-extra-tool-add"))
                                    .label("Add")
                                    .small()
                                    .accessibility_label("Add extra read-only tool")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.add_supervisor_extra_tool(surface, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id(format!("{prefix}-extra-commands"))
                    .test_support()
                    .role(Role::Group)
                    .aria_label("Extra safe-shell programs")
                    .aria_value(extra_commands.join(", "))
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(0x293244))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .child("Extra safe-shell programs"),
                    )
                    .child(extra_command_chips)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(cmd_input, |el, input| {
                                el.child(
                                    focusable_input(
                                        input,
                                        KitInput::new(input)
                                            .id(format!("{prefix}-extra-command-input"))
                                            .aria_label("Extra safe-shell programs")
                                            .small(),
                                    )
                                    .flex_1()
                                    .min_w(px(140.)),
                                )
                            })
                            .child(
                                Button::new(format!("{prefix}-extra-command-add"))
                                    .label("Add")
                                    .small()
                                    .accessibility_label("Add extra safe-shell program")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.add_supervisor_extra_command(surface, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(0x293244))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(render_readonly_catalog_group(
                        format!("{prefix}-builtin-tools"),
                        "Built-in read-only tools",
                        &catalog.builtin_read_only_tools,
                        false,
                    ))
                    .child(render_readonly_catalog_group(
                        format!("{prefix}-builtin-commands"),
                        "Built-in safe-shell programs",
                        &catalog.builtin_read_only_commands,
                        false,
                    ))
                    .child(render_readonly_catalog_group(
                        format!("{prefix}-forbidden-tools"),
                        "Never allowed tools",
                        &catalog.forbidden_tools,
                        true,
                    ))
                    .child(render_readonly_catalog_group(
                        format!("{prefix}-forbidden-commands"),
                        "Never allowed commands",
                        &catalog.forbidden_commands,
                        true,
                    )),
            )
    }

    fn render_bot_mode_decisions(&self) -> impl IntoElement {
        div()
            .id("bot-mode-decisions")
            .test_support()
            .role(Role::Region)
            .aria_label("Supervisor decision feed")
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("bot-mode-decisions-heading")
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label("Decision feed")
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x94a3b8))
                    .child(format!(
                        "DECISION FEED ({})",
                        self.supervisor.decisions.len()
                    )),
            )
            .when(self.supervisor.decisions.is_empty(), |element| {
                element.child(div().text_xs().text_color(rgb(0x64748b)).child(
                    "No supervisor decisions recorded yet. Enable a policy above and save to \
                     activate.",
                ))
            })
            .children(
                self.supervisor
                    .decisions
                    .iter()
                    .rev()
                    .take(50)
                    .enumerate()
                    .map(|(idx, decision)| render_bot_mode_decision_row(idx, decision)),
            )
    }
}

fn render_bot_mode_decision_row(
    idx: usize,
    decision: &SupervisorDecisionRecord,
) -> impl IntoElement {
    let outcome_label = match decision.outcome {
        SupervisorDecisionOutcome::Applied => "applied",
        SupervisorDecisionOutcome::Conflict => "conflict",
        SupervisorDecisionOutcome::Recorded => "recorded",
    };
    let summary = supervisor_action_summary(&decision.action);
    div()
        .id(("bot-mode-decision-row", idx))
        .test_support()
        .role(Role::Group)
        .aria_label(format!(
            "{} ({outcome_label}): {summary}",
            decision.action.tag()
        ))
        .w_full()
        .p_2p5()
        .rounded_md()
        .bg(rgb(0x1b1d24))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x93c5fd))
                        .child(decision.action.tag()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x94a3b8))
                        .child(outcome_label),
                ),
        )
        .child(div().text_sm().text_color(rgb(0xe5e7eb)).child(summary))
}
