use super::*;
use crate::view::archive::{PROJECT_DELETE_CANCELLATION, project_deletion_consequence};
use gpui_kit::component::checkbox::Checkbox;

impl LoomView {
    /// The confirmation an archived project deletion goes through.
    ///
    /// It covers the whole window, so it also covers the full-screen
    /// archived-sessions surface that usually opens it. Nothing is submitted
    /// until Delete is pressed, and a refusal keeps the dialog open with the
    /// backend's reason so the deletion can be retried.
    pub(crate) fn render_project_delete_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(dialog) = &self.project_delete_dialog else {
            return div().into_any();
        };
        let in_flight = dialog.in_flight;
        let consequence = project_deletion_consequence(&dialog.name, dialog.session_count);
        let mut card = div()
            .id("project-delete-card")
            .test_support()
            .w(px(460.))
            .p_4()
            .rounded_lg()
            .bg(rgb(0x1b1d24))
            .border_1()
            .border_color(rgb(0x3b4555))
            .shadow_lg()
            .text_color(rgb(0xe5e7eb))
            .child(
                div()
                    .id("project-delete-title")
                    .test_support()
                    .aria_label("Delete project")
                    .text_sm()
                    .text_color(rgb(0xf3f4f6))
                    .child("Delete project"),
            )
            .child(
                div()
                    .id("project-delete-project")
                    .test_support()
                    .aria_label(dialog.name.clone())
                    .mt_2()
                    .text_sm()
                    .child(dialog.name.clone()),
            )
            .child(
                div()
                    .id("project-delete-consequence")
                    .test_support()
                    .aria_label(consequence.clone())
                    .mt_1()
                    .text_xs()
                    .text_color(rgb(0x8f98a6))
                    .child(consequence),
            )
            .child(
                div()
                    .id("project-delete-cancellation")
                    .test_support()
                    .aria_label(PROJECT_DELETE_CANCELLATION)
                    .mt_1()
                    .text_xs()
                    .text_color(rgb(0x8f98a6))
                    .child(PROJECT_DELETE_CANCELLATION),
            )
            .child(
                div().mt_3().child(
                    Checkbox::new("project-delete-force")
                        .checked(dialog.force)
                        .disabled(in_flight)
                        .label("Discard checkouts that have changes or a lock")
                        .on_change({
                            let view = cx.entity();
                            move |checked, _, cx| {
                                let checked = *checked;
                                view.update(cx, |view, cx| {
                                    view.set_project_delete_force(checked, cx);
                                });
                            }
                        }),
                ),
            );
        if let Some(refusal) = dialog.refusal.clone() {
            card = card.child(
                div()
                    .id("project-delete-refusal")
                    .test_support()
                    .aria_label(format!("Delete refused: {refusal}"))
                    .mt_3()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(ERROR_CARD_SURFACE))
                    .border_1()
                    .border_color(rgb(ERROR_CARD_ACCENT))
                    .text_sm()
                    .text_color(rgb(ERROR_CARD_ACCENT))
                    .child(format!("Delete refused: {refusal}")),
            );
        }
        div()
            .id("project-delete-dialog")
            .test_support()
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::hsla(0., 0., 0., 0.55))
            .child(
                card.child(
                    div()
                        .mt_3()
                        .flex()
                        .justify_end()
                        .gap_1()
                        .child(
                            Button::new("project-delete-cancel")
                                .label("Cancel")
                                .disabled(in_flight)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.cancel_project_delete(cx);
                                })),
                        )
                        .child(
                            Button::new("project-delete-confirm")
                                .label("Delete")
                                .danger()
                                .disabled(in_flight)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.confirm_project_delete(cx);
                                })),
                        ),
                ),
            )
            .into_any()
    }

    /// Renders the dialog that renames the session or project on screen.
    pub(crate) fn render_rename_dialog(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.rename_dialog else {
            return div().into_any();
        };
        let phone = layout.phone;
        dialog_surface(
            "rename-dialog",
            phone,
            dialog_card(phone)
                .id("rename-card")
                .test_support()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xf3f4f6))
                        .child(if dialog.is_project {
                            "Rename project"
                        } else {
                            "Rename session"
                        }),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(rgb(0x8f98a6))
                        .child(format!("Current name: {}", dialog.session.name)),
                )
                .child({
                    let rename_input = self
                        .rename_input_state
                        .as_ref()
                        .expect("rename input initialized before rendering");
                    focusable_input(
                        rename_input,
                        KitInput::new(rename_input)
                            .id("rename-session-input")
                            .small(),
                    )
                    .mt_3()
                })
                .child(
                    div()
                        .mt_3()
                        .flex()
                        .justify_end()
                        .gap_1()
                        .child(
                            dialog_action(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x242833))
                                    .hover(|style| style.bg(rgb(0x293244)))
                                    .text_sm()
                                    .cursor_pointer(),
                                phone,
                            )
                            .id("cancel-rename")
                            .test_support()
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_rename_dialog(cx);
                            })),
                        )
                        .child(
                            dialog_action(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x2563eb))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer(),
                                phone,
                            )
                            .id("confirm-rename")
                            .test_support()
                            .child("Rename")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_rename(cx);
                                cx.notify();
                            })),
                        ),
                ),
        )
    }

    /// Renders the sub project dialog: the one field that names a branch of the
    /// project on screen. Everything else the branch needs is inherited, so
    /// there is nothing else to choose.
    pub(crate) fn render_sub_project_dialog(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.sub_project_dialog else {
            return div().into_any();
        };
        let phone = layout.phone;
        dialog_surface(
            "sub-project-dialog",
            phone,
            dialog_card(phone)
                .id("sub-project-card")
                .test_support()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xf3f4f6))
                        .child("New sub project"),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(rgb(0x8f98a6))
                        .child(format!(
                            "Branches from {}. It gets its own session, sources, and checkouts.",
                            dialog.parent_name
                        )),
                )
                .child({
                    let sub_project_input = self
                        .sub_project_input_state
                        .as_ref()
                        .expect("sub project input initialized before rendering");
                    focusable_input(
                        sub_project_input,
                        KitInput::new(sub_project_input)
                            .id("sub-project-name-input")
                            .small(),
                    )
                    .mt_3()
                })
                .child(
                    div()
                        .mt_3()
                        .flex()
                        .justify_end()
                        .gap_1()
                        .child(
                            dialog_action(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x242833))
                                    .hover(|style| style.bg(rgb(0x293244)))
                                    .text_sm()
                                    .cursor_pointer(),
                                phone,
                            )
                            .id("cancel-sub-project")
                            .test_support()
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_sub_project_dialog(cx);
                            })),
                        )
                        .child(
                            dialog_action(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x2563eb))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer(),
                                phone,
                            )
                            .id("confirm-sub-project")
                            .test_support()
                            .child("Create")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_sub_project(cx);
                                cx.notify();
                            })),
                        ),
                ),
        )
    }

    pub(crate) fn render_source_dialog(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.source_dialog else {
            return div().into_any();
        };
        let phone = layout.phone;
        let is_start = dialog.purpose == SessionSourceDialogPurpose::StartSession;
        let selected_is_cached = dialog.choice == SessionSourceChoice::GitHub
            && dialog.selected_repository.as_deref().is_some_and(|name| {
                self.cloned_repositories
                    .iter()
                    .any(|repository| repository.full_name == name)
            });
        let selected_repo = dialog.selected_repository.as_deref();
        let repository_query = self
            .repository_filter_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let repository_query = repository_query.trim().to_owned();
        let query_ready = repository_query.chars().count() >= GITHUB_REPOSITORY_QUERY_MIN_CHARS;
        let cloned_names = self
            .cloned_repositories
            .iter()
            .map(|repository| repository.full_name.as_str())
            .collect::<Vec<_>>();
        // The "Run on" picker lists connected workers with the home worker
        // first. Selecting one scopes repository discovery and creation.
        let mut worker_choices = self
            .worker_nodes
            .iter()
            .map(|node| (node.status.node_id.clone(), worker_node_display_name(node)))
            .collect::<Vec<_>>();
        worker_choices = order_session_nodes(worker_choices, &self.default_backend_node_id);
        let worker_online = self
            .worker_nodes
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
        for repository in &self.cloned_repositories {
            let name = repository.full_name.clone();
            let selected = selected_repo == Some(name.as_str());
            let subtitle = cloned_repository_subtitle(repository);
            cloned_rows = cloned_rows.child(
                div()
                    .id(format!("cloned-repository-{name}"))
                    .p_2()
                    .rounded_sm()
                    .bg(if selected {
                        rgb(0x263b58)
                    } else {
                        rgb(0x171c25)
                    })
                    .border_1()
                    .border_color(if selected {
                        rgb(0x2563eb)
                    } else {
                        rgb(0x1f6b4d)
                    })
                    .cursor_pointer()
                    .child(div().text_sm().child(name.clone()))
                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(subtitle))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(dialog) = &mut this.source_dialog {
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
                        rgb(0x263b58)
                    } else {
                        rgb(0x171c25)
                    })
                    .border_1()
                    .border_color(if selected {
                        rgb(0x2563eb)
                    } else if already_cloned {
                        rgb(0x1f6b4d)
                    } else {
                        rgb(0x293244)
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
                                        .bg(rgb(0x10291f))
                                        .border_1()
                                        .border_color(rgb(0x1f6b4d))
                                        .text_xs()
                                        .text_color(rgb(0x34d399))
                                        .child("cloned here"),
                                )
                            }),
                    )
                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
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
                        if let Some(dialog) = &mut this.source_dialog {
                            dialog.selected_repository = Some(name.clone());
                        }
                        cx.notify();
                    })),
            );
        }

        let mut dialog_body = div();
        if dialog.choice == SessionSourceChoice::LocalDirectory {
            dialog_body = dialog_body
                .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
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
                                .source_path_input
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
                            .bg(rgb(0x0f1115))
                            .border_1()
                            .border_color(rgb(0x3b4555))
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
                                    .text_color(rgb(0x8f98a6))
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
                            .text_color(rgb(0x7f8b9c))
                            .child("ON THIS NODE"),
                    )
                    .when(!self.cloned_repositories.is_empty(), |row| {
                        row.child(
                            div()
                                .rounded_sm()
                                .px_2()
                                .bg(rgb(0x10291f))
                                .border_1()
                                .border_color(rgb(0x1f6b4d))
                                .text_xs()
                                .text_color(rgb(0x34d399))
                                .child(format!("{} clones", self.cloned_repositories.len())),
                        )
                    }),
            );
            github_body = if self.cloned_repositories_loading && self.cloned_repositories.is_empty()
            {
                github_body.child(
                    div()
                        .mt_2()
                        .text_sm()
                        .text_color(rgb(0x8f98a6))
                        .child("Loading cached repositories…"),
                )
            } else if self.cloned_repositories.is_empty() {
                github_body.child(div().mt_2().text_xs().text_color(rgb(0x8f98a6)).child(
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
                        .text_color(rgb(0x8f98a6))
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
                        .text_color(rgb(0x5c6572))
                        .child(div().flex_1().h(px(1.)).bg(rgb(0x232c39)))
                        .child("Find another repository")
                        .child(div().flex_1().h(px(1.)).bg(rgb(0x232c39))),
                );
                let filter_input = self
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
                        .text_color(rgb(0x8f98a6))
                        .child(format!(
                            "Type at least {GITHUB_REPOSITORY_QUERY_MIN_CHARS} characters to search GitHub."
                        )),
                )
                } else if dialog.repositories_loading {
                    github_body.child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(rgb(0x8f98a6))
                            .child("Searching GitHub…"),
                    )
                } else if let Some(error) = &dialog.error {
                    github_body
                        .child(
                            div()
                                .mt_2()
                                .text_sm()
                                .text_color(rgb(0xfca5a5))
                                .child(error.clone()),
                        )
                        .child(div().mt_2().text_xs().text_color(rgb(0x8f98a6)).child(
                            "Authorize GitHub repository access in Settings to browse \
                                     repositories.",
                        ))
                        .child(
                            Button::new("connect-github-from-repository-picker")
                                .label("Open GitHub settings")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.source_dialog = None;
                                    this.open_settings_from_menu(cx);
                                })),
                        )
                } else if dialog.repositories.is_empty() {
                    github_body.child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(rgb(0x8f98a6))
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
                .text_color(rgb(0x8f98a6))
                .child("Start a new project with no files or repositories.");
        }
        if let Some(error) = &dialog.error
            && dialog.choice != SessionSourceChoice::GitHub
        {
            dialog_body = dialog_body.child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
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
                        rgb(0x263b58)
                    } else {
                        rgb(0x171c25)
                    })
                    .border_1()
                    .border_color(if selected {
                        rgb(0x2563eb)
                    } else {
                        rgb(0x293244)
                    })
                    .cursor_pointer()
                    .when(!selected, |row| row.hover(|style| style.bg(rgb(0x20242c))))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(Icon::new(icon).size_4().text_color(if selected {
                        rgb(0x93c5fd)
                    } else {
                        rgb(0x8f98a6)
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
                                    .text_color(rgb(0xf3f4f6))
                                    .child(choice_title),
                            )
                            .child(div().text_xs().text_color(rgb(0x8f98a6)).child(description)),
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
            run_on = run_on.child(div().text_xs().text_color(rgb(0x8f98a6)).child("Run on"));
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
            .text_color(rgb(0x8f98a6))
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
            .bg(rgb(0x111318))
            .text_color(rgb(0xe5e7eb))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(0x242833))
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
                                    .text_color(rgb(0xf3f4f6))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("source-dialog-subtitle")
                                    .test_support()
                                    .mt_1()
                                    .text_xs()
                                    .text_color(rgb(0x8f98a6))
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
                            .bg(rgb(0x20242c))
                            .hover(|style| style.bg(rgb(0x293244)))
                            .text_color(rgb(0xb7c0d0))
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
            // stay reachable while the repository list scrolls.
            pane = pane.child(
                div()
                    .flex()
                    .justify_center()
                    .border_t_1()
                    .border_color(rgb(0x242833))
                    .p_3()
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
    fn render_worker_sign_in_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(0x8f98a6));
        let can_sign_in = self.login_enabled && self.offers_github_sign_in();
        let remembered = self.remembered_identity(&node_id);
        if let Some(login) = identity {
            row = row
                .child(
                    div()
                        .flex_1()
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
        row = row.child(div().flex_1().child(message));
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

    pub(crate) fn render_github_login_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(state) = &self.github_login else {
            return div().into_any();
        };
        let body = match state {
            GitHubLoginState::Starting => div()
                .text_sm()
                .text_color(rgb(0x8f98a6))
                .child("Requesting a GitHub device code..."),
            GitHubLoginState::Awaiting {
                verification_uri,
                user_code,
                expires_in,
            } => div()
                .text_sm()
                .text_color(rgb(0xe5e7eb))
                .child("Open this URL in a browser:")
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgb(0x93c5fd))
                                .child(verification_uri.clone()),
                        )
                        .child(
                            div()
                                .id("open-github-verification-url")
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(0x2563eb))
                                .hover(|style| style.bg(rgb(0x1d4ed8)))
                                .text_xs()
                                .text_color(rgb(0xffffff))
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
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(0x20242c))
                                .hover(|style| style.bg(rgb(0x293244)))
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
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgb(0xfef3c7))
                                .child(format!("Enter code: {user_code}")),
                        )
                        .child(
                            div()
                                .id("copy-github-user-code")
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(rgb(0x20242c))
                                .hover(|style| style.bg(rgb(0x293244)))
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
                        .text_color(rgb(0x8f98a6))
                        .child(format!(
                            "Waiting for authorization (expires in {expires_in}s)"
                        )),
                ),
            GitHubLoginState::Success => div()
                .text_sm()
                .text_color(rgb(0x9ad7bd))
                .child(self.github_login_kind.success_message()),
            GitHubLoginState::Error(error) => div()
                .text_sm()
                .text_color(rgb(0xfca5a5))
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
            .p_6()
            .flex()
            .flex_col()
            .bg(rgb(0x111318))
            .text_color(rgb(0xe5e7eb))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xf3f4f6))
                            .child(self.github_login_kind.pane_title()),
                    )
                    .child(
                        div()
                            .id("close-github-login")
                            .test_support()
                            .w(px(28.))
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(rgb(0x20242c))
                            .hover(|style| style.bg(rgb(0x293244)))
                            .text_color(rgb(0xb7c0d0))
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
                    .aria_label(self.github_login_kind.intro())
                    .mt_2()
                    .text_xs()
                    .text_color(rgb(0x8f98a6))
                    .child(self.github_login_kind.intro()),
            )
            .child(div().mt_4().child(body))
            .into_any()
    }

    pub(crate) fn render_settings_dialog(
        &self,
        section: SettingsSection,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phone = layout.phone;
        let default_model_body = self.default_model_select.as_ref().map_or_else(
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

        let content: gpui_kit::AnyElement = match section {
            SettingsSection::Agents => div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(settings_section_heading("AGENTS"))
                .child(
                    settings_card()
                        .child(settings_row(
                            "Auto-approve non-destructive actions",
                            "In Agent and Edit, writes, commands, and network won't prompt",
                            Switch::new("session-auto-approve-toggle")
                                .checked(self.auto_approve_actions)
                                .disabled(
                                    !self.is_connected()
                                        || self.approval_settings_request_in_flight,
                                )
                                .accessibility_label("Auto-approve non-destructive actions")
                                .on_change({
                                    let view = cx.entity();
                                    move |_checked, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.toggle_auto_approve_actions(cx);
                                        });
                                    }
                                }),
                            true,
                            phone,
                        ))
                        .child(settings_row(
                            "Ask before destructive actions",
                            "Deletes, pushes, and other irreversible actions prompt first",
                            Switch::new("session-ask-before-destructive-toggle")
                                .checked(self.ask_before_destructive_actions)
                                .disabled(
                                    !self.is_connected()
                                        || self.approval_settings_request_in_flight,
                                )
                                .accessibility_label("Ask before destructive actions")
                                .on_change({
                                    let view = cx.entity();
                                    move |_checked, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.toggle_ask_before_destructive_actions(cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Default model for new sessions",
                            "Used when a session has no model of its own",
                            if phone {
                                div().w_full()
                            } else {
                                div().w(px(320.))
                            }
                            .child(default_model_body),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Session indicator pulse threshold",
                            "Pulse when CPU usage is above this value",
                            settings_stepper(
                                "cpu-pulse-threshold-value",
                                Button::new("cpu-pulse-threshold-decrease")
                                    .label("-")
                                    .accessibility_label(
                                        "Decrease session indicator pulse threshold",
                                    )
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.cpu_pulse_threshold_percent
                                                == 0,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_cpu_pulse_threshold(-1, cx);
                                    })),
                                format!(
                                    "{}%",
                                    self.workspace_config.cpu_pulse_threshold_percent.min(100)
                                ),
                                Button::new("cpu-pulse-threshold-increase")
                                    .label("+")
                                    .accessibility_label(
                                        "Increase session indicator pulse threshold",
                                    )
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.cpu_pulse_threshold_percent
                                                >= 100,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_cpu_pulse_threshold(1, cx);
                                    })),
                            ),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Parallel project agents",
                            "Maximum delegated agents running at once",
                            settings_stepper(
                                "project-agent-concurrency-value",
                                Button::new("project-agent-concurrency-decrease")
                                    .label("-")
                                    .accessibility_label("Decrease parallel project agents")
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.project_agent_concurrency
                                                <= loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_project_agent_concurrency(-1, cx);
                                    })),
                                self.workspace_config.project_agent_concurrency.to_string(),
                                Button::new("project-agent-concurrency-increase")
                                    .label("+")
                                    .accessibility_label("Increase parallel project agents")
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.project_agent_concurrency
                                                >= loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_project_agent_concurrency(1, cx);
                                    })),
                            ),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Run queue timeout",
                            "How long a run may wait for a free agent slot before it is rejected",
                            settings_stepper(
                                "run-admission-timeout-value",
                                Button::new("run-admission-timeout-decrease")
                                    .label("-")
                                    .accessibility_label("Decrease run queue timeout")
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.run_admission_timeout_secs
                                                <= loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_run_admission_timeout(-5, cx);
                                    })),
                                format!(
                                    "{} min",
                                    self.workspace_config.run_admission_timeout_secs / 60
                                ),
                                Button::new("run-admission-timeout-increase")
                                    .label("+")
                                    .accessibility_label("Increase run queue timeout")
                                    .small()
                                    .disabled(
                                        !self.is_connected()
                                            || self.workspace_config.run_admission_timeout_secs
                                                >= loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.adjust_run_admission_timeout(5, cx);
                                    })),
                            ),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Auto-archive completed sub agents",
                            "Archive a delegated agent once its task is done and any code change is integrated",
                            Switch::new("auto-archive-completed-agents-toggle")
                                .checked(self.workspace_config.auto_archive_completed_agents)
                                .disabled(!self.is_connected())
                                .accessibility_label("Auto-archive completed sub agents")
                                .on_change({
                                    let view = cx.entity();
                                    move |checked, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.set_auto_archive_completed_agents(*checked, cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Automatic project titles",
                            "Name a project from the work its agent plans, or from its goal; a manual rename stops it",
                            Switch::new("auto-title-projects-toggle")
                                .checked(self.workspace_config.auto_title_projects)
                                .disabled(!self.is_connected())
                                .accessibility_label("Automatic project titles")
                                .on_change({
                                    let view = cx.entity();
                                    move |checked, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.set_auto_title_projects(*checked, cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        // How much of the agent's own output the transcript
                        // shows belongs with the agent settings, not with the
                        // window appearance ones.
                        .child(settings_row(
                            "Show model reasoning",
                            "Reveal the model's thinking above each answer",
                            Switch::new("show-reasoning-toggle")
                                .checked(self.show_reasoning)
                                .accessibility_label("Show model reasoning")
                                .on_change({
                                    let view = cx.entity();
                                    move |_checked, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.toggle_show_reasoning(cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Session issue links",
                            "Link the related issue above the conversation in the session header",
                            Switch::new("show-issue-references-toggle")
                                .checked(self.show_issue_references)
                                .accessibility_label("Session issue links")
                                .on_change({
                                    let view = cx.entity();
                                    move |checked, _window, cx| {
                                        let show = *checked;
                                        view.update(cx, |view, cx| {
                                            view.set_show_issue_references(show, cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Session pull request links",
                            "Link the related pull request above the conversation in the session header",
                            Switch::new("show-pull-request-references-toggle")
                                .checked(self.show_pull_request_references)
                                .accessibility_label("Session pull request links")
                                .on_change({
                                    let view = cx.entity();
                                    move |checked, _window, cx| {
                                        let show = *checked;
                                        view.update(cx, |view, cx| {
                                            view.set_show_pull_request_references(show, cx);
                                        });
                                    }
                                }),
                            false,
                            phone,
                        ))
                        .child(settings_row(
                            "Output detail",
                            self.output_detail.description(),
                            settings_choice_container(
                                OutputDetail::ALL
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, detail)| {
                                        let selected = detail == self.output_detail;
                                        settings_choice_chip(
                                            ("output-detail", index),
                                            detail.label(),
                                            selected,
                                            cx.listener(move |this, _, _, cx| {
                                                this.set_output_detail(detail, cx);
                                            }),
                                        )
                                        .into_any_element()
                                    })
                                    .collect(),
                            ),
                            false,
                            phone,
                        )),
                )
                .into_any_element(),
            SettingsSection::Supervisor => {
                let connected = self.is_connected();
                let busy = self.supervisor.policy_busy();
                let policy = &self.supervisor.policy;
                let strategy_label = match policy.afk.question_strategy {
                    loom_protocol::QuestionStrategy::Escalate => "Escalate",
                    loom_protocol::QuestionStrategy::Simplest => "Simplest (rules-only)",
                };
                let status_text = if self.supervisor.stored {
                    format!("Active (v{})", self.supervisor.version)
                } else {
                    "Dormant (no policy saved yet — sends 0 requests)".to_owned()
                };
                div()
                    .id("settings-supervisor-section")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(settings_section_heading("SUPERVISOR"))
                    .when_some(self.supervisor.error.clone(), |el, error| {
                        el.child(
                            div()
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
                        settings_card()
                            .child(settings_row(
                                "Policy scope",
                                &status_text,
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .children(self.render_supervisor_scope_preset_pill(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        cx,
                                    ))
                                    .child(
                                        Button::new("supervisor-scope-workspace")
                                            .label("Workspace")
                                            .small()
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
                                        Button::new("supervisor-scope-project")
                                            .label("Project")
                                            .small()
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
                                "Approve allowlisted read-only calls and deny writes after timeout",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Switch::new("supervisor-afk-toggle")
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
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "afk-enabled",
                                        loom_protocol::SupervisorPolicyField::AfkEnabled,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "AFK auto-approve read-only calls",
                                "Allowlisted read-only tools and safe commands only (fail-closed)",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Switch::new("supervisor-ro-auto-approve-toggle")
                                            .checked(policy.afk.read_only_auto_approve)
                                            .disabled(!connected || busy)
                                            .accessibility_label("AFK auto-approve read-only calls")
                                            .on_change({
                                                let view = cx.entity();
                                                move |_checked, _window, cx| {
                                                    view.update(cx, |view, cx| {
                                                        view.supervisor.toggle_read_only_auto_approve();
                                                        cx.notify();
                                                    });
                                                }
                                            }),
                                    )
                                    .children(self.render_supervisor_provenance_controls(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "ro-auto-approve",
                                        loom_protocol::SupervisorPolicyField::AfkReadOnlyAutoApprove,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "AFK question strategy",
                                "How AFK answers agent questions (supervisor model when configured, else rules)",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new("supervisor-question-strategy")
                                            .label(strategy_label)
                                            .small()
                                            .disabled(!connected || busy)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.cycle_question_strategy();
                                                cx.notify();
                                            })),
                                    )
                                    .children(self.render_supervisor_provenance_controls(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "question-strategy",
                                        loom_protocol::SupervisorPolicyField::AfkQuestionStrategy,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "AFK deny non-read-only after",
                                "Wait time before rejecting writes with the carry-on message",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(settings_stepper(
                                        "supervisor-deny-after-value",
                                        Button::new("supervisor-deny-after-decrease")
                                            .label("-")
                                            .small()
                                            .disabled(!connected || busy || policy.afk.deny_after_secs <= 1)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_deny_after_secs(-30);
                                                cx.notify();
                                            })),
                                        format!("{}s", policy.afk.deny_after_secs),
                                        Button::new("supervisor-deny-after-increase")
                                            .label("+")
                                            .small()
                                            .disabled(!connected || busy || policy.afk.deny_after_secs >= 3600)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_deny_after_secs(30);
                                                cx.notify();
                                            })),
                                    ))
                                    .children(self.render_supervisor_provenance_controls(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "deny-after",
                                        loom_protocol::SupervisorPolicyField::AfkDenyAfterSecs,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "Hung-command watch",
                                "Emit one advisory notice when a tool call runs past threshold",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Switch::new("supervisor-hung-watch-toggle")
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
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "hung-watch",
                                        loom_protocol::SupervisorPolicyField::HungWatchEnabled,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "Hung-command threshold",
                                "Seconds before flagging a running tool call",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(settings_stepper(
                                        "supervisor-hung-threshold-value",
                                        Button::new("supervisor-hung-threshold-decrease")
                                            .label("-")
                                            .small()
                                            .disabled(!connected || busy || policy.hung_watch.threshold_secs <= 10)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_hung_threshold_secs(-30);
                                                cx.notify();
                                            })),
                                        format!("{}s", policy.hung_watch.threshold_secs),
                                        Button::new("supervisor-hung-threshold-increase")
                                            .label("+")
                                            .small()
                                            .disabled(!connected || busy || policy.hung_watch.threshold_secs >= 7200)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_hung_threshold_secs(30);
                                                cx.notify();
                                            })),
                                    ))
                                    .children(self.render_supervisor_provenance_controls(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "hung-threshold",
                                        loom_protocol::SupervisorPolicyField::HungWatchThresholdSecs,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "Usage guard",
                                "Emit one advisory warning when a provider window crosses threshold",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Switch::new("supervisor-usage-guard-toggle")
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
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "usage-guard",
                                        loom_protocol::SupervisorPolicyField::UsageGuardEnabled,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "Usage warning threshold",
                                "Percent of a provider window before warning",
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(settings_stepper(
                                        "supervisor-usage-warn-value",
                                        Button::new("supervisor-usage-warn-decrease")
                                            .label("-")
                                            .small()
                                            .disabled(!connected || busy || policy.usage_guard.warn_at_pct <= 1)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_usage_warn_pct(-5);
                                                cx.notify();
                                            })),
                                        format!("{}%", policy.usage_guard.warn_at_pct),
                                        Button::new("supervisor-usage-warn-increase")
                                            .label("+")
                                            .small()
                                            .disabled(!connected || busy || policy.usage_guard.warn_at_pct >= 100)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.supervisor.adjust_usage_warn_pct(5);
                                                cx.notify();
                                            })),
                                    ))
                                    .children(self.render_supervisor_provenance_controls(
                                        SupervisorSettingsSurface::Settings,
                                        connected,
                                        "usage-warn",
                                        loom_protocol::SupervisorPolicyField::UsageGuardWarnAtPct,
                                        cx,
                                    )),
                                false,
                                phone,
                            ))
                            .child(self.render_supervisor_carry_on_row(
                                SupervisorSettingsSurface::Settings,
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
                                Button::new("supervisor-policy-refresh")
                                    .label("Reload")
                                    .ghost()
                                    .small()
                                    .disabled(!connected || busy)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_supervisor_policy(cx);
                                    })),
                            )
                            .child(
                                Button::new("supervisor-policy-save")
                                    .label(if self.supervisor.saving_policy {
                                        "Saving…"
                                    } else {
                                        "Save policy"
                                    })
                                    .primary()
                                    .small()
                                    .disabled(!connected || busy)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.save_supervisor_policy_from(
                                            SupervisorSettingsSurface::Settings,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(self.render_supervisor_model_preferences_section(
                        SupervisorSettingsSurface::Settings,
                        connected,
                        cx,
                    ))
                    .child(self.render_supervisor_allowlists_section(
                        SupervisorSettingsSurface::Settings,
                        connected,
                        cx,
                    ))
                    .child(self.render_supervisor_instructions_and_presets_section(
                        SupervisorSettingsSurface::Settings,
                        connected,
                        phone,
                        cx,
                    ))
                    .into_any_element()
            }
            SettingsSection::Providers => {
                let node_name = self
                    .providers_node_id
                    .as_ref()
                    .and_then(|node_id| self.node_names.get(node_id))
                    .map_or("this worker", String::as_str);
                div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(settings_section_heading("PROVIDERS"))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x8f98a6))
                        .child(format!("Configured on {node_name}")),
                )
                .child(
                    settings_card().child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .gap_3()
                            .px_4()
                            .py_3()
                            .child(
                                div()
                                    .w(px(30.))
                                    .h(px(30.))
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .bg(rgb(0x20242c))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(AssetIconName::Globe)
                                            .size_4()
                                            .text_color(rgb(0x93c5fd)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(
                                        div()
                                            .id("settings-github-copilot-title")
                                            .test_support()
                                            .aria_label("GitHub Copilot")
                                            .text_sm()
                                            .child("GitHub Copilot"),
                                    )
                                    .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
                                        "Lets this worker use GitHub Copilot as a model \
                                         provider. Separate from signing in to the worker.",
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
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
                                    }),
                            ),
                    ),
                )
                .child(
                    settings_card().child(settings_row(
                        "GitHub repository access",
                        "Authorize clone, push, and pull requests through the GitHub CLI app on the worker",
                        div()
                            .flex()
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
                                        .on_click(cx.listener(
                                            Self::authorize_github_repository,
                                        )),
                                )
                            }),
                        true,
                        phone,
                    )),
                )
                .child(
                    settings_card().child(settings_row(
                        "Allow GitHub writes and pull requests",
                        "Let the agent push branches and open pull requests with the connected account",
                        Switch::new("github-write-access-toggle")
                            .checked(self.github_write_access)
                            .disabled(!self.github_repository_connected)
                            .accessibility_label("Allow GitHub writes and pull requests")
                            .on_change({
                                let view = cx.entity();
                                move |checked, _window, cx| {
                                    let enabled = *checked;
                                    view.update(cx, |view, cx| {
                                        view.toggle_github_write_access(enabled, cx);
                                    });
                                }
                            }),
                        true,
                        phone,
                    )),
                )
                .child(self.render_providers(cx))
                .into_any_element()
            }
            SettingsSection::Workers => {
                let mut card = settings_card();
                if self.worker_nodes.is_empty() {
                    let empty_message = "No worker connected. Add one below to load your sessions.";
                    card = card.child(
                        div()
                            .id("worker-nodes-empty")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(empty_message)
                            .px_4()
                            .py_3()
                            .text_xs()
                            .text_color(rgb(0x8f98a6))
                            .child(empty_message),
                    );
                }
                card = card.children(self.worker_nodes.iter().enumerate().map(|(index, node)| {
                    let id = node.id;
                    let status = &node.status;
                    let node_id = status.node_id.clone();
                    let resources = &status.resources;
                    let display_name = worker_node_display_name(node);
                    let connection_label = match node.connection_state {
                        WorkerConnectionState::Disconnected => "not connected",
                        WorkerConnectionState::Connecting => "connecting",
                        WorkerConnectionState::Connected if status.online => "connected · online",
                        WorkerConnectionState::Connected => "connected · offline",
                        WorkerConnectionState::Failed => "connection failed",
                    };
                    let status_heading = format!("{display_name} · {connection_label}");
                    let resource_summary = format_worker_node_resources(resources);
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
                        .px_4()
                        .py_3()
                        .when(index > 0, |element| {
                            element.border_t_1().border_color(rgb(0x242833))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .id(format!("worker-node-status-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(status_heading.clone())
                                        .text_sm()
                                        .text_color(rgb(0xe5e7eb))
                                        .child(status_heading),
                                )
                                .child(
                                    div()
                                        .id(format!("worker-node-resources-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(resource_summary.clone())
                                        .text_xs()
                                        .text_color(rgb(0x8f98a6))
                                        .child(resource_summary),
                                )
                                .child(
                                    div()
                                        .id(format!("worker-node-identity-{id}"))
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(identity_summary.clone())
                                        .text_xs()
                                        .text_color(rgb(0x64748b))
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
                                                rgb(0xfca5a5)
                                            } else {
                                                rgb(0xfcd34d)
                                            })
                                            .child(detail.to_owned()),
                                    )
                                }),
                        )
                        .when(!node.is_local, |element| {
                            element.child(
                                Button::new(format!("remove-worker-node-{id}"))
                                    .label("Remove")
                                    .accessibility_label(format!("Remove {display_name}"))
                                    .small()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.remove_worker_node(id, cx)
                                    })),
                            )
                        })
                        .when(
                            !node.is_local && self.node_backends.contains_key(&node_id),
                            |element| {
                                element.child(
                                    Button::new(format!("worker-node-providers-{id}"))
                                        .label("Providers")
                                        .accessibility_label(format!("Providers for {display_name}"))
                                        .small()
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.open_providers_for_node(node_id.clone(), cx)
                                        })),
                                )
                            },
                        )
                }));

                let connect_hint = if cfg!(target_family = "wasm") {
                    "Enter a ws:// or wss:// worker URL. Leave the access token empty to sign in \
                     with GitHub. URLs are shared; access tokens are not."
                } else {
                    "Enter a ws:// or wss:// worker URL, or ssh://user@host to install and connect \
                     a worker over SSH. Leave the access token empty to sign in with GitHub. URLs \
                     are shared; access tokens are not."
                };

                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(settings_section_heading("WORKERS"))
                    .when_some(self.browser_startup_error.as_deref(), |element, error| {
                        element.child(
                            div()
                                .id("worker-browser-startup-error")
                                .test_support()
                                .role(Role::Alert)
                                .aria_label(error.to_owned())
                                .text_xs()
                                .text_color(rgb(0xfca5a5))
                                .child(error.to_owned()),
                        )
                    })
                    .child(card)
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
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.connect_worker_node(cx)
                                        })),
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
                                        .text_color(rgb(0xfca5a5))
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
                            .text_color(rgb(0x64748b))
                            .child(connect_hint),
                    )
                    .child(self.render_worker_sign_in_row(cx))
                    .into_any_element()
            }
            SettingsSection::Appearance => div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(settings_section_heading("APPEARANCE"))
                .child(
                    settings_card()
                        .child(settings_row(
                            "Theme",
                            "Follow the system or choose a palette",
                            settings_choice_container(
                                ThemeChoice::ALL
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, choice)| {
                                        let selected = choice == self.theme_choice;
                                        settings_choice_chip(
                                            ("theme-choice", index),
                                            choice.label(),
                                            selected,
                                            cx.listener(move |this, _, window, cx| {
                                                this.select_theme(choice, window, cx);
                                            }),
                                        )
                                        .into_any_element()
                                    })
                                    .collect(),
                            ),
                            true,
                            phone,
                        ))
                        .child(settings_row(
                            "Font size",
                            "Relative to the system display scale",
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
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.adjust_font_scale(
                                                -FONT_SCALE_STEP_PERCENT,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child({
                                    let value = format!("{}%", self.font_scale_percent);
                                    div()
                                        .id("font-scale-value")
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_value(value.clone())
                                        .w(px(52.))
                                        .text_center()
                                        .text_sm()
                                        .child(value)
                                })
                                .child(
                                    Button::new("font-scale-increase")
                                        .label("+")
                                        .accessibility_label("Increase font size")
                                        .small()
                                        .disabled(self.font_scale_percent >= MAX_FONT_SCALE_PERCENT)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.adjust_font_scale(
                                                FONT_SCALE_STEP_PERCENT,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("font-scale-reset")
                                        .label("Reset")
                                        .accessibility_label("Reset font size")
                                        .ghost()
                                        .small()
                                        .disabled(
                                            self.font_scale_percent == DEFAULT_FONT_SCALE_PERCENT,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_font_scale_percent(
                                                DEFAULT_FONT_SCALE_PERCENT,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                            false,
                            phone,
                        )),
                )
                .into_any_element(),
            SettingsSection::About => {
                let subtitle = about_backend_label(
                    self.demo_workspace,
                    self.browser_client,
                    self.backend_endpoint.as_deref(),
                );
                let version = about_version_label(about_build_version(), about_git_revision());
                let platform = about_platform_label(
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    self.browser_client,
                );
                let protocol =
                    about_protocol(CURRENT_PROTOCOL_VERSION, self.server_protocol_version);
                let protocol_color = if protocol.mismatch {
                    rgb(0xfcd34d)
                } else {
                    rgb(0xb7c0d0)
                };

                let mut links_card = settings_card();
                for (index, link) in about_links().into_iter().enumerate() {
                    let url = link.url();
                    let open_url = url.clone();
                    let label = link.label;
                    links_card = links_card.child(settings_row(
                        label,
                        url.as_str(),
                        Button::new(link.id)
                            .label("Open")
                            .ghost()
                            .small()
                            .accessibility_label(format!("Open {label}"))
                            .tooltip(format!("Open {label}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(error) = open_external_url(&open_url) {
                                    this.record_status(format!(
                                        "Could not open {label} ({open_url}): {error}. The URL is shown above and can be copied."
                                    ));
                                }
                                cx.notify();
                            })),
                        index == 0,
                        phone,
                    ));
                }

                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(settings_section_heading("ABOUT"))
                    .child(
                        settings_card().child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .px_4()
                                .py_6()
                                .child(div().text_lg().text_color(rgb(0xf3f4f6)).child("Loom"))
                                .child(
                                    div()
                                        .id("about-subtitle")
                                        .test_support()
                                        .text_sm()
                                        .text_color(rgb(0x8f98a6))
                                        .child(subtitle),
                                ),
                        ),
                    )
                    .child(settings_section_heading("THIS BUILD"))
                    .child(
                        settings_card()
                            .child(settings_row(
                                "Version",
                                "",
                                about_value("about-version", version, rgb(0xb7c0d0)),
                                true,
                                phone,
                            ))
                            .child(settings_row(
                                "Platform",
                                "",
                                about_value("about-platform", platform, rgb(0xb7c0d0)),
                                false,
                                phone,
                            ))
                            .child(settings_row(
                                "Protocol",
                                "",
                                about_value("about-protocol", protocol.text, protocol_color),
                                false,
                                phone,
                            )),
                    )
                    .child(settings_section_heading("LINKS"))
                    .child(links_card)
                    .into_any_element()
            }
        };

        div()
            .id("settings-dialog")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Settings")
            .occlude()
            .size_full()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0x111318))
            .text_color(rgb(0xe5e7eb))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .when(!phone, |element| element.px_6().py_4())
                    .when(phone, |element| element.py_3())
                    .border_b_1()
                    .border_color(rgb(0x242833))
                    .child(
                        div()
                            .id("settings-dialog-title")
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label("Settings")
                            .text_sm()
                            .text_color(rgb(0xf3f4f6))
                            .child("Settings"),
                    )
                    .child(
                        Button::new("close-settings")
                            .icon(Icon::new(IconName::Close))
                            .ghost()
                            .small()
                            .accessibility_label("Close settings")
                            .tooltip("Close settings")
                            .on_click(cx.listener(Self::close_settings)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .when(phone, |element| element.flex_col())
                    .child(settings_nav(section, phone, cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .w_full()
                            .h_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("settings-content")
                                    .test_support()
                                    .size_full()
                                    .p_4()
                                    .when(!phone, |element| element.p_6().pr(px(28.)))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.settings_scroll_handle)
                                    .child(content),
                            )
                            .child(
                                div().absolute().inset_0().child(
                                    Scrollbar::vertical(&self.settings_scroll_handle)
                                        .id("settings-content-scrollbar")
                                        .mode(ScrollbarMode::Always)
                                        .viewport_from_layout(),
                                ),
                            ),
                    ),
            )
            .into_any()
    }

    /// Every provider configured on the shown worker. GitHub Copilot is
    /// included: it carries no API key, but it does carry a discovered model
    /// catalog that the worker drops on a restart, so it needs the same
    /// refresh action as an API-key provider.
    fn render_providers(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let providers = self.providers.iter().collect::<Vec<_>>();
        let mut body = div().w_full().flex().flex_col().gap_2();
        if providers.is_empty() {
            body = body.child(
                settings_card().child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(rgb(0x8f98a6))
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
                                        .text_color(rgb(0xf3f4f6))
                                        .child(provider.display_name.clone()),
                                )
                                .child(div().text_xs().text_color(rgb(0x8f98a6)).child(detail)),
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
                                .text_color(rgb(0x8f98a6))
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
                        .text_color(rgb(0xf3f4f6))
                        .child("Add an OpenAI-compatible provider"),
                )
                .child(div().text_xs().text_color(rgb(0x8f98a6)).child(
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
                        .child(div().text_xs().text_color(rgb(0x8f98a6)).child(label))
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
                    .text_color(rgb(0x8f98a6))
                    .child(status.clone()),
            );
        }
        card.into_any_element()
    }
}

/// The surface a small dialog is drawn on.
///
/// A wider layout floats the card at the offset these dialogs have always used.
/// A phone cannot hold it there: the card's fixed width added to that offset
/// puts its right side past the viewport edge, so a phone insets the card inside
/// the viewport, over a dimmed backdrop, instead.
fn dialog_surface(id: &'static str, phone: bool, card: impl IntoElement) -> gpui_kit::AnyElement {
    div()
        .id(id)
        .test_support()
        .occlude()
        .absolute()
        .when(phone, |element| {
            element
                .top(px(0.))
                .left(px(0.))
                .size_full()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::hsla(0., 0., 0., 0.55))
        })
        .when(!phone, |element| element.top(px(120.)).left(px(280.)))
        .child(card)
        .into_any()
}

/// The card a small dialog is drawn on, sized to the layout showing it. The
/// caller names it, so both the card and its actions can be identified.
fn dialog_card(phone: bool) -> gpui_kit::Div {
    div()
        .when(phone, |card| card.w_full().max_w(px(420.)))
        .when(!phone, |card| card.w(px(420.)))
        .p_3()
        .rounded_lg()
        .bg(rgb(0x1b1d24))
        .border_1()
        .border_color(rgb(0x3b4555))
        .shadow_lg()
        .text_color(rgb(0xe5e7eb))
}

/// Gives one dialog action a finger-sized target that splits the card's width,
/// which a phone needs because there the card is as narrow as the screen.
fn dialog_action(button: gpui_kit::Div, phone: bool) -> gpui_kit::Div {
    button.when(phone, |button| {
        button
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .min_h(px(44.))
    })
}

/// Subtitle for a repository already cloned on the worker node, e.g.
/// `main · cloned 3m ago`.
fn cloned_repository_subtitle(repository: &ClonedRepository) -> String {
    let mut parts = Vec::new();
    if let Some(branch) = &repository.branch {
        parts.push(branch.clone());
    }
    let now = Timestamp::now().as_unix_millis();
    parts.push(format!(
        "cloned {}",
        relative_time(repository.last_used_at.as_unix_millis(), now)
    ));
    parts.join(" · ")
}
