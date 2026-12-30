use crate::collaboration::addressing_for;
use crate::view::runs::SessionRunPresentation;

use super::*;

impl LoomView {
    pub(crate) fn render_composer(
        &mut self,
        layout: ResponsiveLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.awaits_sign_in() {
            return self.render_sign_in_prompt(layout, cx).into_any_element();
        }
        let permissions = self.session_permissions();
        let presentation = self.session_run_presentation();
        let composer = self
            .composer_input
            .as_ref()
            .expect("composer input initialized before rendering");
        let value = composer.read(cx).value().to_string();
        // A leading `@` mention decides the recipient, so the draft itself is
        // the control and no mode can be left set from an earlier message.
        let addressing = addressing_for(&value, &self.collaboration.roster);
        let placeholder = if !permissions.can_act {
            "Observers can read this session but not send messages"
        } else if addressing.to_people {
            "Message the people in this session (not sent to the agent)..."
        } else if presentation.has_pending_input {
            "Answer the agent question..."
        } else if self.session.sending_message {
            "Sending direction..."
        } else if self.active_run_id.is_some() {
            "Send follow-up direction, or @name to message people..."
        } else {
            "Describe a task, @name to message people, or type / for commands"
        };
        if self.composer_placeholder.as_deref() != Some(placeholder) {
            composer.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
            self.composer_placeholder = Some(placeholder.to_owned());
            // Store the last presented placeholder so updating the component
            // does not keep invalidating the view on every render.
            // This is presentation state only; the text stays in InputState.
        }
        let height = composer_height(&value, layout.phone);
        let view = cx.entity();
        let completion_rows = match &self.session.composer_completion {
            Some(completion) if completion.kind == CompletionKind::Command => {
                commands_matching(&completion.query)
                    .into_iter()
                    .map(|command| {
                        (
                            format!("/{}", command.name),
                            command.title.to_owned(),
                            command.description.to_owned(),
                        )
                    })
                    .collect::<Vec<_>>()
            }
            Some(completion) if completion.kind == CompletionKind::Person => self
                .people_completion_candidates(&completion.query)
                .into_iter()
                .map(|(name, detail)| (format!("@{name}"), name, detail))
                .collect::<Vec<_>>(),
            Some(completion) => self
                .file_completion_candidates()
                .into_iter()
                .filter(|path| path.contains(&completion.query))
                .map(|path| (format!("@{path}"), path, String::new()))
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        // The composer is a card centred under the transcript column rather
        // than a band across the pane, so the conversation reads as one page.
        let column = div()
            .w_full()
            .max_w(TIMELINE_CONTENT_MAX_WIDTH)
            .flex()
            .flex_col()
            .when_some(self.status_banner.clone(), |element, banner| {
                element.child(self.render_status_banner(&banner, cx))
            })
            .when_some(self.collaboration.conflict.clone(), |element, conflict| {
                element.child(
                    div()
                        .id("run-conflict-notice")
                        .test_support()
                        .w_full()
                        .mb_2()
                        .px_3()
                        .py_2()
                        .rounded_sm()
                        .bg(theme::info_surface())
                        .text_color(theme::info())
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::warning())
                                        .child(conflict.heading()),
                                )
                                .child(div().text_sm().child(conflict.message())),
                        )
                        .child(
                            Button::new("dismiss-run-conflict")
                                .label("Dismiss")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.collaboration.conflict = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(!self.queued_for_active_session().is_empty(), |element| {
                let queued = self.queued_for_active_session();
                let live = self.run_can_interrupt();
                let count = queued.len();
                let heading = if live {
                    if count == 1 {
                        "Queued: the agent reads it at its next step".to_owned()
                    } else {
                        format!("{count} queued: the agent reads them at its next step")
                    }
                } else {
                    "Queued: delivered when the run continues".to_owned()
                };
                element.child(
                    div()
                        .id("queued-directions")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(heading.clone())
                        .w_full()
                        .mb_2()
                        .px_3()
                        .py_2()
                        .rounded_sm()
                        .bg(theme::surface())
                        .border_l_2()
                        .border_color(theme::accent())
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_xs()
                                        .text_color(theme::accent())
                                        .child(heading),
                                )
                                .child(
                                    Button::new("cancel-queued-directions")
                                        .label("Cancel")
                                        .accessibility_label(
                                            "Cancel the queued messages and edit them again",
                                        )
                                        .ghost()
                                        .when(layout.touch, |button| button.h(layout.control_size()))
                                        .when(!layout.touch, |button| button.small())
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.cancel_queued_directions(cx)
                                        })),
                                )
                                .when(live, |row| {
                                    row.child(
                                        Button::new("send-queued-now")
                                            .label("Interrupt and send now")
                                            .accessibility_label(
                                                "Interrupt the agent and send the queued messages now",
                                            )
                                            .when(layout.touch, |button| {
                                                button.h(layout.control_size())
                                            })
                                            .when(!layout.touch, |button| button.small())
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.force_queued_directions(cx)
                                            })),
                                    )
                                }),
                        )
                        .children(queued.into_iter().enumerate().map(|(index, direction)| {
                            div()
                                .id(("queued-direction", index))
                                .test_support()
                                .text_sm()
                                .text_color(theme::foreground())
                                .line_clamp(2)
                                .child(direction.text.clone())
                        })),
                )
            })
            .when_some(self.offline_strip(), |element, text| {
                let queued = self.connectivity.offline_queue.count_for(self.active_session.id) > 0;
                element.child(
                    div()
                        .id("offline-strip")
                        .test_support()
                        .w_full()
                        .mb_2()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(theme::warning_surface())
                        .text_color(theme::warning())
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w(px(0.)).text_xs().child(text))
                        .when(queued, |strip| {
                            strip.child(
                                Button::new("discard-offline-prompts")
                                    .label("Discard queued")
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.discard_offline_prompts(cx);
                                    })),
                            )
                        }),
                )
            })
            .child(self.render_run_status(layout).when(
                layout.phone && permissions.can_act,
                |row| {
                    row.children(self.render_run_control_buttons(&presentation, layout, cx))
                        .when(presentation.can_stop, |row| {
                            row.child(
                                Button::new("interrupt-run")
                                    .label("Stop")
                                    .danger()
                                    .small()
                                    .h(px(32.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.interrupt_active_run(cx);
                                    })),
                            )
                        })
                },
            ))
            .when_some(self.session.composer_completion.clone(), |element, completion| {
                element.child(
                    div()
                        .id("composer-completions")
                        .test_support()
                        .w_full()
                        .max_h(if layout.phone { px(180.) } else { px(240.) })
                        .overflow_y_scroll()
                        .rounded_lg()
                        .bg(theme::background())
                        .border_1()
                        .border_color(theme::border_strong())
                        .mb_2()
                        .children(completion_rows.into_iter().enumerate().map(
                            |(index, (insert, title, description))| {
                                let selected = index == completion.selected;
                                let view = view.clone();
                                div()
                                    .id(("completion-row", index))
                                    .px_3()
                                    .py_1()
                                    .when(layout.touch, |el| el.min_h(px(44.)))
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .cursor_pointer()
                                    .when(selected, |element| element.bg(theme::active()))
                                    .hover(|style| style.bg(theme::active()))
                                    .child(
                                        div()
                                            .font_family(mono_font())
                                            .text_sm()
                                            .text_color(theme::accent())
                                            .child(insert),
                                    )
                                    .child(div().text_xs().text_color(theme::foreground()).child(title))
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::muted())
                                            .child(description),
                                    )
                                    .on_click(move |_, window, cx| {
                                        view.update(cx, |this, cx| {
                                            if let Some(completion) =
                                                this.session.composer_completion.as_mut()
                                            {
                                                completion.selected = index;
                                            }
                                            this.accept_composer_completion(window, cx);
                                        });
                                    })
                            },
                        )),
                )
            })
            .child(
                div()
                    .id("composer-input-box")
                    .test_support()
                    .w_full()
                    .rounded_xl()
                    .bg(theme::raised())
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_color(theme::foreground())
                    .child(
                        div()
                            .id("composer-field")
                            .test_support()
                            .p_3()
                            // The wrapper, not only the text element, is the
                            // field's tap target: a tap on the padding must
                            // start editing and request the virtual keyboard
                            // inside the tap's user gesture without duplicating
                            // the inner textarea's own touch keyboard request.
                            .cursor_text()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.focus_composer_on_tap(window, cx);
                                }),
                            )
                            .child(
                                Textarea::new(composer)
                                    .aria_label(placeholder)
                                    .disabled(!permissions.can_act)
                                    .h(px(height))
                                    .appearance(false)
                                    .bordered(false),
                            ),
                    )
                    .when(layout.phone && permissions.can_act, |box_el| {
                        box_el.when_some(addressing.hint(), |box_el, hint| {
                            box_el.child(div().px_3().pb_1().child(self.render_recipient_hint(hint)))
                        })
                    })
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .flex()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .items_center()
                                    .gap_1()
                                    .min_w(px(0.))
                                    .when(!layout.phone && permissions.can_act, |element| {
                                        element.when_some(addressing.hint(), |element, hint| {
                                            element.child(self.render_recipient_hint(hint))
                                        })
                                    })
                                    .child(self.render_model_picker(layout, window, cx))
                                    .child(
                                        Button::new("open-command-palette")
                                            .icon(Icon::new(command_palette_icon()))
                                            .ghost()
                                            .when(layout.touch, |button| {
                                                button
                                                    .large()
                                                    .h(layout.control_size())
                                                    .w(layout.control_size())
                                            })
                                            .when(!layout.touch, |button| button.xsmall())
                                            .tooltip(format!(
                                                "Command palette ({})",
                                                command_palette_shortcut_label()
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_command_palette(cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_2()
                                    .when(!layout.phone && permissions.can_act, |element| {
                                        element.children(self.render_run_control_buttons(
                                            &presentation,
                                            layout,
                                            cx,
                                        ))
                                    })
                                    .when(
                                        !layout.phone && presentation.can_stop && permissions.can_act,
                                        |element| {
                                            element.child(
                                                Button::new("interrupt-run")
                                                    .label("Stop")
                                                    .danger()
                                                    .when(layout.touch, |button| {
                                                        button.small().h(layout.control_size())
                                                    })
                                                    .when(!layout.touch, |button| button.small())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.interrupt_active_run(cx);
                                                    })),
                                            )
                                        },
                                    )
                                    .child(
                                        Button::new("send-message")
                                            .icon(Icon::new(AssetIconName::ArrowUp))
                                            .primary()
                                            .when(layout.touch, |button| {
                                                button
                                                    .large()
                                                    .h(layout.control_size())
                                                    .w(layout.control_size())
                                            })
                                            .when(!layout.touch, |button| button.small())
                                            .tooltip(if addressing.to_people {
                                                "Send to people (Enter)"
                                            } else {
                                                "Send to agent (Enter)"
                                            })
                                            .disabled(!permissions.can_act)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.submit_composer(cx);
                                            })),
                                    ),
                            ),
                    ),
            );
        div()
            .w_full()
            .px_3()
            .pt_2()
            // Reserve the space hidden by an on-screen keyboard so the field
            // and send action stay visible while typing on mobile.
            .pb(px(16.) + bottom_occlusion(window))
            .window_rounded_conversation()
            .bg(theme::background())
            .flex()
            .justify_center()
            .child(column)
            .into_any_element()
    }

    /// The sign-in prompt that stands in for the composer on a pre-login
    /// connection, which may read, sign in, and do nothing else.
    fn render_sign_in_prompt(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let node_id = self.active_node_id().to_owned();
        // A remembered person is a hint only: the connection cannot resume an
        // identity, so the prompt names them and still starts a device flow.
        let remembered = self.remembered_identity(&node_id);
        let message = remembered.map_or_else(
            || "Sign in to this worker to send messages and start runs.".to_owned(),
            |identity| format!("Sign in again as {}", identity.display_name),
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("composer-sign-in-message")
                    .test_support()
                    .aria_label(message.clone())
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(message),
            )
            .child(
                div()
                    .id("composer-sign-in-note")
                    .test_support()
                    .aria_label(self.sign_in_retention_note(&node_id))
                    .text_xs()
                    .text_color(theme::muted())
                    .child(self.sign_in_retention_note(&node_id)),
            );
        if self.offers_github_sign_in() {
            body = body.child(
                Button::new("composer-sign-in-github")
                    .label("Sign in with GitHub")
                    .primary()
                    .when(layout.touch, |button| button.h(layout.control_size()))
                    .when(!layout.touch, |button| button.small())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.begin_identity_sign_in(node_id.clone(), cx);
                    })),
            );
        } else {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("This worker does not offer GitHub sign-in."),
            );
        }
        div()
            .id("composer-sign-in-prompt")
            .test_support()
            .w_full()
            .px_3()
            .pt_3()
            .pb(px(12.))
            .window_rounded_conversation()
            .bg(theme::surface())
            .border_t_1()
            .border_color(theme::border())
            .when_some(self.status_banner.clone(), |element, banner| {
                element.child(self.render_status_banner(&banner, cx))
            })
            .child(body)
            .into_any_element()
    }

    /// Pause, Resume, and Retry for the active run, shown only in the states
    /// the server accepts them.
    fn render_run_control_buttons(
        &self,
        presentation: &SessionRunPresentation,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> Vec<Button> {
        let mut buttons = Vec::new();
        let candidates = [
            (
                presentation.can_pause,
                "pause-run",
                "Pause",
                loom_core::RunControlAction::Pause,
            ),
            (
                presentation.can_resume,
                "resume-run",
                "Resume",
                loom_core::RunControlAction::Resume,
            ),
            (
                presentation.can_retry,
                "retry-run",
                "Retry",
                loom_core::RunControlAction::Retry,
            ),
        ];
        for (visible, id, label, action) in candidates {
            if !visible {
                continue;
            }
            buttons.push(
                Button::new(id)
                    .label(label)
                    .outline()
                    .when(layout.phone, |button| button.small().h(px(32.)))
                    .when(!layout.phone && layout.touch, |button| {
                        button.small().h(layout.control_size())
                    })
                    .when(!layout.touch, |button| button.small())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.control_run(action.clone(), cx);
                    })),
            );
        }
        buttons
    }

    /// The recipient the draft's leading mention selects, shown as a passive
    /// hint so peer chat is never a hidden mode: the text decides.
    ///
    /// Only a people route reaches this, because a draft to the agent is the
    /// default and announces nothing, so the hint always reads as the people
    /// colour.
    fn render_recipient_hint(&self, hint: String) -> impl IntoElement {
        div()
            .id("composer-recipient-hint")
            .test_support()
            .text_xs()
            .text_color(theme::info())
            .child(hint)
    }

    /// A dismissible banner for the latest operational status or backend error.
    /// Kept out of the conversation timeline so it does not read as a message.
    ///
    /// A connectivity failure reads as plain language here, with its raw code
    /// and message one disclosure away and a real retry control beside it. An
    /// operation error keeps the operation and code in its heading, because
    /// there the worker did answer.
    fn render_status_banner(
        &self,
        note: &SystemNote,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let (surface, accent, text_color) = match note.tone {
            SystemTone::Error => (theme::surface(), theme::danger(), theme::foreground()),
            SystemTone::Neutral => (theme::control(), theme::muted(), theme::muted()),
        };
        let details = note.details.clone();
        // The label follows the reconnecting state: a spent schedule asks for a
        // retry rather than offering one that is already running.
        let retry_label = self
            .connectivity
            .reconnecting
            .as_ref()
            .map_or("Retry", Reconnecting::retry_label);
        div()
            .id("status-banner")
            .test_support()
            .w_full()
            .mb_2()
            .px_3()
            .py_2()
            .rounded_sm()
            .bg(surface)
            .text_color(text_color)
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .when_some(note.heading.clone(), |element, heading| {
                        element.child(div().text_xs().text_color(accent).child(heading))
                    })
                    // TextView, not a plain div, so the message can be selected
                    // and copied.
                    .child(render_timeline_text(
                        "status-banner-text".to_owned(),
                        note.text.clone(),
                        text_color,
                    ))
                    .when_some(note.progress.clone(), |element, progress| {
                        element.child(div().mt_1().text_xs().text_color(accent).child(progress))
                    })
                    .when_some(details.clone(), |element, raw| {
                        element.child(
                            div()
                                .mt_1()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("status-banner-details")
                                        .label(if self.status_details_open {
                                            "Hide details"
                                        } else {
                                            "Details"
                                        })
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_status_details(cx)
                                        })),
                                )
                                .child(
                                    Button::new("status-banner-copy-details")
                                        .icon(Icon::new(AssetIconName::Copy))
                                        .ghost()
                                        .xsmall()
                                        .tooltip("Copy error details")
                                        .accessibility_label("Copy error details")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                raw.clone(),
                                            ));
                                        }),
                                )
                                .when(self.status_details_open, |row| {
                                    row.child(div().text_xs().font_family(mono_font()).child(
                                        render_timeline_text(
                                            "status-banner-details-text".to_owned(),
                                            // A fence keeps the raw text literal.
                                            format!("```\n{}\n```", details.unwrap_or_default()),
                                            text_color,
                                        ),
                                    ))
                                }),
                        )
                    })
                    .when(note.retryable, |element| {
                        element.child(
                            div().mt_1().child(
                                Button::new("status-banner-retry")
                                    .label(retry_label)
                                    .small()
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.retry_status_action(cx)),
                                    ),
                            ),
                        )
                    }),
            )
            .child(
                Button::new("dismiss-status-banner")
                    .icon(Icon::new(IconName::Close))
                    .ghost()
                    .xsmall()
                    .accessibility_label("Dismiss message")
                    .on_click(cx.listener(|view, _, _, cx| view.dismiss_status_banner(cx))),
            )
            .into_any_element()
    }

    pub(crate) fn render_command_palette(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = self
            .command_palette_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let matches = commands_matching(&query);
        let view = cx.entity();
        let phone = layout.phone;
        let touch = layout.touch;
        let rows = matches
            .into_iter()
            .enumerate()
            .map(|(index, command)| {
                let selected = index == self.command_palette_selection;
                let name = command.name;
                let view = view.clone();
                div()
                    .id(("palette-row", index))
                    .px_3()
                    .py_2()
                    .when(touch, |el| el.min_h(px(44.)))
                    .flex()
                    .items_center()
                    .gap_3()
                    .cursor_pointer()
                    .when(selected, |element| element.bg(theme::active()))
                    .hover(|style| style.bg(theme::active()))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(command.title),
                    )
                    .when(!phone, |element| {
                        element.when_some(command.shortcut, |element, shortcut| {
                            element.child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(command_shortcut_label(shortcut)),
                            )
                        })
                    })
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.command_palette_open = false;
                            this.command_palette_selection = 0;
                            this.run_command(name, None, cx);
                        });
                    })
            })
            .collect::<Vec<_>>();
        let keyboard_padding = bottom_occlusion(window);
        let available_list_h = if phone {
            let visible_h = window.fully_visible_bounds().size.height;
            (visible_h - px(96.)).clamp(px(140.), px(320.))
        } else {
            px(360.)
        };
        div()
            .id("command-palette-backdrop")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .px_3()
            .when(phone, |el| el.pt_4().pb(px(16.) + keyboard_padding))
            .when(!phone, |el| el.pt(px(110.)).pb(px(16.) + keyboard_padding))
            .flex()
            .items_start()
            .justify_center()
            .window_rounded()
            .bg(gpui_kit::hsla(0., 0., 0., 0.5))
            .on_click(cx.listener(|this, _, _, cx| this.close_command_palette(cx)))
            .child(
                div()
                    .id("command-palette")
                    .test_support()
                    .w_full()
                    .max_w(px(560.))
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .bg(theme::control())
                    .border_1()
                    .border_color(theme::border_strong())
                    .shadow_lg()
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_b_1()
                            .border_color(theme::active())
                            .when_some(self.command_palette_input.clone(), |row, input| {
                                row.cursor_text()
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        focus_input_on_tap(&input, window, cx)
                                    })
                            })
                            .child(
                                Icon::new(command_palette_icon())
                                    .size_4()
                                    .text_color(theme::muted()),
                            )
                            .child(div().flex_1().when_some(
                                self.command_palette_input.as_ref(),
                                |element, input| {
                                    element.child(KitInput::new(input).id("command-palette-input"))
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("command-palette-list")
                            .max_h(available_list_h)
                            .overflow_y_scroll()
                            .children(rows),
                    ),
            )
    }
}
