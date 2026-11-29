//! Supervisor protocol dispatch: policies, journaled decisions, and proposals.

use std::collections::BTreeSet;

use loom_core::{
    AgentSessionId, ErrorCode, LoomError, Principal, Result, SupervisorProposalId, Timestamp,
    WorkspaceId,
};
use loom_protocol::{
    ClientRequest, ServerResponse, SupervisorAction, SupervisorDecisionRecord, SupervisorPolicy,
    SupervisorProposalRecord, SupervisorProposalResolution, SupervisorProposalStatus,
    SupervisorRequest, SupervisorResponse, SupervisorScope, WorkspaceEvent, WorkspaceFeedEvent,
};
use loom_supervisor::project_proposals;

use super::*;

const MAX_SUPERVISOR_DECISIONS_LIMIT: usize = 500;

impl InProcessConnection {
    pub(super) fn supervisor_dispatch(
        &self,
        request: ClientRequest,
        _request_id: RequestId,
    ) -> Result<ServerResponse> {
        let ClientRequest::Supervisor(request) = request else {
            unreachable!("request was routed to the wrong dispatch domain");
        };
        let response = match request {
            SupervisorRequest::GetPolicy { scope } => {
                self.validate_supervisor_scope(scope)?;
                match self.backend.supervisor.get_policy(scope) {
                    Some(stored) => SupervisorResponse::Policy {
                        scope,
                        version: stored.version,
                        stored: true,
                        policy: stored.policy,
                        updated_at: Some(stored.updated_at),
                    },
                    None => SupervisorResponse::Policy {
                        scope,
                        version: 0,
                        stored: false,
                        policy: SupervisorPolicy::default(),
                        updated_at: None,
                    },
                }
            }
            SupervisorRequest::SetPolicy {
                scope,
                expected_version,
                policy,
            } => {
                self.validate_supervisor_scope(scope)?;
                let stored = self.backend.supervisor.set_policy(
                    self.backend.persistence.as_ref(),
                    scope,
                    expected_version,
                    &policy,
                )?;
                SupervisorResponse::Policy {
                    scope,
                    version: stored.version,
                    stored: true,
                    policy: stored.policy,
                    updated_at: Some(stored.updated_at),
                }
            }
            SupervisorRequest::ListDecisions {
                scope,
                since,
                limit,
            } => {
                if let Some(scope) = scope {
                    self.validate_supervisor_scope(scope)?;
                }
                let (decisions, proposals) = self.query_supervisor_journal(scope, since, limit)?;
                SupervisorResponse::Decisions {
                    decisions,
                    proposals,
                }
            }
            SupervisorRequest::ResolveProposal {
                proposal_id,
                accept,
            } => {
                let proposal = self.resolve_supervisor_proposal(proposal_id, accept)?;
                SupervisorResponse::ProposalResolved {
                    proposal: Box::new(proposal),
                }
            }
            SupervisorRequest::RecordDecision { decision } => {
                if matches!(self.principal(), Principal::Person(_)) {
                    return Err(LoomError::new(
                        ErrorCode::AuthorizationDenied,
                        "only the supervisor bot or an operator may record supervisor decisions",
                        false,
                    ));
                }
                self.backend
                    .workspace_records()?
                    .get(decision.workspace_id)?;
                let (existing_decisions, _) =
                    self.load_workspace_supervisor_events(decision.workspace_id)?;
                let duplicate = existing_decisions.iter().any(|existing| {
                    existing.id == decision.id
                        || (decision.dedupe_key.is_some()
                            && existing.dedupe_key == decision.dedupe_key)
                });
                if !duplicate {
                    self.backend.journal()?.append_workspace(
                        decision.workspace_id,
                        WorkspaceEvent::SupervisorDecision {
                            decision: decision.clone(),
                        },
                    );
                    self.backend.persist_state()?;
                }
                SupervisorResponse::DecisionRecorded {
                    decision,
                    duplicate,
                }
            }
        };
        Ok(ServerResponse::Supervisor(response))
    }

    fn validate_supervisor_scope(&self, scope: SupervisorScope) -> Result<WorkspaceId> {
        match scope {
            SupervisorScope::Workspace(workspace_id) => {
                self.backend.workspace_records()?.get(workspace_id)?;
                Ok(workspace_id)
            }
            SupervisorScope::Project(project_id) => {
                let root_session_id = AgentSessionId::from_uuid(*project_id.as_uuid());
                let session = self.backend.sessions()?.get(root_session_id)?;
                Ok(session.workspace_id)
            }
        }
    }

    fn load_workspace_supervisor_events(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<(
        Vec<SupervisorDecisionRecord>,
        Vec<SupervisorProposalResolution>,
    )> {
        let events = self.workspace_events_since(workspace_id, None)?;
        let mut decisions = Vec::new();
        let mut seen_decision_ids = BTreeSet::new();
        let mut resolutions = Vec::new();
        for event in events {
            let WorkspaceFeedEvent::Workspace(envelope) = event else {
                continue;
            };
            match envelope.event {
                WorkspaceEvent::SupervisorDecision { decision } => {
                    if seen_decision_ids.insert(decision.id) {
                        decisions.push(*decision);
                    }
                }
                WorkspaceEvent::SupervisorProposalResolved { resolution } => {
                    resolutions.push(resolution);
                }
                WorkspaceEvent::Renamed { .. } | WorkspaceEvent::ConfigChanged { .. } => {}
            }
        }
        Ok((decisions, resolutions))
    }

    fn query_supervisor_journal(
        &self,
        scope: Option<SupervisorScope>,
        since: Option<Timestamp>,
        limit: Option<u32>,
    ) -> Result<(Vec<SupervisorDecisionRecord>, Vec<SupervisorProposalRecord>)> {
        let workspace_ids: Vec<WorkspaceId> = match scope {
            Some(scope) => vec![self.validate_supervisor_scope(scope)?],
            None => {
                let authorized = self.authorized_workspaces()?;
                self.backend
                    .workspace_records()?
                    .list()
                    .into_iter()
                    .map(|workspace| workspace.id)
                    .filter(|id| {
                        authorized
                            .as_ref()
                            .is_none_or(|allowed| allowed.contains(id))
                    })
                    .collect()
            }
        };

        let mut all_decisions = Vec::new();
        let mut all_resolutions = Vec::new();
        for workspace_id in workspace_ids {
            let (decisions, resolutions) = self.load_workspace_supervisor_events(workspace_id)?;
            all_decisions.extend(decisions);
            all_resolutions.extend(resolutions);
        }

        if let Some(filter_scope) = scope {
            all_decisions.retain(|decision| match filter_scope {
                SupervisorScope::Workspace(ws_id) => decision.workspace_id == ws_id,
                SupervisorScope::Project(proj_id) => {
                    decision.scope == filter_scope || decision.project_id == Some(proj_id)
                }
            });
        }

        if let Some(since) = since {
            all_decisions.retain(|decision| decision.created_at >= since);
        }

        all_decisions.sort_by_key(|decision| (decision.created_at, decision.id));
        let proposals = project_proposals(&all_decisions, &all_resolutions);

        let max_items = limit
            .map(|value| (value as usize).min(MAX_SUPERVISOR_DECISIONS_LIMIT))
            .unwrap_or(MAX_SUPERVISOR_DECISIONS_LIMIT);
        if all_decisions.len() > max_items {
            let start = all_decisions.len() - max_items;
            all_decisions.drain(..start);
        }

        Ok((all_decisions, proposals))
    }

    fn resolve_supervisor_proposal(
        &self,
        proposal_id: SupervisorProposalId,
        accept: bool,
    ) -> Result<SupervisorProposalRecord> {
        let (_, proposals) = self.query_supervisor_journal(None, None, None)?;
        let Some(mut proposal) = proposals.into_iter().find(|entry| entry.id == proposal_id) else {
            return Err(LoomError::not_found("supervisor proposal", proposal_id));
        };
        if proposal.status != SupervisorProposalStatus::Pending {
            return Err(LoomError::conflict(format!(
                "supervisor proposal {proposal_id} is already resolved"
            )));
        }

        if accept {
            match &proposal.action {
                SupervisorAction::ProposeArchive { session_id, .. } => {
                    let archive_req = ClientRequest::Session(SessionRequest::ArchiveAgentSession {
                        session_id: *session_id,
                    });
                    self.authorize_request_access(&archive_req)?;
                    self.archive_session(*session_id)?;
                }
                SupervisorAction::ProposeModel { .. } | SupervisorAction::ProposeReview { .. } => {
                    // Model preferences and multi-model review execution are
                    // deferred to later slices; slice 1 still records user
                    // acceptance cleanly in the journal.
                }
                _ => {}
            }
        }

        let resolved_at = Timestamp::now();
        let resolution = SupervisorProposalResolution {
            proposal_id,
            accepted: accept,
            resolved_at,
        };
        self.backend.journal()?.append_workspace(
            proposal.workspace_id,
            WorkspaceEvent::SupervisorProposalResolved { resolution },
        );
        self.backend.persist_state()?;

        proposal.status = if accept {
            SupervisorProposalStatus::Accepted
        } else {
            SupervisorProposalStatus::Rejected
        };
        proposal.resolved_at = Some(resolved_at);
        Ok(proposal)
    }
}
