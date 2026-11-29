//! Inspector tab rendering the supervisor overview on return, open proposals
//! (with Accept/Reject controls), and journaled decision log.

use loom_protocol::{
    SupervisorAction, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorProposalRecord,
};

use super::*;

impl LoomView {
    pub(super) fn render_inspector_supervisor(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let overview = self.supervisor.overview();
        let open_proposals = self.supervisor.open_proposals();
        let connected = self.is_connected();

        let overview_heading = if self.supervisor.overview_since.is_some() {
            "OVERVIEW ON RETURN (SINCE LAST VIEW)"
        } else {
            "OVERVIEW ON RETURN"
        };

        let header_actions = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(card_title_font())
                    .text_color(rgb(0x94a3b8))
                    .child(overview_heading),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(self.supervisor.overview_since.is_some(), |el| {
                        el.child(
                            Button::new("supervisor-show-all-decisions")
                                .label("Show all")
                                .ghost()
                                .small()
                                .disabled(!connected || self.supervisor.loading_decisions)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.refresh_supervisor_decisions_all(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("supervisor-open-settings")
                            .label("Settings")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.open_settings_section(SettingsSection::Supervisor, cx);
                            })),
                    )
                    .child(
                        Button::new("supervisor-refresh-decisions")
                            .label(if self.supervisor.loading_decisions {
                                "Loading…"
                            } else {
                                "Refresh"
                            })
                            .ghost()
                            .small()
                            .disabled(!connected || self.supervisor.loading_decisions)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_supervisor_decisions_live(cx);
                            })),
                    ),
            );

        let summary_card = div()
            .id("supervisor-overview-card")
            .w_full()
            .p_3()
            .rounded_md()
            .bg(rgb(0x161b26))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_2()
            .child(header_actions)
            .child(
                div()
                    .text_size(card_value_font())
                    .text_color(rgb(0xe2e8f0))
                    .child(format!(
                        "Approved: {}  ·  Rejected: {}  ·  Answered: {}",
                        overview.approved_count, overview.rejected_count, overview.answered_count
                    )),
            )
            .child(
                div()
                    .text_size(card_label_font())
                    .text_color(rgb(0x94a3b8))
                    .child(format!(
                        "Hung notices: {}  ·  Usage warnings: {}  ·  Conflicts: {}  ·  Open proposals: {}",
                        overview.hung_notices_count,
                        overview.usage_warnings_count,
                        overview.conflicts_count,
                        overview.open_proposals_count,
                    )),
            );

        let mut proposal_rows = Vec::with_capacity(open_proposals.len());
        for (idx, proposal) in open_proposals.iter().enumerate() {
            proposal_rows.push(self.render_proposal_row(idx, proposal, connected, cx));
        }

        let proposals_section = div()
            .id("supervisor-proposals-section")
            .w_full()
            .p_3()
            .rounded_md()
            .bg(rgb(0x161b26))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(card_title_font())
                    .text_color(rgb(0x94a3b8))
                    .child(format!("OPEN PROPOSALS ({})", open_proposals.len())),
            )
            .when(proposal_rows.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(card_label_font())
                        .text_color(rgb(0x64748b))
                        .child("No pending proposals."),
                )
            })
            .children(proposal_rows);

        let decisions_section = div()
            .id("supervisor-decisions-section")
            .w_full()
            .p_3()
            .rounded_md()
            .bg(rgb(0x161b26))
            .border_1()
            .border_color(rgb(0x293244))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(card_title_font())
                    .text_color(rgb(0x94a3b8))
                    .child(format!(
                        "DECISION LOG ({})",
                        self.supervisor.decisions.len()
                    )),
            )
            .when(self.supervisor.decisions.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(card_label_font())
                        .text_color(rgb(0x64748b))
                        .child(
                            "No supervisor decisions recorded yet. Enable a policy in Settings -> \
                             Supervisor to activate.",
                        ),
                )
            })
            .children(
                self.supervisor
                    .decisions
                    .iter()
                    .rev()
                    .take(50)
                    .enumerate()
                    .map(|(idx, decision)| render_decision_row(idx, decision)),
            );

        div()
            .id("inspector-supervisor-panel")
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .when_some(self.supervisor.error.clone(), |el, error| {
                el.child(
                    div()
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(ERROR_CARD_SURFACE))
                        .border_1()
                        .border_color(rgb(ERROR_CARD_ACCENT))
                        .text_size(card_label_font())
                        .text_color(rgb(ERROR_CARD_FOREGROUND))
                        .child(error),
                )
            })
            .child(summary_card)
            .child(proposals_section)
            .child(decisions_section)
    }

    fn render_proposal_row(
        &self,
        idx: usize,
        proposal: &SupervisorProposalRecord,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let proposal_id = proposal.id;
        let busy = self.supervisor.resolving_proposal.is_some();
        div()
            .id(("supervisor-proposal-row", idx))
            .w_full()
            .p_2()
            .rounded_md()
            .bg(rgb(0x1e2536))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(card_value_font())
                    .text_color(rgb(0xf8fafc))
                    .child(format!(
                        "{}: {}",
                        proposal.action.tag(),
                        supervisor_action_summary(&proposal.action)
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("supervisor-proposal-accept", idx))
                            .label("Accept")
                            .primary()
                            .small()
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.resolve_supervisor_proposal(proposal_id, true, cx);
                            })),
                    )
                    .child(
                        Button::new(("supervisor-proposal-reject", idx))
                            .label("Reject")
                            .ghost()
                            .small()
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.resolve_supervisor_proposal(proposal_id, false, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn render_decision_row(idx: usize, decision: &SupervisorDecisionRecord) -> impl IntoElement {
    let outcome_label = match decision.outcome {
        SupervisorDecisionOutcome::Applied => "applied",
        SupervisorDecisionOutcome::Conflict => "conflict",
        SupervisorDecisionOutcome::Recorded => "recorded",
    };
    div()
        .id(("supervisor-decision-row", idx))
        .w_full()
        .p_2()
        .rounded_md()
        .bg(rgb(0x1e2536))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(card_label_font())
                        .text_color(rgb(0x93c5fd))
                        .child(decision.action.tag()),
                )
                .child(
                    div()
                        .text_size(card_label_font())
                        .text_color(rgb(0x94a3b8))
                        .child(outcome_label),
                ),
        )
        .child(
            div()
                .text_size(card_value_font())
                .text_color(rgb(0xe2e8f0))
                .child(supervisor_action_summary(&decision.action)),
        )
}

fn supervisor_action_summary(action: &SupervisorAction) -> String {
    match action {
        SupervisorAction::Approve { reason, .. }
        | SupervisorAction::Reject { reason, .. }
        | SupervisorAction::Answer { reason, .. }
        | SupervisorAction::Direct { reason, .. }
        | SupervisorAction::ProposeArchive { reason, .. }
        | SupervisorAction::ProposeModel { reason, .. }
        | SupervisorAction::ProposeReview { reason, .. } => reason.clone(),
        SupervisorAction::Notify { text, .. } => text.clone(),
    }
}
