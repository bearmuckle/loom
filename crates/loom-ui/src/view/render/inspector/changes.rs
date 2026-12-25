use super::*;

use gpui_kit::component::diff::Diff;

impl LoomView {
    pub(crate) fn render_inspector_changes(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let layout = responsive_layout_for(window);
        let phone = layout.phone;
        let touch = layout.touch;
        let show_file_list = !phone || self.review.selected_path.is_none();
        let show_detail = !phone || self.review.selected_path.is_some();
        let mut body = div()
            .when(!phone, |element| {
                element
                    .w(px(240.))
                    .h_full()
                    .border_r_1()
                    .border_color(theme::border())
            })
            .when(phone, |element| element.flex_1().min_h(px(0.)).w_full())
            .id("changes-sidebar-scroll")
            .test_support()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .pb(px(8.) + bottom_occlusion(window));

        let filter = self
            .review_filter_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let mut visible_repository_files = 0usize;
        if let Some(input) = self.review_filter_input.as_ref() {
            body = body.child(
                focusable_input(input, KitInput::new(input).id("review-file-filter").small())
                    .w_full()
                    .pb_1(),
            );
        }

        if self.project_child_review.is_none() && self.session_repositories.len() > 1 {
            body = body.child(section_heading("REPOSITORIES"));
            for (index, repository) in self.session_repositories.iter().enumerate() {
                let selected = self.selected_repository_id == Some(repository.id);
                let repository_id = repository.id;
                let name = repository_display_name(&repository.source);
                body = body.child(
                    div()
                        .id(("review-repository", index))
                        .px_2()
                        .py_1()
                        .when(touch, |el| el.min_h(px(44.)).flex().items_center())
                        .rounded_sm()
                        .cursor_pointer()
                        .when(selected, |element| element.bg(theme::active()))
                        .hover(|style| style.bg(theme::control()))
                        .text_sm()
                        .text_color(if selected {
                            theme::foreground()
                        } else {
                            theme::muted()
                        })
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_session_repository(repository_id, cx);
                        })),
                );
            }
        }

        if let Some(status) = &self.review.vcs {
            let matching = status
                .files
                .iter()
                .filter(|file| filter.is_empty() || file.path.to_lowercase().contains(&filter))
                .collect::<Vec<_>>();
            visible_repository_files = matching.len();
            let (files, additions, deletions) = git_status_totals(status);
            body = body.child(
                div()
                    .mt_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_heading(if self.project_child_review.is_some() {
                        "CHILD WORKTREE CHANGES"
                    } else {
                        "REPOSITORY CHANGES"
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font())
                            .text_xs()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div().text_color(theme::muted()).child(format!("{files}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme::success())
                                            .child(format!("+{additions}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme::danger())
                                            .child(format!("-{deletions}")),
                                    ),
                            ),
                    ),
            );
            for (index, file) in matching.iter().enumerate() {
                let path = file.path.clone();
                let project_child_review = self.project_child_review.is_some();
                let staged = matches!(
                    file.worktree,
                    GitFileStatusKind::Unknown | GitFileStatusKind::Ignored
                );
                let selected = self.review.selected_path.as_deref() == Some(&file.path)
                    && self.review.selected_staged == staged;
                let kind = if staged { file.index } else { file.worktree };
                let (additions, deletions) = if staged {
                    (file.index_additions, file.index_deletions)
                } else {
                    (file.worktree_additions, file.worktree_deletions)
                };
                body = body.child(
                    div()
                        .id(("git-file", index))
                        .px_2()
                        .py_1()
                        .when(touch, |el| el.min_h(px(44.)))
                        .rounded_sm()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .when(selected, |element| element.bg(theme::active()))
                        .hover(|style| style.bg(theme::control()))
                        .child(
                            div()
                                .w(px(12.))
                                .flex_shrink_0()
                                .font_family(mono_font())
                                .text_sm()
                                .text_color(git_status_color(kind))
                                .child(git_status_glyph(kind)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_sm()
                                .text_color(theme::foreground())
                                .child(file.path.clone()),
                        )
                        .when(file.conflicted, |element| {
                            element.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme::danger_surface())
                                    .text_xs()
                                    .text_color(theme::danger())
                                    .child("conflict"),
                            )
                        })
                        .when(additions > 0 || deletions > 0, |element| {
                            element.child(counts(additions, deletions))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !project_child_review {
                                this.open_review_diff(path.clone(), staged, cx);
                            }
                        })),
                );
                if !staged && file.index != GitFileStatusKind::Unknown {
                    let path = file.path.clone();
                    let project_child_review = self.project_child_review.is_some();
                    body = body.child(
                        div()
                            .id(("git-staged-file", index))
                            .ml_5()
                            .mr_1()
                            .px_1()
                            .py_1()
                            .when(touch, |el| el.min_h(px(40.)))
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::control()))
                            .child(div().text_xs().text_color(theme::accent()).child("staged"))
                            .child(div().flex_1())
                            .child(counts(file.index_additions, file.index_deletions))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !project_child_review {
                                    this.open_review_diff(path.clone(), true, cx);
                                }
                            })),
                    );
                }
            }
        }

        let workspace_changes = if self.project_child_review.is_some() {
            Vec::new()
        } else {
            self.review
                .changes
                .iter()
                .enumerate()
                .filter(|(_, change)| {
                    self.review.repositories_loaded
                        && !belongs_to_repository(&change.path, &self.session_repositories)
                        && (filter.is_empty() || change.path.to_lowercase().contains(&filter))
                })
                .collect::<Vec<_>>()
        };
        let visible_workspace_files = workspace_changes.len();
        if !workspace_changes.is_empty() {
            body = body.child(div().mt_2().child(section_heading("OTHER WORKSPACE FILES")));
        }
        for (index, change) in workspace_changes {
            let path = change.path.clone();
            body = body.child(
                div()
                    .id(("review-file", index))
                    .px_2()
                    .py_1()
                    .when(touch, |el| el.min_h(px(44.)))
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::control()))
                    .child(
                        div()
                            .w(px(44.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(change_color(change.kind))
                            .child(change_kind_label(change.kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(change.path.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_review_file(path.clone(), cx);
                        cx.notify();
                    })),
            );
        }

        if self.project_child_review.is_none() && !self.review.repositories_loaded {
            body = body.child(empty_note("Loading repositories…"));
        } else if self.review.changes.is_empty()
            && self
                .review
                .vcs
                .as_ref()
                .is_none_or(|status| status.files.is_empty())
        {
            body = body.child(empty_note("No changed files"));
        } else if visible_repository_files == 0 && visible_workspace_files == 0 {
            body = body.child(empty_note("No files match the filter"));
        }

        let mut detail = div().flex_1().min_w(px(0.)).min_h(px(0.)).flex().flex_col();
        if let Some(path) = &self.review.selected_path {
            detail = detail.child(self.render_changes_detail_header(path, layout, cx));
        }
        if self.review.loading_diff {
            detail = detail.child(div().p_3().text_sm().child("Loading diff…"));
        } else if let Some(error) = &self.review.diff_error {
            detail = detail.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(theme::danger())
                    .child(error.clone()),
            );
        } else if let Some(diff) = &self.review.selected_diff {
            if diff.binary {
                detail = detail.child(empty_note("Binary file: no text diff is available."));
            } else if let Some(diff_view) = &self.review.diff_view {
                // The component owns its vertical and horizontal scrolling, so
                // it is given the remaining height directly instead of a scroll
                // wrapper of our own.
                detail = detail.child(
                    div()
                        .id("review-diff-surface")
                        .test_support()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .child(
                            Diff::new(diff_view)
                                .header_visible(false)
                                .soft_wrap(self.review.wrap_lines),
                        ),
                );
            } else {
                detail = detail.child(empty_note(if diff.truncated {
                    "The first changed line exceeds the review size limit."
                } else {
                    "No line changes in this version of the file."
                }));
            }
            if diff.truncated {
                detail =
                    detail.child(
                        div().p_2().text_xs().text_color(theme::warning()).child(
                            "Diff exceeds the review size limit; showing the beginning only.",
                        ),
                    );
            }
        } else if let Some(file) = &self.review.selected_file {
            detail = detail.child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .id("review-file-scroll")
                    .overflow_y_scroll()
                    .p_3()
                    .child(file_content_view(
                        "review-file-content",
                        file,
                        self.review.wrap_lines,
                    )),
            );
        } else {
            detail = detail.child(empty_note("Select a changed file to review its diff."));
        }

        div()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .flex()
            .when(phone, |element| element.flex_col())
            .when(show_file_list, |element| element.child(body))
            .when(show_detail, |element| element.child(detail))
    }

    fn render_changes_detail_header(
        &self,
        path: &str,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phone = layout.phone;
        let touch = layout.touch;
        let subtitle = if self.project_child_review.is_some() {
            "Project child checkout · read only"
        } else if self.review.selected_file.is_some() {
            "Current file · no repository diff"
        } else if self.review.selected_staged {
            "Staged changes · read only"
        } else {
            "Working changes · read only"
        };
        let path_owned = path.to_owned();
        let patch_text = self
            .review
            .selected_diff
            .as_ref()
            .map(|diff| diff.patch.clone())
            .unwrap_or_default();
        div()
            .w_full()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme::border())
            .flex()
            .when(phone, |el| el.flex_col().gap_2())
            .when(!phone, |el| el.items_center().justify_between().gap_2())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.))
                    .when(phone, |row| {
                        row.child(
                            Button::new("changes-back-to-files")
                                .icon(Icon::new(IconName::ChevronLeft))
                                .label("Files")
                                .ghost()
                                .h(layout.control_size())
                                .accessibility_label("Back to changed files")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.review.selected_path = None;
                                    this.review.selected_file = None;
                                    this.review.clear_diff();
                                    this.review.diff_error = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .text_color(theme::foreground())
                                    .child(path.to_owned()),
                            )
                            .child(div().text_xs().text_color(theme::muted()).child(subtitle)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .when(self.review.diff_view.is_some(), |header| {
                        header
                            .child(
                                Button::new("previous-review-hunk")
                                    .icon(Icon::new(AssetIconName::ArrowUp))
                                    .ghost()
                                    .when(touch, |button| {
                                        button.h(layout.control_size()).w(layout.control_size())
                                    })
                                    .when(!touch, |button| button.xsmall())
                                    .tooltip("Previous hunk")
                                    .accessibility_label("Previous hunk")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.jump_review_hunk(false, cx)
                                    })),
                            )
                            .child(
                                Button::new("next-review-hunk")
                                    .icon(Icon::new(AssetIconName::ArrowDown))
                                    .ghost()
                                    .when(touch, |button| {
                                        button.h(layout.control_size()).w(layout.control_size())
                                    })
                                    .when(!touch, |button| button.xsmall())
                                    .tooltip("Next hunk")
                                    .accessibility_label("Next hunk")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.jump_review_hunk(true, cx)
                                    })),
                            )
                    })
                    .child(
                        Button::new("toggle-review-wrap")
                            .label(if self.review.wrap_lines {
                                "No wrap"
                            } else {
                                "Wrap"
                            })
                            .ghost()
                            .when(touch, |button| button.h(layout.control_size()))
                            .when(!touch, |button| button.xsmall())
                            .tooltip("Toggle line wrapping")
                            .accessibility_label("Toggle line wrapping")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_review_wrap(cx))),
                    )
                    .when(!patch_text.is_empty(), |header| {
                        header.child(
                            Button::new("copy-review-patch")
                                .icon(Icon::new(AssetIconName::Copy))
                                .ghost()
                                .when(touch, |button| {
                                    button.h(layout.control_size()).w(layout.control_size())
                                })
                                .when(!touch, |button| button.xsmall())
                                .tooltip("Copy diff patch")
                                .accessibility_label("Copy diff patch")
                                .on_click({
                                    let patch_text = patch_text.clone();
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            patch_text.clone(),
                                        ));
                                    }
                                }),
                        )
                    })
                    .child(
                        Button::new("copy-review-path")
                            .label("Path")
                            .ghost()
                            .when(touch, |button| button.h(layout.control_size()))
                            .when(!touch, |button| button.xsmall())
                            .tooltip("Copy file path")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    path_owned.clone(),
                                ));
                            }),
                    ),
            )
    }
}

fn counts(additions: u32, deletions: u32) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .font_family(mono_font())
        .text_xs()
        .when(additions > 0, |element| {
            element.child(
                div()
                    .text_color(theme::success())
                    .child(format!("+{additions}")),
            )
        })
        .when(deletions > 0, |element| {
            element.child(
                div()
                    .text_color(theme::danger())
                    .child(format!("-{deletions}")),
            )
        })
}

fn repository_display_name(source: &str) -> String {
    let name = source
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("Repository");
    // A recorded source is the clone URL or path the repository was attached
    // from, so a GitHub checkout would otherwise read `loom.git`.
    name.strip_suffix(".git").unwrap_or(name).to_owned()
}

fn git_status_totals(status: &GitRepositoryStatus) -> (usize, u64, u64) {
    let mut additions = 0;
    let mut deletions = 0;
    for file in &status.files {
        let staged = matches!(
            file.worktree,
            GitFileStatusKind::Unknown | GitFileStatusKind::Ignored
        );
        let (file_additions, file_deletions) = if staged {
            (file.index_additions, file.index_deletions)
        } else {
            (file.worktree_additions, file.worktree_deletions)
        };
        additions += u64::from(file_additions);
        deletions += u64::from(file_deletions);
    }
    (status.files.len(), additions, deletions)
}

/// Renders a read-only file with line numbers when the lines are short enough,
/// otherwise falls back to plain wrapping text.
pub(crate) fn file_content_view(
    id: impl Into<gpui_kit::ElementId>,
    file: &loom_protocol::SessionFilesystemFile,
    wrap: bool,
) -> gpui_kit::AnyElement {
    let language = Language::from_path(&file.path);
    if wrap {
        render_code_block_wrapped(id, &file.content, language)
    } else {
        render_code_block(id, &file.content, language, true)
    }
}

fn render_code_block_wrapped(
    id: impl Into<gpui_kit::ElementId>,
    code: &str,
    language: Language,
) -> gpui_kit::AnyElement {
    let spans = syntax::highlight(code, language);
    let mut lines = code.split('\n').collect::<Vec<_>>();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    let mut column = div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .font_family(mono_font())
        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
        .whitespace_normal();
    let mut offset = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let line_start = offset;
        let line_end = line_start + line.len();
        let highlights = syntax::line_highlights(&spans, line_start..line_end);
        column = column.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .w_full()
                .child(
                    div()
                        .w(px(34.))
                        .flex_shrink_0()
                        .pr_2()
                        .text_right()
                        .text_color(theme::muted())
                        .child(format!("{}", index + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(StyledText::new(line.to_string()).with_highlights(highlights)),
                ),
        );
        offset = line_end + 1;
    }
    column.into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_labels_read_a_clone_url_as_its_repository_name() {
        // A recorded source is the clone URL or path it was attached from.
        assert_eq!(
            repository_display_name("https://github.com/bearmuckle/loom.git"),
            "loom"
        );
        assert_eq!(
            repository_display_name("ssh://git@github.com/bearmuckle/loom.git"),
            "loom"
        );
        assert_eq!(repository_display_name("/home/bjorn/src/loom"), "loom");
        // A legacy display name still renders as it did.
        assert_eq!(repository_display_name("repositories/parent"), "parent");
        assert_eq!(repository_display_name(""), "Repository");
    }
}
