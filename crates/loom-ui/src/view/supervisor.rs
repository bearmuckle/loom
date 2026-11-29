//! Controller actions for the Supervisor settings section and inspector panel.

use loom_core::{ProjectId, SupervisorProposalId, Timestamp};
use loom_protocol::{
    ClientRequest, ServerResponse, SupervisorRequest, SupervisorResponse, SupervisorScope,
};

use crate::state::SupervisorScopeChoice;

use super::*;

impl LoomView {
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
    /// proposals (the on-return overview).
    pub(crate) fn refresh_supervisor_decisions(&mut self, cx: &mut Context<Self>) {
        if !self.is_connected() {
            return;
        }
        let scope = SupervisorScope::Workspace(self.active_session.workspace_id);
        self.supervisor.loading_decisions = true;
        self.supervisor.error = None;
        self.supervisor.last_viewed_at = Some(Timestamp::now());
        self.dispatch(
            cx,
            ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
                scope: Some(scope),
                since: None,
                limit: Some(100),
            }),
            |view, response, _| {
                view.supervisor.loading_decisions = false;
                match response.result {
                    Ok(ServerResponse::Supervisor(SupervisorResponse::Decisions {
                        decisions,
                        proposals,
                    })) => {
                        view.supervisor.apply_decisions(decisions, proposals);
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
                        view.refresh_supervisor_decisions(cx);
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
