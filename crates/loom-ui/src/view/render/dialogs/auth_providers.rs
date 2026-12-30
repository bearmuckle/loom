use super::*;

impl LoomView {
    pub(crate) fn render_github_login_dialog(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(state) = &self.github.login else {
            return div().into_any();
        };
        let touch = layout.touch;
        let body = match state {
            GitHubLoginState::Starting => div()
                .text_sm()
                .text_color(theme::muted())
                .child("Requesting a GitHub device code..."),
            GitHubLoginState::Awaiting {
                verification_uri,
                user_code,
                expires_in,
            } => div()
                .text_sm()
                .text_color(theme::foreground())
                .child("Open this URL in a browser:")
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .text_color(theme::accent())
                                .child(verification_uri.clone()),
                        )
                        .child(
                            div()
                                .id("open-github-verification-url")
                                .px_3()
                                .py_1()
                                .when(touch, |el| {
                                    el.min_h(px(44.)).flex().items_center().justify_center()
                                })
                                .rounded_sm()
                                .bg(theme::accent())
                                .hover(|style| style.bg(theme::accent_hover()))
                                .text_xs()
                                .text_color(theme::accent_foreground())
                                .cursor_pointer()
                                .child("Open")
                                .on_click({
                                    let verification_uri = verification_uri.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        if let Err(error) = open_external_url(&verification_uri) {
                                            this.record_status(format!(
                                                "Could not open GitHub URL: {error}"
                                            ));
                                        }
                                        cx.notify();
                                    })
                                }),
                        )
                        .child(
                            div()
                                .id("copy-github-verification-url")
                                .px_3()
                                .py_1()
                                .when(touch, |el| {
                                    el.min_h(px(44.)).flex().items_center().justify_center()
                                })
                                .rounded_sm()
                                .bg(theme::control())
                                .hover(|style| style.bg(theme::active()))
                                .text_xs()
                                .cursor_pointer()
                                .child("Copy")
                                .on_click({
                                    let verification_uri = verification_uri.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        this.copy_github_login_value(
                                            verification_uri.clone(),
                                            "verification URL",
                                            cx,
                                        );
                                    })
                                }),
                        ),
                )
                .child(
                    div()
                        .mt_3()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(140.))
                                .text_color(theme::warning())
                                .child(format!("Enter code: {user_code}")),
                        )
                        .child(
                            div()
                                .id("copy-github-user-code")
                                .px_3()
                                .py_1()
                                .when(touch, |el| {
                                    el.min_h(px(44.)).flex().items_center().justify_center()
                                })
                                .rounded_sm()
                                .bg(theme::control())
                                .hover(|style| style.bg(theme::active()))
                                .text_xs()
                                .cursor_pointer()
                                .child("Copy code")
                                .on_click({
                                    let user_code = user_code.clone();
                                    cx.listener(move |this, _, _, cx| {
                                        this.copy_github_login_value(
                                            user_code.clone(),
                                            "device code",
                                            cx,
                                        );
                                    })
                                }),
                        ),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!(
                            "Waiting for authorization (expires in {expires_in}s)"
                        )),
                ),
            GitHubLoginState::Success => div()
                .text_sm()
                .text_color(theme::success())
                .child(self.github.login_kind.success_message()),
            GitHubLoginState::Error(error) => div()
                .text_sm()
                .text_color(theme::danger())
                .child(error.clone()),
        };
        div()
            .id("github-login-dialog")
            .test_support()
            .occlude()
            .size_full()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .when(layout.phone, |el| el.p_4())
            .when(!layout.phone, |el| el.p_6())
            .flex()
            .flex_col()
            .window_rounded_conversation()
            .bg(theme::background())
            .text_color(theme::foreground())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(self.github.login_kind.pane_title()),
                    )
                    .child(
                        div()
                            .id("close-github-login")
                            .test_support()
                            .w(px(if touch { 44. } else { 28. }))
                            .h(px(if touch { 44. } else { 28. }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(theme::control())
                            .hover(|style| style.bg(theme::active()))
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .tooltip(|_, cx| {
                                cx.new(|_| LoomTooltip {
                                    text: "Close GitHub connection".into(),
                                })
                                .into()
                            })
                            .child(Icon::new(IconName::Close).size_4())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_github_login(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("github-login-intro")
                    .test_support()
                    .aria_label(self.github.login_kind.intro())
                    .mt_2()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(self.github.login_kind.intro()),
            )
            .child(div().mt_4().child(body))
            .into_any()
    }

    /// Every provider configured on the shown worker. GitHub Copilot is
    /// included: it carries no API key, but it does carry a discovered model
    /// catalog that the worker drops on a restart, so it needs the same
    /// refresh action as an API-key provider.
    pub(in crate::view::render) fn render_providers(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let providers = self.providers.iter().collect::<Vec<_>>();
        let mut body = div().w_full().flex().flex_col().gap_2();
        if providers.is_empty() {
            body = body.child(
                settings_card().child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(theme::muted())
                        .child("No providers are configured."),
                ),
            );
        } else {
            for provider in providers {
                let api_key_configurable = provider.api_key_configurable;
                let configured = provider.credential_id.is_some();
                let provider_id = provider.id.clone();
                let model_count = provider.models.len();
                let models = format!(
                    "{model_count} model{}",
                    if model_count == 1 { "" } else { "s" }
                );
                let (status, positive) = if !api_key_configurable {
                    ("ready", true)
                } else if configured {
                    ("key set", true)
                } else {
                    ("key needed", false)
                };
                let detail = if api_key_configurable {
                    format!("{models} · API key provider")
                } else {
                    format!("{models} · no API key needed")
                };
                let limits_line = provider.usage_limits.as_ref().and_then(|limits| {
                    let now_secs = Timestamp::now().as_unix_millis() / 1_000;
                    super::inspector::run::compact_provider_limits_summary(limits, now_secs)
                });
                let mut card = settings_card().child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme::foreground())
                                        .child(provider.display_name.clone()),
                                )
                                .child(div().text_xs().text_color(theme::muted()).child(detail))
                                .when_some(limits_line, |col, line| {
                                    col.child(
                                        div()
                                            .mt_1()
                                            .text_xs()
                                            .text_color(theme::accent())
                                            .child(line),
                                    )
                                }),
                        )
                        .child(settings_status_pill(status, positive)),
                );
                if api_key_configurable {
                    let mut actions = div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .pb_3();
                    if let Some(input) = self.provider_api_key_inputs.get(&provider.id) {
                        actions = actions.child(
                            focusable_input(
                                input,
                                KitInput::new(input)
                                    .id(format!("provider-api-key-input-{}", provider.id.as_str()))
                                    .content_type(InputContentType::Password)
                                    .small(),
                            )
                            .flex_1()
                            .min_w(px(160.)),
                        );
                    }
                    let save_id = provider_id.clone();
                    actions = actions.child(
                        Button::new(format!("configure-api-key-{}", provider.id.as_str()))
                            .label("Save key")
                            .small()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.configure_api_key_provider(save_id.clone(), window, cx);
                            })),
                    );
                    if configured {
                        let remove_id = provider_id.clone();
                        actions = actions.child(
                            Button::new(format!("remove-api-key-{}", provider.id.as_str()))
                                .label("Remove key")
                                .danger()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_api_key_provider(remove_id.clone(), cx);
                                })),
                        );
                    }
                    card = card.child(actions);
                    if let Some(status) = self.provider_setup_status.get(&provider.id) {
                        card = card.child(
                            div()
                                .id(format!("provider-setup-status-{}", provider.id.as_str()))
                                .px_4()
                                .pb_2()
                                .text_xs()
                                .text_color(theme::muted())
                                .child(status.clone()),
                        );
                    }
                }
                if configured {
                    let node_id = self
                        .providers_node_id
                        .clone()
                        .unwrap_or_else(|| self.default_backend_node_id.clone());
                    card = card.child(
                        div().px_4().pb_3().child(
                            Button::new(format!(
                                "refresh-provider-models-{}",
                                provider.id.as_str()
                            ))
                            .label("Refresh models")
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.refresh_models_for_node_async(node_id.clone(), cx);
                                },
                            )),
                        ),
                    );
                }
                // Only a provider this pane can also add is removable: a
                // built-in provider's configuration belongs to the worker.
                if provider.kind == loom_model::ProviderKind::OpenAiCompatible {
                    let remove_id = provider_id.clone();
                    card = card.child(
                        div().px_4().pb_3().child(
                            Button::new(format!("remove-provider-{}", provider.id.as_str()))
                                .label("Remove provider")
                                .danger()
                                .xsmall()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_provider(remove_id.clone(), cx);
                                })),
                        ),
                    );
                }
                body = body.child(card);
            }
        }
        body = body.child(self.render_provider_add_form(cx));
        body.into_any_element()
    }

    /// The form that registers an OpenAI-compatible provider such as OpenCode Go
    /// or OpenCode Zen. Its API key is saved afterwards with the row the new
    /// provider gets, so no separate key mechanism exists.
    fn render_provider_add_form(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let mut card = settings_card().child(
            div()
                .px_4()
                .pt_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(theme::foreground())
                        .child("Add an OpenAI-compatible provider"),
                )
                .child(div().text_xs().text_color(theme::muted()).child(
                    "OpenCode Go, OpenCode Zen, or another gateway. Save its API key \
                             after it is added.",
                )),
        );
        let mut fields = div().w_full().flex().flex_col().gap_2().px_4().py_3();
        for (label, id, input) in [
            (
                "Provider id",
                "provider-add-id",
                self.provider_add_form.id.as_ref(),
            ),
            (
                "Endpoint",
                "provider-add-endpoint",
                self.provider_add_form.endpoint.as_ref(),
            ),
            (
                "Models",
                "provider-add-models",
                self.provider_add_form.models.as_ref(),
            ),
        ] {
            if let Some(input) = input {
                fields = fields.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_xs().text_color(theme::muted()).child(label))
                        .child(focusable_input(
                            input,
                            KitInput::new(input).id(format!("{id}-input")).small(),
                        )),
                );
            }
        }
        card = card.child(fields).child(
            div().px_4().pb_3().child(
                Button::new("add-openai-compatible-provider")
                    .label("Add provider")
                    .small()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.add_openai_compatible_provider(cx);
                    })),
            ),
        );
        if let Some(status) = &self.provider_add_form.status {
            card = card.child(
                div()
                    .id("provider-add-status")
                    .px_4()
                    .pb_3()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(status.clone()),
            );
        }
        card.into_any_element()
    }
}
