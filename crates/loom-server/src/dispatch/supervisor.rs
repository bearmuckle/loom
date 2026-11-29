//! Supervisor protocol dispatch: policies, journaled decisions, and proposals.

use std::collections::BTreeSet;

use loom_core::{
    AgentSessionId, ErrorCode, LoomError, Result, SessionRole, SupervisorProposalId, Timestamp,
    WorkspaceId,
};
use loom_protocol::{
    ClientRequest, ServerResponse, SupervisorAction, SupervisorAllowlistCatalog,
    SupervisorDecisionRecord, SupervisorPolicy, SupervisorProposalRecord,
    SupervisorProposalResolution, SupervisorProposalStatus, SupervisorRequest, SupervisorResponse,
    SupervisorScope, WorkspaceEvent, WorkspaceFeedEvent,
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
                if matches!(scope, SupervisorScope::Workspace(_))
                    && self.supervisor_bot().is_none()
                    && !self.retains_operator_authority()
                {
                    return Err(LoomError::new(
                        ErrorCode::AuthorizationDenied,
                        "workspace supervisor policy requires operator authority",
                        false,
                    ));
                }
                self.validate_supervisor_scope(scope)?;
                match self.backend.supervisor.get_policy(scope) {
                    Some(stored) => SupervisorResponse::Policy {
                        scope,
                        version: stored.version,
                        stored: true,
                        policy: stored.policy,
                        updated_at: Some(stored.updated_at),
                        catalog: Box::new(SupervisorAllowlistCatalog::current()),
                    },
                    None => SupervisorResponse::Policy {
                        scope,
                        version: 0,
                        stored: false,
                        policy: SupervisorPolicy::default(),
                        updated_at: None,
                        catalog: Box::new(SupervisorAllowlistCatalog::current()),
                    },
                }
            }
            SupervisorRequest::SetPolicy {
                scope,
                expected_version,
                policy,
            } => {
                self.authorize_supervisor_policy_write(scope)?;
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
                    catalog: Box::new(SupervisorAllowlistCatalog::current()),
                }
            }
            SupervisorRequest::AllowExtraTool {
                scope,
                expected_version,
                tool,
            } => {
                self.authorize_supervisor_policy_write(scope)?;
                self.validate_supervisor_scope(scope)?;
                let stored = self.backend.supervisor.update_policy(
                    self.backend.persistence.as_ref(),
                    scope,
                    expected_version,
                    |policy| policy.allow_extra_read_only_tool(&tool),
                )?;
                SupervisorResponse::Policy {
                    scope,
                    version: stored.version,
                    stored: true,
                    policy: stored.policy,
                    updated_at: Some(stored.updated_at),
                    catalog: Box::new(SupervisorAllowlistCatalog::current()),
                }
            }
            SupervisorRequest::RemoveExtraTool {
                scope,
                expected_version,
                tool,
            } => {
                self.authorize_supervisor_policy_write(scope)?;
                self.validate_supervisor_scope(scope)?;
                let stored = self.backend.supervisor.update_policy(
                    self.backend.persistence.as_ref(),
                    scope,
                    expected_version,
                    |policy| policy.remove_extra_read_only_tool(&tool),
                )?;
                SupervisorResponse::Policy {
                    scope,
                    version: stored.version,
                    stored: true,
                    policy: stored.policy,
                    updated_at: Some(stored.updated_at),
                    catalog: Box::new(SupervisorAllowlistCatalog::current()),
                }
            }
            SupervisorRequest::AllowExtraCommand {
                scope,
                expected_version,
                command,
            } => {
                self.authorize_supervisor_policy_write(scope)?;
                self.validate_supervisor_scope(scope)?;
                let stored = self.backend.supervisor.update_policy(
                    self.backend.persistence.as_ref(),
                    scope,
                    expected_version,
                    |policy| policy.allow_extra_read_only_command(&command),
                )?;
                SupervisorResponse::Policy {
                    scope,
                    version: stored.version,
                    stored: true,
                    policy: stored.policy,
                    updated_at: Some(stored.updated_at),
                    catalog: Box::new(SupervisorAllowlistCatalog::current()),
                }
            }
            SupervisorRequest::RemoveExtraCommand {
                scope,
                expected_version,
                command,
            } => {
                self.authorize_supervisor_policy_write(scope)?;
                self.validate_supervisor_scope(scope)?;
                let stored = self.backend.supervisor.update_policy(
                    self.backend.persistence.as_ref(),
                    scope,
                    expected_version,
                    |policy| policy.remove_extra_read_only_command(&command),
                )?;
                SupervisorResponse::Policy {
                    scope,
                    version: stored.version,
                    stored: true,
                    policy: stored.policy,
                    updated_at: Some(stored.updated_at),
                    catalog: Box::new(SupervisorAllowlistCatalog::current()),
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
                if self.supervisor_bot().is_none() && !self.retains_operator_authority() {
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

    fn authorize_supervisor_policy_write(&self, scope: SupervisorScope) -> Result<()> {
        if matches!(scope, SupervisorScope::Workspace(_)) && !self.retains_operator_authority() {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "workspace supervisor policy requires operator authority",
                false,
            ));
        }
        Ok(())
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

        let readable = self.readable_sessions()?;
        let auth = self.auth_session();
        all_decisions.retain(|decision| {
            self.decision_visible_to_caller(decision, readable.as_ref(), auth.as_ref())
        });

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

    fn decision_visible_to_caller(
        &self,
        decision: &SupervisorDecisionRecord,
        readable: Option<&BTreeSet<AgentSessionId>>,
        auth: Option<&AuthSession>,
    ) -> bool {
        if self.supervisor_bot().is_some() {
            return true;
        }
        let session_restricted_token =
            auth.is_some_and(|session| session.scope().sessions.is_some());
        if readable.is_none() && !session_restricted_token {
            return true;
        }
        let Some(target_session) = decision_target_session_id(decision) else {
            // Workspace-wide decisions without a bound session/project are
            // visible only to operators and the built-in supervisor bot.
            return false;
        };
        let allowed_by_role = readable.is_none_or(|sessions| sessions.contains(&target_session));
        let allowed_by_token =
            auth.is_none_or(|session| session.scope().allows_session(target_session));
        allowed_by_role && allowed_by_token
    }

    fn find_supervisor_proposal(
        &self,
        proposal_id: SupervisorProposalId,
    ) -> Result<Option<SupervisorProposalRecord>> {
        let workspace_ids: Vec<WorkspaceId> = self
            .backend
            .workspace_records()?
            .list()
            .into_iter()
            .map(|workspace| workspace.id)
            .collect();
        let mut all_decisions = Vec::new();
        let mut all_resolutions = Vec::new();
        for workspace_id in workspace_ids {
            let (decisions, resolutions) = self.load_workspace_supervisor_events(workspace_id)?;
            all_decisions.extend(decisions);
            all_resolutions.extend(resolutions);
        }
        all_decisions.sort_by_key(|decision| (decision.created_at, decision.id));
        let proposals = project_proposals(&all_decisions, &all_resolutions);
        Ok(proposals.into_iter().find(|entry| entry.id == proposal_id))
    }

    fn authorize_proposal_resolution(&self, proposal: &SupervisorProposalRecord) -> Result<()> {
        if let Some(authorized) = self.authorized_workspaces()?
            && !authorized.contains(&proposal.workspace_id)
        {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "token is not authorized for the proposal's workspace",
                false,
            ));
        }

        let target_session = proposal_target_session_id(proposal);
        if let Some(auth) = self.auth_session() {
            if !auth.scope().allows_workspace(proposal.workspace_id) {
                return Err(LoomError::new(
                    ErrorCode::AuthorizationDenied,
                    "token is not authorized for the proposal's workspace",
                    false,
                ));
            }
            if let Some(session_id) = target_session
                && !auth.scope().allows_session(session_id)
            {
                return Err(unauthorized_session(session_id));
            }
        }

        if self.retains_operator_authority() {
            return Ok(());
        }

        let Some(target_session_id) = target_session else {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "resolving a workspace-scoped supervisor proposal requires operator authority",
                false,
            ));
        };

        let Some(participant) = self.participant() else {
            return Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                "resolving a supervisor proposal requires operator authority or the session owner role",
                false,
            ));
        };

        match self.session_role(participant.id, target_session_id)? {
            None => Err(unauthorized_session(target_session_id)),
            Some(role) if role < SessionRole::Owner => Err(LoomError::new(
                ErrorCode::AuthorizationDenied,
                format!(
                    "resolving a supervisor proposal needs the owner role in session \
                     {target_session_id}; you are {}",
                    role.as_str()
                ),
                false,
            )),
            Some(_) => Ok(()),
        }
    }

    fn resolve_supervisor_proposal(
        &self,
        proposal_id: SupervisorProposalId,
        accept: bool,
    ) -> Result<SupervisorProposalRecord> {
        let Some(mut proposal) = self.find_supervisor_proposal(proposal_id)? else {
            return Err(LoomError::not_found("supervisor proposal", proposal_id));
        };
        self.authorize_proposal_resolution(&proposal)?;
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

fn decision_target_session_id(decision: &SupervisorDecisionRecord) -> Option<AgentSessionId> {
    decision
        .session_id
        .or_else(|| {
            decision
                .project_id
                .map(|project_id| AgentSessionId::from_uuid(*project_id.as_uuid()))
        })
        .or_else(|| match decision.scope {
            SupervisorScope::Project(project_id) => {
                Some(AgentSessionId::from_uuid(*project_id.as_uuid()))
            }
            SupervisorScope::Workspace(_) => None,
        })
}

fn proposal_target_session_id(proposal: &SupervisorProposalRecord) -> Option<AgentSessionId> {
    match &proposal.action {
        SupervisorAction::ProposeArchive { session_id, .. }
        | SupervisorAction::ProposeModel { session_id, .. }
        | SupervisorAction::ProposeReview { session_id, .. } => Some(*session_id),
        _ => proposal.session_id.or_else(|| match proposal.scope {
            SupervisorScope::Project(project_id) => {
                Some(AgentSessionId::from_uuid(*project_id.as_uuid()))
            }
            SupervisorScope::Workspace(_) => None,
        }),
    }
}
