//! Integration tests for supervisor slice 1:
//! - dormant when no policy is saved (0 requests)
//! - bot principal denied ArchiveAgentSession and owner/merge/config requests
//! - SetPolicy optimistic version conflicts and persistence across restart
//! - AFK mode approving read-only within 1 s, rejecting write after deny_after,
//!   and answering questions via rules, all recorded in ListDecisions
//! - server restart during pending approval yields exactly one approval
//! - user approving first gives the bot a Conflict and no further requests
//! - hung-watch notice fires exactly once per tool call after threshold
//! - usage warning fires exactly once per threshold crossing per provider
//! - user proposal resolution archives only after explicit confirmation

#[allow(unused_imports)]
use super::support::*;
use super::*;

use loom_core::{
    Author, ErrorCode, ParticipantId, ParticipantIdentity, PolicyDecision, Principal, ProjectId,
    RunControlAction, SessionRole, Timestamp,
};
use loom_model::{UsageLimitWindow, UsageLimits};
use loom_protocol::{
    AccessRequest, ActivityDetail, AgentActivityData, AgentActivityKind, AgentActivityRecord,
    AgentActivityStatus, AgentRunState, CollaborationRequest, CollaborationResponse,
    ControlRequest, ControlResponse, ProjectRequest, QuestionStrategy, RunActionOutcome,
    RunRequest, RunResponse, ServerResponse, SessionRequest, SessionResponse, SupervisorAction,
    SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorNoticeKind, SupervisorPolicy,
    SupervisorProposalStatus, SupervisorRequest, SupervisorResponse, SupervisorScope,
    WorkspaceRequest, WorkspaceResponse,
};
use loom_supervisor::{derive_decision_id, derive_proposal_id, derive_request_id};

fn req(connection: &InProcessConnection, request: ClientRequest) -> Result<ServerResponse> {
    connection.request(RequestEnvelope::new(request)).result
}

fn create_workspace_and_session(
    connection: &InProcessConnection,
    name: &str,
) -> (WorkspaceId, AgentSessionId) {
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) = req(
        connection,
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: format!("{name}-ws"),
        }),
    )
    .unwrap() else {
        panic!("expected WorkspaceCreated");
    };
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) = req(
        connection,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: ws.id,
            name: format!("{name}-session"),
        }),
    )
    .unwrap() else {
        panic!("expected AgentSessionCreated");
    };
    (ws.id, session.id)
}

fn wait_for_run_state(
    connection: &InProcessConnection,
    run_id: loom_core::RunId,
    predicate: impl Fn(AgentRunState) -> bool,
) -> AgentRunSnapshotProjection {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ServerResponse::Run(RunResponse::AgentRunSnapshot(snapshot)) = req(
            connection,
            ClientRequest::Run(RunRequest::GetAgentRunSnapshot {
                run_id,
                activity_detail: ActivityDetail::Full,
            }),
        )
        .unwrap() else {
            panic!("expected AgentRunSnapshot");
        };
        if predicate(snapshot.run.state) {
            return *snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for run state; last state was {:?}",
            snapshot.run.state
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn list_decisions(
    connection: &InProcessConnection,
    scope: Option<SupervisorScope>,
    since: Option<Timestamp>,
) -> (
    Vec<SupervisorDecisionRecord>,
    Vec<loom_protocol::SupervisorProposalRecord>,
) {
    let ServerResponse::Supervisor(SupervisorResponse::Decisions {
        decisions,
        proposals,
    }) = req(
        connection,
        ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
            scope,
            since,
            limit: None,
        }),
    )
    .unwrap()
    else {
        panic!("expected SupervisorResponse::Decisions");
    };
    (decisions, proposals)
}

#[test]
fn without_saved_policy_supervisor_sends_zero_requests() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-dormant");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (_ws_id, session_id) = create_workspace_and_session(&conn, "dormant");

    let mut driver = SupervisorDriver::new(&backend);

    // Run a tool call that awaits approval, with no policy stored anywhere.
    req(
        &conn,
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy {
                read: PolicyDecision::RequireApproval,
                ..ApprovalPolicy::default()
            },
            auto_approve_actions: Some(false),
        }),
    )
    .unwrap();
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "list files".to_owned(),
            model: Some(model_id),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };

    let first_turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    endpoint.respond_with_tool(first_turn, "list_files", serde_json::json!({}));
    wait_for_run_state(&conn, run.id, |state| {
        state == AgentRunState::AwaitingApproval
    });

    // Step multiple times — must send literally 0 protocol requests.
    assert_eq!(driver.step_once(Timestamp::now()), 0);
    assert_eq!(driver.step_once(Timestamp::now()), 0);
    assert_eq!(driver.requests_sent(), 0);
    let (decisions, _) = list_decisions(&conn, None, None);
    assert!(decisions.is_empty());

    let _ = req(
        &conn,
        ClientRequest::Run(RunRequest::InterruptAgentRun { run_id: run.id }),
    );
}

#[test]
fn bot_identity_is_denied_archive_owner_and_admin_requests() {
    let backend = InProcessBackend::new();
    let operator = backend.connect();
    negotiate(&operator);
    let (ws_id, session_id) = create_workspace_and_session(&operator, "bot-auth");

    let bot = backend.connect_supervisor_bot();
    assert!(matches!(bot.principal(), Principal::SupervisorBot(_)));
    let negotiated = bot.request(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: backend.supported_capabilities.clone(),
        },
    )));
    let ServerResponse::Control(ControlResponse::Negotiated(result)) = negotiated.result.unwrap()
    else {
        panic!("expected Negotiated");
    };
    assert!(
        !result
            .capabilities
            .contains(Capability::ControlAgentSession)
    );
    assert!(!result.capabilities.contains(Capability::DeleteAgentSession));
    assert!(
        !result
            .capabilities
            .contains(Capability::ConfigureSupervisor)
    );
    assert!(
        !result
            .capabilities
            .contains(Capability::IntegrateProjectChild)
    );
    assert!(result.capabilities.contains(Capability::ApproveAgentAction));
    assert!(
        result
            .capabilities
            .contains(Capability::ReadSupervisorDecisions)
    );

    let denied_requests = [
        ClientRequest::Session(SessionRequest::ArchiveAgentSession { session_id }),
        ClientRequest::Session(SessionRequest::DeleteAgentSession {
            session_id,
            force: true,
        }),
        ClientRequest::Session(SessionRequest::RenameAgentSession {
            session_id,
            name: "bot-rename".to_owned(),
        }),
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::auto_approve(),
            auto_approve_actions: Some(true),
        }),
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id,
            participant_id: ParticipantId::new(),
        }),
        ClientRequest::Project(ProjectRequest::IntegrateProjectChild {
            project_id: loom_core::ProjectId::from_uuid(*session_id.as_uuid()),
            manager_session_id: session_id,
            task_id: loom_core::TaskId::new(),
            expected_parent_revision: "HEAD".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: SupervisorScope::Workspace(ws_id),
            expected_version: 0,
            policy: SupervisorPolicy::default(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: loom_core::SupervisorProposalId::new(),
            accept: true,
        }),
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: "bot-ws".to_owned(),
        }),
    ];

    for request in denied_requests {
        let error = req(&bot, request.clone()).unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::AuthorizationDenied,
            "expected AuthorizationDenied for {request:?}, got {error:?}"
        );
    }
}

#[test]
fn set_policy_rejects_stale_version_and_survives_server_restart() {
    let dir = std::env::temp_dir().join(format!("loom-sup-policy-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");

    let ws_id = {
        let backend = InProcessBackend::new_persistent(&db_path).unwrap();
        let conn = backend.connect();
        negotiate(&conn);
        let (ws_id, _) = create_workspace_and_session(&conn, "persist");
        let scope = SupervisorScope::Workspace(ws_id);

        // Initial read reports dormant default (version 0, stored: false).
        let ServerResponse::Supervisor(SupervisorResponse::Policy {
            version, stored, ..
        }) = req(
            &conn,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope }),
        )
        .unwrap()
        else {
            panic!("expected Policy");
        };
        assert_eq!(version, 0);
        assert!(!stored);

        // Saving with wrong expected_version fails with Conflict.
        let err = req(
            &conn,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version: 1,
                policy: SupervisorPolicy::default(),
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);

        // Saving with expected_version 0 stores version 1.
        let mut policy = SupervisorPolicy::default();
        policy.afk.enabled = true;
        policy.afk.deny_after_secs = 25;
        policy.afk.carry_on_message = "Carry on without writes".to_owned();
        let ServerResponse::Supervisor(SupervisorResponse::Policy {
            version, stored, ..
        }) = req(
            &conn,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version: 0,
                policy: policy.clone(),
            }),
        )
        .unwrap()
        else {
            panic!("expected Policy");
        };
        assert_eq!(version, 1);
        assert!(stored);

        // Stale expected_version 0 now fails with Conflict.
        let err = req(
            &conn,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version: 0,
                policy: policy.clone(),
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);

        backend.shutdown().unwrap();
        ws_id
    };

    // Reopen persistent backend and confirm policy survived restart.
    let reopened = InProcessBackend::new_persistent(&db_path).unwrap();
    let conn = reopened.connect();
    negotiate(&conn);
    let scope = SupervisorScope::Workspace(ws_id);
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version,
        stored,
        policy,
        ..
    }) = req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 1);
    assert!(stored);
    assert!(policy.afk.enabled);
    assert_eq!(policy.afk.deny_after_secs, 25);
    assert_eq!(policy.afk.carry_on_message, "Carry on without writes");

    reopened.shutdown().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn afk_approves_read_only_within_1s_and_rejects_write_after_deny_after() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-afk");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "afk-flow");
    let scope = SupervisorScope::Workspace(ws_id);

    // Default approval policy: commands and writes require approval; ask_user
    // enters NeedsInput directly without an approval prompt.
    req(
        &conn,
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        }),
    )
    .unwrap();

    // Enable AFK with deny_after = 1s and rules-only simplest question answers.
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.read_only_auto_approve = true;
    policy.afk.deny_after_secs = 1;
    policy.afk.carry_on_message = "AFK timeout: carry on without writing".to_owned();
    policy.afk.question_strategy = QuestionStrategy::Simplest;
    req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        }),
    )
    .unwrap();

    // Start the real in-process background driver task.
    let driver_handle = run_supervisor_driver(Arc::clone(&backend), Duration::from_millis(100));

    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "inspect and edit".to_owned(),
            model: Some(model_id),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };

    // Turn 1: allowlisted read-only command (`run_command ls`) -> must be approved within 1 s.
    let turn1 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let approved_start = Instant::now();
    endpoint.respond_with_tool(
        turn1,
        "run_command",
        serde_json::json!({"command": "ls", "args": []}),
    );

    // Turn 2 arrives once the read-only call was approved and executed!
    let turn2 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert!(
        approved_start.elapsed() < Duration::from_secs(1),
        "read-only approval took {:?}, expected < 1s",
        approved_start.elapsed()
    );

    // Turn 2: write tool call (`apply_patch`) -> must be rejected after deny_after (1 s)
    // with the configured carry-on message.
    endpoint.respond_with_tool(
        turn2,
        "apply_patch",
        serde_json::json!({"path": "foo.txt", "patch": "@@ -0,0 +1 @@\n+hi\n"}),
    );

    // Turn 3 arrives after AFK rejects the write call.
    let turn3 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn3_body = turn3.request.to_string();
    assert!(
        turn3_body.contains("AFK timeout: carry on without writing"),
        "expected carry-on text in rejection tool result, got: {turn3_body}"
    );

    // Turn 3: ask_user question -> live model path attempts drafting; failing that call
    // falls back deterministically to the rules-only Simplest strategy.
    endpoint.respond_with_tool(
        turn3,
        "ask_user",
        serde_json::json!({"prompt": "Which option?\n1. Complex rewrite\n2. Simple patch"}),
    );

    let supervisor_draft_req = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    endpoint.respond_with_failure(
        supervisor_draft_req,
        400,
        "supervisor drafting unavailable in rules-fallback test",
    );

    let turn4 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn4_body = turn4.request.to_string();
    assert!(
        turn4_body.contains("User is away (AFK rule)") && turn4_body.contains("Simple patch"),
        "expected rules-only simplest option in answer, got: {turn4_body}"
    );
    endpoint.respond_with_text(turn4, "All done.");

    wait_for_run_state(&conn, run.id, |state| state == AgentRunState::Completed);
    driver_handle.stop().await;

    // Verify all 3 decisions appear in ListDecisions.
    let (decisions, _) = list_decisions(&conn, Some(scope), None);
    assert!(
        decisions
            .iter()
            .any(|d| matches!(d.action, SupervisorAction::Approve { .. })
                && d.outcome == SupervisorDecisionOutcome::Applied),
        "expected Approve decision in {decisions:?}"
    );
    assert!(
        decisions.iter().any(|d| matches!(
            &d.action,
            SupervisorAction::Reject { reason, .. } if reason == "AFK timeout: carry on without writing"
        ) && d.outcome == SupervisorDecisionOutcome::Applied),
        "expected Reject decision with carry-on text in {decisions:?}"
    );
    assert!(
        decisions
            .iter()
            .any(|d| matches!(d.action, SupervisorAction::Answer { .. })
                && d.outcome == SupervisorDecisionOutcome::Applied),
        "expected Answer decision in {decisions:?}"
    );

    // Verify collaboration history attributes actions to Author::SupervisorBot.
    let ServerResponse::Collaboration(CollaborationResponse::SessionCollaboration {
        entries, ..
    }) = req(
        &conn,
        ClientRequest::Collaboration(CollaborationRequest::ListSessionCollaboration {
            session_id,
            after_sequence: None,
            limit: 50,
        }),
    )
    .unwrap()
    else {
        panic!("expected SessionCollaboration");
    };
    assert!(
        entries
            .iter()
            .any(|(_, entry)| matches!(entry.author, Author::SupervisorBot { .. })),
        "expected SupervisorBot author in collaboration entries: {entries:?}"
    );
}

#[test]
fn server_restart_during_pending_approval_gives_exactly_one_approval() {
    let dir = std::env::temp_dir().join(format!("loom-sup-restart-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-restart");

    // Phase 1: reach AwaitingApproval, then shut down BEFORE any approval runs.
    let (ws_id, session_id, run_id, tool_call_id) = {
        let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
        let backend =
            InProcessBackend::with_provider_registry_persistent(providers, &db_path).unwrap();
        let conn = backend.connect();
        negotiate(&conn);
        let (ws_id, session_id) = create_workspace_and_session(&conn, "restart-approval");
        let scope = SupervisorScope::Workspace(ws_id);

        req(
            &conn,
            ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
                session_id,
                policy: ApprovalPolicy {
                    read: PolicyDecision::RequireApproval,
                    ..ApprovalPolicy::default()
                },
                auto_approve_actions: Some(false),
            }),
        )
        .unwrap();

        let mut policy = SupervisorPolicy::default();
        policy.afk.enabled = true;
        req(
            &conn,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope,
                expected_version: 0,
                policy,
            }),
        )
        .unwrap();

        let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
            &conn,
            ClientRequest::Run(RunRequest::StartSessionAgentRun {
                session_id,
                task: "list files".to_owned(),
                model: Some(model_id.clone()),
                thinking: None,
                system_instructions: None,
                repository_instructions: None,
            }),
        )
        .unwrap() else {
            panic!("expected AgentRunStarted");
        };

        let turn1 = endpoint
            .requests
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        endpoint.respond_with_tool(turn1, "list_files", serde_json::json!({}));
        let snapshot = wait_for_run_state(&conn, run.id, |state| {
            state == AgentRunState::AwaitingApproval
        });
        let tool_call_id = snapshot.pending_approval.unwrap().id;

        // Shut down while the run is still AwaitingApproval.
        backend.shutdown().unwrap();
        (ws_id, session_id, run.id, tool_call_id)
    };

    // Phase 2: reopen from disk while still AwaitingApproval; a fresh driver
    // approves the pending tool call exactly once.
    let expected_revision = {
        let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
        let restarted =
            InProcessBackend::with_provider_registry_persistent(providers, &db_path).unwrap();
        let conn = restarted.connect();
        negotiate(&conn);

        let snapshot = wait_for_run_state(&conn, run_id, |state| {
            state == AgentRunState::AwaitingApproval
        });
        assert_eq!(
            snapshot.pending_approval.as_ref().map(|c| c.id),
            Some(tool_call_id)
        );

        let ServerResponse::Collaboration(CollaborationResponse::RunRevision { revision, .. }) =
            req(
                &conn,
                ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id }),
            )
            .unwrap()
        else {
            panic!("expected RunRevision");
        };

        let mut driver = SupervisorDriver::new(&restarted);
        assert_eq!(driver.step_once(Timestamp::now()), 1);
        // Immediate second tick sends no duplicate approval.
        assert_eq!(driver.step_once(Timestamp::now()), 0);

        let turn2 = endpoint
            .requests
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        endpoint.respond_with_text(turn2, "Done.");
        wait_for_run_state(&conn, run_id, |state| state == AgentRunState::Completed);

        restarted.shutdown().unwrap();
        revision
    };

    // Phase 3: reopen a second time and verify durable idempotency + zero duplicates.
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id);
    let reopened =
        InProcessBackend::with_provider_registry_persistent(providers, &db_path).unwrap();
    let conn = reopened.connect();
    negotiate(&conn);
    let scope = SupervisorScope::Workspace(ws_id);

    let bot = reopened.connect_supervisor_bot();
    negotiate(&bot);
    let derived_id = derive_request_id(1, run_id, Some(tool_call_id), "approve");
    let replay = bot.request(RequestEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        request_id: derived_id,
        request: ClientRequest::Collaboration(CollaborationRequest::ControlRun {
            run_id,
            expected: expected_revision,
            action: RunControlAction::Approve { tool_call_id },
        }),
    });
    assert!(replay.replayed, "expected idempotent replay across restart");

    let mut fresh_driver = SupervisorDriver::new(&reopened);
    assert_eq!(fresh_driver.step_once(Timestamp::now()), 0);

    let (decisions, _) = list_decisions(&conn, Some(scope), None);
    let approve_decisions: Vec<_> = decisions
        .iter()
        .filter(|d| matches!(d.action, SupervisorAction::Approve { .. }))
        .collect();
    assert_eq!(approve_decisions.len(), 1);

    let ServerResponse::Collaboration(CollaborationResponse::SessionCollaboration {
        entries, ..
    }) = req(
        &conn,
        ClientRequest::Collaboration(CollaborationRequest::ListSessionCollaboration {
            session_id,
            after_sequence: None,
            limit: 50,
        }),
    )
    .unwrap()
    else {
        panic!("expected SessionCollaboration");
    };
    let approve_entries = entries
        .iter()
        .filter(|(_, e)| {
            matches!(
                e.kind,
                loom_core::CollaborationEntryKind::RunControl {
                    action: RunControlAction::Approve { .. }
                }
            )
        })
        .count();
    assert_eq!(approve_entries, 1);

    reopened.shutdown().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn user_approving_first_gives_bot_conflict_and_bot_sends_nothing_more() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-race");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let user = backend.connect();
    negotiate(&user);
    let (ws_id, session_id) = create_workspace_and_session(&user, "race");
    let scope = SupervisorScope::Workspace(ws_id);

    req(
        &user,
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy {
                read: PolicyDecision::RequireApproval,
                ..ApprovalPolicy::default()
            },
            auto_approve_actions: Some(false),
        }),
    )
    .unwrap();

    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    req(
        &user,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        }),
    )
    .unwrap();

    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &user,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "read".to_owned(),
            model: Some(model_id),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    let turn1 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    endpoint.respond_with_tool(turn1, "list_files", serde_json::json!({}));
    let snapshot = wait_for_run_state(&user, run.id, |state| {
        state == AgentRunState::AwaitingApproval
    });
    let tool_call_id = snapshot.pending_approval.unwrap().id;
    let ServerResponse::Collaboration(CollaborationResponse::RunRevision {
        revision: initial_revision,
        ..
    }) = req(
        &user,
        ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id: run.id }),
    )
    .unwrap()
    else {
        panic!("expected RunRevision");
    };

    // Drive through the real SupervisorDriver::step_once(), racing the user
    // approval right after the driver has observed RunRevision + Snapshot and
    // decided to approve, immediately before the driver sends ControlRun.
    let mut driver = SupervisorDriver::new(&backend);
    let race_backend = Arc::clone(&backend);
    let user_raced = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let user_raced_hook = Arc::clone(&user_raced);
    let run_id = run.id;
    driver.set_before_action_hook(move || {
        if !user_raced_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let human = race_backend.connect();
            negotiate(&human);
            let ServerResponse::Collaboration(CollaborationResponse::RunAction(outcome)) = req(
                &human,
                ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                    run_id,
                    expected: initial_revision,
                    action: RunControlAction::Approve { tool_call_id },
                }),
            )
            .unwrap() else {
                panic!("expected RunAction");
            };
            assert!(matches!(*outcome, RunActionOutcome::Accepted { .. }));
        }
    });

    // The driver runs against its pre-snapshot revision, hits Conflict,
    // records SupervisorDecisionOutcome::Conflict, and marks the call handled.
    let recorded = driver.step_once(Timestamp::now());
    assert!(user_raced.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(recorded, 1);

    // Stepping again while the run is still executing (before turn 2 finishes)
    // must send zero further approvals or decisions.
    let turn2 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert_eq!(driver.step_once(Timestamp::now()), 0);
    endpoint.respond_with_text(turn2, "Done.");
    wait_for_run_state(&user, run.id, |state| state == AgentRunState::Completed);
    assert_eq!(driver.step_once(Timestamp::now()), 0);

    let (decisions, _) = list_decisions(&user, Some(scope), None);
    assert_eq!(decisions.len(), 1);
    assert!(matches!(
        decisions[0].action,
        SupervisorAction::Approve {
            tool_call_id: id, ..
        } if id == tool_call_id
    ));
    assert_eq!(decisions[0].outcome, SupervisorDecisionOutcome::Conflict);

    // Collaboration history contains only the human's approval, never the bot's.
    let ServerResponse::Collaboration(CollaborationResponse::SessionCollaboration {
        entries, ..
    }) = req(
        &user,
        ClientRequest::Collaboration(CollaborationRequest::ListSessionCollaboration {
            session_id,
            after_sequence: None,
            limit: 50,
        }),
    )
    .unwrap()
    else {
        panic!("expected SessionCollaboration");
    };
    let approve_entries: Vec<_> = entries
        .iter()
        .filter(|(_, e)| {
            matches!(
                e.kind,
                loom_core::CollaborationEntryKind::RunControl {
                    action: RunControlAction::Approve { .. }
                }
            )
        })
        .collect();
    assert_eq!(approve_entries.len(), 1);
    assert!(
        !matches!(approve_entries[0].1.author, Author::SupervisorBot { .. }),
        "expected only human approval, got {:?}",
        approve_entries[0].1.author
    );
}

#[test]
fn hung_watch_notice_comes_exactly_once_per_tool_call_after_threshold() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-hung");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "hung");
    let scope = SupervisorScope::Workspace(ws_id);

    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = false;
    policy.hung_watch.enabled = true;
    policy.hung_watch.threshold_secs = 60;
    req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        }),
    )
    .unwrap();

    // Start a run and pause it on the first model turn so we can attach a
    // realistic in-flight `Started` tool activity to the run's state.
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "long command".to_owned(),
            model: Some(model_id),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    let turn1 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();

    let tool_call_id = ToolCallId::new();
    let started_at = Timestamp::from_unix_millis(1_000_000);
    {
        let handle = backend.runs().unwrap().get(&run.id).unwrap().clone();
        let mut state = handle.state.lock().unwrap();
        state.activities.push(AgentActivityRecord {
            id: ActivityId::new(),
            run_id: run.id,
            timeline_ordinal: 1,
            parent_id: None,
            step_id: None,
            kind: AgentActivityKind::Command,
            status: AgentActivityStatus::Started,
            started_at,
            completed_at: None,
            elapsed_ms: None,
            data: AgentActivityData::Command {
                call: ToolCall {
                    id: tool_call_id,
                    name: "run_command".to_owned(),
                    arguments: serde_json::json!({"command": "cargo", "args": ["test"]}),
                },
                command: "cargo".to_owned(),
                args: vec!["test".to_owned()],
                cwd: None,
                result: None,
            },
        });
    }

    let mut driver = SupervisorDriver::new(&backend);

    // Before threshold (59s): 0 notices.
    assert_eq!(driver.step_once(Timestamp::from_unix_millis(1_059_000)), 0);
    assert!(list_decisions(&conn, Some(scope), None).0.is_empty());

    // At threshold (60s): 1 notice.
    assert_eq!(driver.step_once(Timestamp::from_unix_millis(1_060_000)), 1);

    // Repeated ticks and even a brand-new driver (simulating restart) emit 0 more.
    assert_eq!(driver.step_once(Timestamp::from_unix_millis(1_120_000)), 0);
    let mut restarted_driver = SupervisorDriver::new(&backend);
    assert_eq!(
        restarted_driver.step_once(Timestamp::from_unix_millis(1_200_000)),
        0
    );

    let (decisions, _) = list_decisions(&conn, Some(scope), None);
    let hung_notices: Vec<_> = decisions
        .iter()
        .filter(|d| {
            matches!(
                d.action,
                SupervisorAction::Notify {
                    kind: SupervisorNoticeKind::HungToolCall,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(hung_notices.len(), 1);
    assert_eq!(hung_notices[0].tool_call_id, Some(tool_call_id));

    endpoint.respond_with_text(turn1, "done");
    wait_for_run_state(&conn, run.id, |state| state == AgentRunState::Completed);
}

#[test]
fn usage_warning_comes_exactly_once_per_threshold_crossing_per_provider() {
    let backend = InProcessBackend::new();
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, _) = create_workspace_and_session(&conn, "usage");
    let scope = SupervisorScope::Workspace(ws_id);

    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = false;
    policy.usage_guard.enabled = true;
    policy.usage_guard.warn_at_pct = 80;
    req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        }),
    )
    .unwrap();

    let provider_id = deterministic_descriptor().provider;
    let mut driver = SupervisorDriver::new(&backend);

    // Below threshold (75%): 0 warnings.
    backend
        .providers
        .record_usage_limits(
            provider_id.clone(),
            UsageLimits {
                status: "allowed".to_owned(),
                windows: vec![UsageLimitWindow {
                    name: "five_hour".to_owned(),
                    used_percent: Some(75),
                    resets_at: Some(2_000_000_000),
                    status: Some("allowed".to_owned()),
                }],
                using_overage: false,
                reported_at: Some(1_900_000_000),
            },
        )
        .unwrap();
    assert_eq!(driver.step_once(Timestamp::now()), 0);

    // Crosses threshold (82%): emits exactly 1 warning.
    backend
        .providers
        .record_usage_limits(
            provider_id.clone(),
            UsageLimits {
                status: "allowed_warning".to_owned(),
                windows: vec![UsageLimitWindow {
                    name: "five_hour".to_owned(),
                    used_percent: Some(82),
                    resets_at: Some(2_000_000_000),
                    status: Some("allowed_warning".to_owned()),
                }],
                using_overage: false,
                reported_at: Some(1_900_000_100),
            },
        )
        .unwrap();
    assert_eq!(driver.step_once(Timestamp::now()), 1);

    // Subsequent ticks and fresh driver (restart) emit 0 duplicates for the same window.
    assert_eq!(driver.step_once(Timestamp::now()), 0);
    let mut fresh_driver = SupervisorDriver::new(&backend);
    assert_eq!(fresh_driver.step_once(Timestamp::now()), 0);

    let (decisions, _) = list_decisions(&conn, Some(scope), None);
    let warnings: Vec<_> = decisions
        .iter()
        .filter(|d| {
            matches!(
                d.action,
                SupervisorAction::Notify {
                    kind: SupervisorNoticeKind::UsageWarning,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(warnings.len(), 1);
}

#[test]
fn proposal_resolution_archives_only_after_explicit_user_acceptance() {
    let backend = InProcessBackend::new();
    let user = backend.connect();
    negotiate(&user);
    let (ws_id, session_id) = create_workspace_and_session(&user, "proposal");
    let scope = SupervisorScope::Workspace(ws_id);

    // Bot records a ProposeArchive decision — session stays Idle.
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    let decision_id = derive_decision_id(scope, 1, "propose-archive:session");
    let proposal_id = derive_proposal_id(decision_id);
    req(
        &bot,
        ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
            decision: Box::new(SupervisorDecisionRecord {
                id: decision_id,
                scope,
                workspace_id: ws_id,
                project_id: None,
                session_id: Some(session_id),
                run_id: None,
                tool_call_id: None,
                policy_version: 1,
                action: SupervisorAction::ProposeArchive {
                    session_id,
                    reason: "session finished".to_owned(),
                },
                outcome: SupervisorDecisionOutcome::Recorded,
                dedupe_key: None,
                created_at: Timestamp::now(),
            }),
        }),
    )
    .unwrap();

    // Session is NOT archived yet, and proposal is Pending.
    let ServerResponse::Session(SessionResponse::AgentSession(session)) = req(
        &user,
        ClientRequest::Session(SessionRequest::GetAgentSession { session_id }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(session.state, AgentSessionState::Idle);
    let (_, proposals) = list_decisions(&user, Some(scope), None);
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].id, proposal_id);
    assert_eq!(proposals[0].status, SupervisorProposalStatus::Pending);

    // Bot cannot resolve the proposal itself.
    let bot_err = req(
        &bot,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: true,
        }),
    )
    .unwrap_err();
    assert_eq!(bot_err.code, ErrorCode::AuthorizationDenied);

    // User accepts the proposal -> session becomes Archived!
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &user,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: true,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Accepted);

    let ServerResponse::Session(SessionResponse::AgentSession(archived)) = req(
        &user,
        ClientRequest::Session(SessionRequest::GetAgentSession { session_id }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(archived.state, AgentSessionState::Archived);

    // Resolving a second time returns Conflict.
    let second_err = req(
        &user,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: false,
        }),
    )
    .unwrap_err();
    assert_eq!(second_err.code, ErrorCode::Conflict);
}

#[test]
fn non_operator_persons_and_session_scoped_tokens_cannot_escalate_supervisor_requests() {
    let backend = InProcessBackend::new();
    let operator = backend.connect();
    negotiate(&operator);
    let (ws_id, session_a) = create_workspace_and_session(&operator, "auth-a");
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session_b_rec)) = req(
        &operator,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: ws_id,
            name: "auth-b-session".to_owned(),
        }),
    )
    .unwrap() else {
        panic!("expected AgentSessionCreated");
    };
    let session_b = session_b_rec.id;
    let project_a = ProjectId::from_uuid(*session_a.as_uuid());
    let project_b = ProjectId::from_uuid(*session_b.as_uuid());
    let ws_scope = SupervisorScope::Workspace(ws_id);
    let proj_a_scope = SupervisorScope::Project(project_a);
    let proj_b_scope = SupervisorScope::Project(project_b);

    // Seed decisions: a ProposeModel on session_a, a ProposeArchive on session_b,
    // and a workspace-wide UsageWarning (no session/project).
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    let dec_a_id = derive_decision_id(proj_a_scope, 1, "propose-model:a");
    let prop_a_id = derive_proposal_id(dec_a_id);
    let dec_b_id = derive_decision_id(proj_b_scope, 1, "propose-archive:b");
    let prop_b_id = derive_proposal_id(dec_b_id);
    let dec_ws_id = derive_decision_id(ws_scope, 1, "usage:ws");

    for decision in [
        SupervisorDecisionRecord {
            id: dec_a_id,
            scope: proj_a_scope,
            workspace_id: ws_id,
            project_id: Some(project_a),
            session_id: Some(session_a),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: SupervisorAction::ProposeModel {
                session_id: session_a,
                kind: "routine".to_owned(),
                model_id: "fast".to_owned(),
                thinking: None,
                reason: "routine task".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(1_000),
        },
        SupervisorDecisionRecord {
            id: dec_b_id,
            scope: proj_b_scope,
            workspace_id: ws_id,
            project_id: Some(project_b),
            session_id: Some(session_b),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: SupervisorAction::ProposeArchive {
                session_id: session_b,
                reason: "done".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(2_000),
        },
        SupervisorDecisionRecord {
            id: dec_ws_id,
            scope: ws_scope,
            workspace_id: ws_id,
            project_id: None,
            session_id: None,
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: SupervisorAction::Notify {
                kind: SupervisorNoticeKind::UsageWarning,
                text: "Workspace usage 85%".to_owned(),
                dedupe_key: "usage:ws:85".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: Some("usage:ws:85".to_owned()),
            created_at: Timestamp::from_unix_millis(3_000),
        },
    ] {
        req(
            &bot,
            ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
                decision: Box::new(decision),
            }),
        )
        .unwrap();
    }

    let tokens = AuthTokenStore::new();
    let connect_person = |name: &str| {
        let identity = ParticipantIdentity {
            id: ParticipantId::new(),
            display_name: name.to_owned(),
        };
        let issued = tokens
            .issue_for_participant(AuthorizationScope::all(), identity.clone())
            .unwrap();
        let conn = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
        negotiate(&conn);
        (identity, conn)
    };

    let (_ungranted_id, ungranted) = connect_person("ungranted");
    let (observer_id, observer) = connect_person("observer");
    let (participant_id, participant) = connect_person("participant");
    let (owner_id, owner) = connect_person("owner");

    // Grant roles on session_a only (none of observer, participant, or owner has any grant on session_b).
    req(
        &operator,
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id: session_a,
            participant_id: owner_id.id,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id: session_a,
            participant_id: owner_id.id,
            role: SessionRole::Owner,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id: session_a,
            participant_id: participant_id.id,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id: session_a,
            participant_id: participant_id.id,
            role: SessionRole::Participant,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id: session_a,
            participant_id: observer_id.id,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id: session_a,
            participant_id: observer_id.id,
            role: SessionRole::Observer,
        }),
    )
    .unwrap();

    // Session-scoped token restricted to session_a (with all capabilities).
    let scoped_issued = tokens
        .issue(AuthorizationScope {
            sessions: Some([session_a].into_iter().collect()),
            ..AuthorizationScope::all()
        })
        .unwrap();
    let scoped_token =
        backend.connect_authenticated(tokens.authenticate(&scoped_issued.token).unwrap());
    negotiate(&scoped_token);

    // 1. None of ungranted / observer / participant / owner / session-scoped token may GetPolicy
    //    or SetPolicy on Workspace scope.
    for conn in [&ungranted, &observer, &participant, &owner, &scoped_token] {
        let get_err = req(
            conn,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope: ws_scope }),
        )
        .unwrap_err();
        assert_eq!(get_err.code, ErrorCode::AuthorizationDenied);

        let set_err = req(
            conn,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope: ws_scope,
                expected_version: 0,
                policy: SupervisorPolicy::default(),
            }),
        )
        .unwrap_err();
        assert_eq!(set_err.code, ErrorCode::AuthorizationDenied);
    }

    // 2. Project scope policy: SetPolicy stays Owner-only; GetPolicy succeeds for readers
    //    (Owner, Participant, and Observer on that project), while outsiders and tokens without
    //    project access are denied both GetPolicy and SetPolicy.
    let mut stored_proj_policy = SupervisorPolicy::default();
    stored_proj_policy.afk.enabled = true;
    stored_proj_policy.afk.deny_after_secs = 42;
    req(
        &owner,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: proj_a_scope,
            expected_version: 0,
            policy: stored_proj_policy.clone(),
        }),
    )
    .unwrap();

    // Owner, Participant, and Observer on project_a can all read the stored policy.
    for reader in [&owner, &participant, &observer] {
        let ServerResponse::Supervisor(SupervisorResponse::Policy {
            scope,
            version,
            stored,
            policy,
            ..
        }) = req(
            reader,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope: proj_a_scope,
            }),
        )
        .unwrap()
        else {
            panic!("expected SupervisorResponse::Policy");
        };
        assert_eq!(scope, proj_a_scope);
        assert_eq!(version, 1);
        assert!(stored);
        assert_eq!(policy, stored_proj_policy);
    }

    // Participant and Observer cannot mutate project_a policy (AuthorizationDenied).
    for non_owner in [&participant, &observer] {
        assert_eq!(
            req(
                non_owner,
                ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                    scope: proj_a_scope,
                    expected_version: 1,
                    policy: SupervisorPolicy::default(),
                }),
            )
            .unwrap_err()
            .code,
            ErrorCode::AuthorizationDenied
        );
    }

    // Outsider (no grant on project_a) is denied both GetPolicy and SetPolicy on project_a.
    assert!(
        req(
            &ungranted,
            ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                scope: proj_a_scope
            }),
        )
        .is_err()
    );
    assert!(
        req(
            &ungranted,
            ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                scope: proj_a_scope,
                expected_version: 1,
                policy: SupervisorPolicy::default(),
            }),
        )
        .is_err()
    );

    // Callers with access only to project_a (owner, participant, observer, and session_a token)
    // are denied GetPolicy and SetPolicy on unreadable project_b.
    for conn in [&owner, &participant, &observer, &scoped_token] {
        assert!(
            req(
                conn,
                ClientRequest::Supervisor(SupervisorRequest::GetPolicy {
                    scope: proj_b_scope,
                }),
            )
            .is_err()
        );
        assert!(
            req(
                conn,
                ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
                    scope: proj_b_scope,
                    expected_version: 0,
                    policy: SupervisorPolicy::default(),
                }),
            )
            .is_err()
        );
    }

    // 3. ListDecisions must filter out unreadable sessions and workspace-wide notices.
    let (ungranted_decisions, ungranted_proposals) = list_decisions(&ungranted, None, None);
    assert!(ungranted_decisions.is_empty());
    assert!(ungranted_proposals.is_empty());
    let (ungranted_ws_decisions, _) = list_decisions(&ungranted, Some(ws_scope), None);
    assert!(ungranted_ws_decisions.is_empty());
    assert!(
        req(
            &ungranted,
            ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
                scope: Some(proj_a_scope),
                since: None,
                limit: None,
            }),
        )
        .is_err()
    );

    // Observer sees ONLY session_a, never session_b or workspace-wide usage warning.
    let (observer_decisions, observer_proposals) = list_decisions(&observer, None, None);
    assert_eq!(observer_decisions.len(), 1);
    assert_eq!(observer_decisions[0].id, dec_a_id);
    assert_eq!(observer_proposals.len(), 1);
    assert_eq!(observer_proposals[0].id, prop_a_id);
    assert!(
        req(
            &observer,
            ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
                scope: Some(proj_b_scope),
                since: None,
                limit: None,
            }),
        )
        .is_err()
    );

    // Session-scoped token sees ONLY session_a, never session_b or workspace-wide notice.
    let (scoped_decisions, scoped_proposals) = list_decisions(&scoped_token, None, None);
    assert_eq!(scoped_decisions.len(), 1);
    assert_eq!(scoped_decisions[0].id, dec_a_id);
    assert_eq!(scoped_proposals.len(), 1);
    assert_eq!(scoped_proposals[0].id, prop_a_id);

    // 4. ResolveProposal requires Owner (for all proposal kinds and both accept/reject).
    for accept in [true, false] {
        assert_eq!(
            req(
                &observer,
                ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                    proposal_id: prop_a_id,
                    accept,
                }),
            )
            .unwrap_err()
            .code,
            ErrorCode::AuthorizationDenied
        );
        assert!(
            req(
                &ungranted,
                ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                    proposal_id: prop_a_id,
                    accept,
                }),
            )
            .is_err()
        );
        assert_eq!(
            req(
                &scoped_token,
                ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                    proposal_id: prop_a_id,
                    accept,
                }),
            )
            .unwrap_err()
            .code,
            ErrorCode::AuthorizationDenied
        );
    }
    // Owner of session_a cannot resolve proposal on session_b, but CAN reject proposal on session_a.
    assert!(
        req(
            &owner,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id: prop_b_id,
                accept: false,
            }),
        )
        .is_err()
    );
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &owner,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: prop_a_id,
            accept: false,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Rejected);
}

#[test]
fn project_scoped_usage_guard_fires_for_active_project_and_lists_under_project_scope() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-proj-usage");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "proj-usage");
    let project_id = ProjectId::from_uuid(*session_id.as_uuid());
    let ws_scope = SupervisorScope::Workspace(ws_id);
    let proj_scope = SupervisorScope::Project(project_id);

    // Workspace policy has a high threshold (95%), while the project overrides
    // warn_at_pct to 70%.
    let mut ws_policy = SupervisorPolicy::default();
    ws_policy.afk.enabled = false;
    ws_policy.usage_guard.enabled = true;
    ws_policy.usage_guard.warn_at_pct = 95;
    req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: ws_scope,
            expected_version: 0,
            policy: ws_policy,
        }),
    )
    .unwrap();

    let mut proj_policy = SupervisorPolicy::default();
    proj_policy.afk.enabled = false;
    proj_policy.usage_guard.enabled = true;
    proj_policy.usage_guard.warn_at_pct = 70;
    req(
        &conn,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: proj_scope,
            expected_version: 0,
            policy: proj_policy,
        }),
    )
    .unwrap();

    // Start an active run in the project.
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "check project usage".to_owned(),
            model: Some(model_id),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    let turn1 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();

    // Record provider usage at 78% — above project threshold (70%), below workspace threshold (95%).
    let provider_id = ProviderId::new("scripted-project");
    backend
        .providers
        .record_usage_limits(
            provider_id,
            UsageLimits {
                status: "allowed_warning".to_owned(),
                windows: vec![UsageLimitWindow {
                    name: "five_hour".to_owned(),
                    used_percent: Some(78),
                    resets_at: Some(2_100_000_000),
                    status: Some("allowed_warning".to_owned()),
                }],
                using_overage: false,
                reported_at: Some(2_000_000_000),
            },
        )
        .unwrap();

    let mut driver = SupervisorDriver::new(&backend);
    assert_eq!(driver.step_once(Timestamp::now()), 1);
    // Repeated step does not duplicate the warning.
    assert_eq!(driver.step_once(Timestamp::now()), 0);

    let (proj_decisions, _) = list_decisions(&conn, Some(proj_scope), None);
    assert_eq!(proj_decisions.len(), 1);
    assert_eq!(proj_decisions[0].scope, proj_scope);
    assert_eq!(proj_decisions[0].project_id, Some(project_id));
    assert!(matches!(
        proj_decisions[0].action,
        SupervisorAction::Notify {
            kind: SupervisorNoticeKind::UsageWarning,
            ..
        }
    ));

    endpoint.respond_with_text(turn1, "done");
    wait_for_run_state(&conn, run.id, |state| state == AgentRunState::Completed);
}

#[test]
fn server_side_allowlist_merge_enforces_auth_validation_versions_and_preserves_other_fields() {
    let backend = InProcessBackend::new();
    let operator = backend.connect();
    negotiate(&operator);
    let (ws_id, session_id) = create_workspace_and_session(&operator, "allowlist-merge");
    let project_id = ProjectId::from_uuid(*session_id.as_uuid());
    let ws_scope = SupervisorScope::Workspace(ws_id);
    let proj_scope = SupervisorScope::Project(project_id);

    // 1. GetPolicy returns the live classifier-derived catalog even before any policy is stored.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version,
        stored,
        catalog,
        ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope: ws_scope }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 0);
    assert!(!stored);
    assert!(
        catalog
            .builtin_read_only_tools
            .contains(&"read_file".to_owned())
    );
    assert!(
        catalog
            .builtin_read_only_commands
            .contains(&"git".to_owned())
    );
    assert!(catalog.forbidden_tools.contains(&"run_command".to_owned()));
    assert!(catalog.forbidden_commands.contains(&"bash".to_owned()));

    // 2. Starting from dormant (version 0), AllowExtraTool creates version 1 from default policy.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version,
        stored,
        policy,
        catalog: merge_catalog,
        ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: ws_scope,
            expected_version: 0,
            tool: "  custom_inspector  ".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 1);
    assert!(stored);
    assert_eq!(
        policy.afk.extra_read_only_tools,
        vec!["custom_inspector".to_owned()]
    );
    assert_eq!(merge_catalog, catalog);

    // 3. Seed non-default settings via SetPolicy, then verify server-side merge verbs do NOT
    //    clobber AFK, carry_on_message, hung_watch, usage_guard, or existing allowlist entries.
    let mut custom_policy = policy;
    custom_policy.afk.enabled = true;
    custom_policy.afk.read_only_auto_approve = false;
    custom_policy.afk.question_strategy = QuestionStrategy::Simplest;
    custom_policy.afk.deny_after_secs = 42;
    custom_policy.afk.carry_on_message = "Custom away note".to_owned();
    custom_policy.hung_watch.enabled = false;
    custom_policy.hung_watch.threshold_secs = 180;
    custom_policy.usage_guard.enabled = true;
    custom_policy.usage_guard.warn_at_pct = 75;
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetPolicy {
            scope: ws_scope,
            expected_version: 1,
            policy: custom_policy.clone(),
        }),
    )
    .unwrap();

    // Add extra command `jq` at version 2 -> version 3; all other fields stay intact.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 2,
            command: " jq ".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 3);
    assert_eq!(
        policy.afk.extra_read_only_tools,
        vec!["custom_inspector".to_owned()]
    );
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    assert!(policy.afk.enabled);
    assert!(!policy.afk.read_only_auto_approve);
    assert_eq!(policy.afk.question_strategy, QuestionStrategy::Simplest);
    assert_eq!(policy.afk.deny_after_secs, 42);
    assert_eq!(policy.afk.carry_on_message, "Custom away note");
    assert!(!policy.hung_watch.enabled);
    assert_eq!(policy.hung_watch.threshold_secs, 180);
    assert_eq!(policy.usage_guard.warn_at_pct, 75);

    // Adding a duplicate is idempotent after normalize (still succeeds and keeps 1 entry).
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 3,
            command: "jq".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 4);
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);

    // Removing an absent name is idempotent success and does not clobber existing entries.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
            scope: ws_scope,
            expected_version: 4,
            command: "never_added".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 5);
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    assert_eq!(policy.afk.carry_on_message, "Custom away note");

    // Removing an existing tool and command works without touching other fields.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
            scope: ws_scope,
            expected_version: 5,
            tool: "custom_inspector".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 6);
    assert!(policy.afk.extra_read_only_tools.is_empty());
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    assert_eq!(policy.afk.carry_on_message, "Custom away note");

    // 4. Stale expected_version fails with Conflict on merge verbs.
    for stale_request in [
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: ws_scope,
            expected_version: 2,
            tool: "other_tool".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
            scope: ws_scope,
            expected_version: 2,
            tool: "other_tool".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 2,
            command: "yq".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
            scope: ws_scope,
            expected_version: 2,
            command: "jq".to_owned(),
        }),
    ] {
        let err = req(&operator, stale_request).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
    }

    // 5. Validation errors fail cleanly without bumping version.
    for invalid_request in [
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: ws_scope,
            expected_version: 6,
            tool: "run_command".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: ws_scope,
            expected_version: 6,
            tool: "write_file".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 6,
            command: "bash".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 6,
            command: "git".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 6,
            command: "/bin/jq".to_owned(),
        }),
    ] {
        let err = req(&operator, invalid_request).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }
    let ServerResponse::Supervisor(SupervisorResponse::Policy { version, .. }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::GetPolicy { scope: ws_scope }),
    )
    .unwrap() else {
        panic!("expected Policy");
    };
    assert_eq!(version, 6);

    // 6. Authorization: supervisor bot is denied all merge requests; project scope requires Owner
    //    (Participant/Observer denied); workspace scope requires operator authority.
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    for bot_req in [
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraTool {
            scope: ws_scope,
            expected_version: 6,
            tool: "t".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraTool {
            scope: ws_scope,
            expected_version: 6,
            tool: "t".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 6,
            command: "jq".to_owned(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::RemoveExtraCommand {
            scope: ws_scope,
            expected_version: 6,
            command: "jq".to_owned(),
        }),
    ] {
        assert_eq!(
            req(&bot, bot_req).unwrap_err().code,
            ErrorCode::AuthorizationDenied
        );
    }

    let tokens = AuthTokenStore::new();
    let connect_person = |name: &str| {
        let identity = ParticipantIdentity {
            id: ParticipantId::new(),
            display_name: name.to_owned(),
        };
        let issued = tokens
            .issue_for_participant(AuthorizationScope::all(), identity.clone())
            .unwrap();
        let conn = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
        negotiate(&conn);
        (identity, conn)
    };
    let (owner_id, owner) = connect_person("merge-owner");
    let (participant_id, participant) = connect_person("merge-participant");
    for (pid, role) in [
        (owner_id.id, SessionRole::Owner),
        (participant_id.id, SessionRole::Participant),
    ] {
        req(
            &operator,
            ClientRequest::Access(AccessRequest::GrantSessionAccess {
                session_id,
                participant_id: pid,
            }),
        )
        .unwrap();
        req(
            &operator,
            ClientRequest::Access(AccessRequest::SetSessionRole {
                session_id,
                participant_id: pid,
                role,
            }),
        )
        .unwrap();
    }

    // Non-operator (even project owner) is denied workspace-scope merges.
    assert_eq!(
        req(
            &owner,
            ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
                scope: ws_scope,
                expected_version: 6,
                command: "yq".to_owned(),
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );
    // Project participant is denied project-scope merges.
    assert_eq!(
        req(
            &participant,
            ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
                scope: proj_scope,
                expected_version: 0,
                command: "jq".to_owned(),
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );
    // Project owner succeeds on project-scope merge.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &owner,
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: proj_scope,
            expected_version: 0,
            command: "jq".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 1);
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
}

#[test]
fn server_model_preference_merge_auth_validation_conflict_and_non_clobber() {
    let backend = InProcessBackend::new();
    let operator = backend.connect();
    negotiate(&operator);

    let (workspace_id, session_id) = create_workspace_and_session(&operator, "model-pref-merge");
    let project_id = ProjectId::from_uuid(*session_id.as_uuid());
    let ws_scope = SupervisorScope::Workspace(workspace_id);
    let proj_scope = SupervisorScope::Project(project_id);

    // 1. SetModelPreference on fresh scope (expected_version = 0) starts from
    //    default policy and normalizes kind + provider/model IDs.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version,
        stored,
        policy,
        ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: ws_scope,
            expected_version: 0,
            kind: " Review ".to_owned(),
            model: "anthropic/claude-sonnet-4".to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::High),
            fallbacks: vec!["openai/gpt-5".to_owned(), "openai/gpt-5".to_owned()],
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert!(stored);
    assert_eq!(version, 1);
    let review = policy.model_preferences.get("review").unwrap();
    assert_eq!(
        review.model,
        r#"loom:model:v1:["anthropic","claude-sonnet-4"]"#
    );
    assert_eq!(review.thinking, Some(loom_protocol::ThinkingLevel::High));
    assert_eq!(
        review.fallbacks,
        vec![r#"loom:model:v1:["openai","gpt-5"]"#]
    );

    // 2. Unrelated policy fields (AFK + allowlists) survive model-preference merges.
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::AllowExtraCommand {
            scope: ws_scope,
            expected_version: 1,
            command: "jq".to_owned(),
        }),
    )
    .unwrap();
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: ws_scope,
            expected_version: 2,
            kind: "cheap".to_owned(),
            model: "deepseek/deepseek-chat".to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::Off),
            fallbacks: Vec::new(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 3);
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);
    assert!(policy.model_preferences.contains_key("review"));
    assert!(policy.model_preferences.contains_key("cheap"));

    // 3. Stale expected_version returns Conflict.
    assert_eq!(
        req(
            &operator,
            ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                scope: ws_scope,
                expected_version: 2,
                kind: "plan".to_owned(),
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );

    // 4. Validation rejects invalid kind, empty model, `current`, bare model.
    for (kind, model) in [
        ("-bad", "openai/gpt-5"),
        ("plan", ""),
        ("plan", "current"),
        ("plan", "gpt-5"),
    ] {
        assert_eq!(
            req(
                &operator,
                ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                    scope: ws_scope,
                    expected_version: 3,
                    kind: kind.to_owned(),
                    model: model.to_owned(),
                    thinking: None,
                    fallbacks: Vec::new(),
                }),
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidRequest,
            "expected ({kind}, {model}) to fail validation"
        );
    }

    // 5. UnsetModelPreference is idempotent when absent and removes only the named kind.
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            scope: ws_scope,
            expected_version: 3,
            kind: "absent".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 4);
    assert_eq!(policy.model_preferences.len(), 2);

    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            scope: ws_scope,
            expected_version: 4,
            kind: "review".to_owned(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 5);
    assert!(!policy.model_preferences.contains_key("review"));
    assert!(policy.model_preferences.contains_key("cheap"));
    assert_eq!(policy.afk.extra_read_only_commands, vec!["jq".to_owned()]);

    // 6. Authorization: SupervisorBot is denied; workspace requires operator;
    //    project requires Owner role (Participant denied).
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    for bot_req in [
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: ws_scope,
            expected_version: 5,
            kind: "plan".to_owned(),
            model: "openai/gpt-5".to_owned(),
            thinking: None,
            fallbacks: Vec::new(),
        }),
        ClientRequest::Supervisor(SupervisorRequest::UnsetModelPreference {
            scope: ws_scope,
            expected_version: 5,
            kind: "cheap".to_owned(),
        }),
    ] {
        assert_eq!(
            req(&bot, bot_req).unwrap_err().code,
            ErrorCode::AuthorizationDenied
        );
    }

    let tokens = AuthTokenStore::new();
    let connect_person = |name: &str| {
        let identity = ParticipantIdentity {
            id: ParticipantId::new(),
            display_name: name.to_owned(),
        };
        let issued = tokens
            .issue_for_participant(AuthorizationScope::all(), identity.clone())
            .unwrap();
        let conn = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
        negotiate(&conn);
        (identity, conn)
    };
    let (owner_id, owner) = connect_person("model-pref-owner");
    let (participant_id, participant) = connect_person("model-pref-participant");
    for (pid, role) in [
        (owner_id.id, SessionRole::Owner),
        (participant_id.id, SessionRole::Participant),
    ] {
        req(
            &operator,
            ClientRequest::Access(AccessRequest::GrantSessionAccess {
                session_id,
                participant_id: pid,
            }),
        )
        .unwrap();
        req(
            &operator,
            ClientRequest::Access(AccessRequest::SetSessionRole {
                session_id,
                participant_id: pid,
                role,
            }),
        )
        .unwrap();
    }

    assert_eq!(
        req(
            &owner,
            ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                scope: ws_scope,
                expected_version: 5,
                kind: "plan".to_owned(),
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );
    assert_eq!(
        req(
            &participant,
            ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
                scope: proj_scope,
                expected_version: 0,
                kind: "plan".to_owned(),
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );
    let ServerResponse::Supervisor(SupervisorResponse::Policy {
        version, policy, ..
    }) = req(
        &owner,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope: proj_scope,
            expected_version: 0,
            kind: "plan".to_owned(),
            model: "openai/gpt-5".to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::Medium),
            fallbacks: Vec::new(),
        }),
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 1);
    assert_eq!(
        policy.model_preferences["plan"].model,
        r#"loom:model:v1:["openai","gpt-5"]"#
    );
}

#[test]
fn resolve_propose_model_switches_run_model_handles_no_run_and_enforces_auth() {
    use loom_model::{ModelCapabilities, ModelDescriptor, ProviderId};
    use loom_protocol::{SupervisorProposalResolutionOutcome, SupervisorProposalStatus};
    use loom_providers::{ProviderConfig, ProviderRegistry};

    let endpoint = ScriptedOpenAiEndpoint::start();
    let provider_id = ProviderId::new("scripted");
    let first_raw = ModelId::new("model-alpha");
    let second_raw = ModelId::new("model-beta");
    let first_qualified = ModelId::for_provider(&provider_id, &first_raw);
    let second_qualified = ModelId::for_provider(&provider_id, &second_raw);

    let descriptor = |id: ModelId| ModelDescriptor {
        id,
        provider: provider_id.clone(),
        display_name: "Scripted test model".to_owned(),
        context_window: Some(16_384),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: false,
        },
    };
    let mut config = ProviderConfig::openai_compatible(
        provider_id.clone(),
        "Scripted",
        &endpoint.endpoint,
        descriptor(first_raw.clone()),
        None,
    );
    config.models.push(descriptor(second_raw.clone()));
    let registry = ProviderRegistry::default();
    registry.register(config).unwrap();

    let backend = InProcessBackend::with_provider_registry(registry);
    let operator = backend.connect();
    negotiate(&operator);

    let (workspace_id, session_with_run) =
        create_workspace_and_session(&operator, "propose-model-resolve");
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(idle_session)) = req(
        &operator,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id,
            name: "idle-for-propose-model".to_owned(),
        }),
    )
    .unwrap() else {
        panic!("expected idle session");
    };
    let session_without_run = idle_session.id;

    // Start a run on `session_with_run` with `first_qualified` and complete one turn so it's idle.
    let ServerResponse::Run(RunResponse::AgentRunStarted(started)) = req(
        &operator,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: session_with_run,
            task: "Say hi".to_owned(),
            model: Some(first_qualified.clone()),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected run started");
    };
    let run_id = started.id;
    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted turn");
    endpoint.respond_with_text(turn, "Hello");
    let settled = await_settled_run(&operator, run_id);
    assert_eq!(settled.model, first_qualified);

    let scope = SupervisorScope::Workspace(workspace_id);
    let record_proposal = |target_session: AgentSessionId, key: &str, model_id: &ModelId| {
        let decision_id = derive_decision_id(scope, 1, key);
        let proposal_id = derive_proposal_id(decision_id);
        let decision = SupervisorDecisionRecord {
            id: decision_id,
            scope,
            workspace_id,
            project_id: None,
            session_id: Some(target_session),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: SupervisorAction::ProposeModel {
                session_id: target_session,
                kind: "review".to_owned(),
                model_id: model_id.as_str().to_owned(),
                thinking: None,
                reason: "Switch to model-beta for review".to_owned(),
            },
            outcome: SupervisorDecisionOutcome::Recorded,
            dedupe_key: Some(key.to_owned()),
            created_at: Timestamp::now(),
        };
        req(
            &operator,
            ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
                decision: Box::new(decision),
            }),
        )
        .unwrap();
        proposal_id
    };

    // 1. Unauthorized caller (Participant) cannot resolve ProposeModel.
    let tokens = AuthTokenStore::new();
    let participant_identity = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "proposal-participant".to_owned(),
    };
    let issued = tokens
        .issue_for_participant(AuthorizationScope::all(), participant_identity.clone())
        .unwrap();
    let participant = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
    negotiate(&participant);
    req(
        &operator,
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id: session_with_run,
            participant_id: participant_identity.id,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id: session_with_run,
            participant_id: participant_identity.id,
            role: SessionRole::Participant,
        }),
    )
    .unwrap();

    let accept_proposal_id = record_proposal(
        session_with_run,
        "propose-model:accept-run",
        &second_qualified,
    );
    assert_eq!(
        req(
            &participant,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id: accept_proposal_id,
                accept: true,
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );

    // 2. Accepting ProposeModel on a session WITH a run actually switches the run model!
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: accept_proposal_id,
            accept: true,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Accepted);
    assert!(matches!(
        proposal.resolution_outcome,
        Some(SupervisorProposalResolutionOutcome::Applied {
            run_id: Some(switched_run),
            model_id: Some(ref switched_model),
            ..
        }) if switched_run == run_id && switched_model == second_qualified.as_str()
    ));

    // Confirm the run itself now reports the switched model.
    let ServerResponse::Run(RunResponse::AgentRun(updated_run)) = req(
        &operator,
        ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
    )
    .unwrap() else {
        panic!("expected AgentRun");
    };
    assert_eq!(updated_run.model, second_qualified);

    // 3. Re-resolving an already-resolved proposal fails with Conflict.
    assert_eq!(
        req(
            &operator,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id: accept_proposal_id,
                accept: true,
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );

    // 4. Rejecting a ProposeModel proposal is journal-only and does not switch the run model.
    let reject_proposal_id = record_proposal(
        session_with_run,
        "propose-model:reject-run",
        &first_qualified,
    );
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: reject_proposal_id,
            accept: false,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Rejected);
    assert_eq!(
        proposal.resolution_outcome,
        Some(SupervisorProposalResolutionOutcome::Rejected)
    );
    let ServerResponse::Run(RunResponse::AgentRun(still_second)) = req(
        &operator,
        ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
    )
    .unwrap() else {
        panic!("expected AgentRun");
    };
    assert_eq!(still_second.model, second_qualified);

    // 5. Accepting ProposeModel on an idle session with NO run does not panic
    //    and returns structured RecordedNoActiveRun outcome (not a silent no-op).
    let no_run_proposal_id = record_proposal(
        session_without_run,
        "propose-model:no-run",
        &second_qualified,
    );
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: no_run_proposal_id,
            accept: true,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Accepted);
    assert!(matches!(
        proposal.resolution_outcome,
        Some(SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
            ref model_id,
            ref detail,
        }) if model_id == second_qualified.as_str() && detail.contains("no run yet")
    ));

    // 6. Driver emits ProposeModel once for an idle session when a default model
    //    preference is configured on workspace scope.
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope,
            expected_version: 0,
            kind: "default".to_owned(),
            model: second_qualified.as_str().to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::Medium),
            fallbacks: Vec::new(),
        }),
    )
    .unwrap();
    let mut driver = SupervisorDriver::new(&backend);
    let first_pass = driver.step_once(Timestamp::now());
    assert_eq!(
        first_pass, 1,
        "expected one ProposeModel for the idle session"
    );
    let second_pass = driver.step_once(Timestamp::now());
    assert_eq!(second_pass, 0, "idle session proposal must be deduplicated");
    let ServerResponse::Supervisor(SupervisorResponse::Decisions { proposals, .. }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ListDecisions {
            scope: Some(scope),
            since: None,
            limit: None,
        }),
    )
    .unwrap() else {
        panic!("expected Decisions");
    };
    assert!(proposals.iter().any(|p| {
        p.status == SupervisorProposalStatus::Pending
            && matches!(
                &p.action,
                SupervisorAction::ProposeModel {
                    session_id,
                    kind,
                    model_id,
                    ..
                } if *session_id == session_without_run
                    && kind == "default"
                    && model_id == second_qualified.as_str()
            )
    }));
}

#[test]
fn supervisor_bot_is_denied_set_agent_run_model_even_when_preference_stored() {
    use loom_model::{ModelCapabilities, ModelDescriptor, ProviderConfig, ProviderId};
    use loom_providers::ProviderRegistry;
    use loom_supervisor::derive_proposal_id;

    let endpoint = ScriptedOpenAiEndpoint::start();
    let provider_id = ProviderId::new("scripted");
    let first_raw = ModelId::new("model-alpha");
    let second_raw = ModelId::new("model-beta");
    let first_qualified = ModelId::for_provider(&provider_id, &first_raw);
    let second_qualified = ModelId::for_provider(&provider_id, &second_raw);

    let descriptor = |id: ModelId| ModelDescriptor {
        id,
        provider: provider_id.clone(),
        display_name: "Scripted test model".to_owned(),
        context_window: Some(16_384),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: false,
        },
    };
    let mut config = ProviderConfig::openai_compatible(
        provider_id.clone(),
        "Scripted",
        &endpoint.endpoint,
        descriptor(first_raw.clone()),
        None,
    );
    config.models.push(descriptor(second_raw.clone()));
    let registry = ProviderRegistry::default();
    registry.register(config).unwrap();

    let backend = InProcessBackend::with_provider_registry(registry);
    let operator = backend.connect();
    negotiate(&operator);
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);

    let (workspace_id, session_id) = create_workspace_and_session(&operator, "bot-auth-model");
    let scope = SupervisorScope::Workspace(workspace_id);

    // Store a model preference referencing second_qualified so we prove the
    // bot principal is still denied (fail-closed) even with a stored preference.
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope,
            expected_version: 0,
            kind: "default".to_owned(),
            model: second_qualified.as_str().to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::High),
            fallbacks: Vec::new(),
        }),
    )
    .unwrap();

    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = req(
        &operator,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "initial".to_owned(),
            model: Some(first_qualified.clone()),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    let run_id = run.id;
    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted turn");
    endpoint.respond_with_text(turn, "Hello");
    let _ = await_settled_run(&operator, run_id);

    // 1. Supervisor bot cannot switch to an arbitrary or preference-backed model.
    for target in [ModelId::new("deterministic/demo"), second_qualified.clone()] {
        let err = req(
            &bot,
            ClientRequest::Run(RunRequest::SetAgentRunModel {
                run_id,
                model: target,
                thinking: Some(loom_protocol::ThinkingLevel::High),
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::AuthorizationDenied);
    }

    // Run model remains untouched.
    let ServerResponse::Run(RunResponse::AgentRun(unchanged)) = req(
        &operator,
        ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
    )
    .unwrap() else {
        panic!("expected AgentRun");
    };
    assert_eq!(unchanged.model, first_qualified);
    assert_eq!(unchanged.thinking, None);

    // 2. Operator accepting a ProposeModel proposal (with thinking) still applies.
    let decision_id = derive_decision_id(scope, 1, "propose-model:with-thinking");
    let proposal_id = derive_proposal_id(decision_id);
    let decision = SupervisorDecisionRecord {
        id: decision_id,
        scope,
        workspace_id,
        project_id: None,
        session_id: Some(session_id),
        run_id: Some(run_id),
        tool_call_id: None,
        policy_version: 1,
        action: SupervisorAction::ProposeModel {
            session_id,
            kind: "default".to_owned(),
            model_id: second_qualified.as_str().to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::High),
            reason: "Apply default model preference with high thinking.".to_owned(),
        },
        outcome: SupervisorDecisionOutcome::Recorded,
        dedupe_key: Some("propose-model:with-thinking".to_owned()),
        created_at: Timestamp::now(),
    };
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
            decision: Box::new(decision),
        }),
    )
    .unwrap();
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: true,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Accepted);
    let ServerResponse::Run(RunResponse::AgentRun(switched)) = req(
        &operator,
        ClientRequest::Run(RunRequest::GetAgentRun { run_id }),
    )
    .unwrap() else {
        panic!("expected AgentRun");
    };
    assert_eq!(switched.model, second_qualified);
    assert_eq!(switched.thinking, Some(loom_protocol::ThinkingLevel::High));
}

#[test]
fn accept_propose_model_on_idle_session_persists_intended_model_and_consumes_on_start() {
    use loom_model::{ModelCapabilities, ModelDescriptor, ProviderConfig, ProviderId};
    use loom_protocol::SupervisorProposalResolutionOutcome;
    use loom_providers::ProviderRegistry;
    use loom_supervisor::derive_proposal_id;

    let endpoint = ScriptedOpenAiEndpoint::start();
    let provider_id = ProviderId::new("scripted");
    let first_raw = ModelId::new("model-alpha");
    let second_raw = ModelId::new("model-beta");
    let first_qualified = ModelId::for_provider(&provider_id, &first_raw);
    let second_qualified = ModelId::for_provider(&provider_id, &second_raw);

    let descriptor = |id: ModelId| ModelDescriptor {
        id,
        provider: provider_id.clone(),
        display_name: "Scripted test model".to_owned(),
        context_window: Some(16_384),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: false,
        },
    };
    let mut config = ProviderConfig::openai_compatible(
        provider_id.clone(),
        "Scripted",
        &endpoint.endpoint,
        descriptor(first_raw.clone()),
        None,
    );
    config.models.push(descriptor(second_raw.clone()));
    let registry = ProviderRegistry::default();
    registry.register(config).unwrap();

    let backend = InProcessBackend::with_provider_registry(registry);
    let operator = backend.connect();
    negotiate(&operator);

    let (workspace_id, session_consume) =
        create_workspace_and_session(&operator, "Idle consume session");
    let scope = SupervisorScope::Workspace(workspace_id);

    let create_session = |name: &str| {
        let ServerResponse::Session(SessionResponse::AgentSessionCreated(s)) = req(
            &operator,
            ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id,
                name: name.to_owned(),
            }),
        )
        .unwrap() else {
            panic!("expected AgentSessionCreated");
        };
        s.id
    };

    let record_model_proposal =
        |session_id: AgentSessionId,
         key: &str,
         model: &ModelId,
         thinking: Option<loom_protocol::ThinkingLevel>| {
            let decision_id = derive_decision_id(scope, 1, key);
            let proposal_id = derive_proposal_id(decision_id);
            let decision = SupervisorDecisionRecord {
                id: decision_id,
                scope,
                workspace_id,
                project_id: None,
                session_id: Some(session_id),
                run_id: None,
                tool_call_id: None,
                policy_version: 1,
                action: SupervisorAction::ProposeModel {
                    session_id,
                    kind: "review".to_owned(),
                    model_id: model.as_str().to_owned(),
                    thinking,
                    reason: "Propose model for next run".to_owned(),
                },
                outcome: SupervisorDecisionOutcome::Recorded,
                dedupe_key: Some(key.to_owned()),
                created_at: Timestamp::now(),
            };
            req(
                &operator,
                ClientRequest::Supervisor(SupervisorRequest::RecordDecision {
                    decision: Box::new(decision),
                }),
            )
            .unwrap();
            proposal_id
        };

    // 1. Starting without model on a fresh session (no intended_model) fails with InvalidRequest.
    for missing in [None, Some(ModelId::new("   "))] {
        let err = req(
            &operator,
            ClientRequest::Run(RunRequest::StartSessionAgentRun {
                session_id: session_consume,
                task: "needs model".to_owned(),
                model: missing,
                thinking: None,
                system_instructions: None,
                repository_instructions: None,
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    // 2. Unauthorized accept (Participant role) fails and does NOT set intended_model.
    let tokens = AuthTokenStore::new();
    let participant_identity = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "viewer-2".to_owned(),
    };
    let issued = tokens
        .issue_for_participant(AuthorizationScope::all(), participant_identity.clone())
        .unwrap();
    let participant = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
    negotiate(&participant);
    req(
        &operator,
        ClientRequest::Access(AccessRequest::GrantSessionAccess {
            session_id: session_consume,
            participant_id: participant_identity.id,
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id: session_consume,
            participant_id: participant_identity.id,
            role: SessionRole::Participant,
        }),
    )
    .unwrap();
    let proposal_id = record_model_proposal(
        session_consume,
        "idle-propose:consume",
        &second_qualified,
        Some(loom_protocol::ThinkingLevel::High),
    );
    assert_eq!(
        req(
            &participant,
            ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
                proposal_id,
                accept: true,
            }),
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );
    let ServerResponse::Session(SessionResponse::AgentSession(before_accept)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSession {
            session_id: session_consume,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(before_accept.intended_model, None);
    assert_eq!(before_accept.intended_thinking, None);

    // 3. Operator accept persists intended_model + intended_thinking and journals Accepted / RecordedNoActiveRun.
    let ServerResponse::Supervisor(SupervisorResponse::ProposalResolved { proposal }) = req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id,
            accept: true,
        }),
    )
    .unwrap() else {
        panic!("expected ProposalResolved");
    };
    assert_eq!(proposal.status, SupervisorProposalStatus::Accepted);
    assert!(matches!(
        proposal.resolution_outcome,
        Some(SupervisorProposalResolutionOutcome::RecordedNoActiveRun {
            ref model_id,
            ref detail,
        }) if model_id == second_qualified.as_str() && detail.contains("next-run model")
    ));
    let ServerResponse::Session(SessionResponse::AgentSession(after_accept)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSession {
            session_id: session_consume,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(
        after_accept.intended_model.as_deref(),
        Some(second_qualified.as_str())
    );
    assert_eq!(
        after_accept.intended_thinking,
        Some(loom_protocol::ThinkingLevel::High)
    );

    // 4. Later StartSessionAgentRun without `model` consumes intended_model + intended_thinking,
    //    sends reasoning_effort="high" to the OpenAI-compatible provider, and clears them.
    let ServerResponse::Run(RunResponse::AgentRunStarted(started)) = req(
        &operator,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: session_consume,
            task: "run with stored model".to_owned(),
            model: None,
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    assert_eq!(started.model, second_qualified);
    assert_eq!(started.thinking, Some(loom_protocol::ThinkingLevel::High));
    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted turn");
    assert_eq!(turn.request["model"], "model-beta");
    assert_eq!(turn.request["reasoning_effort"], "high");
    endpoint.respond_with_text(turn, "Done");
    let _ = await_settled_run(&operator, started.id);

    let ServerResponse::Session(SessionResponse::AgentSession(after_start)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSession {
            session_id: session_consume,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(after_start.intended_model, None);
    assert_eq!(after_start.intended_thinking, None);

    // 5. Explicit client model ALWAYS wins over stored intended_model and clears it.
    let session_override = create_session("Idle override session");
    let override_proposal = record_model_proposal(
        session_override,
        "idle-propose:override",
        &second_qualified,
        Some(loom_protocol::ThinkingLevel::High),
    );
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::ResolveProposal {
            proposal_id: override_proposal,
            accept: true,
        }),
    )
    .unwrap();
    let ServerResponse::Run(RunResponse::AgentRunStarted(explicit_run)) = req(
        &operator,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: session_override,
            task: "explicit model wins".to_owned(),
            model: Some(first_qualified.clone()),
            thinking: Some(loom_protocol::ThinkingLevel::Low),
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };
    assert_eq!(explicit_run.model, first_qualified);
    assert_eq!(
        explicit_run.thinking,
        Some(loom_protocol::ThinkingLevel::Low)
    );
    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted override turn");
    assert_eq!(turn.request["model"], "model-alpha");
    assert_eq!(turn.request["reasoning_effort"], "low");
    endpoint.respond_with_text(turn, "Explicit won");
    let _ = await_settled_run(&operator, explicit_run.id);

    let ServerResponse::Session(SessionResponse::AgentSession(after_override)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSession {
            session_id: session_override,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSession");
    };
    assert_eq!(after_override.intended_model, None);
    assert_eq!(after_override.intended_thinking, None);
}

#[test]
fn delegated_child_spawn_persists_and_starts_with_supervisor_thinking_level() {
    use loom_model::{ModelCapabilities, ModelDescriptor, ProviderConfig, ProviderId};
    use loom_providers::ProviderRegistry;

    let temp_dir = std::env::temp_dir().join(format!(
        "loom-supervisor-child-thinking-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let db_path = temp_dir.join("state.db");

    let endpoint = ScriptedOpenAiEndpoint::start();
    let provider_id = ProviderId::new("scripted");
    let first_raw = ModelId::new("model-alpha");
    let second_raw = ModelId::new("model-beta");
    let first_qualified = ModelId::for_provider(&provider_id, &first_raw);
    let second_qualified = ModelId::for_provider(&provider_id, &second_raw);

    let descriptor = |id: ModelId| ModelDescriptor {
        id,
        provider: provider_id.clone(),
        display_name: "Scripted test model".to_owned(),
        context_window: Some(16_384),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: ModelCapabilities {
            streaming: false,
            tool_calling: true,
            vision: false,
            json_mode: false,
        },
    };
    let mut config = ProviderConfig::openai_compatible(
        provider_id.clone(),
        "Scripted",
        &endpoint.endpoint,
        descriptor(first_raw.clone()),
        None,
    );
    config.models.push(descriptor(second_raw.clone()));
    let registry = ProviderRegistry::default();
    registry.register(config).unwrap();

    let backend = InProcessBackend::with_provider_registry_persistent(registry, &db_path).unwrap();
    let operator = backend.connect();
    negotiate(&operator);

    let (workspace_id, root_session) =
        create_workspace_and_session(&operator, "Child Thinking Manager");
    let scope = SupervisorScope::Workspace(workspace_id);

    // Preference WITH thinking (`high`) for `review`, and WITHOUT thinking for `plain`.
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope,
            expected_version: 0,
            kind: "review".to_owned(),
            model: second_qualified.as_str().to_owned(),
            thinking: Some(loom_protocol::ThinkingLevel::High),
            fallbacks: Vec::new(),
        }),
    )
    .unwrap();
    req(
        &operator,
        ClientRequest::Supervisor(SupervisorRequest::SetModelPreference {
            scope,
            expected_version: 1,
            kind: "plain".to_owned(),
            model: second_qualified.as_str().to_owned(),
            thinking: None,
            fallbacks: Vec::new(),
        }),
    )
    .unwrap();

    let extension = backend
        .project_agent_tools(
            root_session,
            first_qualified.clone(),
            ProjectAgentToolGrants {
                delegation: true,
                inspection: true,
                ..ProjectAgentToolGrants::default()
            },
        )
        .unwrap()
        .expect("manager project tools");
    let tools =
        ToolExecutor::new_with_workspace(operator.session_filesystem(root_session).unwrap())
            .with_extension(extension);

    // 1. Delegating a `review` child applies the supervisor preference with `thinking: High`,
    //    persists `thinking` on the delegated task, and starts the child run with `High`.
    let review_result = tools.execute(&ToolCall {
        id: ToolCallId::new(),
        name: "delegate_project_task".to_owned(),
        arguments: serde_json::json!({
            "child_name": "reviewer-high",
            "kind": "review",
            "intent": "Review the change with high reasoning."
        }),
    });
    assert!(review_result.success, "{}", review_result.output);
    let review_json: serde_json::Value = serde_json::from_str(&review_result.output).unwrap();
    let review_task_id: loom_core::TaskId =
        review_json["task_id"].as_str().unwrap().parse().unwrap();
    let review_child_session: AgentSessionId = review_json["child_session_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let persisted_review = backend
        .persistence
        .as_ref()
        .unwrap()
        .load_delegated_task(review_task_id)
        .unwrap()
        .expect("persisted review task");
    assert_eq!(persisted_review.model_id, second_qualified.as_str());
    assert_eq!(
        persisted_review.thinking,
        Some(loom_protocol::ThinkingLevel::High)
    );

    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted review child turn");
    assert_eq!(turn.request["model"], "model-beta");
    assert_eq!(turn.request["reasoning_effort"], "high");
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(review_snapshot)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSessionSnapshot {
            session_id: review_child_session,
            activity_detail: ActivityDetail::Full,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSessionSnapshot");
    };
    let review_run = review_snapshot
        .active_run
        .expect("active review child run")
        .run;
    assert_eq!(review_run.model, second_qualified);
    assert_eq!(
        review_run.thinking,
        Some(loom_protocol::ThinkingLevel::High)
    );
    endpoint.respond_with_text(turn, "Review complete");
    let _ = await_settled_run(&operator, review_run.id);

    // 2. Delegating a `plain` child (preference with `thinking: None`) persists `None`
    //    and starts the child run with `thinking: None` (no `reasoning_effort` on the wire).
    let plain_result = tools.execute(&ToolCall {
        id: ToolCallId::new(),
        name: "delegate_project_task".to_owned(),
        arguments: serde_json::json!({
            "child_name": "worker-plain",
            "kind": "plain",
            "intent": "Do a quick check without thinking."
        }),
    });
    assert!(plain_result.success, "{}", plain_result.output);
    let plain_json: serde_json::Value = serde_json::from_str(&plain_result.output).unwrap();
    let plain_task_id: loom_core::TaskId = plain_json["task_id"].as_str().unwrap().parse().unwrap();
    let plain_child_session: AgentSessionId = plain_json["child_session_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let persisted_plain = backend
        .persistence
        .as_ref()
        .unwrap()
        .load_delegated_task(plain_task_id)
        .unwrap()
        .expect("persisted plain task");
    assert_eq!(persisted_plain.model_id, second_qualified.as_str());
    assert_eq!(persisted_plain.thinking, None);

    let turn = endpoint
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("scripted plain child turn");
    assert_eq!(turn.request["model"], "model-beta");
    assert!(
        turn.request.get("reasoning_effort").is_none(),
        "task without thinking must not send reasoning_effort: {}",
        turn.request
    );
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(plain_snapshot)) = req(
        &operator,
        ClientRequest::Session(SessionRequest::GetAgentSessionSnapshot {
            session_id: plain_child_session,
            activity_detail: ActivityDetail::Full,
        }),
    )
    .unwrap() else {
        panic!("expected AgentSessionSnapshot");
    };
    let plain_run = plain_snapshot
        .active_run
        .expect("active plain child run")
        .run;
    assert_eq!(plain_run.model, second_qualified);
    assert_eq!(plain_run.thinking, None);
    endpoint.respond_with_text(turn, "Plain complete");
    let _ = await_settled_run(&operator, plain_run.id);

    drop(operator);
    backend.shutdown().unwrap();
    drop(backend);
    let _ = std::fs::remove_dir_all(&temp_dir);
}
