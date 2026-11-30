//! Primary main surface for supervisor bot mode: away/live overview, open
//! proposals with inline Accept/Reject controls, policy quick settings, and the
//! live decision feed.

use loom_protocol::{
    FieldProvenance, QuestionStrategy, SupervisorDecisionOutcome, SupervisorDecisionRecord,
    SupervisorPolicyField, SupervisorProposalRecord, format_preference_model_id,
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
            ))
            .child(self.render_supervisor_instructions_and_presets_section(
                SupervisorSettingsSurface::BotMode,
                connected,
                phone,
                cx,
            ))
            .child(self.render_bot_mode_composer(connected, phone, cx));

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
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(self.render_supervisor_scope_preset_pill(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                cx,
                            ))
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
                            .gap_2()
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
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "deny-after",
                                SupervisorPolicyField::AfkDenyAfterSecs,
                                cx,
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
                            )
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "afk-enabled",
                                SupervisorPolicyField::AfkEnabled,
                                cx,
                            )),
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
                            .gap_2()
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
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "hung-threshold",
                                SupervisorPolicyField::HungWatchThresholdSecs,
                                cx,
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
                            )
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "hung-watch",
                                SupervisorPolicyField::HungWatchEnabled,
                                cx,
                            )),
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
                            .gap_2()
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
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "usage-warn",
                                SupervisorPolicyField::UsageGuardWarnAtPct,
                                cx,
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
                            )
                            .children(self.render_supervisor_provenance_controls(
                                SupervisorSettingsSurface::BotMode,
                                connected,
                                "usage-guard",
                                SupervisorPolicyField::UsageGuardEnabled,
                                cx,
                            )),
                        false,
                        phone,
                    ))
                    .child(self.render_supervisor_carry_on_row(
                        SupervisorSettingsSurface::BotMode,
                        connected,
                        cx,
                    )),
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
        connected: bool,
        cx: &mut Context<Self>,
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
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0xf3f4f6))
                                    .child("Carry-on message"),
                            )
                            .children(self.render_supervisor_provenance_controls(
                                surface,
                                connected,
                                "carry-on-message",
                                SupervisorPolicyField::AfkCarryOnMessage,
                                cx,
                            )),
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

        let linked = self.supervisor.applied_preset_id.is_some();
        let applied_preset = self.supervisor.applied_preset_id.and_then(|id| {
            self.supervisor
                .presets
                .iter()
                .find(|preset| preset.id == id)
        });
        let mut visible_kinds: std::collections::BTreeSet<&str> =
            prefs.keys().map(String::as_str).collect();
        if linked {
            for (kind, prov) in &self.supervisor.provenance.model_preferences {
                if *prov == FieldProvenance::Override && !prefs.contains_key(kind) {
                    visible_kinds.insert(kind.as_str());
                }
            }
        }

        let summary_value = visible_kinds
            .iter()
            .map(|kind| {
                if let Some(pref) = prefs.get(*kind) {
                    let mut entry = format!("{kind}={}", format_preference_model_id(&pref.model));
                    if let Some(level) = pref.thinking {
                        entry.push_str(&format!(" ({level})"));
                    }
                    entry
                } else {
                    format!("{kind}=(removed)")
                }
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

        if visible_kinds.is_empty() {
            rows = rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("None configured. Add a free-text kind (e.g. plan, build, review, cheap, or default) below."),
            );
        } else {
            for (idx, kind) in visible_kinds.iter().enumerate() {
                let kind_owned = (*kind).to_owned();
                let item_id = format!("{prefix}-model-pref-item-{idx}");
                if let Some(pref) = prefs.get(*kind) {
                    let remove_kind = kind_owned.clone();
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
                                            .child(kind_owned.clone()),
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
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .children(self.render_supervisor_provenance_controls(
                                        surface,
                                        connected,
                                        &format!("model-pref-{idx}"),
                                        SupervisorPolicyField::ModelPreference(Some(
                                            kind_owned.clone(),
                                        )),
                                        cx,
                                    ))
                                    .child(
                                        Button::new(remove_id)
                                            .label("Remove")
                                            .ghost()
                                            .xsmall()
                                            .accessibility_label(format!(
                                                "Remove model preference {kind}"
                                            ))
                                            .disabled(!connected || busy)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.remove_supervisor_model_preference(
                                                    remove_kind.clone(),
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                } else {
                    let preset_note = applied_preset
                        .and_then(|preset| preset.bundle.model_preferences.get(*kind))
                        .map(|preset_pref| {
                            format!(
                                "Removed (preset: {})",
                                format_preference_model_id(&preset_pref.model)
                            )
                        })
                        .unwrap_or_else(|| "Removed from preset".to_owned());
                    let aria = format!("{kind}: {preset_note}");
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
                            .bg(rgb(0x1f232c))
                            .border_1()
                            .border_color(rgb(0x5b4a1f))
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
                                            .bg(rgb(0x2a2313))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xfcd34d))
                                            .child(kind_owned.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x94a3b8))
                                            .child(preset_note),
                                    ),
                            )
                            .child(div().flex().flex_wrap().items_center().gap_1().children(
                                self.render_supervisor_provenance_controls(
                                    surface,
                                    connected,
                                    &format!("model-pref-{idx}"),
                                    SupervisorPolicyField::ModelPreference(Some(kind_owned)),
                                    cx,
                                ),
                            )),
                    );
                }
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
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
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
                            .children(self.render_supervisor_provenance_controls(
                                surface,
                                connected,
                                "model-prefs",
                                SupervisorPolicyField::ModelPreference(None),
                                cx,
                            )),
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
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child("Extra read-only tools"),
                            )
                            .children(self.render_supervisor_provenance_controls(
                                surface,
                                connected,
                                "extra-tools",
                                SupervisorPolicyField::AfkExtraReadOnlyTools,
                                cx,
                            )),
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
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child("Extra safe-shell programs"),
                            )
                            .children(self.render_supervisor_provenance_controls(
                                surface,
                                connected,
                                "extra-commands",
                                SupervisorPolicyField::AfkExtraReadOnlyCommands,
                                cx,
                            )),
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

    pub(super) fn render_supervisor_scope_preset_pill(
        &self,
        surface: SupervisorSettingsSurface,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let preset_id = self.supervisor.applied_preset_id?;
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let preset_name = self
            .supervisor
            .applied_preset_name
            .as_deref()
            .unwrap_or("Preset");
        let preset_version = self.supervisor.applied_preset_version.unwrap_or(1);
        let pill_text = format!("Preset: {preset_name} v{preset_version}");
        let busy = self.supervisor.policy_busy();

        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id(format!("{prefix}-applied-preset-pill"))
                        .test_support()
                        .role(Role::Label)
                        .aria_label(format!("Applied preset {preset_id}"))
                        .aria_value(pill_text.clone())
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x202b3b))
                        .text_xs()
                        .text_color(rgb(0x93c5fd))
                        .child(pill_text),
                )
                .child(
                    Button::new(format!("{prefix}-preset-detach"))
                        .label("Detach")
                        .ghost()
                        .xsmall()
                        .accessibility_label("Detach applied preset")
                        .disabled(!connected || busy)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.detach_supervisor_preset(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_supervisor_provenance_controls(
        &self,
        surface: SupervisorSettingsSurface,
        connected: bool,
        slug: &str,
        field: SupervisorPolicyField,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        self.supervisor.applied_preset_id?;
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let prov = self.supervisor.field_provenance(&field);
        let (label, bg, fg) = match prov {
            FieldProvenance::Preset => ("Preset", 0x202b3b, 0x93c5fd),
            FieldProvenance::Override => ("Override", 0x2a2313, 0xfcd34d),
            FieldProvenance::Local => return None,
        };
        let busy = self.supervisor.policy_busy();
        let mut group = div().flex().items_center().gap_1().child(
            div()
                .id(format!("{prefix}-provenance-{slug}"))
                .test_support()
                .role(Role::Label)
                .aria_label(label)
                .aria_value(label)
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(bg))
                .text_xs()
                .text_color(rgb(fg))
                .child(label),
        );
        if prov == FieldProvenance::Override {
            group = group.child(
                Button::new(format!("{prefix}-reset-{slug}"))
                    .label("Reset")
                    .ghost()
                    .xsmall()
                    .accessibility_label(format!("Reset {slug} override to preset"))
                    .disabled(!connected || busy)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.clear_supervisor_override(field.clone(), cx);
                    })),
            );
        }
        Some(group.into_any_element())
    }

    pub(super) fn render_supervisor_instructions_and_presets_section(
        &self,
        surface: SupervisorSettingsSurface,
        connected: bool,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prefix = match surface {
            SupervisorSettingsSurface::Settings => "supervisor",
            SupervisorSettingsSurface::BotMode => "bot-mode",
        };
        let busy = self.supervisor.policy_busy();
        let inputs = self.supervisor_inputs(surface);
        let instr_input = inputs.instructions.as_ref();

        let instructions_card = div()
            .id(format!("{prefix}-instructions-section"))
            .test_support()
            .role(Role::Region)
            .aria_label("Behavior instructions")
            .w_full()
            .p_3()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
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
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child("Behavior instructions"),
                            )
                            .children(self.render_supervisor_provenance_controls(
                                surface,
                                connected,
                                "instructions",
                                SupervisorPolicyField::Instructions,
                                cx,
                            )),
                    )
                    .child(
                        Button::new(format!("{prefix}-instructions-save"))
                            .label("Save instructions")
                            .ghost()
                            .xsmall()
                            .accessibility_label("Save supervisor behavior instructions")
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.save_supervisor_policy_from(surface, cx);
                            })),
                    ),
            )
            .when_some(instr_input, |el, input| {
                el.child(
                    div()
                        .id(format!("{prefix}-instructions-input"))
                        .test_support()
                        .w_full()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x293244))
                        .bg(rgb(0x11151d))
                        .p_1p5()
                        .child(
                            Textarea::new(input)
                                .aria_label("Behavior instructions")
                                .h(px(56.)),
                        ),
                )
            });

        let mut preset_rows = div().w_full().flex().flex_col().gap_1p5();
        if self.supervisor.presets.is_empty() {
            preset_rows = preset_rows.child(div().text_xs().text_color(rgb(0x64748b)).child(
                if self.supervisor.loading_presets {
                    "Loading global presets…"
                } else {
                    "No supervisor presets loaded yet."
                },
            ));
        } else {
            for (idx, preset) in self.supervisor.presets.iter().enumerate() {
                let preset_id = preset.id;
                let preset_for_edit = preset.clone();
                let is_applied = self.supervisor.applied_preset_id == Some(preset.id);
                let row = div()
                    .id(format!("{prefix}-preset-row-{idx}"))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(preset.name.clone())
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgb(0x1b1d24))
                    .border_1()
                    .border_color(if is_applied {
                        rgb(0x3b82f6)
                    } else {
                        rgb(0x30343f)
                    })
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
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf3f4f6))
                                    .child(preset.name.clone()),
                            )
                            .when(preset.builtin, |el| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(0x20242c))
                                        .text_xs()
                                        .text_color(rgb(0x94a3b8))
                                        .child("Built-in"),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x8f98a6))
                                    .child(format!("v{}", preset.version)),
                            )
                            .when(is_applied, |el| {
                                el.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(0x202b3b))
                                        .text_xs()
                                        .text_color(rgb(0x93c5fd))
                                        .child("Applied"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(format!("{prefix}-preset-apply-{idx}"))
                                    .label(if is_applied { "Re-apply" } else { "Apply" })
                                    .ghost()
                                    .xsmall()
                                    .accessibility_label(format!("Apply preset {}", preset.name))
                                    .disabled(!connected || busy)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.apply_supervisor_preset(preset_id, cx);
                                    })),
                            )
                            .child(
                                Button::new(format!("{prefix}-preset-edit-{idx}"))
                                    .label("Edit")
                                    .ghost()
                                    .xsmall()
                                    .accessibility_label(format!("Edit preset {}", preset.name))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.open_edit_preset_editor(preset_for_edit.clone(), cx);
                                    })),
                            )
                            .when(!preset.builtin, |el| {
                                el.child(
                                    Button::new(format!("{prefix}-preset-delete-{idx}"))
                                        .label("Delete")
                                        .ghost()
                                        .xsmall()
                                        .accessibility_label(format!(
                                            "Delete preset {}",
                                            preset.name
                                        ))
                                        .disabled(!connected || busy || is_applied)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.delete_supervisor_preset(preset_id, cx);
                                        })),
                                )
                            }),
                    );
                preset_rows = preset_rows.child(row);
            }
        }

        let editor_card = self.supervisor.preset_editor.as_ref().map(|draft| {
            let strategy_label = match draft.bundle.afk.question_strategy {
                QuestionStrategy::Escalate => "Strategy: Escalate",
                QuestionStrategy::Simplest => "Strategy: Simplest",
            };
            let thinking_label = match inputs.preset_model_thinking {
                Some(level) => format!("Thinking: {level}"),
                None => "Thinking: none".to_owned(),
            };
            let title = if draft.preset_id.is_some() {
                if draft.builtin {
                    "Edit built-in preset".to_owned()
                } else {
                    format!("Edit preset (v{})", draft.expected_version)
                }
            } else {
                "New global preset".to_owned()
            };

            let mut editor_tools = div().w_full().flex().flex_wrap().gap_1();
            for (i, tool) in draft.bundle.afk.extra_read_only_tools.iter().enumerate() {
                let tool_name = tool.clone();
                editor_tools = editor_tools.child(
                    Button::new(format!("{prefix}-preset-editor-tool-rm-{i}"))
                        .label(format!("{tool_name} ×"))
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.remove_preset_editor_extra_tool(&tool_name, cx);
                        })),
                );
            }

            let mut editor_cmds = div().w_full().flex().flex_wrap().gap_1();
            for (i, cmd) in draft.bundle.afk.extra_read_only_commands.iter().enumerate() {
                let cmd_name = cmd.clone();
                editor_cmds = editor_cmds.child(
                    Button::new(format!("{prefix}-preset-editor-cmd-rm-{i}"))
                        .label(format!("{cmd_name} ×"))
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.remove_preset_editor_extra_command(&cmd_name, cx);
                        })),
                );
            }

            let mut editor_models = div().w_full().flex().flex_wrap().gap_1();
            for (i, (kind, pref)) in draft.bundle.model_preferences.iter().enumerate() {
                let rm_kind = kind.clone();
                let mut label = format!("{kind}={}", format_preference_model_id(&pref.model));
                if let Some(level) = pref.thinking {
                    label.push_str(&format!(" ({level})"));
                }
                if !pref.fallbacks.is_empty() {
                    let fbs = pref
                        .fallbacks
                        .iter()
                        .map(|fb| format_preference_model_id(fb))
                        .collect::<Vec<_>>()
                        .join(", ");
                    label.push_str(&format!(" [fallback: {fbs}]"));
                }
                label.push_str(" ×");
                editor_models = editor_models.child(
                    Button::new(format!("{prefix}-preset-editor-model-rm-{i}"))
                        .label(label)
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.remove_preset_editor_model_pref(&rm_kind, cx);
                        })),
                );
            }

            let preset_staged_fallbacks = inputs.preset_model_fallbacks.clone();
            let can_add_preset_fallback = !busy
                && inputs.preset_model_selected_fallback.is_some()
                && preset_staged_fallbacks.len() < loom_protocol::MAX_MODEL_PREFERENCE_FALLBACKS;
            let preset_staged_fallbacks_summary = preset_staged_fallbacks
                .iter()
                .map(|model| format_preference_model_id(model.as_str()))
                .collect::<Vec<_>>()
                .join(", ");
            let mut preset_staged_fallbacks_row = div()
                .id(format!("{prefix}-preset-editor-model-fallback-list"))
                .test_support()
                .role(Role::Group)
                .aria_label("Staged preset fallback models")
                .aria_value(preset_staged_fallbacks_summary)
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1();
            for (idx, fb_model) in preset_staged_fallbacks.iter().enumerate() {
                let label = format_preference_model_id(fb_model.as_str());
                preset_staged_fallbacks_row = preset_staged_fallbacks_row.child(
                    div()
                        .id(format!("{prefix}-preset-editor-model-fallback-item-{idx}"))
                        .test_support()
                        .role(Role::Group)
                        .aria_label(format!("Preset fallback {}: {label}", idx + 1))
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
                            Button::new(format!(
                                "{prefix}-preset-editor-model-fallback-remove-{idx}"
                            ))
                            .label("×")
                            .ghost()
                            .xsmall()
                            .accessibility_label(format!("Remove preset fallback {label}"))
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.remove_preset_editor_model_pref_fallback(surface, idx, cx);
                                },
                            )),
                        ),
                );
            }

            div()
                .id(format!("{prefix}-preset-editor"))
                .test_support()
                .role(Role::Group)
                .aria_label("Preset editor")
                .w_full()
                .p_3()
                .rounded_md()
                .bg(rgb(0x11151d))
                .border_1()
                .border_color(rgb(0x334155))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xf3f4f6))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new(format!("{prefix}-preset-editor-cancel"))
                                        .label("Cancel")
                                        .ghost()
                                        .xsmall()
                                        .disabled(busy)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_preset_editor(cx);
                                        })),
                                )
                                .child(
                                    Button::new(format!("{prefix}-preset-editor-save"))
                                        .label(if self.supervisor.saving_preset {
                                            "Saving…"
                                        } else {
                                            "Save preset"
                                        })
                                        .primary()
                                        .xsmall()
                                        .disabled(!connected || busy)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.save_preset_editor(surface, cx);
                                        })),
                                ),
                        ),
                )
                .when_some(inputs.preset_name.as_ref(), |el, input| {
                    el.child(focusable_input(
                        input,
                        KitInput::new(input)
                            .id(format!("{prefix}-preset-editor-name"))
                            .aria_label("Preset name")
                            .small(),
                    ))
                })
                .when_some(inputs.preset_instructions.as_ref(), |el, input| {
                    el.child(
                        div()
                            .id(format!("{prefix}-preset-editor-instructions"))
                            .test_support()
                            .w_full()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(0x293244))
                            .bg(rgb(0x171c25))
                            .p_1p5()
                            .child(
                                Textarea::new(input)
                                    .aria_label("Preset behavior instructions")
                                    .h(px(64.)),
                            ),
                    )
                })
                .when_some(inputs.preset_carry_on.as_ref(), |el, input| {
                    el.child(focusable_input(
                        input,
                        KitInput::new(input)
                            .id(format!("{prefix}-preset-editor-carry-on"))
                            .aria_label("Preset carry-on message")
                            .small(),
                    ))
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new(format!("{prefix}-preset-editor-afk"))
                                .label(format!("AFK: {}", draft.bundle.afk.enabled))
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_preset_editor_afk(cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-ro"))
                                .label(format!(
                                    "RO approve: {}",
                                    draft.bundle.afk.read_only_auto_approve
                                ))
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_preset_editor_ro_auto_approve(cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-strategy"))
                                .label(strategy_label)
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.cycle_preset_editor_strategy(cx);
                                })),
                        )
                        .child(settings_stepper(
                            match surface {
                                SupervisorSettingsSurface::Settings => {
                                    "supervisor-preset-editor-deny-after"
                                }
                                SupervisorSettingsSurface::BotMode => {
                                    "bot-mode-preset-editor-deny-after"
                                }
                            },
                            Button::new(format!("{prefix}-preset-editor-deny-dec"))
                                .label("-")
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.adjust_preset_editor_deny_after(-30, cx);
                                })),
                            format!("Deny {}s", draft.bundle.afk.deny_after_secs),
                            Button::new(format!("{prefix}-preset-editor-deny-inc"))
                                .label("+")
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.adjust_preset_editor_deny_after(30, cx);
                                })),
                        ))
                        .child(
                            Button::new(format!("{prefix}-preset-editor-hung"))
                                .label(format!(
                                    "Hung {} ({}s)",
                                    draft.bundle.hung_watch.enabled,
                                    draft.bundle.hung_watch.threshold_secs
                                ))
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_preset_editor_hung_watch(cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-hung-step"))
                                .label("+60s")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.adjust_preset_editor_hung_threshold(60, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-usage"))
                                .label(format!(
                                    "Usage {} ({}%)",
                                    draft.bundle.usage_guard.enabled,
                                    draft.bundle.usage_guard.warn_at_pct
                                ))
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_preset_editor_usage_guard(cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-usage-step"))
                                .label("+5%")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.adjust_preset_editor_usage_warn(5, cx);
                                })),
                        ),
                )
                .child(editor_tools)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .when_some(inputs.preset_extra_tool.as_ref(), |el, input| {
                            el.child(
                                focusable_input(
                                    input,
                                    KitInput::new(input)
                                        .id(format!("{prefix}-preset-editor-tool-input"))
                                        .small(),
                                )
                                .flex_1()
                                .min_w(px(120.)),
                            )
                        })
                        .child(
                            Button::new(format!("{prefix}-preset-editor-tool-add"))
                                .label("+ Tool")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.add_preset_editor_extra_tool(surface, cx);
                                })),
                        )
                        .when_some(inputs.preset_extra_command.as_ref(), |el, input| {
                            el.child(
                                focusable_input(
                                    input,
                                    KitInput::new(input)
                                        .id(format!("{prefix}-preset-editor-cmd-input"))
                                        .small(),
                                )
                                .flex_1()
                                .min_w(px(120.)),
                            )
                        })
                        .child(
                            Button::new(format!("{prefix}-preset-editor-cmd-add"))
                                .label("+ Cmd")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.add_preset_editor_extra_command(surface, cx);
                                })),
                        ),
                )
                .child(editor_models)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .when_some(inputs.preset_model_kind.as_ref(), |el, input| {
                            el.child(
                                focusable_input(
                                    input,
                                    KitInput::new(input)
                                        .id(format!("{prefix}-preset-editor-model-kind"))
                                        .small(),
                                )
                                .w(px(120.)),
                            )
                        })
                        .when_some(inputs.preset_model_id.as_ref(), |el, input| {
                            el.child(
                                focusable_input(
                                    input,
                                    KitInput::new(input)
                                        .id(format!("{prefix}-preset-editor-model-id"))
                                        .small(),
                                )
                                .flex_1()
                                .min_w(px(140.)),
                            )
                        })
                        .child(
                            Button::new(format!("{prefix}-preset-editor-model-thinking"))
                                .label(thinking_label)
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.cycle_preset_editor_model_thinking(surface, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("{prefix}-preset-editor-model-add"))
                                .label("+ Model")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.add_preset_editor_model_pref(surface, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .when_some(inputs.preset_model_fallback_select.as_ref(), |el, state| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w(px(140.))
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
                                                "{prefix}-preset-editor-model-fallback-select"
                                            ))
                                            .w_full()
                                            .menu_width(px(280.))
                                            .small()
                                            .disabled(busy)
                                            .accessibility_label("Optional preset fallback model")
                                            .placeholder("Add fallback…")
                                            .search_placeholder("Search fallback"),
                                    ),
                            )
                        })
                        .child(
                            Button::new(format!("{prefix}-preset-editor-model-fallback-add"))
                                .label("+ Fallback")
                                .ghost()
                                .xsmall()
                                .accessibility_label("Add preset fallback model")
                                .disabled(!can_add_preset_fallback)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.add_preset_editor_model_pref_fallback(surface, cx);
                                })),
                        ),
                )
                .when(!preset_staged_fallbacks.is_empty(), |el| {
                    el.child(preset_staged_fallbacks_row)
                })
        });

        let presets_card = div()
            .id(format!("{prefix}-presets"))
            .test_support()
            .role(Role::Region)
            .aria_label("Supervisor presets")
            .w_full()
            .p_3()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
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
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id(format!("{prefix}-presets-heading"))
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(3)
                            .aria_label("Supervisor presets")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .child("Global presets"),
                    )
                    .child(
                        Button::new(format!("{prefix}-preset-new"))
                            .label("+ New preset")
                            .ghost()
                            .xsmall()
                            .accessibility_label("Create supervisor preset")
                            .disabled(busy)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.open_new_preset_editor(cx);
                            })),
                    ),
            )
            .when_some(self.supervisor.preset_error.clone(), |el, error| {
                el.child(
                    div()
                        .id(format!("{prefix}-presets-error"))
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
            .child(preset_rows);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .when(phone, |el| el.flex_col().gap_2())
                    .when(!phone, |el| el.flex_row().items_start().gap_3())
                    .child(
                        div()
                            .when(!phone, |el| el.flex_1().min_w(px(0.)))
                            .when(phone, |el| el.w_full())
                            .child(instructions_card),
                    )
                    .child(
                        div()
                            .when(!phone, |el| el.flex_1().min_w(px(0.)))
                            .when(phone, |el| el.w_full())
                            .child(presets_card),
                    ),
            )
            .children(editor_card)
    }

    fn render_bot_mode_composer(
        &self,
        connected: bool,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input = self
            .supervisor_inputs(SupervisorSettingsSurface::BotMode)
            .bot_chat_input
            .as_ref();
        let sending = self.supervisor.sending_chat;
        let has_messages = !self.supervisor.chat_messages.is_empty();

        div()
            .id("bot-mode-composer")
            .test_support()
            .role(Role::Region)
            .aria_label("Supervisor conversation")
            .w_full()
            .p_3()
            .rounded_lg()
            .bg(rgb(0x171c25))
            .border_1()
            .border_color(rgb(0x293244))
            .when(phone, |el| el.p_2p5())
            .flex()
            .flex_col()
            .gap_1p5()
            .when_some(self.supervisor.chat_error.clone(), |el, err| {
                el.child(
                    div()
                        .id("bot-mode-composer-error")
                        .test_support()
                        .role(Role::Alert)
                        .text_xs()
                        .text_color(rgb(ERROR_CARD_FOREGROUND))
                        .child(err),
                )
            })
            .when(has_messages, |el| {
                let mut rows = div()
                    .id("bot-mode-composer-messages")
                    .test_support()
                    .w_full()
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1p5();
                for (idx, entry) in self.supervisor.chat_messages.iter().enumerate() {
                    let source_tag = match (entry.model_id.as_deref(), entry.used_fallback) {
                        (Some(model), false) => {
                            format!("model: {}", format_preference_model_id(model))
                        }
                        (Some(model), true) => {
                            format!("fallback model: {}", format_preference_model_id(model))
                        }
                        (None, true) => "rules-only fallback".to_owned(),
                        (None, false) => "supervisor".to_owned(),
                    };
                    rows = rows.child(
                        div()
                            .id(format!("bot-mode-composer-reply-{idx}"))
                            .test_support()
                            .role(Role::Group)
                            .aria_label(format!("Supervisor reply: {}", entry.reply))
                            .w_full()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(0x171c25))
                            .border_1()
                            .border_color(rgb(0x293244))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x94a3b8))
                                            .child(format!("You: {}", entry.user)),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(if entry.used_fallback {
                                                rgb(0x2a2313)
                                            } else {
                                                rgb(0x202b3b)
                                            })
                                            .text_xs()
                                            .text_color(if entry.used_fallback {
                                                rgb(0xfcd34d)
                                            } else {
                                                rgb(0x93c5fd)
                                            })
                                            .child(source_tag),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xe5e7eb))
                                    .child(entry.reply.clone()),
                            ),
                    );
                }
                el.child(rows)
            })
            .child(
                div()
                    .w_full()
                    .max_w(px(920.))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(input, |el, input| {
                        el.child(
                            focusable_input(
                                input,
                                KitInput::new(input)
                                    .id("bot-mode-composer-input")
                                    .aria_label("Ask the supervisor bot")
                                    .small(),
                            )
                            .flex_1()
                            .min_w(px(0.)),
                        )
                    })
                    .child(
                        Button::new("bot-mode-composer-send")
                            .label(if sending { "Asking…" } else { "Ask" })
                            .primary()
                            .small()
                            .accessibility_label("Send supervisor chat message")
                            .disabled(!connected || sending)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send_bot_mode_chat(cx);
                            })),
                    ),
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
