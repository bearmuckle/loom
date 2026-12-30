//! The dialog that moves a project to another worker.

use super::dialogs::{dialog_card, dialog_surface};
use super::*;
use crate::theme;
use crate::view::migration::{MigrationPhase, MigrationPreflightState, describe_migration_warning};
use gpui_kit::component::checkbox::Checkbox;

impl LoomView {
    pub(crate) fn render_migration_dialog(
        &self,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(dialog) = &self.dialogs.migration else {
            return div().into_any();
        };
        let phone = layout.phone;
        let source_name = self
            .node_names
            .get(&dialog.source_node_id)
            .cloned()
            .unwrap_or_else(|| dialog.source_node_id.clone());
        let mut card = dialog_card(phone)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(theme::foreground())
                    .child("Move project to another worker"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(format!("{} · now on {source_name}", dialog.name)),
            );

        match &dialog.phase {
            MigrationPhase::Choosing => {
                card = self.migration_choices(card, phone, cx);
            }
            MigrationPhase::Moving { received, total } => {
                let text = if *total == 0 {
                    "Starting the copy…".to_owned()
                } else {
                    format!(
                        "Copying the project… {} of {} KiB",
                        received / 1024,
                        total.div_ceil(1024)
                    )
                };
                card = card.child(
                    div()
                        .id("project-migration-progress")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .text_sm()
                        .text_color(theme::muted())
                        .child(text),
                );
            }
            MigrationPhase::Reattaching {
                current,
                total,
                path,
            } => {
                let text = format!(
                    "Cloning repositories on the new worker… ({current} of {total}): {path}"
                );
                card = card.child(
                    div()
                        .id("project-migration-reattaching")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .text_sm()
                        .text_color(theme::muted())
                        .child(text),
                );
            }
            MigrationPhase::Done(outcome) => {
                card = card
                    .child(
                        div()
                            .id("project-migration-done")
                            .test_support()
                            .role(Role::Status)
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(format!(
                                "Moved to {} · {} session(s). The project is archived on {source_name}.",
                                outcome.target_name, outcome.sessions
                            )),
                    )
                    .when_some(outcome.source_not_archived.clone(), |card, reason| {
                        card.child(
                            div()
                                .id("project-migration-not-archived")
                                .test_support()
                                .text_xs()
                                .text_color(theme::warning())
                                .child(format!(
                                    "The copy is safe, but {source_name} could not archive its own: {reason} Archive it there yourself so it exists once."
                                )),
                        )
                    });
                if !outcome.reattached.is_empty() {
                    card = card
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::muted())
                                .child(format!("Cloned on {}:", outcome.target_name)),
                        )
                        .children(
                            outcome
                                .reattached
                                .iter()
                                .enumerate()
                                .map(|(index, source)| {
                                    div()
                                        .id(("project-migration-reattached", index))
                                        .test_support()
                                        .text_xs()
                                        .text_color(theme::foreground())
                                        .child(format!("{} · {}", source.path, source.source))
                                }),
                        );
                }
                if !outcome.reattach_failures.is_empty() {
                    card = card
                        .child(div().text_xs().text_color(theme::warning()).child(format!(
                            "Could not clone automatically (attach again on {}):",
                            outcome.target_name
                        )))
                        .children(outcome.reattach_failures.iter().enumerate().map(
                            |(index, failure)| {
                                div()
                                    .id(("project-migration-reattach-failed", index))
                                    .test_support()
                                    .text_xs()
                                    .text_color(theme::warning())
                                    .child(format!(
                                        "{} · {} ({})",
                                        failure.source.path, failure.source.source, failure.reason
                                    ))
                            },
                        ));
                }
                if !outcome.detached.is_empty() {
                    card = card
                        .child(div().text_xs().text_color(theme::muted()).child(
                            "Attach again on the new worker, these local sources did not move:",
                        ))
                        .children(outcome.detached.iter().enumerate().map(|(index, source)| {
                            div()
                                .id(("project-migration-detached", index))
                                .test_support()
                                .text_xs()
                                .text_color(theme::foreground())
                                .child(format!("{} · {}", source.path, source.source))
                        }));
                }
            }
            MigrationPhase::Failed(message) => {
                card = card
                    .child(
                        div()
                            .id("project-migration-failed")
                            .test_support()
                            .role(Role::Alert)
                            .text_sm()
                            .text_color(theme::danger())
                            .child(message.clone()),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(format!(
                        "Nothing was archived; the project is still on {source_name}."
                    )));
            }
        }

        let moving = matches!(
            dialog.phase,
            MigrationPhase::Moving { .. } | MigrationPhase::Reattaching { .. }
        );
        let done = matches!(dialog.phase, MigrationPhase::Done(_));
        let can_start = dialog.can_start();
        let actions = div()
            .mt_2()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("close-project-migration")
                    .label(if done { "Close" } else { "Cancel" })
                    .small()
                    .when(layout.touch, |button| button.h(layout.control_size()))
                    .disabled(moving)
                    .on_click(cx.listener(|view, _, _, cx| view.close_migration_dialog(cx))),
            )
            .when(done, |row| {
                row.child(
                    Button::new("open-migrated-project")
                        .label("Open it")
                        .primary()
                        .small()
                        .when(layout.touch, |button| button.h(layout.control_size()))
                        .on_click(cx.listener(|view, _, _, cx| view.open_migrated_project(cx))),
                )
            })
            .when(
                !done && !matches!(dialog.phase, MigrationPhase::Failed(_)),
                |row| {
                    row.child(
                        Button::new("start-project-migration")
                            .label("Move project")
                            .primary()
                            .small()
                            .when(layout.touch, |button| button.h(layout.control_size()))
                            .disabled(!can_start)
                            .on_click(
                                cx.listener(|view, _, _, cx| view.start_project_migration(cx)),
                            ),
                    )
                },
            );
        dialog_surface(
            "project-migration-dialog",
            phone,
            window,
            card.child(actions),
        )
    }

    /// The worker choice, what the move leaves behind, and the confirmation.
    fn migration_choices(
        &self,
        card: gpui_kit::Div,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let Some(dialog) = &self.dialogs.migration else {
            return card;
        };
        let targets = self.migration_targets(&dialog.source_node_id);
        let mut card = card;
        if targets.is_empty() {
            return card.child(
                div()
                    .id("project-migration-no-target")
                    .test_support()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(
                        "There is no other connected worker to move it to. Connect one under Settings, on the Workers page.",
                    ),
            );
        }
        let selected = dialog.target_node_id.clone();
        card = card
            .child(div().text_xs().text_color(theme::muted()).child("Move to"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(targets.into_iter().map(|(node_id, name)| {
                        Button::new(format!("migration-target-{node_id}"))
                            .label(name.clone())
                            .accessibility_label(format!("Move to {name}"))
                            .small()
                            .when(phone, |button| button.h(PHONE_TOUCH_TARGET))
                            .when(selected.as_deref() == Some(node_id.as_str()), |button| {
                                button.primary()
                            })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.select_migration_target(node_id.clone(), cx)
                            }))
                    })),
            );
        card = match &dialog.preflight {
            MigrationPreflightState::Loading => card.child(
                div()
                    .id("project-migration-checking")
                    .test_support()
                    .role(Role::Status)
                    .text_xs()
                    .text_color(theme::muted())
                    .child("Checking what the move leaves behind…"),
            ),
            MigrationPreflightState::Failed(message) => card.child(
                div()
                    .id("project-migration-preflight-failed")
                    .test_support()
                    .role(Role::Alert)
                    .text_sm()
                    .text_color(theme::danger())
                    .child(message.clone()),
            ),
            MigrationPreflightState::Ready(preflight) => {
                let mut card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!(
                            "{} session(s). Conversations and project state move. Remote Git repositories are cloned fresh on the new worker; uncommitted files, unpushed commits, and mounted folders stay here. The project is archived here once the copy is verified.",
                            preflight.session_count
                        )),
                );
                for (index, blocker) in preflight.blockers.iter().enumerate() {
                    card = card.child(
                        div()
                            .id(("project-migration-blocker", index))
                            .test_support()
                            .text_sm()
                            .text_color(theme::danger())
                            .child(format!("Can't move yet: {blocker}")),
                    );
                }
                for (index, warning) in preflight.warnings.iter().enumerate() {
                    card = card.child(
                        div()
                            .id(("project-migration-warning", index))
                            .test_support()
                            .text_xs()
                            .text_color(theme::warning())
                            .child(describe_migration_warning(warning)),
                    );
                }
                if preflight.needs_acknowledgement() && preflight.can_move() {
                    let acknowledged = dialog.acknowledged;
                    let view = cx.entity();
                    card = card.child(
                        Checkbox::new("project-migration-acknowledge")
                            .checked(acknowledged)
                            .label("Move anyway and leave this local state on this worker")
                            .on_change(move |checked, _, cx| {
                                let checked = *checked;
                                view.update(cx, |view, cx| {
                                    view.set_migration_acknowledged(checked, cx)
                                });
                            }),
                    );
                }
                card
            }
        };
        let _ = phone;
        card
    }
}
