//! Controller actions for the Supervisor settings section, inspector panel,
//! and bot-mode surface.

use loom_core::{
    AgentSessionSnapshot, EventSequence, ProjectId, SupervisorProposalId, Timestamp, WorkspaceId,
};
use loom_protocol::{
    ActivityDetail, ClientRequest, EventsRequest, EventsResponse, ServerResponse, SupervisorAction,
    SupervisorRequest, SupervisorResponse, SupervisorScope, WorkspaceEvent, WorkspaceFeedEvent,
};

use crate::state::SupervisorScopeChoice;

use super::*;

/// Human-readable summary text for a [`SupervisorAction`], shared between the
/// bot-mode main view and the inspector Supervisor tab.
pub(crate) fn supervisor_action_summary(action: &SupervisorAction) -> String {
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

impl LoomView {
    /// Whether any supervisor view (the bot-mode main surface or the inspector
    /// Supervisor tab) is currently visible and should receive live updates.
    pub(crate) fn supervisor_surface_visible(&self) -> bool {
        self.bot_mode || (self.review.open && self.review.tab == InspectorTab::Supervisor)
    }

    /// Switches between the session-centric layout and bot mode.
    pub(crate) fn toggle_bot_mode(&mut self, cx: &mut Context<Self>) {
        self.set_bot_mode(!self.bot_mode, cx);
    }

    /// Sets bot mode on or off, persisting the preference and loading the
    /// supervisor policy and on-return overview when entering bot mode.
    pub(crate) fn set_bot_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.bot_mode == enabled {
            return;
        }
        self.bot_mode = enabled;
        self.persist_ui_preferences();
        if enabled {
            self.dismiss_surfaces();
            self.session_drawer_open = false;
            if self.review.open && self.review.tab == InspectorTab::Supervisor {
                self.review.open = false;
            }
            self.refresh_supervisor_policy(cx);
            self.refresh_supervisor_decisions_on_return(cx);
        }
        cx.notify();
    }

    /// Expands or collapses the folded sessions disclosure inside the bot-mode
    /// sidebar.
    pub(crate) fn toggle_bot_mode_sessions_expanded(&mut self, cx: &mut Context<Self>) {
        self.bot_mode_sessions_expanded = !self.bot_mode_sessions_expanded;
        cx.notify();
    }

    /// Focuses the primary bot-mode supervisor view from the bot-mode sidebar,
    /// dismissing any covering surface or mobile drawer.
    pub(crate) fn focus_bot_mode_main(&mut self, cx: &mut Context<Self>) {
        let had_surface = self.covering_surface().is_some();
        self.dismiss_surfaces();
        self.session_drawer_open = false;
        if had_surface {
            self.refresh_supervisor_decisions_on_return(cx);
        }
        cx.notify();
    }

    /// Drills into a session from the folded sessions list in the bot-mode
    /// sidebar, returning to the session-centric view for that session.
    pub(crate) fn open_session_from_bot_mode(
        &mut self,
        session: AgentSessionSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.bot_mode = false;
        self.persist_ui_preferences();
        self.navigate_to_session(session, cx);
    }
    /// Resolves the [`SupervisorScope`] currently targeted by the Supervisor
    /// settings section.
    pub(crate) fn active_supervisor_scope(&self) -> SupervisorScope {
        match self.supervisor.scope_choice {
            SupervisorScopeChoice::Workspace => {
                SupervisorScope::Workspace(self.active_session.workspace_id)
            }
            SupervisorScopeChoice::Project => {
                let root_id = self
                    .project_snapshot
                    .as_ref()
                    .map(|project| project.project_id)
                    .unwrap_or_else(|| ProjectId::from_uuid(*self.active_session.id.as_uuid()));
                SupervisorScope::Project(root_id)
            }
        }
    }

    /// Switches between workspace and project supervisor policy scope.
    pub(crate) fn select_supervisor_scope_choice(
        &mut self,
        choice: SupervisorScopeChoice,
        cx: &mut Context<Self>,
    ) {
        if self.supervisor.scope_choice != choice {
            self.supervisor.scope_choice = choice;
            self.refresh_supervisor_policy(cx);
        }
        cx.notify();
    }

    /// Loads the stored (or dormant default) supervisor policy for the selected
    /// workspace or project scope.
    pub(crate) fn refresh_supervisor_policy(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected() {
            return;
        }
        let scope = self.active_supervisor_scope();
        self.supervisor.loading_policy = true;
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope }),
            move |view, response, _| {
                view.supervisor.loading_policy = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        ..
                    })) => {
                        if view.active_supervisor_scope() == returned_scope {
                            view.supervisor
                                .apply_policy(returned_scope, version, stored, policy);
                        }
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("load supervisor policy", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "load supervisor policy",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Persists the current in-memory policy edits with optimistic concurrency.
    pub(crate) fn save_supervisor_policy(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected() || self.supervisor.saving_policy {
            return;
        }
        let scope = self.active_supervisor_scope();
        let expected_version = if self.supervisor.scope == Some(scope) {
            self.supervisor.version
        } else {
            0
        };
        let policy = self.supervisor.policy.clone();
        self.supervisor.saving_policy = true;
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version,
                policy,
            }),
            move |view, response, cx| {
                view.supervisor.saving_policy = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Policy {
                        scope: returned_scope,
                        version,
                        stored,
                        policy,
                        ..
                    })) => {
                        view.supervisor
                            .apply_policy(returned_scope, version, stored, policy);
                        view.record_status(format!(
                            "Saved supervisor policy (v{version}) for {returned_scope}"
                        ));
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("save supervisor policy", error);
                        view.refresh_supervisor_policy(cx);
                    }
                    Ok(other) => view.record_backend_error(
                        "save supervisor policy",
                        unexpected_response("supervisor policy", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Queries the workspace event journal for supervisor decisions and
    /// proposals since the user last viewed the tab (the on-return overview),
    /// then advances `last_viewed_at`.
    pub(crate) fn refresh_supervisor_decisions(&mut self, cx: &mut Context<Self>) {
        self.refresh_supervisor_decisions_on_return(cx);
    }

    /// Queries the on-return overview using `since = last_viewed_at` (when
    /// viewing the same workspace) and advances `last_viewed_at` on receipt.
    pub(crate) fn refresh_supervisor_decisions_on_return(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        let since = if self.supervisor.decisions_workspace_id == Some(workspace_id) {
            self.supervisor.last_viewed_at
        } else {
            None
        };
        self.fetch_supervisor_decisions(workspace_id, since, true, cx);
    }

    /// Refreshes the currently displayed overview window without advancing the
    /// `since` cutoff (used for live updates and the manual Refresh button).
    pub(crate) fn refresh_supervisor_decisions_live(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        let since = if self.supervisor.decisions_workspace_id == Some(workspace_id) {
            self.supervisor.overview_since
        } else {
            None
        };
        self.fetch_supervisor_decisions(workspace_id, since, false, cx);
    }

    /// Clears the `since` cutoff and loads all recorded decisions for the
    /// active workspace.
    pub(crate) fn refresh_supervisor_decisions_all(&mut self, cx: &mut Context<Self>) {
        let workspace_id = self.active_session.workspace_id;
        self.fetch_supervisor_decisions(workspace_id, None, true, cx);
    }

    fn fetch_supervisor_decisions(
        &mut self,
        workspace_id: WorkspaceId,
        since: Option<Timestamp>,
        advance_last_viewed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() {
            return;
        }
        let scope = SupervisorScope::Workspace(workspace_id);
        self.supervisor.loading_decisions = true;
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
                scope: Some(scope),
                since,
                limit: Some(100),
            }),
            move |view, response, _| {
                view.supervisor.loading_decisions = false;
                if view.active_session.workspace_id != workspace_id {
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Decisions {
                        decisions,
                        proposals,
                    })) => {
                        if advance_last_viewed || view.supervisor.last_viewed_at.is_none() {
                            view.supervisor.apply_decisions_for(
                                workspace_id,
                                since,
                                decisions,
                                proposals,
                                Timestamp::now(),
                            );
                        } else {
                            view.supervisor.decisions_workspace_id = Some(workspace_id);
                            view.supervisor.overview_since = since;
                            view.supervisor.apply_decisions(decisions, proposals);
                        }
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("load supervisor decisions", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "load supervisor decisions",
                        unexpected_response("supervisor decisions", other),
                    ),
                }
            },
        );
        cx.notify();
    }

    /// Applies one live [`WorkspaceEvent`] to the Supervisor projection and
    /// refreshes the active Supervisor surface when it is visible.
    pub(crate) fn handle_supervisor_workspace_event(
        &mut self,
        event: &WorkspaceEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.supervisor.apply_workspace_event(event);
        if changed {
            if self.supervisor_surface_visible() && !self.supervisor.loading_decisions {
                self.refresh_supervisor_decisions_live(cx);
            }
            cx.notify();
        }
        changed
    }

    /// Pulls newly journaled workspace events after `after_sequence` when a
    /// Supervisor surface is visible so live `SupervisorDecision` and
    /// `SupervisorProposalResolved` events update immediately.
    pub(crate) fn poll_supervisor_workspace_events(
        &mut self,
        workspace_id: WorkspaceId,
        after_sequence: Option<EventSequence>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() {
            return;
        }
        self.dispatch(
            cx,
            ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: ActivityDetail::Replies,
                session_id: None,
                workspace_id: Some(workspace_id),
                after_sequence,
                stream_epoch: None,
            }),
            move |view, response, cx| {
                if view.active_session.workspace_id != workspace_id {
                    return;
                }
                match response.result {
                    Ok(ServerResponse::Events(EventsResponse::WorkspaceEvents {
                        events, ..
                    })) => {
                        for entry in events {
                            if let WorkspaceFeedEvent::Workspace(envelope) = entry {
                                view.handle_supervisor_workspace_event(&envelope.event, cx);
                            }
                        }
                    }
                    Ok(ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
                        ..
                    })) => {
                        if view.supervisor_surface_visible() && !view.supervisor.loading_decisions {
                            view.refresh_supervisor_decisions_live(cx);
                        }
                    }
                    Err(_) | Ok(_) => {
                        // Non-operator connections without cross-workspace event
                        // stream access still refresh cleanly via ListDecisions.
                        if view.supervisor_surface_visible() && !view.supervisor.loading_decisions {
                            view.refresh_supervisor_decisions_live(cx);
                        }
                    }
                }
            },
        );
    }

    /// Accepts or rejects an open supervisor proposal from the Decisions panel.
    pub(crate) fn resolve_supervisor_proposal(
        &mut self,
        proposal_id: SupervisorProposalId,
        accept: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_connected() || self.supervisor.resolving_proposal.is_some() {
            return;
        }
        self.supervisor.resolving_proposal = Some(proposal_id);
        self.supervisor.error = None;
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id,
                accept,
            }),
            move |view, response, cx| {
                view.supervisor.resolving_proposal = None;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::ProposalResolved {
                        proposal,
                    })) => {
                        view.supervisor.apply_proposal_resolved(*proposal);
                        view.record_status(if accept {
                            "Accepted supervisor proposal".to_owned()
                        } else {
                            "Rejected supervisor proposal".to_owned()
                        });
                        view.refresh_supervisor_decisions_live(cx);
                    }
                    Err(error) => {
                        view.supervisor.error = Some(error.message.clone());
                        view.record_backend_error("resolve supervisor proposal", error);
                    }
                    Ok(other) => view.record_backend_error(
                        "resolve supervisor proposal",
                        unexpected_response("supervisor proposal", other),
                    ),
                }
            },
        );
        cx.notify();
    }
}
