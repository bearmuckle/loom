use super::*;

impl LoomView {
    pub(crate) fn render_source_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.dialogs.source else {
            return div().into_any();
        };
        let phone = layout.phone;
        let is_start = dialog.purpose == SessionSourceDialogPurpose::StartSession;
        let selected_is_cached = dialog.choice == SessionSourceChoice::GitHub
            && dialog.selected_repository.as_deref().is_some_and(|name| {
                self.source_discovery
                    .cloned_repositories
                    .iter()
                    .any(|repository| repository.full_name == name)
            });
        let selected_repo = dialog.selected_repository.as_deref();
        let repository_query = self
            .dialogs
            .repository_filter_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let repository_query = repository_query.trim().to_owned();
        let query_ready = repository_query.chars().count() >= GITHUB_REPOSITORY_QUERY_MIN_CHARS;
        let cloned_names = self
            .source_discovery
            .cloned_repositories
            .iter()
            .map(|repository| repository.full_name.as_str())
            .collect::<Vec<_>>();
        // The "Run on" picker lists connected workers with the home worker
        // first. Selecting one scopes repository discovery and creation.
        let mut worker_choices = self
            .workers
            .entries
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect::<Vec<_>>();
        worker_choices = order_session_nodes(worker_choices, &self.default_backend_node_id);
        let worker_online = self
            .workers
            .entries
            .iter()
            .map(|node| {
                (
                    node.status.node_id.clone(),
                    matches!(node.connection_state, WorkerConnectionState::Connected)
                        && node.status.online,
                )
            })
            .collect::<BTreeMap<_, _>>();

        let mut cloned_rows = div().flex().flex_col().gap_1();
        for repository in &self.source_discovery.cloned_repositories {
            let name = repository.full_name.clone();
            let selected = selected_repo == Some(name.as_str());
            let subtitle = cloned_repository_subtitle(repository);
            cloned_rows = cloned_rows.child(
                div()
                    .id(format!("cloned-repository-{name}"))
                    .p_2()
                    .rounded_sm()
                    .bg(if selected {
                        theme::active()
                    } else {
                        theme::surface()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent()
                    } else {
                        theme::success()
                    })
                    .cursor_pointer()
                    .child(div().text_sm().child(name.clone()))
                    .child(div().text_xs().text_color(theme::muted()).child(subtitle))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dialog) = &mut this.dialogs.source {
                            dialog.selected_repository = Some(name.clone());
                        }
                        cx.notify();
                    })),
            );
        }

        let mut repository_rows = div().flex().flex_col().gap_1();
        for repository in &dialog.repositories {
            let name = repository.full_name.clone();
            let selected = selected_repo == Some(name.as_str());
            let already_cloned = cloned_names.contains(&name.as_str());
            repository_rows = repository_rows.child(
                div()
                    .id(format!("github-repository-{name}"))
                    .p_2()
                    .rounded_sm()
                    .bg(if selected {
                        theme::active()
                    } else {
                        theme::surface()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent()
                    } else if already_cloned {
                        theme::success()
                    } else {
                        theme::active()
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().child(name.clone()))
                            .when(already_cloned, |row| {
                                row.child(
                                    div()
                                        .rounded_sm()
                                        .px_2()
                                        .bg(theme::success_surface())
                                        .border_1()
                                        .border_color(theme::success())
                                        .text_xs()
                                        .text_color(theme::success())
                                        .child("cloned here"),
                                )
                            }),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(
                        repository.description.clone().unwrap_or_else(|| {
                            if repository.private {
                                "Private repository"
                            } else {
                                "Public repository"
                            }
                            .to_owned()
                        }),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dialog) = &mut this.dialogs.source {
                            dialog.selected_repository = Some(name.clone());
                        }
                        cx.notify();
                    })),
            );
        }

        let mut dialog_body = div();
        if dialog.choice == SessionSourceChoice::LocalDirectory {
            dialog_body = dialog_body
                .child(div().text_xs().text_color(theme::muted()).child(
                    "Attach a local folder in place. Git repositories in that folder are available for review.",
                ))
                .child(
                    div()
                        .mt_2()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child({
                            let source_input = self
                                .dialogs.source_path_input
                                .as_ref()
                                .expect("source input initialized before rendering");
                            focusable_input(
                                source_input,
                                KitInput::new(source_input)
                                    .id("local-session-directory-path")
                                    .appearance(false)
                                    .bordered(false),
                            )
                            .flex_1()
                            .min_h(px(34.))
                            .px_2()
                            .rounded_sm()
                            .bg(theme::background())
                            .border_1()
                            .border_color(theme::border_strong())
                        })
                        .when(cfg!(not(target_family = "wasm")), |row| {
                            row.child(
                                Button::new("browse-local-session-directory")
                                    .label("Browse…")
                                    .small()
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.browse_local_directory(cx);
                                    })),
                            )
                        }),
                )
                .when_some(self.local_current_directory.as_ref(), |body, directory| {
                    body.child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(format!("Current folder: {}", directory.display())),
                            )
                            .child(
                                Button::new("use-current-session-directory")
                                    .label("Use current folder")
                                    .small()
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.use_current_source_directory(cx);
                                    })),
                            ),
                    )
                });
        } else if dialog.choice == SessionSourceChoice::GitHub {
            // A column: the heading row, cloned repositories, search field and
            // results stack vertically instead of sharing one row.
            let mut github_body = div().w_full().flex().flex_col().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child("ON THIS NODE"),
                    )
                    .when(
                        !self.source_discovery.cloned_repositories.is_empty(),
                        |row| {
                            row.child(
                                div()
                                    .rounded_sm()
                                    .px_2()
                                    .bg(theme::success_surface())
                                    .border_1()
                                    .border_color(theme::success())
                                    .text_xs()
                                    .text_color(theme::success())
                                    .child(format!(
                                        "{} clones",
                                        self.source_discovery.cloned_repositories.len()
                                    )),
                            )
                        },
                    ),
            );
            github_body = if self.source_discovery.cloned_repositories_loading
                && self.source_discovery.cloned_repositories.is_empty()
            {
                github_body.child(
                    div()
                        .mt_2()
                        .text_sm()
                        .text_color(theme::muted())
                        .child("Loading cached repositories…"),
                )
            } else if self.source_discovery.cloned_repositories.is_empty() {
                github_body.child(div().mt_2().text_xs().text_color(theme::muted()).child(
                    "No repositories are cloned on this worker yet. Search below to add one.",
                ))
            } else {
                github_body.child(div().mt_2().child(cloned_rows))
            };
            if self.repository_search_session().is_none() {
                // A connection bound to a person searches only for a session
                // it owns, so the search stays hidden here.
                dialog_body = github_body.child(
                    div()
                        .id("repository-search-unavailable")
                        .test_support()
                        .mt_3()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(
                            "Only a session owner can search GitHub. Use a repository already cloned on this worker.",
                        ),
                );
            } else {
                github_body = github_body.child(
                    div()
                        .mt_3()
                        .mb_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(div().flex_1().h(px(1.)).bg(theme::border()))
                        .child("Find another repository")
                        .child(div().flex_1().h(px(1.)).bg(theme::border())),
                );
                let filter_input = self
                    .dialogs
                    .repository_filter_input
                    .as_ref()
                    .expect("repository filter initialized before rendering");
                github_body = github_body.child(focusable_input(
                    filter_input,
                    KitInput::new(filter_input)
                        .id("github-repository-filter")
                        .small(),
                ));
                github_body = if !query_ready {
                    github_body.child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!(
                            "Type at least {GITHUB_REPOSITORY_QUERY_MIN_CHARS} characters to search GitHub."
                        )),
                )
                } else if dialog.repositories_loading {
                    github_body.child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(theme::muted())
                            .child("Searching GitHub…"),
                    )
                } else if let Some(error) = &dialog.error {
                    github_body
                        .child(
                            div()
                                .mt_2()
                                .text_sm()
                                .text_color(theme::danger())
                                .child(error.clone()),
                        )
                        .child(div().mt_2().text_xs().text_color(theme::muted()).child(
                            "Authorize GitHub repository access in Settings to browse \
                                     repositories.",
                        ))
                        .child(
                            Button::new("connect-github-from-repository-picker")
                                .label("Open GitHub settings")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dialogs.source = None;
                                    this.open_settings_from_menu(cx);
                                })),
                        )
                } else if dialog.repositories.is_empty() {
                    github_body.child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(format!("No repositories match \"{repository_query}\".")),
                    )
                } else {
                    github_body.child(
                        div()
                            .mt_2()
                            .max_h(px(240.))
                            .overflow_y_scrollbar()
                            .child(repository_rows),
                    )
                };
                dialog_body = github_body;
            }
        } else {
            dialog_body = dialog_body
                .text_sm()
                .text_color(theme::muted())
                .child("Start a new project with no files or repositories.");
        }
        if let Some(error) = &dialog.error
            && dialog.choice != SessionSourceChoice::GitHub
        {
            dialog_body = dialog_body.child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(theme::danger())
                    .child(error.clone()),
            );
        }

        // The choices used to be a joined button group, which read as one
        // segmented control and left no room to explain a choice. Each choice is
        // its own full-width row instead: an icon, the choice title, and one line
        // saying what it does. The rows match the repository rows in this pane,
        // and stacking them keeps each one a full-width target on phones.
        let mut choices = Vec::new();
        if is_start {
            choices.push((
                "source-empty",
                AssetIconName::Sparkles,
                "Empty project",
                "Start a new project with no files or repositories.",
                SessionSourceChoice::Empty,
            ));
        }
        if dialog.local_directory_available {
            choices.push((
                "source-local-directory",
                AssetIconName::FolderOpen,
                "Local folder",
                "Attach a folder that is already on this machine.",
                SessionSourceChoice::LocalDirectory,
            ));
        }
        choices.push((
            "source-github",
            AssetIconName::GitBranch,
            "GitHub repository",
            "Clone or pick a repository from GitHub.",
            SessionSourceChoice::GitHub,
        ));
        let mut source_choices = div().w_full().flex().flex_col().gap_2();
        for (id, icon, choice_title, description, choice) in choices {
            let selected = dialog.choice == choice;
            source_choices = source_choices.child(
                div()
                    .id(id)
                    .test_support()
                    .aria_selected(selected)
                    .w_full()
                    .min_h(px(44.))
                    .p_2()
                    .rounded_sm()
                    .bg(if selected {
                        theme::active()
                    } else {
                        theme::surface()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent()
                    } else {
                        theme::active()
                    })
                    .cursor_pointer()
                    .when(!selected, |row| {
                        row.hover(|style| style.bg(theme::control()))
                    })
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(Icon::new(icon).size_4().text_color(if selected {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme::foreground())
                                    .child(choice_title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(description),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_source(choice, cx))),
            );
        }

        let title = if is_start {
            "New project"
        } else {
            "Add to this session"
        };
        let subtitle = if is_start {
            "Set up a new project on the selected worker."
        } else {
            "Add a repository or folder to the active session."
        };
        let confirm_label = if is_start {
            if selected_is_cached {
                "Start from existing clone"
            } else {
                "Create project"
            }
        } else if selected_is_cached {
            "Add existing clone"
        } else {
            "Add to session"
        };
        let mut run_on = div().w_full().flex().flex_col().gap_1();
        if is_start && worker_choices.len() > 1 {
            run_on = run_on.child(div().text_xs().text_color(theme::muted()).child("Run on"));
            // One button per worker: they stay separate controls rather than a
            // joined group, and wrap or stack full width on phones.
            let mut row = div().flex().flex_wrap().items_center().gap_1();
            for (node_id, label) in &worker_choices {
                let selected = *node_id == dialog.target_node_id;
                let online = worker_online.get(node_id).copied().unwrap_or(false);
                let click_node = node_id.clone();
                row = row.child(
                    Button::new(format!("source-worker-node-{node_id}"))
                        .label(label.clone())
                        .small()
                        .when(phone, |button| button.w_full())
                        .selected(selected)
                        .disabled(!online)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.choose_source_node(click_node.clone(), cx);
                        })),
                );
            }
            run_on = run_on.child(row);
        }

        let hint = div()
            .w_full()
            .text_xs()
            .text_color(theme::muted())
            .child(if is_start {
                "Choose what the new project starts with."
            } else {
                "Choose a repository or folder to add to the active session."
            });
        let mut form = div().w_full().flex().flex_col().gap_3();
        if is_start && worker_choices.len() > 1 {
            form = form.child(run_on);
        }
        let form = form.child(hint).child(source_choices).child(dialog_body);

        // The fixed-width modal clipped its contents on phones and wasted space
        // on desktop. Use a full-height pane in the central area (like
        // Settings) at every width.
        let mut pane = div()
            .id("source-dialog-pane")
            .test_support()
            .occlude()
            .size_full()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .window_rounded_conversation()
            .bg(theme::background())
            .text_color(theme::foreground())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("source-dialog-title")
                                    .test_support()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::foreground())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("source-dialog-subtitle")
                                    .test_support()
                                    .mt_1()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .id("close-source-dialog")
                            .test_support()
                            .w(px(if phone { 44. } else { 30. }))
                            .h(px(if phone { 44. } else { 30. }))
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
                                    text: "Close new project".into(),
                                })
                                .into()
                            })
                            .child(Icon::new(IconName::Close).size_4())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_source_dialog(cx);
                            })),
                    ),
            );
        let mut form_container = div()
            .id("source-dialog-form")
            .test_support()
            .w_full()
            .max_w(px(640.))
            .child(form);
        if !phone {
            // Desktop keeps the actions next to the content they act on, inside
            // the same centered max-width container as the form.
            form_container =
                form_container.child(Self::source_dialog_action_row(confirm_label, false, cx));
        }
        pane = pane.child(
            div()
                .id("source-dialog-content")
                .test_support()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .when(phone, |element| element.p_4())
                .when(!phone, |element| element.px_6().py_5())
                .overflow_y_scroll()
                // Keep the form readable when the pane is much wider than
                // a phone instead of stretching controls edge to edge.
                .child(form_container),
        );
        if phone {
            // Phone keeps the actions pinned below the scrollable body so they
            // stay reachable while the repository list scrolls, and reserves
            // bottom space above any active software keyboard.
            pane = pane.child(
                div()
                    .flex()
                    .justify_center()
                    .border_t_1()
                    .border_color(theme::border())
                    .px_3()
                    .pt_3()
                    .pb(px(12.) + bottom_occlusion(window))
                    .child(Self::source_dialog_action_row(confirm_label, true, cx)),
            );
        }
        pane.into_any_element()
    }

    /// The cancel/confirm row of the new-project pane.
    ///
    /// Phone renders it in a footer below the scrollable body so it stays
    /// reachable while the repository list scrolls; desktop renders it inside
    /// the form, next to the content the actions apply to.
    fn source_dialog_action_row(
        confirm_label: &str,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        div()
            .id("source-dialog-actions")
            .test_support()
            .w_full()
            .flex()
            .gap_2()
            .when(!phone, |row| row.justify_end())
            .child(
                div().when(phone, |element| element.flex_1()).child(
                    Button::new("cancel-session-source")
                        .label("Cancel")
                        .when(phone, |button| button.w_full().h(px(44.)))
                        .when(!phone, |button| button.small())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_source_dialog(cx);
                        })),
                ),
            )
            .child(
                div().when(phone, |element| element.flex_1()).child(
                    Button::new("confirm-session-source")
                        .label(confirm_label)
                        .primary()
                        .when(phone, |button| button.w_full().h(px(44.)))
                        .when(!phone, |button| button.small())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_source_dialog(cx);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// The sign-in row of the WORKERS section.
    ///
    /// A worker is reachable either with an operator access token or by signing
    /// in with GitHub; this row names which state the selected worker is in and
    /// offers the action that fits.
    pub(in crate::view::render) fn render_worker_sign_in_row(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let node_id = self.default_backend_node_id.clone();
        let awaiting_sign_in = self.node_awaits_sign_in(&node_id);
        let operator = self.node_uses_operator_token(&node_id);
        let identity = self
            .collaboration
            .identity
            .as_ref()
            .filter(|_| !awaiting_sign_in)
            .map(|identity| identity.display_name.clone());
        let mut row = div()
            .id("worker-sign-in-row")
            .test_support()
            .w_full()
            .flex()
            // On a narrow page the sign-in button wraps under the message.
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(theme::muted());
        let can_sign_in = self.login_enabled && self.offers_github_sign_in();
        let remembered = self.remembered_identity(&node_id);
        if let Some(login) = identity {
            row = row
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(format!("Signed in as {login}")),
                )
                .when(can_sign_in, |element| {
                    element.child(
                        Button::new("worker-reauth-github")
                            .label("Re-authenticate")
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener({
                                let node_id = node_id.clone();
                                move |view, _, _, cx| {
                                    view.reauthenticate_github(node_id.clone(), cx);
                                }
                            })),
                    )
                })
                .child(
                    Button::new("worker-sign-out-github")
                        .label("Sign out")
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener({
                            let node_id = node_id.clone();
                            move |view, _, _, cx| {
                                view.sign_out_github_for_node(node_id.clone(), cx);
                            }
                        })),
                );
            return row;
        }
        let message = if operator {
            "Connected with an access token. Link a GitHub account for attribution.".to_owned()
        } else if let Some(identity) = remembered {
            // Display only: the sign-in prompt names the person the flow will
            // sign in as, if the client kept a credential to resume them.
            format!(
                "Sign in again as {}. {}",
                identity.display_name,
                self.sign_in_retention_note(&node_id)
            )
        } else if awaiting_sign_in {
            format!(
                "This worker is waiting for a GitHub sign-in. {}",
                self.sign_in_retention_note(&node_id)
            )
        } else {
            format!(
                "Sign in with GitHub to join this worker's roster. {}",
                self.sign_in_retention_note(&node_id)
            )
        };
        row = row.child(div().flex_1().min_w(px(160.)).child(message));
        if can_sign_in {
            row = row.child(
                Button::new("worker-sign-in-github")
                    .label("Sign in with GitHub")
                    .outline()
                    .xsmall()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.begin_identity_sign_in(node_id.clone(), cx);
                    })),
            );
        }
        row
    }
}
