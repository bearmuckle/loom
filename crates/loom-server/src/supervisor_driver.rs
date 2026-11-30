//! In-process supervisor driver that acts exclusively as an ordinary protocol
//! client over [`InProcessConnection`] with the restricted [`SupervisorBot`]
//! principal and capability set.
//!
//! Architectural invariant: the driver has **no** backend back doors. Every
//! read and every action (`ControlRun`, `AnswerAgentQuestion`, `DirectAgent`,
//! `RecordDecision`, `GetPolicy`, `ListProviders`, etc.) goes through
//! `InProcessConnection::request`, subject to capability checks, principal
//! enforcement, revision checks, and idempotency.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use loom_core::{
    AgentSessionId, AgentSessionState, Capability, CapabilitySet, ErrorCode, ProjectId, RequestId,
    RunControlAction, RunId, RunRevision, Timestamp, ToolCallId, WorkspaceId,
};
use loom_protocol::{
    ActivityDetail, AgentActivityData, AgentActivityRecord, AgentActivityStatus,
    AgentRunSnapshotProjection, CURRENT_PROTOCOL_VERSION, ClientRequest, CollaborationRequest,
    CollaborationResponse, ControlRequest, ControlResponse, ProjectRequest, ProjectResponse,
    ProviderRequest, ProviderResponse, RequestEnvelope, ResponseEnvelope, RunActionOutcome,
    RunRequest, RunResponse, ServerResponse, SessionRequest, SessionResponse, SupervisorAction,
    SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorPolicy, SupervisorPromptKind,
    SupervisorRequest, SupervisorResponse, SupervisorScope, WorkspaceRequest, WorkspaceResponse,
    build_supervisor_prompt, rules_floor_allows_approval, simplest_uses_model_path,
};
use loom_providers::ProviderRegistry;
use loom_supervisor::{Observation, decide, derive_decision_id, derive_request_id};
use tokio::sync::Notify;

use crate::{
    InProcessBackend, InProcessConnection,
    supervisor_model::{
        DEFAULT_SUPERVISOR_MODEL_TIMEOUT, complete_supervisor_prompt, live_supervisor_model_ids,
    },
};

/// Default polling interval of the in-process supervisor driver when at least
/// one policy is stored. Kept well under 1 s so AFK read-only approvals land
/// promptly.
pub const DEFAULT_SUPERVISOR_DRIVER_INTERVAL: Duration = Duration::from_millis(200);

/// Narrow capability set granted to the built-in supervisor bot principal.
///
/// Deliberately excludes session archival/deletion, policy configuration,
/// provider/credential administration, worktree integration/merge, and access
/// management.
pub fn supervisor_bot_capabilities() -> CapabilitySet {
    CapabilitySet::new([
        Capability::ReadAgentSession,
        Capability::SubscribeSessionEvents,
        Capability::SubscribeWorkspaceEvents,
        Capability::ReadAgentRun,
        Capability::ApproveAgentAction,
        Capability::ControlAgentRun,
        Capability::ListProviders,
        Capability::ReadUsage,
        Capability::ReadProject,
        Capability::ReadSupervisorDecisions,
    ])
}

/// Stateful, single-threaded supervisor driver operating purely over an
/// ordinary [`InProcessConnection`].
pub struct SupervisorDriver {
    connection: InProcessConnection,
    providers: ProviderRegistry,
    model_timeout: Duration,
    negotiated: bool,
    has_policies: Arc<AtomicBool>,
    has_model_preferences: Arc<AtomicBool>,
    requests_sent: Arc<AtomicU64>,
    first_seen_approval: BTreeMap<(RunId, ToolCallId), Timestamp>,
    first_seen_question: BTreeMap<(RunId, u64), Timestamp>,
    handled_approvals: BTreeSet<(RunId, ToolCallId)>,
    handled_questions: BTreeSet<(RunId, u64)>,
    recorded_dedupe_keys: BTreeSet<String>,
    #[cfg(test)]
    before_action_hook: Option<Box<dyn FnMut() + Send>>,
}

impl SupervisorDriver {
    /// Builds a supervisor driver backed by the worker's restricted bot
    /// connection.
    pub fn new(backend: &Arc<InProcessBackend>) -> Self {
        Self {
            connection: backend.connect_supervisor_bot(),
            providers: backend.providers.clone(),
            model_timeout: DEFAULT_SUPERVISOR_MODEL_TIMEOUT,
            negotiated: false,
            has_policies: backend.supervisor.has_policies_flag(),
            has_model_preferences: backend.supervisor.has_model_preferences_flag(),
            requests_sent: Arc::new(AtomicU64::new(0)),
            first_seen_approval: BTreeMap::new(),
            first_seen_question: BTreeMap::new(),
            handled_approvals: BTreeSet::new(),
            handled_questions: BTreeSet::new(),
            recorded_dedupe_keys: BTreeSet::new(),
            #[cfg(test)]
            before_action_hook: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_model_timeout(&mut self, timeout: Duration) {
        self.model_timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn set_before_action_hook(&mut self, hook: impl FnMut() + Send + 'static) {
        self.before_action_hook = Some(Box::new(hook));
    }

    /// Total protocol requests this driver has sent through its connection.
    pub fn requests_sent(&self) -> u64 {
        self.requests_sent.load(Ordering::SeqCst)
    }

    /// Runs one supervision pass at logical clock `now`.
    ///
    /// When no supervisor policy has been stored anywhere on the worker, this
    /// returns immediately without sending a single protocol request.
    pub fn step_once(&mut self, now: Timestamp) -> usize {
        if !self.has_policies.load(Ordering::SeqCst) {
            return 0;
        }
        if !self.ensure_negotiated() {
            return 0;
        }

        let workspaces = match self.send(ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces))
        {
            Some(ServerResponse::Workspace(WorkspaceResponse::Workspaces { workspaces })) => {
                workspaces
            }
            _ => return 0,
        };

        let providers = match self.send(ClientRequest::Provider(ProviderRequest::ListProviders)) {
            Some(ServerResponse::Provider(ProviderResponse::Providers { providers })) => providers,
            _ => Vec::new(),
        };

        let watch_model_preferences = self.has_model_preferences.load(Ordering::SeqCst);
        let available_models: Vec<String> = if watch_model_preferences {
            match self.send(ClientRequest::Provider(ProviderRequest::ListModels)) {
                Some(ServerResponse::Provider(ProviderResponse::Models { models })) => models
                    .into_iter()
                    .map(|descriptor| {
                        loom_model::ModelId::for_provider(&descriptor.provider, &descriptor.id)
                            .as_str()
                            .to_owned()
                    })
                    .collect(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };

        let mut actions_taken = 0_usize;

        for workspace in workspaces {
            let ws_scope = SupervisorScope::Workspace(workspace.id);
            let ws_policy = self.fetch_stored_policy(ws_scope);

            if let Some((ws_version, ref policy, _)) = ws_policy {
                actions_taken += self.evaluate_usage_guard(
                    workspace.id,
                    None,
                    ws_scope,
                    ws_version,
                    policy,
                    &providers,
                    now,
                );
            }

            let sessions = match self.send(ClientRequest::Workspace(
                WorkspaceRequest::ListWorkspaceSessions {
                    workspace_id: workspace.id,
                    include_archived: false,
                },
            )) {
                Some(ServerResponse::Session(SessionResponse::AgentSessions { sessions })) => {
                    sessions
                }
                _ => continue,
            };

            let mut project_policies: BTreeMap<
                ProjectId,
                Option<(u64, SupervisorPolicy, Option<u64>)>,
            > = BTreeMap::new();
            let mut evaluated_usage_projects: BTreeSet<ProjectId> = BTreeSet::new();

            for session in sessions {
                let is_idle_for_model_pref =
                    watch_model_preferences && session.state == AgentSessionState::Idle;
                if !is_idle_for_model_pref
                    && !matches!(
                        session.state,
                        AgentSessionState::Planning
                            | AgentSessionState::Executing
                            | AgentSessionState::AwaitingApproval
                            | AgentSessionState::NeedsInput
                            | AgentSessionState::Evaluating
                    )
                {
                    continue;
                }

                let project_id = self.resolve_project_id(session.id);
                let project_policy = project_id.and_then(|pid| {
                    project_policies
                        .entry(pid)
                        .or_insert_with(|| self.fetch_stored_policy(SupervisorScope::Project(pid)))
                        .clone()
                });

                if let (Some(pid), Some((version, proj_policy, _))) = (project_id, &project_policy)
                    && evaluated_usage_projects.insert(pid)
                {
                    actions_taken += self.evaluate_usage_guard(
                        workspace.id,
                        Some(pid),
                        SupervisorScope::Project(pid),
                        *version,
                        proj_policy,
                        &providers,
                        now,
                    );
                }

                let Some((effective_scope, policy_version, policy)) =
                    (match (project_id, project_policy.as_ref()) {
                        (Some(pid), Some((version, policy, _))) => {
                            Some((SupervisorScope::Project(pid), *version, policy.clone()))
                        }
                        _ => ws_policy
                            .as_ref()
                            .map(|(version, policy, _)| (ws_scope, *version, policy.clone())),
                    })
                else {
                    continue;
                };

                if is_idle_for_model_pref {
                    // For a freshly created idle session with no run yet,
                    // CreateAgentSessionInWorkspace has no model field so we
                    // cannot apply a model directly; emit ProposeModel when a
                    // default preference matches (project scope first, then
                    // workspace scope).
                    let model_pref_policy = match (project_id, project_policy.as_ref()) {
                        (Some(pid), Some((version, proj_policy, preset_version)))
                            if proj_policy.resolve_model_preference(None).is_some() =>
                        {
                            Some((
                                SupervisorScope::Project(pid),
                                *version,
                                proj_policy,
                                *preset_version,
                            ))
                        }
                        _ => ws_policy
                            .as_ref()
                            .filter(|(_, p, _)| p.resolve_model_preference(None).is_some())
                            .map(|(version, p, preset_version)| {
                                (ws_scope, *version, p, *preset_version)
                            }),
                    };
                    if let Some((pref_scope, pref_version, pref_policy, preset_version)) =
                        model_pref_policy
                        && self.active_run_id(session.id).is_none()
                    {
                        actions_taken += self.evaluate_idle_session_model_preference(
                            workspace.id,
                            project_id,
                            session.id,
                            pref_scope,
                            pref_version,
                            preset_version,
                            pref_policy,
                            &available_models,
                            now,
                        );
                    }
                    continue;
                }

                let Some(run_id) = self.active_run_id(session.id) else {
                    continue;
                };
                // Read RunRevision BEFORE fetching the snapshot we decide on,
                // and verify the snapshot matches that revision. If a human
                // acted in between, we skip the torn read instead of approving
                // or answering against a newer revision.
                let Some(expected_revision) = self.fetch_run_revision(run_id) else {
                    continue;
                };
                let Some(snapshot) = self.fetch_run_snapshot(run_id) else {
                    continue;
                };
                if snapshot.run.attempt_id != expected_revision.attempt_id
                    || snapshot.run.control_revision != expected_revision.control_revision
                {
                    continue;
                }

                actions_taken += self.evaluate_run(
                    workspace.id,
                    project_id,
                    session.id,
                    Some(session.name.as_str()),
                    effective_scope,
                    policy_version,
                    &policy,
                    expected_revision,
                    &snapshot,
                    now,
                );
            }
        }

        actions_taken
    }

    fn ensure_negotiated(&mut self) -> bool {
        if self.negotiated {
            return true;
        }
        let response = self.send(ClientRequest::Control(ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: supervisor_bot_capabilities(),
        }));
        if matches!(
            response,
            Some(ServerResponse::Control(ControlResponse::Negotiated(_)))
        ) {
            self.negotiated = true;
            true
        } else {
            false
        }
    }

    fn send(&self, request: ClientRequest) -> Option<ServerResponse> {
        self.requests_sent.fetch_add(1, Ordering::SeqCst);
        let envelope = self.connection.request(RequestEnvelope::new(request));
        envelope.result.ok()
    }

    fn send_with_id(&self, request_id: RequestId, request: ClientRequest) -> ResponseEnvelope {
        self.requests_sent.fetch_add(1, Ordering::SeqCst);
        self.connection.request(RequestEnvelope {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            request_id,
            request,
        })
    }

    fn fetch_stored_policy(
        &self,
        scope: SupervisorScope,
    ) -> Option<(u64, SupervisorPolicy, Option<u64>)> {
        match self.send(ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
            scope,
        })) {
            Some(ServerResponse::Supervisor(SupervisorResponse::Policy {
                version,
                stored: true,
                policy,
                meta,
                ..
            })) => Some((version, policy, meta.applied_preset_version)),
            _ => None,
        }
    }

    fn resolve_project_id(&self, session_id: AgentSessionId) -> Option<ProjectId> {
        match self.send(ClientRequest::Project(
            ProjectRequest::GetProjectSnapshotForSession { session_id },
        )) {
            Some(ServerResponse::Project(ProjectResponse::ProjectSnapshot(snapshot))) => {
                Some(snapshot.project_id)
            }
            _ => None,
        }
    }

    fn active_run_id(&self, session_id: AgentSessionId) -> Option<RunId> {
        match self.send(ClientRequest::Session(
            SessionRequest::GetAgentSessionSnapshotMetadata {
                session_id,
                activity_detail: ActivityDetail::Replies,
            },
        )) {
            Some(ServerResponse::Session(SessionResponse::AgentSessionSnapshot(snapshot))) => {
                snapshot.active_run.map(|run| run.run.id)
            }
            _ => None,
        }
    }

    fn fetch_run_snapshot(&self, run_id: RunId) -> Option<AgentRunSnapshotProjection> {
        match self.send(ClientRequest::Run(RunRequest::GetAgentRunSnapshot {
            run_id,
            activity_detail: ActivityDetail::Full,
        })) {
            Some(ServerResponse::Run(RunResponse::AgentRunSnapshot(snapshot))) => Some(*snapshot),
            _ => None,
        }
    }

    fn fetch_run_revision(&self, run_id: RunId) -> Option<RunRevision> {
        match self.send(ClientRequest::Collaboration(
            CollaborationRequest::GetRunRevision { run_id },
        )) {
            Some(ServerResponse::Collaboration(CollaborationResponse::RunRevision {
                revision,
                ..
            })) => Some(revision),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_idle_session_model_preference(
        &mut self,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: AgentSessionId,
        scope: SupervisorScope,
        policy_version: u64,
        preset_version: Option<u64>,
        policy: &SupervisorPolicy,
        available_models: &[String],
        now: Timestamp,
    ) -> usize {
        let obs = Observation::ModelSelection {
            session_id,
            run_id: None,
            kind: None,
            explicit_model: false,
            current_model_id: None,
            available_models: available_models.to_vec(),
            can_apply_directly: false,
        };
        let mut count = 0;
        for action in decide(policy, &obs, now) {
            if let SupervisorAction::ProposeModel { ref kind, .. } = action {
                let dedupe_key = match preset_version {
                    Some(pv) => {
                        format!("session-model:{session_id}:{kind}:v{policy_version}:p{pv}")
                    }
                    None => format!("session-model:{session_id}:{kind}:v{policy_version}"),
                };
                if self.recorded_dedupe_keys.contains(&dedupe_key) {
                    continue;
                }
                if self.record_notice_decision(
                    scope,
                    workspace_id,
                    project_id,
                    Some(session_id),
                    None,
                    None,
                    policy_version,
                    action,
                    dedupe_key.clone(),
                    now,
                ) {
                    count += 1;
                }
                self.recorded_dedupe_keys.insert(dedupe_key);
            }
        }
        count
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_usage_guard(
        &mut self,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        scope: SupervisorScope,
        policy_version: u64,
        policy: &SupervisorPolicy,
        providers: &[loom_model::ProviderSummary],
        now: Timestamp,
    ) -> usize {
        if !policy.usage_guard.enabled {
            return 0;
        }
        let mut count = 0;
        for provider in providers {
            let Some(limits) = &provider.usage_limits else {
                continue;
            };
            for window in &limits.windows {
                let Some(used_pct) = window.used_percent else {
                    continue;
                };
                let used_pct_u8 = used_pct.min(100) as u8;
                let obs = Observation::UsageSnapshot {
                    provider_id: provider.id.as_str().to_owned(),
                    window_name: window.name.clone(),
                    window_label: window.label(),
                    used_pct: used_pct_u8,
                    resets_at_unix_secs: window.resets_at,
                };
                for action in decide(policy, &obs, now) {
                    if let Some(raw_dedupe_key) = action.dedupe_key().map(str::to_owned) {
                        let dedupe_key = match scope {
                            SupervisorScope::Workspace(_) => raw_dedupe_key,
                            SupervisorScope::Project(pid) => {
                                format!("project:{pid}:{raw_dedupe_key}")
                            }
                        };
                        if self.recorded_dedupe_keys.contains(&dedupe_key) {
                            continue;
                        }
                        if self.record_notice_decision(
                            scope,
                            workspace_id,
                            project_id,
                            None,
                            None,
                            None,
                            policy_version,
                            action,
                            dedupe_key.clone(),
                            now,
                        ) {
                            count += 1;
                        }
                        self.recorded_dedupe_keys.insert(dedupe_key);
                    }
                }
            }
        }
        count
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_run(
        &mut self,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: AgentSessionId,
        session_name: Option<&str>,
        scope: SupervisorScope,
        policy_version: u64,
        policy: &SupervisorPolicy,
        expected_revision: RunRevision,
        snapshot: &AgentRunSnapshotProjection,
        now: Timestamp,
    ) -> usize {
        let run_id = snapshot.run.id;
        let mut actions_taken = 0;

        // 1. Pending tool approval.
        if let Some(call) = &snapshot.pending_approval
            && !self.handled_approvals.contains(&(run_id, call.id))
        {
            let requested_at = activity_started_at_for_tool(&snapshot.activities, call.id)
                .unwrap_or_else(|| {
                    *self
                        .first_seen_approval
                        .entry((run_id, call.id))
                        .or_insert(now)
                });
            let obs = Observation::PendingApproval {
                session_id,
                run_id,
                tool_call_id: call.id,
                tool_name: call.name.clone(),
                arguments: call.arguments.clone(),
                requested_at,
            };
            for action in decide(policy, &obs, now) {
                if matches!(action, SupervisorAction::Approve { .. })
                    && !rules_floor_allows_approval(policy, &call.name, &call.arguments)
                {
                    continue;
                }
                if self.execute_approval_action(
                    workspace_id,
                    project_id,
                    session_id,
                    scope,
                    policy_version,
                    run_id,
                    expected_revision,
                    call.id,
                    action,
                    now,
                ) {
                    actions_taken += 1;
                }
            }
        }

        // 2. Pending agent question.
        if let Some(prompt) = &snapshot.pending_input {
            let control_rev = snapshot.run.control_revision;
            if !self.handled_questions.contains(&(run_id, control_rev)) {
                let asked_at = snapshot
                    .activities
                    .iter()
                    .rev()
                    .find(|activity| activity.status == AgentActivityStatus::AwaitingInput)
                    .map(|activity| activity.started_at)
                    .unwrap_or_else(|| {
                        *self
                            .first_seen_question
                            .entry((run_id, control_rev))
                            .or_insert(now)
                    });
                let obs = Observation::PendingQuestion {
                    session_id,
                    run_id,
                    prompt: prompt.clone(),
                    asked_at,
                };
                for mut action in decide(policy, &obs, now) {
                    if let SupervisorAction::Answer {
                        ref mut text,
                        ref mut reason,
                        ..
                    } = action
                        && self.should_draft_afk_answer_with_model(policy)
                    {
                        let built = build_supervisor_prompt(
                            policy,
                            SupervisorPromptKind::AfkAnswer {
                                question: prompt,
                                session_name,
                            },
                        );
                        match complete_supervisor_prompt(
                            &self.providers,
                            policy,
                            &built,
                            self.model_timeout,
                        ) {
                            Ok(reply) => {
                                *text = reply.text;
                                *reason = if reply.used_fallback {
                                    match reply.fallback_reason.as_deref() {
                                        Some(fallback_reason) if !fallback_reason.is_empty() => {
                                            format!(
                                                "AFK model answer via fallback {} ({fallback_reason})",
                                                reply.model_id
                                            )
                                        }
                                        _ => format!(
                                            "AFK model answer via fallback {}",
                                            reply.model_id
                                        ),
                                    }
                                } else {
                                    format!("AFK model answer via {}", reply.model_id)
                                };
                            }
                            Err(fallback_reason) => {
                                *reason = format!("{reason} (model fallback: {fallback_reason})");
                            }
                        }
                    }
                    if self.execute_question_action(
                        workspace_id,
                        project_id,
                        session_id,
                        scope,
                        policy_version,
                        run_id,
                        expected_revision,
                        control_rev,
                        action,
                        now,
                    ) {
                        actions_taken += 1;
                    }
                }
            }
        }

        // 3. Running tool calls (hung-command watch).
        for activity in &snapshot.activities {
            if activity.status != AgentActivityStatus::Started {
                continue;
            }
            let Some((tool_call_id, tool_name)) = tool_call_from_activity(activity) else {
                continue;
            };
            let obs = Observation::RunningToolCall {
                session_id,
                run_id,
                tool_call_id,
                tool_name: tool_name.to_owned(),
                started_at: activity.started_at,
            };
            for action in decide(policy, &obs, now) {
                if let Some(dedupe_key) = action.dedupe_key().map(str::to_owned) {
                    if self.recorded_dedupe_keys.contains(&dedupe_key) {
                        continue;
                    }
                    if self.record_notice_decision(
                        scope,
                        workspace_id,
                        project_id,
                        Some(session_id),
                        Some(run_id),
                        Some(tool_call_id),
                        policy_version,
                        action,
                        dedupe_key.clone(),
                        now,
                    ) {
                        actions_taken += 1;
                    }
                    self.recorded_dedupe_keys.insert(dedupe_key);
                }
            }
        }

        actions_taken
    }

    fn should_draft_afk_answer_with_model(&self, policy: &SupervisorPolicy) -> bool {
        if simplest_uses_model_path(policy, std::iter::empty()) {
            return true;
        }
        live_supervisor_model_ids(&self.providers)
            .map(|models| simplest_uses_model_path(policy, models.iter().map(String::as_str)))
            .unwrap_or(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_approval_action(
        &mut self,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: AgentSessionId,
        scope: SupervisorScope,
        policy_version: u64,
        run_id: RunId,
        expected_revision: RunRevision,
        tool_call_id: ToolCallId,
        action: SupervisorAction,
        now: Timestamp,
    ) -> bool {
        #[cfg(test)]
        if let Some(hook) = self.before_action_hook.as_mut() {
            hook();
        }
        let control_action = match &action {
            SupervisorAction::Approve { tool_call_id, .. } => RunControlAction::Approve {
                tool_call_id: *tool_call_id,
            },
            SupervisorAction::Reject {
                tool_call_id,
                reason,
                ..
            } => RunControlAction::Reject {
                tool_call_id: *tool_call_id,
                reason: Some(reason.clone()),
            },
            _ => return false,
        };
        let request_id =
            derive_request_id(policy_version, run_id, Some(tool_call_id), action.tag());
        let response = self.send_with_id(
            request_id,
            ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                run_id,
                expected: expected_revision,
                action: control_action,
            }),
        );
        self.handle_run_action_response(
            response,
            workspace_id,
            project_id,
            session_id,
            scope,
            policy_version,
            run_id,
            Some(tool_call_id),
            action,
            format!("{}:{run_id}:{tool_call_id}", request_id),
            now,
            |driver| {
                driver.handled_approvals.insert((run_id, tool_call_id));
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_question_action(
        &mut self,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: AgentSessionId,
        scope: SupervisorScope,
        policy_version: u64,
        run_id: RunId,
        expected_revision: RunRevision,
        control_rev: u64,
        action: SupervisorAction,
        now: Timestamp,
    ) -> bool {
        let SupervisorAction::Answer { ref text, .. } = action else {
            return false;
        };
        #[cfg(test)]
        if let Some(hook) = self.before_action_hook.as_mut() {
            hook();
        }
        let action_tag = format!("answer:{control_rev}");
        let request_id = derive_request_id(policy_version, run_id, None, &action_tag);
        let response = self.send_with_id(
            request_id,
            ClientRequest::Collaboration(CollaborationRequest::AnswerAgentQuestion {
                run_id,
                expected: expected_revision,
                text: text.clone(),
            }),
        );
        self.handle_run_action_response(
            response,
            workspace_id,
            project_id,
            session_id,
            scope,
            policy_version,
            run_id,
            None,
            action,
            format!("{}:{run_id}:{control_rev}", request_id),
            now,
            |driver| {
                driver.handled_questions.insert((run_id, control_rev));
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_run_action_response(
        &mut self,
        response: ResponseEnvelope,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: AgentSessionId,
        scope: SupervisorScope,
        policy_version: u64,
        run_id: RunId,
        tool_call_id: Option<ToolCallId>,
        action: SupervisorAction,
        decision_key: String,
        now: Timestamp,
        mark_handled: impl FnOnce(&mut Self),
    ) -> bool {
        let outcome = match response.result {
            Ok(ServerResponse::Collaboration(CollaborationResponse::RunAction(outcome))) => {
                match *outcome {
                    RunActionOutcome::Accepted { .. } => {
                        mark_handled(self);
                        if response.replayed {
                            return false;
                        }
                        SupervisorDecisionOutcome::Applied
                    }
                    RunActionOutcome::Conflict { .. } => {
                        mark_handled(self);
                        SupervisorDecisionOutcome::Conflict
                    }
                }
            }
            Err(error) if matches!(error.code, ErrorCode::Conflict | ErrorCode::InvalidState) => {
                mark_handled(self);
                SupervisorDecisionOutcome::Conflict
            }
            _ => return false,
        };

        let decision = SupervisorDecisionRecord {
            id: derive_decision_id(scope, policy_version, &decision_key),
            scope,
            workspace_id,
            project_id,
            session_id: Some(session_id),
            run_id: Some(run_id),
            tool_call_id,
            policy_version,
            action,
            outcome,
            dedupe_key: None,
            created_at: now,
        };
        let record_req_id = derive_request_id(
            policy_version,
            run_id,
            tool_call_id,
            &format!("record-decision:{decision_key}"),
        );
        let record_resp = self.send_with_id(
            record_req_id,
            ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
                decision: Box::new(decision),
            }),
        );
        matches!(
            record_resp.result,
            Ok(ServerResponse::Supervisor(
                SupervisorResponse::DecisionRecorded {
                    duplicate: false,
                    ..
                }
            ))
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_notice_decision(
        &self,
        scope: SupervisorScope,
        workspace_id: WorkspaceId,
        project_id: Option<ProjectId>,
        session_id: Option<AgentSessionId>,
        run_id: Option<RunId>,
        tool_call_id: Option<ToolCallId>,
        policy_version: u64,
        action: SupervisorAction,
        dedupe_key: String,
        now: Timestamp,
    ) -> bool {
        let decision = SupervisorDecisionRecord {
            id: derive_decision_id(scope, policy_version, &dedupe_key),
            scope,
            workspace_id,
            project_id,
            session_id,
            run_id,
            tool_call_id,
            policy_version,
            action,
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: Some(dedupe_key.clone()),
            created_at: now,
        };
        let synthetic_run = run_id.unwrap_or_else(|| match scope {
            SupervisorScope::Workspace(ws_id) => RunId::from_uuid(*ws_id.as_uuid()),
            SupervisorScope::Project(pid) => RunId::from_uuid(*pid.as_uuid()),
        });
        let request_id =
            derive_request_id(policy_version, synthetic_run, tool_call_id, &dedupe_key);
        let response = self.send_with_id(
            request_id,
            ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
                decision: Box::new(decision),
            }),
        );
        !response.replayed
            && matches!(
                response.result,
                Ok(ServerResponse::Supervisor(
                    SupervisorResponse::DecisionRecorded {
                        duplicate: false,
                        ..
                    }
                ))
            )
    }
}

fn tool_call_from_activity(activity: &AgentActivityRecord) -> Option<(ToolCallId, &str)> {
    match &activity.data {
        AgentActivityData::ToolCall { call, .. }
        | AgentActivityData::File { call, .. }
        | AgentActivityData::Search { call, .. }
        | AgentActivityData::Command { call, .. } => Some((call.id, call.name.as_str())),
        AgentActivityData::ModelTurn { .. } => None,
    }
}

fn activity_started_at_for_tool(
    activities: &[AgentActivityRecord],
    tool_call_id: ToolCallId,
) -> Option<Timestamp> {
    activities.iter().rev().find_map(|activity| {
        let (id, _) = tool_call_from_activity(activity)?;
        (id == tool_call_id).then_some(activity.started_at)
    })
}

/// Handle to a running background supervisor driver task.
pub struct SupervisorDriverHandle {
    stop: Arc<AtomicBool>,
    notify: Arc<Notify>,
    requests_sent: Arc<AtomicU64>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl SupervisorDriverHandle {
    /// Total protocol requests sent by the background supervisor driver.
    pub fn requests_sent(&self) -> u64 {
        self.requests_sent.load(Ordering::SeqCst)
    }

    /// Signals the driver task to stop and awaits its termination.
    pub async fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for SupervisorDriverHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// Spawns the in-process supervisor driver as a tokio background task.
///
/// While no supervisor policy is saved, the task sleeps on the policy-change
/// notification and sends zero protocol requests.
pub fn run_supervisor_driver(
    backend: Arc<InProcessBackend>,
    interval: Duration,
) -> SupervisorDriverHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let policy_changed = backend.supervisor.policy_changed_notifier();
    let has_policies = backend.supervisor.has_policies_flag();
    let mut driver = SupervisorDriver::new(&backend);
    let requests_sent = Arc::clone(&driver.requests_sent);

    let task_stop = Arc::clone(&stop);
    let task_notify = Arc::clone(&policy_changed);
    let task = tokio::spawn(async move {
        loop {
            if task_stop.load(Ordering::SeqCst) {
                break;
            }
            if !has_policies.load(Ordering::SeqCst) {
                task_notify.notified().await;
                continue;
            }
            let now = Timestamp::now();
            driver.step_once(now);
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = task_notify.notified() => {}
            }
        }
    });

    SupervisorDriverHandle {
        stop,
        notify: policy_changed,
        requests_sent,
        task: Some(task),
    }
}
