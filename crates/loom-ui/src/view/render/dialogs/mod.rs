mod auth_providers;
mod source;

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
    pub(crate) fn render_project_delete_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.dialogs.project_delete else {
            return div().into_any();
        };
        let in_flight = dialog.in_flight;
        let title = if dialog.sub_agent {
            "Delete sub-agent"
        } else {
            "Delete project"
        };
        let consequence = if dialog.sub_agent {
            "Permanently deletes this sub-agent session, its transcript, and any remaining checkout."
                .to_owned()
        } else {
            project_deletion_consequence(&dialog.name, dialog.session_count)
        };
        let mut card = div()
            .id("project-delete-card")
            .test_support()
            .w_full()
            .max_w(px(460.))
            .p_4()
            .rounded_lg()
            .bg(theme::control())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .text_color(theme::foreground())
            .child(
                div()
                    .id("project-delete-title")
                    .test_support()
                    .aria_label(title)
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(title),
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
                    .text_color(theme::muted())
                    .child(consequence),
            )
            .when(!dialog.sub_agent, |card| {
                card.child(
                    div()
                        .id("project-delete-cancellation")
                        .test_support()
                        .aria_label(PROJECT_DELETE_CANCELLATION)
                        .mt_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(PROJECT_DELETE_CANCELLATION),
                )
            })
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
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::danger())
                    .text_sm()
                    .text_color(theme::danger())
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
            .p_4()
            .pb(px(16.) + bottom_occlusion(window))
            .flex()
            .items_center()
            .justify_center()
            .window_rounded()
            .bg(gpui_kit::hsla(0., 0., 0., 0.55))
            .child(
                card.child(
                    div()
                        .mt_3()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            div().when(layout.phone, |el| el.flex_1()).child(
                                Button::new("project-delete-cancel")
                                    .label("Cancel")
                                    .when(layout.touch, |button| button.h(layout.control_size()))
                                    .when(layout.phone, |button| button.w_full())
                                    .disabled(in_flight)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.cancel_project_delete(cx);
                                    })),
                            ),
                        )
                        .child(
                            div().when(layout.phone, |el| el.flex_1()).child(
                                Button::new("project-delete-confirm")
                                    .label("Delete")
                                    .danger()
                                    .when(layout.touch, |button| button.h(layout.control_size()))
                                    .when(layout.phone, |button| button.w_full())
                                    .disabled(in_flight)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.confirm_project_delete(cx);
                                    })),
                            ),
                        ),
                ),
            )
            .into_any()
    }

    /// Confirmation modal opened from the phone session header overflow menu
    /// when archiving the active project.
    pub(crate) fn render_archive_confirm_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some((project_session_id, project_name)) = self.dialogs.archive_confirm.clone() else {
            return div().into_any();
        };
        let card = div()
            .id("archive-project-confirm-card")
            .test_support()
            .w_full()
            .max_w(px(420.))
            .p_4()
            .rounded_lg()
            .bg(theme::control())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_2()
            .text_color(theme::foreground())
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Archive project?"),
            )
            .child(div().text_xs().text_color(theme::muted()).child(format!(
                "Moves {project_name} to Archived sessions. You can restore it later."
            )))
            .child(
                div()
                    .mt_2()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div().when(layout.phone, |el| el.flex_1()).child(
                            Button::new("cancel-archive-project-dialog")
                                .label("Cancel")
                                .when(layout.touch, |button| button.h(layout.control_size()))
                                .when(layout.phone, |button| button.w_full())
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.dialogs.archive_confirm = None;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        div().when(layout.phone, |el| el.flex_1()).child(
                            Button::new("confirm-archive-project-dialog")
                                .label("Archive")
                                .danger()
                                .when(layout.touch, |button| button.h(layout.control_size()))
                                .when(layout.phone, |button| button.w_full())
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.dialogs.archive_confirm = None;
                                    view.archive_header_project(project_session_id, cx);
                                })),
                        ),
                    ),
            );
        div()
            .id("archive-project-confirm-dialog")
            .test_support()
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .p_4()
            .pb(px(16.) + bottom_occlusion(window))
            .flex()
            .items_center()
            .justify_center()
            .window_rounded()
            .bg(gpui_kit::hsla(0., 0., 0., 0.55))
            .on_click(cx.listener(|view, _, _, cx| {
                view.dialogs.archive_confirm = None;
                cx.notify();
            }))
            .child(card.on_click(cx.listener(|_, _, _, cx| cx.stop_propagation())))
            .into_any()
    }

    /// Renders the dialog that renames the session or project on screen.
    pub(crate) fn render_rename_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.dialogs.rename else {
            return div().into_any();
        };
        let phone = layout.phone;
        dialog_surface(
            "rename-dialog",
            phone,
            window,
            dialog_card(phone)
                .id("rename-card")
                .test_support()
                .child(div().text_sm().text_color(theme::foreground()).child(
                    if dialog.is_project {
                        "Rename project"
                    } else {
                        "Rename session"
                    },
                ))
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!("Current name: {}", dialog.session.name)),
                )
                .child({
                    let rename_input = self
                        .dialogs
                        .rename_input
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
                                    .bg(theme::border())
                                    .hover(|style| style.bg(theme::active()))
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
                                    .bg(theme::accent())
                                    .text_sm()
                                    .text_color(theme::accent_foreground())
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.dialogs.sub_project else {
            return div().into_any();
        };
        let phone = layout.phone;
        dialog_surface(
            "sub-project-dialog",
            phone,
            window,
            dialog_card(phone)
                .id("sub-project-card")
                .test_support()
                .child(
                    div()
                        .text_sm()
                        .text_color(theme::foreground())
                        .child("New sub project"),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!(
                            "Branches from {}. It gets its own session, sources, and checkouts.",
                            dialog.parent_name
                        )),
                )
                .child({
                    let sub_project_input = self
                        .dialogs
                        .sub_project_input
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
                                    .bg(theme::border())
                                    .hover(|style| style.bg(theme::active()))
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
                                    .bg(theme::accent())
                                    .text_sm()
                                    .text_color(theme::accent_foreground())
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
}

/// The surface a small dialog is drawn on.
///
/// A wider layout floats the card at the offset these dialogs have always used.
/// A phone cannot hold it there: the card's fixed width added to that offset
/// puts its right side past the viewport edge, so a phone insets the card inside
/// the viewport, over a dimmed backdrop, instead.
pub(super) fn dialog_surface(
    id: &'static str,
    phone: bool,
    window: &Window,
    card: impl IntoElement,
) -> gpui_kit::AnyElement {
    let keyboard_padding = px(16.) + bottom_occlusion(window);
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
                .pb(keyboard_padding)
                .flex()
                .items_center()
                .justify_center()
                .window_rounded_conversation()
                .bg(gpui_kit::hsla(0., 0., 0., 0.55))
        })
        .when(!phone, |element| element.top(px(120.)).left(px(280.)))
        .child(card)
        .into_any()
}

/// The card a small dialog is drawn on, sized to the layout showing it. The
/// caller names it, so both the card and its actions can be identified.
pub(super) fn dialog_card(phone: bool) -> gpui_kit::Div {
    div()
        .when(phone, |card| card.w_full().max_w(px(420.)))
        .when(!phone, |card| card.w(px(420.)))
        .p_3()
        .rounded_lg()
        .bg(theme::control())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_lg()
        .text_color(theme::foreground())
}

/// Gives one dialog action a finger-sized target that splits the card's width,
/// which a phone needs because there the card is as narrow as the screen.
pub(super) fn dialog_action(button: gpui_kit::Div, phone: bool) -> gpui_kit::Div {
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
