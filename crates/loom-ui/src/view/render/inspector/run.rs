//! The Run tab: one compact view of the active run.
//!
//! The plan, token usage, and context budget used to be three separate tabs
//! that repeated the same session facts. They are run-scoped status about the
//! same thing, so they share one column here and only the figures that change
//! what the user would do next are shown.

use super::*;

use gpui_kit::component::progress::Progress;
use gpui_kit::component::tag::{Tag, TagVariant};
use loom_model::{ProviderUsageSummary, UsageLimitWindow, UsageLimits};

use crate::state::ProviderLimitsEntry;

impl LoomView {
    pub(crate) fn render_inspector_run(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_node_id = self
            .session_node_ids
            .get(&self.active_session.id)
            .map(String::as_str)
            .unwrap_or(&self.default_backend_node_id);
        let presentation = self.session_run_presentation();
        let active_model = presentation.run_model.as_ref().unwrap_or(&self.model);
        let active_provider_names = self.node_model_provider_names.get(active_node_id);
        let active_provider_id = active_model
            .provider_model()
            .map(|(provider, _)| provider.as_str().to_owned())
            .or_else(|| {
                if active_model.as_str().starts_with("antigravity:") {
                    Some("antigravity".to_owned())
                } else if active_model.as_str().starts_with("claude-code:") {
                    Some("claude-code".to_owned())
                } else {
                    None
                }
            });
        let active_provider_name = active_provider_id.as_deref().map(|id| {
            active_provider_names
                .and_then(|names| names.get(active_model))
                .cloned()
                .unwrap_or_else(|| crate::connection::provider_name_for_id(id))
        });
        let limit_entries = self
            .review
            .usage
            .limits_for_node(active_node_id, active_provider_id.as_deref());
        let show_limits = !limit_entries.is_empty() || self.review.usage.limits_refreshing;
        inspector_scroll(window)
            .child(self.render_run_card())
            .child(self.render_plan_card(cx))
            .child(self.render_usage_card())
            .when(show_limits, |column| {
                column.child(self.render_limits_card(
                    &limit_entries,
                    active_provider_id.as_deref(),
                    active_provider_name.as_deref(),
                    cx,
                ))
            })
            .child(self.render_context_card(cx))
    }

    /// The run's state, model, task, and elapsed time.
    fn render_run_card(&self) -> impl IntoElement {
        let presentation = self.session_run_presentation();
        let model = presentation
            .run_model
            .as_ref()
            .map(ModelId::as_str)
            .unwrap_or_else(|| self.model.as_str())
            .to_owned();
        let task = self
            .matched_active_run()
            .map(|run| run.task.clone())
            .or_else(|| {
                self.session_task_cache
                    .get(&self.active_session.id)
                    .cloned()
            });
        let status_label = session_status_label(presentation.session_state);
        let mut body = div()
            .id("run-status")
            .test_support()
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
                            .id("run-card-status")
                            .test_support()
                            .aria_label(status_label)
                            .child(status_tag(presentation.session_state)),
                    )
                    .when_some(presentation.elapsed_ms, |row, elapsed| {
                        let formatted = format_elapsed_ms(elapsed);
                        row.child(
                            div()
                                .id("run-card-elapsed")
                                .test_support()
                                .aria_label(formatted.clone())
                                .flex_shrink_0()
                                .font_family(mono_font())
                                .text_xs()
                                .text_color(theme::muted())
                                .child(formatted),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .font_family(mono_font())
                    .text_xs()
                    .text_color(theme::muted())
                    .child(model),
            );
        if let Some(task) = task {
            body = body.child(
                div()
                    .w_full()
                    .text_size(card_value_font())
                    .text_color(theme::muted())
                    .child(task),
            );
        }
        card("Status", body)
    }

    /// Plan progress with the checklist behind a disclosure.
    fn render_plan_card(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let Some(plan) = self.plan.as_ref().filter(|plan| !plan.is_empty()) else {
            return card("Plan", empty_note("No plan for the active run.")).into_any_element();
        };
        let collapsed = self.session.plan_collapsed;
        let total = plan.total();
        let done = plan.done_count();

        let mut steps = Vec::new();
        if !collapsed {
            for (index, step) in plan.steps.iter().enumerate() {
                let status = plan.status(index as u32);
                let (text_color, marker_color) = match status {
                    PlanStepStatus::Done => (theme::success(), theme::success()),
                    PlanStepStatus::Active => (theme::foreground(), theme::accent()),
                    PlanStepStatus::Pending => (theme::muted(), theme::muted()),
                };
                steps.push(
                    div()
                        .id(("plan-step", index))
                        .test_support()
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_size(card_value_font())
                        .text_color(text_color)
                        .child(
                            div()
                                .w(px(14.))
                                .flex_shrink_0()
                                .child(Icon::new(status.icon()).small().text_color(marker_color)),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(step.clone())),
                );
            }
        }

        let view_handle = cx.entity().downgrade();
        let action = div()
            .flex()
            .items_center()
            .gap_2()
            .child(mono_note(format!("{done}/{total}")))
            .child(
                Button::new("toggle-plan")
                    .icon(Icon::new(if collapsed {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronUp
                    }))
                    .ghost()
                    .xsmall()
                    .tooltip(if collapsed {
                        "Expand plan"
                    } else {
                        "Collapse plan"
                    })
                    .on_click(move |_, _, cx| {
                        view_handle
                            .update(cx, |view, cx| {
                                view.session.plan_collapsed = !view.session.plan_collapsed;
                                cx.notify();
                            })
                            .ok();
                    }),
            );

        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Progress::new("plan-progress")
                    .value(plan.fraction() * 100.)
                    .xsmall()
                    .w_full()
                    .accessibility_label(format!("{done} of {total} plan steps complete")),
            )
            .child(metric_caption(plan_active_line(plan)))
            .child(
                div()
                    .id("plan-checklist")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(steps),
            );
        card_with_action("Plan", action, body).into_any_element()
    }

    /// Token, cost, and duration accounting for the run, falling back to the
    /// session totals when no run is active.
    pub(crate) fn render_usage_card(&self) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap_2();
        match self.review.usage.total() {
            Some(usage) => {
                body = body
                    .child(
                        metric_row()
                            .id("run-usage")
                            .test_support()
                            .child(metric(
                                "In / out",
                                format!(
                                    "{} / {}",
                                    format_tokens(usage.input_tokens),
                                    format_tokens(usage.output_tokens)
                                ),
                            ))
                            .child(metric(
                                "Cost",
                                usage_cost(self.review.usage.provider(), usage.cost_micros),
                            ))
                            .child(metric(
                                "Time",
                                if usage.elapsed_ms > 0 {
                                    format_elapsed_ms(usage.elapsed_ms)
                                } else {
                                    "-".to_owned()
                                },
                            )),
                    )
                    .when_some(usage_caption(&self.review.usage, usage), |body, caption| {
                        body.child(metric_caption(caption))
                    });
            }
            None if self.review.usage.loading => {
                body = body.child(empty_note("Loading usage…"));
            }
            None => body = body.child(empty_note("No usage recorded for this session.")),
        }
        if let Some(error) = &self.review.usage.error {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(theme::danger())
                    .child(error.clone()),
            );
        }
        card("Usage", body)
    }

    /// The context the next request would carry, as a budget bar.
    fn render_context_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let refresh = Button::new("refresh-context")
            .icon(Icon::new(IconName::RefreshCw))
            .ghost()
            .xsmall()
            .tooltip("Refresh context")
            .accessibility_label("Refresh context")
            .disabled(self.active_run_id.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.refresh_context(cx)));
        let body: gpui_kit::AnyElement = match self.session.context_inspection.as_ref() {
            Some(inspection) => {
                let budget = inspection.budget.effective_input_tokens;
                let over_budget = budget.is_some_and(|budget| inspection.included_tokens > budget);
                let fraction = budget
                    .filter(|budget| *budget > 0)
                    .map(|budget| (inspection.included_tokens as f32 / budget as f32).clamp(0., 1.))
                    .unwrap_or(0.);
                let mut body = div()
                    .id("run-context")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        metric_row()
                            .child(metric(
                                "Used",
                                format!("~{}", format_tokens(inspection.included_tokens)),
                            ))
                            .child(metric(
                                "Budget",
                                budget
                                    .map(format_tokens)
                                    .unwrap_or_else(|| "unknown".to_owned()),
                            )),
                    )
                    .child(
                        Progress::new("context-budget")
                            .value(fraction * 100.)
                            .xsmall()
                            .w_full()
                            .color(if over_budget {
                                theme::danger()
                            } else {
                                theme::accent()
                            })
                            .accessibility_label("Context budget used"),
                    )
                    .child(metric_caption(format!(
                        "{} omitted · {} reserved for output",
                        format_tokens(inspection.omitted_tokens),
                        format_tokens(inspection.budget.reserved_output_tokens)
                    )));
                if over_budget {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_color(theme::danger())
                            .child("Over the model's input budget."),
                    );
                }
                body.into_any_element()
            }
            None => empty_note("No context inspection for this run.").into_any_element(),
        };
        card_with_action("Context", refresh, body)
    }
}

/// A status pill for the session state, using the component tag so the colors
/// follow the active theme.
fn status_tag(state: AgentSessionState) -> Tag {
    let variant = match state {
        AgentSessionState::Executing
        | AgentSessionState::Planning
        | AgentSessionState::Evaluating
        | AgentSessionState::Queued => TagVariant::Info,
        AgentSessionState::AwaitingApproval
        | AgentSessionState::NeedsInput
        | AgentSessionState::Paused => TagVariant::Warning,
        AgentSessionState::Completed => TagVariant::Success,
        AgentSessionState::Failed | AgentSessionState::Cancelled => TagVariant::Danger,
        AgentSessionState::Idle | AgentSessionState::Archived => TagVariant::Secondary,
    };
    Tag::new()
        .with_variant(variant)
        .outline()
        .xsmall()
        .child(session_status_label(state))
}

/// The one-line plan status shown under the progress bar.
fn plan_active_line(plan: &PlanState) -> String {
    match plan.active_step() {
        Some(step) => format!("Now: {step}"),
        None if plan.done_count() >= plan.total() => "All steps complete".to_owned(),
        None => "Waiting to start".to_owned(),
    }
}

/// A cost string for the usage card, or a dash when no figure was recorded.
fn usage_cost(provider: Option<&ProviderUsageSummary>, cost_micros: u64) -> String {
    let known = match provider {
        Some(provider) => Some(provider.cost_micros),
        None => (cost_micros > 0).then_some(cost_micros),
    };
    known
        .map(format_cost_micros)
        .unwrap_or_else(|| "-".to_owned())
}

/// The account plan limits each provider last reported, grouped by provider so
/// it is always clear which provider (and model pool) a limit belongs to.
impl LoomView {
    fn render_limits_card(
        &self,
        entries: &[ProviderLimitsEntry],
        active_provider_id: Option<&str>,
        active_provider_name: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let now_secs = Timestamp::now().as_unix_millis() / 1_000;
        let refreshing = self.review.usage.limits_refreshing;
        let refresh = Button::new("refresh-plan-limits")
            .icon(Icon::new(IconName::RefreshCw))
            .ghost()
            .xsmall()
            .tooltip("Refresh plan limits")
            .accessibility_label("Refresh plan limits")
            .disabled(refreshing)
            .on_click(cx.listener(|this, _, _, cx| this.refresh_plan_limits(cx)));
        let mut body = div()
            .id("plan-limits")
            .test_support()
            .flex()
            .flex_col()
            .gap_3();
        let active_has_limits = active_provider_id
            .is_some_and(|active_id| entries.iter().any(|entry| entry.provider_id == active_id));
        if !entries.is_empty()
            && !active_has_limits
            && let Some(active_name) = active_provider_name
        {
            body = body.child(metric_caption(format!(
                "Active model uses {active_name} (no plan limits reported)"
            )));
        }
        if entries.is_empty() && refreshing {
            body = body.child(empty_note("Refreshing plan limits…"));
        }
        let mut bar_index = 0usize;
        for (provider_index, entry) in entries.iter().enumerate() {
            let is_active = active_provider_id.is_some_and(|id| id == entry.provider_id);
            let status_badge = match entry.limits.status.as_str() {
                "rejected" => Some((TagVariant::Danger, "Limit reached")),
                "allowed_warning" => Some((TagVariant::Warning, "Near limit")),
                _ if is_active => Some((TagVariant::Secondary, "Active")),
                _ => None,
            };
            let mut section = div()
                .id(("plan-limits-provider", provider_index))
                .test_support()
                .aria_label(entry.provider_name.clone())
                .flex()
                .flex_col()
                .gap_2()
                .when(provider_index > 0, |section| {
                    section.pt_2().border_t_1().border_color(theme::active())
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::foreground())
                                .child(entry.provider_name.clone()),
                        )
                        .when_some(status_badge, |row, (variant, label)| {
                            row.child(
                                Tag::new()
                                    .with_variant(variant)
                                    .outline()
                                    .xsmall()
                                    .child(label),
                            )
                        }),
                );
            for window in &entry.limits.windows {
                let label = window.label();
                let mut row = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(metric_caption(format!(
                        "{label} · {}",
                        limit_window_caption(window, now_secs)
                    )));
                // A window that reset since the report no longer has this usage,
                // so only its caption remains.
                let reset = window.resets_at.is_some_and(|at| at <= now_secs);
                if let Some(percent) = window.used_percent.filter(|_| !reset) {
                    let bar_color = limit_window_bar_color(window, percent);
                    row = row.child(
                        Progress::new(("plan-limit", bar_index))
                            .value(percent.min(100) as f32)
                            .xsmall()
                            .w_full()
                            .color(bar_color)
                            .accessibility_label(format!(
                                "{} {label} limit {percent}% used",
                                entry.provider_name
                            )),
                    );
                    bar_index += 1;
                }
                section = section.child(row);
            }
            if let Some(note) = limits_note(&entry.limits) {
                section = section.child(div().text_xs().text_color(theme::danger()).child(note));
            }
            if let Some(age) = limits_age_caption(&entry.limits, now_secs) {
                section = section.child(metric_caption(age));
            }
            body = body.child(section);
        }
        card_with_action("Plan limits", refresh, body)
    }
}

/// Progress bar color for one plan-limit window.
fn limit_window_bar_color(window: &UsageLimitWindow, percent: u32) -> gpui_kit::Rgba {
    if window.status.as_deref() == Some("rejected") || percent >= 100 {
        theme::danger()
    } else if window.status.as_deref() == Some("allowed_warning") || percent >= 85 {
        theme::warning()
    } else {
        theme::accent()
    }
}

/// Compact one-line summary of a provider's plan limits for Settings -> Providers.
pub(crate) fn compact_provider_limits_summary(
    limits: &UsageLimits,
    now_secs: u64,
) -> Option<String> {
    if limits.windows.is_empty() {
        return None;
    }
    let parts: Vec<String> = limits
        .windows
        .iter()
        .map(|window| {
            let label = window.label();
            let reset = window.resets_at.is_some_and(|at| at <= now_secs);
            match window.used_percent {
                Some(pct) if !reset => format!("{label} {pct}% used"),
                Some(_) => format!("{label} resetting"),
                None => format!("{label} unknown"),
            }
        })
        .collect();
    Some(format!("Plan limits: {}", parts.join(" · ")))
}

/// How old stored limits are, once they are older than a minute. Live limits
/// arrive during a run, so only a kept copy from an earlier run says this.
fn limits_age_caption(limits: &UsageLimits, now_secs: u64) -> Option<String> {
    let age = now_secs.checked_sub(limits.reported_at?)?;
    (age >= 60).then(|| {
        format!(
            "Reported {} ago",
            format_elapsed_ms(age.saturating_mul(1_000))
        )
    })
}

/// The used share and reset time of one limit window.
fn limit_window_caption(window: &UsageLimitWindow, now_secs: u64) -> String {
    let used = window
        .used_percent
        .map(|percent| format!("{percent}% used"))
        .unwrap_or_else(|| "usage unknown".to_owned());
    match window.resets_at {
        Some(at) if at > now_secs => format!(
            "{used} · resets in {}",
            format_elapsed_ms((at - now_secs).saturating_mul(1_000))
        ),
        Some(_) => format!("{used} · resetting"),
        None => used,
    }
}

/// A warning when the account is limited or drawing on overage.
fn limits_note(limits: &UsageLimits) -> Option<String> {
    match limits.status.as_str() {
        "rejected" => Some("Plan limit reached.".to_owned()),
        "allowed_warning" => Some("Approaching the plan limit.".to_owned()),
        _ if limits.using_overage => Some("Using paid overage.".to_owned()),
        _ => None,
    }
}

/// The secondary counts that would otherwise need their own cards.
fn usage_caption(state: &UsageState, usage: &UsageSnapshot) -> Option<String> {
    let mut parts = Vec::new();
    if usage.tool_calls > 0 {
        parts.push(format!("{} tool calls", usage.tool_calls));
    }
    if usage.cached_input_tokens > 0 {
        parts.push(format!(
            "{} cached",
            format_tokens(usage.cached_input_tokens)
        ));
    }
    if let Some(jev) = jev_usage_caption(&usage.decider) {
        parts.push(jev);
    }
    if let Some(provider) = state.provider() {
        parts.push(format!("{} requests", provider.requests));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Jev's own tokens, which are counted apart from the chat model's so a person
/// can see what the advisory calls cost. The model is named when the bucket
/// carries one: a session total sums several runs, so it may not.
fn jev_usage_caption(decider: &loom_core::DeciderUsage) -> Option<String> {
    if decider.is_empty() {
        return None;
    }
    let model = decider.model.trim();
    let label = if model.is_empty() {
        "Jev".to_owned()
    } else {
        format!("Jev {model}")
    };
    Some(format!(
        "{label} {} in / {} out · {} call{}",
        format_tokens(decider.input_tokens),
        format_tokens(decider.output_tokens),
        decider.calls,
        if decider.calls == 1 { "" } else { "s" }
    ))
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn the_usage_caption_reports_jev_tokens_apart_from_the_chat_model() {
        let state = UsageState::default();
        let mut usage = UsageSnapshot {
            input_tokens: 1_200,
            output_tokens: 400,
            ..UsageSnapshot::default()
        };
        assert_eq!(usage_caption(&state, &usage), None);

        usage.decider = loom_core::DeciderUsage {
            model: "jev-1.13".to_owned(),
            calls: 2,
            input_tokens: 300,
            output_tokens: 40,
            cached_input_tokens: 0,
            ..Default::default()
        };
        assert_eq!(
            usage_caption(&state, &usage),
            Some("Jev jev-1.13 300 in / 40 out · 2 calls".to_owned()),
            "the chat totals keep their own line and Jev gets its own"
        );

        // A session total sums several runs, so it may name no single model.
        usage.decider.model = String::new();
        usage.decider.calls = 1;
        assert_eq!(
            usage_caption(&state, &usage),
            Some("Jev 300 in / 40 out · 1 call".to_owned())
        );
    }

    #[test]
    fn limit_windows_read_as_names_shares_and_reset_times() {
        let window = |name: &str, used_percent, resets_at| UsageLimitWindow {
            name: name.to_owned(),
            used_percent,
            resets_at,
            status: None,
        };
        assert_eq!(window("five_hour", None, None).label(), "5-hour");
        assert_eq!(window("seven_day", None, None).label(), "Weekly");
        assert_eq!(window("new_kind", None, None).label(), "new kind");
        assert_eq!(
            limit_window_caption(
                &window("five_hour", Some(7), Some(1_000 + 3 * 3_600 + 720)),
                1_000
            ),
            "7% used · resets in 3h 12m"
        );
        assert_eq!(
            limit_window_caption(&window("five_hour", Some(100), Some(10)), 20),
            "100% used · resetting"
        );
        assert_eq!(
            limit_window_caption(&window("five_hour", None, None), 0),
            "usage unknown"
        );
    }

    #[test]
    fn stored_limits_say_how_old_they_are() {
        let limits = |reported_at| UsageLimits {
            status: "allowed".to_owned(),
            windows: Vec::new(),
            using_overage: false,
            reported_at,
        };
        assert_eq!(limits_age_caption(&limits(None), 1_000), None);
        assert_eq!(limits_age_caption(&limits(Some(990)), 1_000), None);
        assert_eq!(limits_age_caption(&limits(Some(2_000)), 1_000), None);
        assert_eq!(
            limits_age_caption(&limits(Some(1_000)), 1_000 + 2 * 3_600 + 300).as_deref(),
            Some("Reported 2h 5m ago")
        );
    }

    #[test]
    fn the_newest_stored_limits_fill_the_card_unless_live_ones_are_newer() {
        let limits = |status: &str, reported_at| UsageLimits {
            status: status.to_owned(),
            windows: Vec::new(),
            using_overage: false,
            reported_at: Some(reported_at),
        };
        let provider = |id: &str, usage_limits| loom_model::ProviderSummary {
            id: loom_model::ProviderId::new(id),
            kind: loom_model::ProviderKind::ClaudeCode,
            display_name: id.to_owned(),
            models: Vec::new(),
            credential_id: None,
            api_key_configurable: false,
            health: loom_model::ProviderHealth::default(),
            usage_limits,
        };
        let providers = vec![
            provider("none", None),
            provider("older", Some(limits("older", 10))),
            provider("newer", Some(limits("newer", 20))),
        ];
        let mut usage = crate::state::UsageState::default();
        usage.adopt_stored_limits(&[provider("none", None)]);
        assert_eq!(usage.limits, None);
        usage.adopt_stored_limits(&providers);
        assert_eq!(
            usage.limits.as_ref().map(|l| l.status.as_str()),
            Some("newer")
        );
        usage.limits = Some(limits("live", 30));
        usage.adopt_stored_limits(&providers);
        assert_eq!(
            usage.limits.as_ref().map(|l| l.status.as_str()),
            Some("live")
        );
    }

    #[test]
    fn limit_notes_warn_only_when_the_account_is_constrained() {
        let limits = |status: &str, using_overage| UsageLimits {
            status: status.to_owned(),
            windows: Vec::new(),
            using_overage,
            reported_at: None,
        };
        assert_eq!(limits_note(&limits("allowed", false)), None);
        assert_eq!(
            limits_note(&limits("allowed", true)).as_deref(),
            Some("Using paid overage.")
        );
        assert_eq!(
            limits_note(&limits("allowed_warning", false)).as_deref(),
            Some("Approaching the plan limit.")
        );
        assert_eq!(
            limits_note(&limits("rejected", true)).as_deref(),
            Some("Plan limit reached.")
        );
    }

    #[test]
    fn provider_limits_keep_provider_identity_order_active_first_and_format_agy_windows() {
        let make_window = |name: &str, used_percent| UsageLimitWindow {
            name: name.to_owned(),
            used_percent: Some(used_percent),
            resets_at: None,
            status: Some("allowed".to_owned()),
        };
        assert_eq!(
            make_window("gemini_five_hour", 7).label(),
            "Gemini · 5-hour"
        );
        assert_eq!(
            make_window("gemini_seven_day", 35).label(),
            "Gemini · Weekly"
        );
        assert_eq!(
            make_window("claude_gpt_five_hour", 0).label(),
            "Claude & GPT · 5-hour"
        );
        assert_eq!(
            make_window("claude_gpt_seven_day", 0).label(),
            "Claude & GPT · Weekly"
        );

        let agy_limits = UsageLimits {
            status: "allowed".to_owned(),
            windows: vec![
                make_window("gemini_five_hour", 7),
                make_window("gemini_seven_day", 35),
            ],
            using_overage: false,
            reported_at: Some(100),
        };
        let claude_limits = UsageLimits {
            status: "allowed".to_owned(),
            windows: vec![make_window("five_hour", 12)],
            using_overage: false,
            reported_at: Some(200),
        };
        assert_eq!(
            compact_provider_limits_summary(&agy_limits, 100).as_deref(),
            Some("Plan limits: Gemini · 5-hour 7% used · Gemini · Weekly 35% used")
        );

        let provider = |id: &str, name: &str, kind, usage_limits| loom_model::ProviderSummary {
            id: loom_model::ProviderId::new(id),
            kind,
            display_name: name.to_owned(),
            models: Vec::new(),
            credential_id: None,
            api_key_configurable: false,
            health: loom_model::ProviderHealth::default(),
            usage_limits,
        };
        let mut usage = crate::state::UsageState::default();
        usage.adopt_stored_limits_for_node(
            "worker-a",
            &[
                provider(
                    "antigravity",
                    "Antigravity",
                    loom_model::ProviderKind::Antigravity,
                    Some(agy_limits.clone()),
                ),
                provider(
                    "claude-code",
                    "Claude Code",
                    loom_model::ProviderKind::ClaudeCode,
                    Some(claude_limits.clone()),
                ),
            ],
            true,
        );
        // Active provider comes first even when another provider reported later.
        let ordered = usage.limits_for_node("worker-a", Some("antigravity"));
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].provider_id, "antigravity");
        assert_eq!(ordered[0].provider_name, "Antigravity");
        assert_eq!(ordered[1].provider_id, "claude-code");
        assert_eq!(ordered[1].provider_name, "Claude Code");

        // Without an active match, newest report comes first.
        let by_recency = usage.limits_for_node("worker-a", Some("openai"));
        assert_eq!(by_recency[0].provider_id, "claude-code");
        assert_eq!(by_recency[1].provider_id, "antigravity");
    }
}
