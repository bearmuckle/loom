use super::*;
use gpui_kit::Anchor;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::ButtonCustomVariant;
use gpui_kit::component::link::Link;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::separator::Separator;

impl Render for LoomView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_rem_size(px(
            BASE_FONT_SIZE * self.font_scale_percent as f32 / DEFAULT_FONT_SCALE_PERCENT as f32
        ));
        window.set_window_title(&format!("Loom - {}", self.active_session.name));
        crate::theme::sync_window_corners(window, cx);
        self.ensure_settings_state(window, cx);
        #[cfg(not(target_family = "wasm"))]
        if self.setup.is_some() {
            window.set_window_title("Loom - Set up a worker");
            return self.render_worker_setup(window, cx);
        }
        self.fetch_open_tool_details(cx);
        // The client-drawn strip below is this window's title bar, so full
        // screen removes it. Simple (borderless) full screen removes it too.
        let window_title_bar_visible = !cfg!(target_family = "wasm")
            && !(window.is_fullscreen() || window.is_simple_fullscreen());
        #[cfg(target_family = "wasm")]
        if !self.browser_window_initialized {
            self.browser_window_initialized = true;
            self.observe_system_appearance(window, cx);
            self.composer_focus_handle.focus(window, cx);
            let theme = self.theme_choice;
            self.select_theme(theme, window, cx);
        }
        if self.shortcut_interceptor.is_none() {
            // Keystrokes are dispatched along the focus path, so a view-level
            // handler stops working whenever focus is lost (for example after
            // the command palette input is torn down). Intercept them globally
            // so these shortcuts always fire.
            let view = cx.entity().downgrade();
            self.shortcut_interceptor = Some(cx.intercept_keystrokes(move |event, window, cx| {
                let modifiers = event.keystroke.modifiers;
                let primary = modifiers.platform || modifiers.control;
                let key = event.keystroke.key.as_str();
                // The browser client draws no native window chrome, so it
                // leaves F11 to the browser's own full screen.
                #[cfg(not(target_family = "wasm"))]
                let full_screen_shortcut =
                    key == "f11" && !primary && !modifiers.alt && !modifiers.shift;
                #[cfg(target_family = "wasm")]
                let full_screen_shortcut = false;
                if primary && modifiers.shift && key.eq_ignore_ascii_case("p") {
                    let _ = view.update(cx, |view, cx| view.toggle_command_palette(cx));
                    cx.stop_propagation();
                } else if key == "escape" {
                    let _ = view.update(cx, |view, cx| {
                        if view.handle_escape(cx) {
                            cx.stop_propagation();
                        }
                    });
                } else if primary && !modifiers.shift && key.eq_ignore_ascii_case("b") {
                    // Advertised by the "Toggle review panel" command.
                    let _ = view.update(cx, |view, cx| view.run_command("review", None, cx));
                    cx.stop_propagation();
                } else if primary && key == "," {
                    // Advertised by the "Settings" command.
                    let _ = view.update(cx, |view, cx| view.run_command("settings", None, cx));
                    cx.stop_propagation();
                } else if full_screen_shortcut {
                    window.toggle_fullscreen();
                    // The view hides its own title-bar strip in full screen, so
                    // it redraws without waiting for the platform's resize frame.
                    let _ = view.update(cx, |_, cx| cx.notify());
                    cx.stop_propagation();
                }
            }));
        }
        if self.composer_input.is_none() {
            let input = cx.new(|cx| TextareaState::new(window, cx));
            // On desktop, auto-focus the composer so typing starts immediately;
            // on touch viewports skip initial focus so the page loads in
            // reading mode without priming the mobile software keyboard.
            if !responsive_layout_for(window).touch {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => view.refresh_composer_completion(cx),
                    InputEvent::PressEnter { shift: false, .. } => {
                        if view.session.composer_completion.is_some() {
                            view.pending_completion_accept = true;
                            cx.notify();
                        } else {
                            view.submit_composer(cx);
                        }
                    }
                    _ => {}
                },
            ));
            self.composer_input = Some(input);
        }
        if self.clear_composer_on_render {
            if let Some(input) = self.composer_input.as_ref() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.clear_composer_on_render = false;
        }
        if let Some(draft) = self.sync_composer_draft_on_render.take()
            && let Some(input) = self.composer_input.as_ref()
        {
            input.update(cx, |state, cx| state.set_value(draft, window, cx));
        }
        // A refused send hands the text back so the person can review the run
        // and send again without retyping it. Only an empty composer is
        // refilled, so newer typing is never overwritten.
        if let Some(draft) = self.collaboration.restore_draft.take()
            && let Some(input) = self.composer_input.as_ref()
            && input.read(cx).value().trim().is_empty()
        {
            input.update(cx, |state, cx| state.set_value(draft, window, cx));
        }
        if self.pending_completion_accept {
            self.pending_completion_accept = false;
            self.accept_composer_completion(window, cx);
        }
        if self.command_palette_open && self.command_palette_input.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or search…"));
            input.update(cx, |state, cx| state.focus(window, cx));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => view.confirm_command_palette(cx),
                    _ => {}
                },
            ));
            self.command_palette_input = Some(input);
        } else if !self.command_palette_open && self.command_palette_input.is_some() {
            if let Some(input) = self.command_palette_input.as_ref() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.command_palette_input = None;
        }
        if self.session_filter_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter projects…"));
            self.input_subscriptions
                .push(cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
            self.session_filter_input = Some(input);
        }
        if self.review_filter_input.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Filter changed files…"));
            self.input_subscriptions
                .push(cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
            self.review_filter_input = Some(input);
        }
        if self.node_input_state.is_none() {
            let initial_value = self.node_input_initial.clone();
            let placeholder = if cfg!(target_family = "wasm") {
                "ws://host:port/ws or wss://host:port/ws"
            } else {
                "ws://127.0.0.1:8765/ws or ssh://user@host"
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(initial_value)
            });
            if self.settings_section() == Some(SettingsSection::Workers) {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        if view.worker_connect_error.take().is_some() {
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => view.connect_worker_node(cx),
                    _ => {}
                },
            ));
            self.node_input_state = Some(input);
        }
        if self.node_token_input_state.is_none() {
            let initial_token = self.node_token_initial.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Access token (optional)")
                    .default_value(initial_token)
                    .masked(true)
            });
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        if view.worker_connect_error.take().is_some() {
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => view.connect_worker_node(cx),
                    _ => {}
                },
            ));
            self.node_token_input_state = Some(input);
        }
        if self.clear_node_on_render {
            if let Some(input) = self.node_input_state.as_ref() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            if let Some(input) = self.node_token_input_state.as_ref() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.clear_node_on_render = false;
        }
        if self.access_note_input.is_none() {
            let input = cx
                .new(|cx| InputState::new(window, cx).placeholder("Optional note for the owners"));
            self.access_note_input = Some(input);
        }
        self.sync_access_deny_inputs(window, cx);
        if std::mem::take(&mut self.clear_access_note)
            && let Some(input) = self.access_note_input.as_ref()
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        if let Some(request_id) = self.clear_access_deny_reason.take()
            && let Some(input) = self.access_deny_inputs.get(&request_id)
        {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        #[cfg(target_family = "wasm")]
        if crate::view::offline::browser_shows_connection_card(
            self.browser_starting,
            self.connected,
            !self.sessions.is_empty(),
        ) {
            return self.render_startup_screen(window, cx);
        }
        if self.dialogs.rename.is_some() && self.dialogs.rename_input.is_none() {
            let initial_value = self
                .dialogs
                .rename
                .as_ref()
                .map(|dialog| dialog.input.clone())
                .unwrap_or_default();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(initial_value)
                    .placeholder("Session name")
            });
            input.update(cx, |state, cx| state.focus(window, cx));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.confirm_rename(cx);
                    }
                },
            ));
            self.dialogs.rename_input = Some(input);
        }
        if self.dialogs.sub_project.is_some() && self.dialogs.sub_project_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Sub project name"));
            input.update(cx, |state, cx| state.focus(window, cx));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.confirm_sub_project(cx);
                    }
                },
            ));
            self.dialogs.sub_project_input = Some(input);
        }
        if self.settings_section() == Some(SettingsSection::Providers) {
            for provider in self
                .providers
                .iter()
                .filter(|provider| provider.api_key_configurable)
            {
                if !self.provider_api_key_inputs.contains_key(&provider.id) {
                    let placeholder = format!("{} API key", provider.display_name);
                    self.provider_api_key_inputs.insert(
                        provider.id.clone(),
                        cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder(placeholder)
                                .masked(true)
                        }),
                    );
                }
            }
            let listed = self
                .providers
                .iter()
                .map(|provider| provider.id.clone())
                .collect::<std::collections::BTreeSet<_>>();
            self.provider_api_key_inputs
                .retain(|provider_id, _| listed.contains(provider_id));
            self.sync_provider_add_form(window, cx);
        } else {
            for input in self.provider_api_key_inputs.values() {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.provider_api_key_inputs.clear();
            self.provider_setup_status.clear();
            self.clear_provider_add_form();
        }
        if let Some(path) = self.source_discovery.pending_source_path.take() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(path)
                    .placeholder("Absolute folder path")
            });
            input.update(cx, |state, cx| state.focus(window, cx));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.confirm_source_dialog(cx);
                    }
                },
            ));
            self.dialogs.source_path_input = Some(input);
        }
        if self
            .dialogs
            .source
            .as_ref()
            .is_some_and(|dialog| dialog.choice == SessionSourceChoice::LocalDirectory)
            && self.dialogs.source_path_input.is_none()
            && self.source_discovery.pending_source_path.is_none()
        {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Absolute folder path"));
            input.update(cx, |state, cx| state.focus(window, cx));
            self.input_subscriptions.push(cx.subscribe(
                &input,
                |view, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        view.confirm_source_dialog(cx);
                    }
                },
            ));
            self.dialogs.source_path_input = Some(input);
        }
        if self.dialogs.source.as_ref().is_some_and(|dialog| {
            dialog.choice == SessionSourceChoice::GitHub && dialog.filter_subscription.is_none()
        }) {
            let filter = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Search GitHub repositories (2+ characters)")
            });
            filter.update(cx, |state, cx| state.focus(window, cx));
            let subscription = cx.subscribe(&filter, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.on_repository_search_changed(cx);
                }
            });
            self.dialogs.repository_filter_input = Some(filter);
            if let Some(dialog) = &mut self.dialogs.source {
                dialog.filter_subscription = Some(subscription);
            }
        }
        self.observe_page_visibility(window, cx);
        self.schedule_worker_node_poll(cx);
        // Project rows show the source each project was created from, so ask for
        // the ones the client does not know yet. The call is idempotent and
        // bounded, and issues nothing once every project has been asked about.
        self.refresh_session_source_labels(cx);
        self.sync_model_select_states(window, cx);
        self.schedule_run_poll(cx);
        self.schedule_workspace_feed_poll(cx);
        let view = cx.entity();
        let layout = responsive_layout_for(window);
        #[cfg(target_family = "wasm")]
        self.sync_browser_back_guard(layout, cx);
        // The left pane's rows are derived from the sessions and project
        // snapshots once per frame; the list itself only rebuilds when they
        // change.
        self.sync_project_list(layout, window, cx);
        let review_panel_visible = review_panel_is_visible(
            layout,
            self.review.open,
            self.sessions.len(),
            self.covering_surface(),
        );
        crate::theme::sync_conversation_corners(layout.phone, !review_panel_visible);
        let panel_layout = h_resizable("loom-sessionfs-panels")
            .with_handle_appearance(Rc::new(|handle, _, _| {
                let active = handle.is_active();
                let line = div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(2.))
                    .w(px(1.))
                    .bg(theme::border());
                let grip = div()
                    .w(px(5.))
                    .h(px(28.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(theme::accent())
                    .opacity(0.)
                    .group_hover("handle", |element| element.opacity(1.))
                    .when(active, |element| element.opacity(1.).h(px(40.)));
                Some(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .relative()
                                .w(px(5.))
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(line)
                                .child(grip),
                        )
                        .into_any(),
                )
            }))
            .children([
                resizable_panel()
                    .size(layout.sidebar_width)
                    .size_range(px(150.)..px(420.))
                    .flex_none()
                    .visible(!layout.phone)
                    .child(div().size_full().when(!layout.phone, |element| {
                        element.child(self.render_session_sidebar(&view, layout, window, cx))
                    })),
                resizable_panel().min_w(px(0.)).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(theme::background())
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.))
                            .items_center()
                            .gap_2()
                            .when(layout.phone, |element| {
                                element.child(
                                    header_icon_action(
                                        Button::new("open-session-drawer")
                                            .icon(Icon::new(AssetIconName::Menu))
                                            .ghost(),
                                        layout,
                                    )
                                    .accessibility_label("Projects")
                                    .tooltip("Projects")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.session_drawer_open = true;
                                        cx.notify();
                                    })),
                                )
                            })
                            // A phone header has no room beside its actions; the
                            // project drawer names the worker there instead.
                            .when(!layout.phone && !self.workers.entries.is_empty(), |element| {
                                element.child(self.render_session_worker_chip(cx))
                            })
                            .child(
                                session_header_title()
                                    .child(
                                        div()
                                            .truncate()
                                            .child(self.active_session.name.clone()),
                                    )
                                    .when_some(
                                        session_header_goal(self.active_session.goal.as_deref()),
                                        |element, goal| element.child(goal),
                                    )
                                    // The session's related issue or pull request,
                                    // derived from its own GitHub calls. It stays
                                    // inside the truncating title column, so it
                                    // cannot push the header actions at phone width.
                                    .when_some(
                                        self.header_session_reference().cloned(),
                                        |element, reference| {
                                            let label = reference.label();
                                            let chip_label = label.clone();
                                            let kind = reference.kind.label();
                                            let url = reference.url();
                                            element.child(
                                                div()
                                                    .id("session-header-reference")
                                                    .test_support()
                                                    .truncate()
                                                    .child(header_tooltip(
                                                        "session-header-reference-tooltip",
                                                        format!("Open {kind} {label}"),
                                                        Link::new("session-header-reference-link")
                                                            .text_xs()
                                                            .text_color(theme::muted())
                                                            .truncate()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Err(error) =
                                                                        open_external_url(&url)
                                                                    {
                                                                        this.record_status(format!(
                                                                            "Could not open {kind} {label} ({url}): {error}. The link text is shown here and can be copied."
                                                                        ));
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(chip_label),
                                                    )),
                                            )
                                        },
                                    )
                                    .when(!layout.phone, |element| {
                                        element.child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(theme::muted())
                                                .child({
                                                    let mut detail = self
                                                        .review
                                                        .vcs
                                                        .as_ref()
                                                        .map(|status| {
                                                            format!(
                                                                "{}  ·  {}",
                                                                status
                                                                    .branch
                                                                    .as_deref()
                                                                    .unwrap_or("detached"),
                                                                if status.clean {
                                                                    "clean"
                                                                } else {
                                                                    "modified"
                                                                }
                                                            )
                                                        })
                                                        .unwrap_or_else(|| {
                                                            let sources = self
                                                                .session_directories
                                                                .len()
                                                                + self.session_repositories.len();
                                                            match sources {
                                                                0 => "No source attached".to_owned(),
                                                                1 => "1 source".to_owned(),
                                                                count => format!("{count} sources"),
                                                            }
                                                        });
                                                    // The person this connection is
                                                    // signed in as, so the header
                                                    // says who is acting.
                                                    if let Some(identity) =
                                                        &self.collaboration.identity
                                                    {
                                                        detail.push_str(&format!(
                                                            "  ·  signed in as {}",
                                                            identity.display_name
                                                        ));
                                                    }
                                                    detail
                                                }),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        session_header_actions()
                            // On narrow phone viewports, collapse secondary
                            // project actions into a single overflow menu so
                            // the session title keeps readable horizontal room.
                            .when(layout.phone, |actions| {
                                let menu_view = view.clone();
                                let can_sub_project =
                                    self.has_header_project() && self.can_manage_sources();
                                let can_manage_sources = self.can_manage_sources();
                                let can_archive = self.has_header_archive();
                                let project_session_id = self.header_project_session_id();
                                let project_name = self.active_session.name.clone();
                                let repositories = self.session_repositories.clone();
                                let directories = self.session_directories.clone();
                                let selected_repository_id = self.selected_repository_id;
                                actions.child(
                                    header_icon_action(
                                        Button::new("session-more-actions")
                                            .icon(Icon::new(IconName::Ellipsis))
                                            .ghost(),
                                        layout,
                                    )
                                    .accessibility_label("Project actions")
                                    .tooltip("Project actions")
                                    .dropdown_menu(move |mut menu, _, _| {
                                        if can_sub_project {
                                            let sub_view = menu_view.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new("New sub project").on_click(
                                                    move |_, _, cx| {
                                                        sub_view.update(cx, |this, cx| {
                                                            this.begin_sub_project_dialog(cx);
                                                        });
                                                    },
                                                ),
                                            );
                                        }
                                        if can_manage_sources {
                                            let add_view = menu_view.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new("Add source…").on_click(
                                                    move |_, _, cx| {
                                                        add_view.update(cx, |this, cx| {
                                                            this.begin_source_dialog(
                                                                SessionSourceDialogPurpose::AddToSession,
                                                                cx,
                                                            );
                                                        });
                                                    },
                                                ),
                                            );
                                        }
                                        if !repositories.is_empty() || !directories.is_empty() {
                                            menu = menu.separator().label("Session sources");
                                            for repository in &repositories {
                                                let repository_id = repository.id;
                                                let select_view = menu_view.clone();
                                                let name = Path::new(&repository.source)
                                                    .file_name()
                                                    .map(|name| {
                                                        name.to_string_lossy()
                                                            .trim_end_matches(".git")
                                                            .to_owned()
                                                    })
                                                    .unwrap_or_else(|| repository.source.clone());
                                                menu = menu.item(
                                                    PopupMenuItem::new(format!("Review: {name}"))
                                                        .checked(
                                                            selected_repository_id
                                                                == Some(repository_id),
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            select_view.update(cx, |this, cx| {
                                                                this.select_session_repository(
                                                                    repository_id,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                );
                                            }
                                            for directory in &directories {
                                                if repositories.iter().any(|repo| {
                                                    repo.path == directory.path
                                                }) {
                                                    continue;
                                                }
                                                let name = Path::new(&directory.source)
                                                    .file_name()
                                                    .map(|name| {
                                                        name.to_string_lossy().into_owned()
                                                    })
                                                    .unwrap_or_else(|| directory.source.clone());
                                                menu = menu.label(format!("Folder: {name}"));
                                            }
                                        }
                                        if can_archive {
                                            let archive_view = menu_view.clone();
                                            let archive_name = project_name.clone();
                                            menu = menu.separator().item(
                                                PopupMenuItem::new("Archive project…").on_click(
                                                    move |_, _, cx| {
                                                        archive_view.update(cx, |this, cx| {
                                                            this.dialogs.archive_confirm = Some((
                                                                project_session_id,
                                                                archive_name.clone(),
                                                            ));
                                                            cx.notify();
                                                        });
                                                    },
                                                ),
                                            );
                                        }
                                        menu
                                    }),
                                )
                            })
                            // Constructive workspace actions sit on the left:
                            // branching a sub project and managing attached
                            // sources. Destructive archive is separated from
                            // them visually, spatially, and by confirmation.
                            .when(
                                !layout.phone
                                    && self.has_header_project()
                                    && self.can_manage_sources(),
                                |actions| {
                                    actions.child(
                                        header_icon_action(
                                            Button::new("new-sub-project")
                                                .icon(Icon::new(AssetIconName::Plus))
                                                .ghost(),
                                            layout,
                                        )
                                        .accessibility_label("New sub project")
                                        .tooltip("New sub project")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.begin_sub_project_dialog(cx);
                                        })),
                                    )
                                },
                            )
                            .when(!layout.phone, |actions| {
                                actions.child(
                                    header_icon_action(
                                        Button::new("session-sources")
                                            .icon(Icon::new(AssetIconName::ListTree))
                                            .ghost(),
                                        layout,
                                    )
                                    .accessibility_label("Session sources")
                                    .tooltip("Session sources")
                                    .dropdown_menu({
                                        let view = view.clone();
                                        let repositories = self.session_repositories.clone();
                                        let directories = self.session_directories.clone();
                                        let selected_repository_id = self.selected_repository_id;
                                        // Only owners attach or detach sources; others
                                        // review the checkouts already attached.
                                        let manage = self.can_manage_sources();
                                        move |mut menu, window, cx| {
                                            menu = menu.label("Session sources");
                                            let add_view = view.clone();
                                            if manage {
                                                menu = menu.item(
                                                    PopupMenuItem::new("Add source…").on_click(
                                                        move |_, _, cx| {
                                                            add_view.update(cx, |this, cx| {
                                                                this.begin_source_dialog(
                                                                    SessionSourceDialogPurpose::AddToSession,
                                                                    cx,
                                                                );
                                                            });
                                                        },
                                                    ),
                                                );
                                            }
                                            if directories.is_empty() && repositories.is_empty() {
                                                menu = menu.separator().label("No sources attached");
                                            } else {
                                                menu = menu.separator();
                                            }
                                            for directory in &directories {
                                                let detach_view = view.clone();
                                                let path = directory.path.clone();
                                                let root_repository = repositories
                                                    .iter()
                                                    .find(|repository| {
                                                        repository.path == directory.path
                                                    });
                                                let name = Path::new(&directory.source)
                                                    .file_name()
                                                    .map(|name| {
                                                        name.to_string_lossy().into_owned()
                                                    })
                                                    .unwrap_or_else(|| directory.source.clone());
                                                let label = if root_repository.is_some() {
                                                    format!("Git repository: {name}")
                                                } else {
                                                    format!("Folder: {name}")
                                                };
                                                let source_menu = PopupMenu::build(
                                                    window,
                                                    cx,
                                                    |mut menu, _, _| {
                                                        menu = menu.label(directory.source.clone());
                                                        if let Some(repository) = root_repository {
                                                            let repository_id = repository.id;
                                                            let select_view = view.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(
                                                                    "Select for review",
                                                                )
                                                                .checked(
                                                                    selected_repository_id
                                                                        == Some(repository_id),
                                                                )
                                                                .on_click(move |_, _, cx| {
                                                                    select_view.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.select_session_repository(
                                                                                repository_id,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                            );
                                                        }
                                                        if !manage {
                                                            return menu;
                                                        }
                                                        menu.item(
                                                            PopupMenuItem::new("Detach source")
                                                                .on_click(move |_, _, cx| {
                                                                    detach_view.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.detach_session_directory(
                                                                                path.clone(),
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                    },
                                                );
                                                menu = menu.item(PopupMenuItem::submenu(
                                                    label,
                                                    source_menu,
                                                ));
                                            }
                                            let other_repositories = repositories
                                                .iter()
                                                .filter(|repository| {
                                                    !directories.iter().any(|directory| {
                                                        directory.path == repository.path
                                                    })
                                                })
                                                .collect::<Vec<_>>();
                                            if !other_repositories.is_empty() {
                                                menu = menu.separator().label("Git repositories");
                                                for repository in other_repositories {
                                                    let repository_id = repository.id;
                                                    let select_view = view.clone();
                                                    let detach_view = view.clone();
                                                    let source_menu = PopupMenu::build(
                                                        window,
                                                        cx,
                                                        |menu, _, _| {
                                                            let menu = menu
                                                                .label(repository.source.clone())
                                                                .item(
                                                                    PopupMenuItem::new(
                                                                        "Select for review",
                                                                    )
                                                                    .checked(
                                                                        selected_repository_id
                                                                            == Some(repository_id),
                                                                    )
                                                                    .on_click(move |_, _, cx| {
                                                                        select_view.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.select_session_repository(
                                                                                    repository_id,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    }),
                                                                );
                                                            if !manage {
                                                                return menu;
                                                            }
                                                            menu.item(
                                                                PopupMenuItem::new("Detach source")
                                                                    .on_click(move |_, _, cx| {
                                                                        detach_view.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.detach_session_repository(
                                                                                    repository_id,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    }),
                                                            )
                                                        },
                                                    );
                                                    let name = Path::new(&repository.source)
                                                        .file_name()
                                                        .map(|name| {
                                                            // The recorded source is the
                                                            // clone URL or path, so drop
                                                            // its `.git` suffix.
                                                            name.to_string_lossy()
                                                                .trim_end_matches(".git")
                                                                .to_owned()
                                                        })
                                                        .unwrap_or_else(|| {
                                                            repository.source.clone()
                                                        });
                                                    menu = menu.item(PopupMenuItem::submenu(
                                                        name,
                                                        source_menu,
                                                    ));
                                                }
                                            }
                                            menu
                                        }
                                    }),
                                )
                            })
                            .when(!layout.phone && self.has_header_archive(), |actions| {
                                let archive_view = view.clone();
                                let project_session_id = self.header_project_session_id();
                                let project_name = self.active_session.name.clone();
                                let danger_ghost = ButtonCustomVariant::new(cx)
                                    .foreground(cx.theme().danger)
                                    .hover(cx.theme().danger.opacity(0.15))
                                    .active(cx.theme().danger.opacity(0.25));
                                actions
                                    .child(
                                        div()
                                            .id("session-header-archive-separator")
                                            .test_support()
                                            .flex()
                                            .items_center()
                                            .mx_1()
                                            .child(Separator::vertical().w(px(1.)).h(px(16.))),
                                    )
                                    .child(
                                        Popover::new(format!(
                                            "archive-project-popover:{project_session_id}"
                                        ))
                                        .anchor(Anchor::TopRight)
                                        .offset(px(4.))
                                        .trigger(
                                            header_icon_action(
                                                Button::new("archive-project")
                                                    .icon(Icon::new(AssetIconName::Archive))
                                                    .custom(danger_ghost),
                                                layout,
                                            )
                                            .accessibility_label("Archive project")
                                            .tooltip("Archive project"),
                                        )
                                        .content(move |_, _, cx| {
                                            let popover = cx.entity();
                                            let cancel_popover = popover.clone();
                                            let confirm_popover = popover.clone();
                                            let confirm_view = archive_view.clone();
                                            div()
                                                .id("archive-project-confirm-popover")
                                                .test_support()
                                                .w(px(260.))
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme::foreground())
                                                        .child("Archive project?"),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme::muted())
                                                        .child(format!(
                                                            "Moves {project_name} to Archived sessions. You can restore it later."
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .mt_1()
                                                        .flex()
                                                        .justify_end()
                                                        .gap_2()
                                                        .child(
                                                            Button::new("cancel-archive-project")
                                                                .label("Cancel")
                                                                .ghost()
                                                                .small()
                                                                .on_click(
                                                                    move |_, window, cx| {
                                                                        cancel_popover.update(
                                                                            cx,
                                                                            |state, cx| {
                                                                                state.dismiss(
                                                                                    window, cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            Button::new("confirm-archive-project")
                                                                .label("Archive")
                                                                .danger()
                                                                .small()
                                                                .on_click(
                                                                    move |_, window, cx| {
                                                                        confirm_popover.update(
                                                                            cx,
                                                                            |state, cx| {
                                                                                state.dismiss(
                                                                                    window, cx,
                                                                                );
                                                                            },
                                                                        );
                                                                        confirm_view.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.archive_header_project(
                                                                                    project_session_id,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    },
                                                                ),
                                                        ),
                                                )
                                        }),
                                    )
                                    .child(
                                        div()
                                            .id("session-header-panel-separator")
                                            .test_support()
                                            .flex()
                                            .items_center()
                                            .mx_1()
                                            .child(Separator::vertical().w(px(1.)).h(px(16.))),
                                    )
                            })
                            .child({
                                let toggle = header_icon_action(
                                    Button::new("toggle-review-sidebar")
                                        .icon(Icon::new(if self.review.open {
                                            IconName::PanelRightClose
                                        } else {
                                            IconName::PanelRightOpen
                                        }))
                                        .ghost(),
                                    layout,
                                )
                                    .accessibility_label("Toggle side panel")
                                    .tooltip("Toggle side panel")
                                    .when(self.review.open, |button| button.secondary())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_review_pane(cx);
                                    }));
                                div()
                                    .relative()
                                    .when(self.review.has_unread(), |element| {
                                        element.child(
                                            div()
                                                .id("review-unread-dot")
                                                .test_support()
                                                .absolute()
                                                .top(px(1.))
                                                .right(px(1.))
                                                .w(px(6.))
                                                .h(px(6.))
                                                .child(Badge::new().dot()),
                                        )
                                    })
                                    .child(toggle)
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .id("timeline-scroll")
                    .test_support()
                    .overflow_hidden()
                    // Tapping the transcript on a touch device dismisses the
                    // mobile software keyboard by blurring the composer so the
                    // full viewport opens up for reading.
                    .on_click(cx.listener(|this, _, window, cx| {
                        use gpui_kit::Focusable as _;
                        if window.last_input_was_touch()
                            && this
                                .composer_input
                                .as_ref()
                                .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
                        {
                            window.blur(cx);
                        }
                    }))
                    .child(self.timeline_entity(cx)),
            )
            .child(self.render_composer(layout, window, cx))
            .when(self.sessions.is_empty(), |element| {
                element.child(
                    div()
                        .absolute()
                        .top(px(0.))
                        .right(px(0.))
                        .bottom(px(0.))
                        .left(px(0.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .window_rounded_conversation()
                        .bg(theme::background())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(AssetIconName::Sparkles)
                                        .size_8()
                                        .text_color(theme::accent()),
                                )
                                .child(
                                    div()
                                        .text_size(gpui_kit::rems(1.25))
                                        .text_color(theme::foreground())
                                        .child("Work with agents, keep the trail"),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme::muted())
                                        .child("Start a session over a repository or folder."),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_xs()
                                .text_color(theme::muted())
                                .child("/ commands")
                                .child("@ files")
                                .when(!layout.phone, |col| {
                                    col.child(format!(
                                        "{} command palette",
                                        command_palette_shortcut_label()
                                    ))
                                }),
                        )
                        .child(
                            Button::new("start-first-session")
                                .label("Create a project")
                                .primary()
                                .when(layout.touch, |button| button.h(layout.control_size()))
                                .on_click(cx.listener(Self::new_session)),
                        ),
                )
            })
            // The covering surface is a single value, so this one child is the
            // only place a surface paints: which one it is does not depend on
            // the order children are added in.
            .child(self.render_covering_surface(layout, window, cx)),
            ),
                resizable_panel()
                    .size(layout.review_width)
                    .size_range(px(340.)..px(900.))
                    .flex_none()
                    .visible(review_panel_visible)
                    .child(div().size_full().when(review_panel_visible, |element| {
                        element.child(self.render_inspector(window, cx))
                    })),
            ]);
        let content = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .window_rounded()
            .bg(theme::background())
            .text_color(theme::foreground())
            .text_size(gpui_kit::rems(0.8125))
            // Initializes the per-frame selection registry before selectable
            // text participants prepaint and register themselves.
            .child(TextSelectionLayer)
            .when(window_title_bar_visible, |element| {
                element.child(
                    div()
                        .id("window-titlebar")
                        .test_support()
                        .h(px(26.))
                        .w_full()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .window_rounded_top()
                        .bg(theme::control())
                        .border_b_1()
                        .border_color(theme::border())
                        .when(cfg!(target_os = "macos"), |element| element.pl(px(72.)))
                        .child(
                            div()
                                .id("window-titlebar-drag")
                                .test_support()
                                // The bar centers its content, so without this the
                                // drag area is only as tall as its label and the
                                // empty stretch above and below it ignores drags.
                                .h_full()
                                .flex()
                                .flex_1()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .window_control_area(WindowControlArea::Drag)
                                .on_mouse_down(MouseButton::Left, |event, window, _| {
                                    if event.click_count == 2 {
                                        window.zoom_window();
                                    } else {
                                        window.start_window_move();
                                    }
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme::muted())
                                                .child("Loom"),
                                        )
                                        .child(div().text_xs().text_color(theme::muted()).child(
                                            if self.demo_workspace { "Demo" } else { "Local" },
                                        )),
                                ),
                        )
                        .child(
                            div().flex().items_center().gap_1().ml_2().child(
                                div()
                                    .id("window-close")
                                    .w(px(20.))
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_sm()
                                    .text_sm()
                                    .text_color(theme::muted())
                                    .hover(|style| {
                                        style
                                            .bg(theme::danger_surface())
                                            .text_color(theme::accent_foreground())
                                    })
                                    .cursor_pointer()
                                    .window_control_area(WindowControlArea::Close)
                                    .child(Icon::new(IconName::Close).size_4())
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_click(|_, window, cx| {
                                        cx.stop_propagation();
                                        window.remove_window();
                                    }),
                            ),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .flex()
                    .relative()
                    .overflow_hidden()
                    .child(panel_layout)
                    .when(layout.phone && self.session_drawer_open, |row| {
                        row.child(
                            div()
                                .id("mobile-session-backdrop")
                                .size_full()
                                .absolute()
                                .top(px(0.))
                                .left(px(0.))
                                .window_rounded_bottom()
                                .bg(gpui_kit::hsla(0., 0., 0., 0.55))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session_drawer_open = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("mobile-session-drawer")
                                .test_support()
                                .absolute()
                                .top(px(0.))
                                .bottom(px(0.))
                                .left(px(0.))
                                .w(layout.sidebar_width)
                                // The full-width drawer covers the panes, so it
                                // must capture taps instead of letting them
                                // reach the header and timeline behind it.
                                .occlude()
                                .shadow_lg()
                                .child(self.render_session_sidebar(&view, layout, window, cx)),
                        )
                    })
                    .when(
                        layout.phone
                            && self.review.open
                            && !self.sessions.is_empty()
                            && !self
                                .covering_surface()
                                .is_some_and(CoveringSurface::hides_review_panel),
                        |element| element.child(self.render_inspector(window, cx)),
                    ),
            )
            .when(self.command_palette_open, |element| {
                element.child(self.render_command_palette(layout, window, cx))
            })
            .when(self.dialogs.archive_confirm.is_some(), |element| {
                element.child(self.render_archive_confirm_dialog(layout, window, cx))
            })
            // Rendered last so the confirmation covers the full-screen
            // archived-sessions surface it is usually opened from.
            .when(self.dialogs.project_delete.is_some(), |element| {
                element.child(self.render_project_delete_dialog(layout, window, cx))
            })
            .when(self.dialogs.phone_pairing.is_some(), |element| {
                element.child(self.render_phone_pairing_dialog(layout, window, cx))
            });
        content.into_any()
    }
}

impl LoomView {
    /// The one covering surface on screen, or an empty element when the
    /// conversation is not covered.
    ///
    /// This exhaustive match is the only place a covering surface is added to
    /// the tree, so adding one to [`CoveringSurface`] fails to compile until it
    /// is drawn here, and two of them can never paint at once.
    fn render_covering_surface(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        match self.covering_surface() {
            None => div().into_any_element(),
            Some(CoveringSurface::Settings(section)) => self
                .render_settings_dialog(section, layout, window, cx)
                .into_any_element(),
            Some(CoveringSurface::ArchivedSessions) => {
                self.render_archived_sessions(layout, window, cx)
            }
            Some(CoveringSurface::NewProject) => self
                .render_source_dialog(layout, window, cx)
                .into_any_element(),
            Some(CoveringSurface::GitHubLogin) => self
                .render_github_login_dialog(layout, cx)
                .into_any_element(),
            Some(CoveringSurface::Rename) => self
                .render_rename_dialog(layout, window, cx)
                .into_any_element(),
            Some(CoveringSurface::SubProject) => self
                .render_sub_project_dialog(layout, window, cx)
                .into_any_element(),
            Some(CoveringSurface::MigrateProject) => self
                .render_migration_dialog(layout, window, cx)
                .into_any_element(),
        }
    }
}
