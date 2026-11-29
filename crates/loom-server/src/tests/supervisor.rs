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
    Author, ErrorCode, ParticipantId, PolicyDecision, Principal, RunControlAction, Timestamp,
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
            model: model_id,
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
            model: model_id,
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

    // Turn 3: ask_user question -> answered by rules-only Simplest strategy.
    endpoint.respond_with_tool(
        turn3,
        "ask_user",
        serde_json::json!({"prompt": "Which option?\n1. Complex rewrite\n2. Simple patch"}),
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

    let (ws_id, session_id, run_id, tool_call_id, expected_revision) = {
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
                model: model_id.clone(),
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
        let ServerResponse::Collaboration(CollaborationResponse::RunRevision { revision, .. }) =
            req(
                &conn,
                ClientRequest::Collaboration(CollaborationRequest::GetRunRevision {
                    run_id: run.id,
                }),
            )
            .unwrap()
        else {
            panic!("expected RunRevision");
        };

        // Driver approves once before restart.
        let mut driver = SupervisorDriver::new(&backend);
        assert_eq!(driver.step_once(Timestamp::now()), 1);

        // Complete the second turn so state persists cleanly.
        let turn2 = endpoint
            .requests
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        endpoint.respond_with_text(turn2, "Done.");
        wait_for_run_state(&conn, run.id, |state| state == AgentRunState::Completed);

        backend.shutdown().unwrap();
        (ws_id, session_id, run.id, tool_call_id, revision)
    };

    // Restart backend from disk.
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id);
    let restarted =
        InProcessBackend::with_provider_registry_persistent(providers, &db_path).unwrap();
    let conn = restarted.connect();
    negotiate(&conn);
    let scope = SupervisorScope::Workspace(ws_id);

    // Replaying the exact derived request id hits the durable idempotency cache.
    let bot = restarted.connect_supervisor_bot();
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

    // Running a fresh driver after restart takes 0 additional actions.
    let mut fresh_driver = SupervisorDriver::new(&restarted);
    assert_eq!(fresh_driver.step_once(Timestamp::now()), 0);

    // Exactly one approval in collaboration history and one approval decision in ListDecisions.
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

    restarted.shutdown().unwrap();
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
            model: model_id,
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

    // Bot reads the revision before the user acts.
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    let ServerResponse::Collaboration(CollaborationResponse::RunRevision {
        revision: stale_revision,
        ..
    }) = req(
        &bot,
        ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id: run.id }),
    )
    .unwrap()
    else {
        panic!("expected RunRevision");
    };

    // User approves first!
    let ServerResponse::Collaboration(CollaborationResponse::RunAction(user_outcome)) = req(
        &user,
        ClientRequest::Collaboration(CollaborationRequest::ControlRun {
            run_id: run.id,
            expected: stale_revision,
            action: RunControlAction::Approve { tool_call_id },
        }),
    )
    .unwrap() else {
        panic!("expected RunAction");
    };
    assert!(matches!(*user_outcome, RunActionOutcome::Accepted { .. }));

    // Bot now sends its approval against the stale revision -> receives Conflict.
    let ServerResponse::Collaboration(CollaborationResponse::RunAction(bot_outcome)) = req(
        &bot,
        ClientRequest::Collaboration(CollaborationRequest::ControlRun {
            run_id: run.id,
            expected: stale_revision,
            action: RunControlAction::Approve { tool_call_id },
        }),
    )
    .unwrap() else {
        panic!("expected RunAction");
    };
    assert!(matches!(*bot_outcome, RunActionOutcome::Conflict { .. }));

    // Finish the run; stepping the driver sends no further approvals.
    let turn2 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    endpoint.respond_with_text(turn2, "Done.");
    wait_for_run_state(&user, run.id, |state| state == AgentRunState::Completed);

    let mut driver = SupervisorDriver::new(&backend);
    assert_eq!(driver.step_once(Timestamp::now()), 0);
    let (decisions, _) = list_decisions(&user, Some(scope), None);
    assert!(
        decisions
            .iter()
            .all(|d| !matches!(d.action, SupervisorAction::Approve { .. })),
        "bot must not record an applied approval after user approved first"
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
            model: model_id,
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
