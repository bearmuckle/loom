//! In-process tests: runs.

#[allow(unused_imports)]
use super::support::*;
use super::*;

#[test]
fn a_parked_run_names_the_tool_call_it_stopped_at() {
    use crate::backend::parked_run_last_tool_call;

    let call = |name: &str| loom_model::ToolCall {
        id: loom_core::ToolCallId::new(),
        name: name.to_owned(),
        arguments: serde_json::json!({}),
    };
    let failed = call("run_command");
    let approval = call("apply_patch");
    let execution = call("read_file");
    assert_eq!(parked_run_last_tool_call(None, None, None), None);
    assert_eq!(
        parked_run_last_tool_call(Some(&failed), Some(&approval), Some(&execution)),
        Some("run_command"),
        "the failed step is the step the run stopped at"
    );
    assert_eq!(
        parked_run_last_tool_call(None, Some(&approval), Some(&execution)),
        Some("apply_patch")
    );
    assert_eq!(
        parked_run_last_tool_call(None, None, Some(&execution)),
        Some("read_file")
    );
}

#[test]
fn resumable_runs_without_pending_tool_intent_are_deferred_on_restore() {
    for state in [
        AgentRunState::Planning,
        AgentRunState::Executing,
        AgentRunState::Evaluating,
        AgentRunState::AwaitingApproval,
        AgentRunState::NeedsInput,
        AgentRunState::Paused,
    ] {
        assert!(run_can_be_deferred_during_restore(
            state,
            Some(false),
            Some(false)
        ));
        assert!(!run_can_be_deferred_during_restore(
            state,
            Some(true),
            Some(false)
        ));
        assert!(!run_can_be_deferred_during_restore(
            state,
            None,
            Some(false)
        ));
    }
    for state in [
        AgentRunState::Completed,
        AgentRunState::Failed,
        AgentRunState::Cancelled,
    ] {
        assert!(!run_can_be_deferred_during_restore(
            state,
            Some(false),
            Some(false)
        ));
    }
}

#[test]
fn runs_deterministic_agent_through_approvals() {
    let root = git_repository();
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "M1 workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "M1 run".to_owned(),
        },
    )));
    let session_id = match session.result.unwrap() {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        },
    )));
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: root.display().to_string(),
            path: "repo".to_owned(),
            revision: None,
            reuse_local: false,
        },
    )));
    assert!(
        matches!(
            attached.result,
            Ok(ServerResponse::Repository(
                RepositoryResponse::SessionRepositoryAttached(_)
            ))
        ),
        "{:?}",
        attached.result
    );
    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id,
            task: "create a demo file".to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: Some("Be concise.".to_owned()),
            repository_instructions: Some("Keep changes focused.".to_owned()),
        },
    )));
    let run_id = match started.result.unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };

    let mut after = None;
    loop {
        let response = connection.request(RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: Some(session_id),
                workspace_id: None,
                after_sequence: after,
                stream_epoch: None,
            },
        )));
        let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
            response.result.unwrap()
        else {
            panic!("unexpected response");
        };
        let mut completed = false;
        for event in &events {
            after = Some(event.sequence);
            if let ServerEvent::Agent {
                event:
                    AgentEvent::ToolApprovalRequired {
                        run_id: event_run,
                        attempt_id,
                        control_revision,
                        call,
                        ..
                    },
            } = &event.event
            {
                assert_eq!(*event_run, run_id);
                let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
                    RunRequest::ApproveAgentAction {
                        run_id,
                        attempt_id: *attempt_id,
                        expected_control_revision: *control_revision,
                        tool_call_id: call.id,
                    },
                )));
                assert!(response.result.is_ok());
            }
            if matches!(
                &event.event,
                ServerEvent::Agent {
                    event: AgentEvent::RunCompleted { .. }
                }
            ) {
                completed = true;
            }
        }
        if completed {
            break;
        }
    }
    let final_run = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = final_run.result.unwrap() else {
        panic!("unexpected response");
    };
    assert_eq!(snapshot.state, AgentRunState::Completed);
    let page = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: None,
            limit: 2,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessagePage { messages, .. }) =
        page.result.unwrap()
    else {
        panic!("unexpected run message page response");
    };
    let oldest_ordinal = messages.last().unwrap().ordinal;
    let previous_page = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: Some(oldest_ordinal),
            limit: 1,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessagePage {
        messages: previous_messages,
        ..
    }) = previous_page.result.unwrap()
    else {
        panic!("unexpected previous run message page response");
    };
    assert!(
        previous_messages
            .iter()
            .all(|message| message.ordinal < oldest_ordinal)
    );
    let header = messages
        .iter()
        .find(|message| message.content_bytes > 0)
        .unwrap();
    let length = header.content_bytes.min(32) as u32;
    let content = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal: header.ordinal,
            byte_offset: 0,
            length,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessageContentRange { content, .. }) =
        content.result.unwrap()
    else {
        panic!("unexpected run message content response");
    };
    assert_eq!(content.len(), length as usize);
    let beyond_content = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal: header.ordinal,
            byte_offset: u64::MAX,
            length: 8,
        },
    )));
    assert!(matches!(
        beyond_content.result,
        Ok(ServerResponse::Run(RunResponse::AgentRunMessageContentRange{ content, .. })) if content.is_empty()
    ));
    let missing_message = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal: oldest_ordinal + 1000,
            byte_offset: 0,
            length: 8,
        },
    )));
    assert_eq!(
        missing_message.result.unwrap_err().code,
        ErrorCode::NotFound
    );
    let empty_page = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: Some(0),
            limit: 1,
        },
    )));
    assert!(matches!(
        empty_page.result,
        Ok(ServerResponse::Run(RunResponse::AgentRunMessagePage{ messages, .. })) if messages.is_empty()
    ));
    let history = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
        history.result.unwrap()
    else {
        panic!("unexpected history response");
    };
    assert!(events.iter().any(|event| {
        matches!(
            &event.event,
            ServerEvent::Agent {
                event: AgentEvent::ActivityRecorded { activity, .. }
            } if activity.run_id == run_id && activity.completed_at.is_some()
        )
    }));
    assert!(
        backend
            .session_root_base
            .join(workspace.id.to_string())
            .join(session_id.to_string())
            .join("fs/loom-m1-demo.txt")
            .is_file()
    );
    fs::remove_dir_all(&backend.session_root_base).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn policy_decisions_are_visible_and_can_stop_agent_writes() {
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate_m2(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Policy workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "M2 policy".to_owned(),
        },
    )));
    let session_id = match session.result.unwrap() {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let default_settings = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(default_settings)) =
        default_settings.result.unwrap()
    else {
        panic!("unexpected session snapshot response");
    };
    assert!(default_settings.auto_approve_actions);
    assert_eq!(
        default_settings.approval_policy,
        loom_core::ApprovalPolicy::auto_approve()
    );
    let other_session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Other session".to_owned(),
        },
    )));
    let other_session_id = match other_session.result.unwrap() {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let policy = loom_core::ApprovalPolicy {
        write: PolicyDecision::Deny,
        ..Default::default()
    };
    let policy_response = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy,
            auto_approve_actions: Some(false),
        },
    )));
    assert!(matches!(
        policy_response.result,
        Ok(ServerResponse::Session(SessionResponse::ApprovalPolicy(_)))
    ));
    let other_settings = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: other_session_id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(other_settings)) =
        other_settings.result.unwrap()
    else {
        panic!("unexpected session snapshot response");
    };
    assert!(other_settings.auto_approve_actions);
    assert_eq!(
        other_settings.approval_policy,
        loom_core::ApprovalPolicy::auto_approve()
    );
    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id,
            task: "attempt a write".to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let run_id = match started.result.unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    await_settled_run(&connection, run_id);
    let events = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
        events.result.unwrap()
    else {
        panic!("unexpected session event response");
    };
    assert!(events.iter().any(|event| {
        matches!(
            &event.event,
            ServerEvent::Agent {
                event: loom_agent::AgentEvent::ToolPolicyEvaluated {
                    run_id: event_run,
                    evaluation,
                    ..
                }
            } if *event_run == run_id
                && evaluation.decision == PolicyDecision::Deny
                && evaluation.reason.contains(&run_id.to_string())
                && evaluation.reason.contains("start a new run")
        )
    }));
    let run = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = run.result.unwrap() else {
        panic!("unexpected run response");
    };
    assert_eq!(snapshot.state, AgentRunState::AwaitingApproval);
    fs::remove_dir_all(&backend.session_root_base).unwrap();
}

/// A run keeps the approval policy it pinned when it started: a session policy
/// change made while it executes is stored for the next run, the response says
/// so, and the run still reports the policy it evaluates against.
#[test]
fn a_running_run_keeps_the_policy_it_pinned_when_the_session_policy_changes() {
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Pinned policy workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Pinned policy".to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        session.result.unwrap()
    else {
        panic!("unexpected session response");
    };

    // A policy whose write dimension requires approval leaves the run waiting
    // for approval instead of completing, so it stays running while the session
    // policy changes.
    let pinned = ApprovalPolicy::default();
    let configured = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id: session.id,
            policy: pinned.clone(),
            auto_approve_actions: Some(false),
        },
    )));
    assert!(matches!(
        configured.result,
        Ok(ServerResponse::Session(SessionResponse::ApprovalPolicy(_)))
    ));

    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id: session.id,
            task: "create a demo file".to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunStarted(started)) = started.result.unwrap() else {
        panic!("unexpected run response");
    };
    let run_id = started.id;
    assert_eq!(
        started.approval_policy,
        Some(pinned.clone()),
        "a started run reports the policy it pinned"
    );
    let settled = await_settled_run(&connection, run_id);
    assert_eq!(settled.state, AgentRunState::AwaitingApproval);
    assert_eq!(settled.approval_policy, Some(pinned.clone()));

    let changed = ApprovalPolicy::auto_approve();
    let changed_response = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id: session.id,
            policy: changed.clone(),
            auto_approve_actions: Some(true),
        },
    )));
    let Ok(ServerResponse::Session(SessionResponse::ApprovalPolicy(update))) =
        changed_response.result
    else {
        panic!("unexpected policy response");
    };
    assert_eq!(update.policy, changed);
    assert_eq!(
        update.applies_from,
        loom_protocol::ApprovalPolicyApplyScope::NextRun,
        "the response says a running run is unaffected"
    );

    // The running run still reports the pinned policy while the session reports
    // the stored one, so a client sees the difference instead of inferring it
    // from a refusal.
    let run = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(run)) = run.result.unwrap() else {
        panic!("unexpected run response");
    };
    assert_eq!(run.state, AgentRunState::AwaitingApproval);
    assert_eq!(run.approval_policy, Some(pinned.clone()));
    assert_ne!(run.approval_policy, Some(changed.clone()));

    let projection = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunSnapshot(projection)) = projection.result.unwrap()
    else {
        panic!("unexpected run snapshot response");
    };
    assert_eq!(projection.run.approval_policy, Some(pinned.clone()));

    let session_snapshot = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: session.id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(session_snapshot)) =
        session_snapshot.result.unwrap()
    else {
        panic!("unexpected session snapshot response");
    };
    assert_eq!(session_snapshot.approval_policy, changed);
    assert_eq!(
        session_snapshot
            .active_run
            .and_then(|active| active.run.approval_policy),
        Some(pinned),
        "the session snapshot separates the stored policy from the run's pinned one"
    );
    fs::remove_dir_all(&backend.session_root_base).unwrap();
}

#[test]
fn completed_runs_keep_indexed_summaries_without_restoring_runtime_objects() {
    let model = ModelId::for_provider(
        &loom_model::ProviderId::new("deterministic"),
        &ModelId::new("deterministic/demo"),
    );
    let persistence =
        std::env::temp_dir().join(format!("loom-server-state-{}.db", WorkspaceId::new()));
    let (run_id, session_root_base) = {
        let backend = InProcessBackend::new_persistent(&persistence).unwrap();
        let session_root_base = backend.session_root_base.clone();
        let connection = backend.connect();
        negotiate_m3(&connection);
        let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Run summary workspace".to_owned(),
            },
        )));
        let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
            workspace.result.unwrap()
        else {
            panic!("unexpected workspace response");
        };
        let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Completed history".to_owned(),
            },
        )));
        let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
            session.result.unwrap()
        else {
            panic!("unexpected session response");
        };
        let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id: session.id,
                task: "answer briefly".to_owned(),
                model: model.clone(),
                system_instructions: None,
                repository_instructions: None,
            },
        )));
        let run_id = match started.result.unwrap() {
            ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
            response => panic!("unexpected response: {response:?}"),
        };
        let settled = await_settled_run(&connection, run_id);
        assert_eq!(settled.state, AgentRunState::Completed);
        backend.flush().unwrap();
        backend.shutdown().unwrap();
        (run_id, session_root_base)
    };

    let backend = InProcessBackend::new_persistent(&persistence).unwrap();
    assert!(backend.runs().unwrap().is_empty());
    assert!(backend.persisted_runs().unwrap().is_empty());
    let connection = backend.connect();
    negotiate_m3(&connection);
    let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    assert!(matches!(
        response.result,
        Ok(ServerResponse::Run(RunResponse::AgentRun(snapshot)))
            if snapshot.state == AgentRunState::Completed
                && snapshot.model == model
                && snapshot.approval_policy == Some(loom_core::ApprovalPolicy::auto_approve())
    ));
    let projection = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
        },
    )));
    assert!(matches!(
        projection.result,
        Ok(ServerResponse::Run(RunResponse::AgentRunSnapshot(snapshot)))
            if snapshot.run.state == AgentRunState::Completed
                && !snapshot.messages.is_empty()
                && snapshot.run.approval_policy == Some(loom_core::ApprovalPolicy::auto_approve())
    ));
    assert!(backend.runs().unwrap().is_empty());
    fs::remove_dir_all(session_root_base).unwrap();
    let _ = fs::remove_file(persistence);
}

#[test]
fn user_direction_queues_while_the_run_is_executing() {
    let temp = std::env::temp_dir().join(format!(
        "loom-active-direction-e2e-{}",
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&temp).unwrap();
    let persistence_path = temp.join("state.sqlite");
    let mut model = ScriptedOpenAiEndpoint::start();
    let model_endpoint = model.endpoint.clone();
    let model_id = ModelId::new("fixture/active-direction");
    let backend = InProcessBackend::with_provider_registry_persistent(
        scripted_project_provider_registry(&model_endpoint, model_id.clone()),
        &persistence_path,
    )
    .unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Active direction e2e".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    let root = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Manager".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    };
    let root_run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id: root,
                task: "Summarize the repository layout.".to_owned(),
                model: model_id.clone(),
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };

    // The first model request is in flight, so the run is executing. A queued
    // direction must not error.
    let active_turn = model.next_for_manager();
    let snapshot = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun {
                run_id: root_run_id,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRun(snapshot)) => snapshot,
        response => panic!("unexpected active run response: {response:?}"),
    };
    assert!(matches!(
        snapshot.state,
        AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating
    ));
    connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::SendAgentMessage {
                run_id: root_run_id,
                attempt_id: snapshot.attempt_id,
                expected_control_revision: snapshot.control_revision,
                message: "Focus on the crates directory.".to_owned(),
            },
        )))
        .result
        .unwrap();

    // This step runs a read tool, then the worker delivers the queued direction
    // before issuing the next model request.
    model.respond_with_tool(active_turn, "list_files", serde_json::json!({}));
    let redirected = model.next_for_manager();
    let messages = redirected.request["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("Focus on the crates directory"))
        }),
        "the queued direction should be delivered on the next model turn"
    );
    model.respond_with_text(redirected, "Repository layout summarized.");

    assert_eq!(
        await_settled_run(&connection, root_run_id).state,
        AgentRunState::Completed
    );

    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    drop(model);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn a_withdrawn_direction_is_never_delivered_to_the_agent() {
    let temp = std::env::temp_dir().join(format!(
        "loom-withdrawn-direction-e2e-{}",
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&temp).unwrap();
    let persistence_path = temp.join("state.sqlite");
    let mut model = ScriptedOpenAiEndpoint::start();
    let model_endpoint = model.endpoint.clone();
    let model_id = ModelId::new("fixture/withdrawn-direction");
    let backend = InProcessBackend::with_provider_registry_persistent(
        scripted_project_provider_registry(&model_endpoint, model_id.clone()),
        &persistence_path,
    )
    .unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Active direction e2e".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    let root = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Manager".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    };
    let root_run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id: root,
                task: "Summarize the repository layout.".to_owned(),
                model: model_id.clone(),
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };

    // The first model request is in flight, so the run is executing. A queued
    // direction must not error.
    let active_turn = model.next_for_manager();
    let snapshot = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun {
                run_id: root_run_id,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRun(snapshot)) => snapshot,
        response => panic!("unexpected active run response: {response:?}"),
    };
    assert!(matches!(
        snapshot.state,
        AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating
    ));
    connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::SendAgentMessage {
                run_id: root_run_id,
                attempt_id: snapshot.attempt_id,
                expected_control_revision: snapshot.control_revision,
                message: "Focus on the crates directory.".to_owned(),
            },
        )))
        .result
        .unwrap();
    // The person changes their mind before the agent reaches its next step.
    let discarded = connection
        .request(RequestEnvelope::new(ClientRequest::Collaboration(
            loom_protocol::CollaborationRequest::DiscardQueuedDirections {
                run_id: root_run_id,
            },
        )))
        .result
        .unwrap();
    assert!(matches!(
        discarded,
        ServerResponse::Collaboration(
            loom_protocol::CollaborationResponse::QueuedDirectionsDiscarded { count: 1, .. }
        )
    ));

    // This step runs a read tool; the worker would deliver the queued direction
    // before the next model request, but it was withdrawn.
    model.respond_with_tool(active_turn, "list_files", serde_json::json!({}));
    let redirected = model.next_for_manager();
    let messages = redirected.request["messages"].as_array().unwrap();
    assert!(
        !messages.iter().any(|message| {
            message["content"]
                .as_str()
                .is_some_and(|content| content.contains("Focus on the crates directory"))
        }),
        "a withdrawn direction must not reach the agent"
    );
    model.respond_with_text(redirected, "Repository layout summarized.");

    assert_eq!(
        await_settled_run(&connection, root_run_id).state,
        AgentRunState::Completed
    );

    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    drop(model);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn queued_direction_continues_a_run_after_a_text_turn_completes() {
    let temp = std::env::temp_dir().join(format!(
        "loom-queued-after-text-turn-{}",
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&temp).unwrap();
    let persistence_path = temp.join("state.sqlite");
    let mut model = ScriptedOpenAiEndpoint::start();
    let model_endpoint = model.endpoint.clone();
    let model_id = ModelId::new("fixture/queued-after-text");
    let backend = InProcessBackend::with_provider_registry_persistent(
        scripted_project_provider_registry(&model_endpoint, model_id.clone()),
        &persistence_path,
    )
    .unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Queued after text turn".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    let session_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Queued follow-up".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    };
    let run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id,
                task: "Explain the workspace layout.".to_owned(),
                model: model_id,
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };

    // Hold Turn 1 in flight, queue a direction, then finish Turn 1 with plain
    // text (no tool call) so the run enters `Completed` before checking the queue.
    let turn_1 = model.next_for_manager();
    let snapshot = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun { run_id },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRun(snapshot)) => snapshot,
        response => panic!("unexpected active run response: {response:?}"),
    };
    connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::SendAgentMessage {
                run_id,
                attempt_id: snapshot.attempt_id,
                expected_control_revision: snapshot.control_revision,
                message: "Also check the README.".to_owned(),
            },
        )))
        .result
        .unwrap();

    model.respond_with_text(turn_1, "Turn 1 complete.");

    // Turn 2 must start automatically with the queued direction instead of
    // leaving it stranded in SQLite.
    let turn_2 = model.next_for_manager();
    let messages = turn_2.request["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| {
            message["role"].as_str() == Some("user")
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("Also check the README."))
        }),
        "queued direction must trigger Turn 2 after a plain-text Turn 1 completion"
    );
    model.respond_with_text(turn_2, "README checked.");

    let settled = await_settled_run(&connection, run_id);
    assert_eq!(settled.state, AgentRunState::Completed);
    let messages = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRunTranscriptPage {
                run_id,
                before_ordinal: None,
                limit: 32,
                activity_detail: ActivityDetail::Full,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunTranscriptPage { messages, .. }) => messages,
        response => panic!("unexpected transcript response: {response:?}"),
    };
    assert!(
        messages
            .iter()
            .any(|message| message.message.content.contains("README checked.")),
        "Turn 2 assistant reply should be persisted in the transcript"
    );

    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    drop(model);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn interrupting_a_finishing_run_discards_queued_directions_before_delivery() {
    let temp = std::env::temp_dir().join(format!(
        "loom-interrupt-discards-queued-{}",
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&temp).unwrap();
    let persistence_path = temp.join("state.sqlite");
    let mut model = ScriptedOpenAiEndpoint::start();
    let model_endpoint = model.endpoint.clone();
    let model_id = ModelId::new("fixture/interrupt-discards-queued");
    let backend = InProcessBackend::with_provider_registry_persistent(
        scripted_project_provider_registry(&model_endpoint, model_id.clone()),
        &persistence_path,
    )
    .unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Interrupt discards queued".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    let session_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Interrupt race".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session.id,
        response => panic!("unexpected session response: {response:?}"),
    };
    let run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id,
                task: "First task.".to_owned(),
                model: model_id,
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };

    let turn_1 = model.next_for_manager();
    let snapshot = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun { run_id },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRun(snapshot)) => snapshot,
        response => panic!("unexpected active run response: {response:?}"),
    };
    connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::SendAgentMessage {
                run_id,
                attempt_id: snapshot.attempt_id,
                expected_control_revision: snapshot.control_revision,
                message: "Queued during turn 1.".to_owned(),
            },
        )))
        .result
        .unwrap();

    // Start `Interrupt` from another connection while Turn 1 is held, then
    // let Turn 1 complete naturally right after the interrupt request begins.
    let stop_connection = backend.connect();
    negotiate(&stop_connection);
    let stop_thread = std::thread::spawn(move || {
        stop_connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                RunRequest::InterruptAgentRun { run_id },
            )))
            .result
    });
    // Give `stop_run` time to set `discard_directions_through` and raise the
    // interrupt flag before releasing the in-flight HTTP response.
    std::thread::sleep(Duration::from_millis(50));
    model.respond_with_text(turn_1, "Turn 1 finished naturally.");

    let stop_result = stop_thread.join().unwrap().unwrap();
    assert!(matches!(
        stop_result,
        ServerResponse::Run(RunResponse::AgentRun(_))
    ));

    // The queued direction must have been discarded rather than triggering
    // Turn 2 behind `Interrupt and send now`.
    let settled = await_settled_run(&connection, run_id);
    assert!(
        matches!(
            settled.state,
            AgentRunState::Cancelled | AgentRunState::Completed
        ),
        "expected settled interrupted run, got {:?}",
        settled.state
    );
    let messages = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRunTranscriptPage {
                run_id,
                before_ordinal: None,
                limit: 32,
                activity_detail: ActivityDetail::Full,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunTranscriptPage { messages, .. }) => messages,
        response => panic!("unexpected transcript response: {response:?}"),
    };
    assert!(
        !messages
            .iter()
            .any(|message| message.message.content.contains("Queued during turn 1.")),
        "interrupting a finishing run must discard queued directions before delivery"
    );

    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    drop(model);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn a_running_model_call_can_be_interrupted_without_blocking_the_request() {
    let (endpoint, started) = slow_model_endpoint();
    let backend =
        InProcessBackend::with_openai_compatible(endpoint, "key", ModelId::new("slow/model"));
    let connection = backend.connect();
    negotiate_m3(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Interruptible workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "interruptible run".to_owned(),
        },
    )));
    let session_id = match session.result.unwrap() {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let started_run = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id,
            task: "stream for a long time".to_owned(),
            model: ModelId::new("slow/model"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let run_id = match started_run.result.unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("model stream started");

    // A second connection controls the run while the first one's model call
    // is still open.
    let observer = backend.connect();
    negotiate_m3(&observer);
    // The delta is journaled while the completion is still open, so a second
    // client sees it before the run ends. A read merges adjacent deltas, so the
    // text an answer carries may run past the first one.
    let mut streamed = false;
    for _ in 0..1_000 {
        let events = observer.request(RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: Some(session_id),
                workspace_id: None,
                after_sequence: None,
                stream_epoch: None,
            },
        )));
        let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
            events.result.unwrap()
        else {
            panic!("unexpected events response");
        };
        if events.iter().any(|event| {
            matches!(
                &event.event,
                ServerEvent::Agent {
                    event: AgentEvent::AssistantMessageDelta { text, .. }
                } if text.contains("thinking")
            )
        }) {
            streamed = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        streamed,
        "an assistant delta was not journaled mid-completion"
    );

    let before = Instant::now();
    let interrupted = observer.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::InterruptAgentRun { run_id },
    )));
    let elapsed = before.elapsed();
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = interrupted.result.unwrap() else {
        panic!("unexpected interrupt response");
    };
    assert_eq!(snapshot.state, AgentRunState::Cancelled);
    assert!(
        elapsed < Duration::from_secs(5),
        "interrupt waited {elapsed:?} for the model call"
    );
    fs::remove_dir_all(&backend.session_root_base).unwrap();
}

#[test]
fn a_running_model_call_can_be_paused_and_resumed() {
    let (endpoint, started) = slow_model_endpoint();
    let backend =
        InProcessBackend::with_openai_compatible(endpoint, "key", ModelId::new("slow/model"));
    let connection = backend.connect();
    negotiate_m3(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Pausable workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "pausable run".to_owned(),
        },
    )));
    let session_id = match session.result.unwrap() {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let started_run = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id,
            task: "stream for a long time".to_owned(),
            model: ModelId::new("slow/model"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let run_id = match started_run.result.unwrap() {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("model stream started");
    let before = Instant::now();
    let paused = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::PauseAgentRun { run_id },
    )));
    let elapsed = before.elapsed();
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = paused.result.unwrap() else {
        panic!("unexpected pause response");
    };
    assert_eq!(snapshot.state, AgentRunState::Paused);
    assert!(
        elapsed < Duration::from_secs(5),
        "pause waited {elapsed:?} for the model call"
    );
    let current = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = current.result.unwrap() else {
        panic!("unexpected run response");
    };
    assert_eq!(snapshot.state, AgentRunState::Paused);
    fs::remove_dir_all(&backend.session_root_base).unwrap();
}

#[test]
fn retryable_mutation_idempotency_survives_backend_restart() {
    let path =
        std::env::temp_dir().join(format!("loom-server-idempotency-{}.db", WorkspaceId::new()));
    let request_id = loom_core::RequestId::new();
    let (workspace_id, first) = {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let connection = backend.connect();
        negotiate(&connection);
        let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Idempotency workspace".to_owned(),
            },
        )));
        let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
            created.result.unwrap()
        else {
            panic!("unexpected workspace response");
        };
        let request = RequestEnvelope::with_request_id(
            request_id,
            ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "durable idempotency".to_owned(),
            }),
        );
        let response = connection.request(request);
        backend.shutdown().unwrap();
        (workspace.id, response)
    };
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let request = RequestEnvelope::with_request_id(
        request_id,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id,
            name: "durable idempotency".to_owned(),
        }),
    );
    let second = connection.request(request);
    assert_eq!(first.result, second.result);
    assert!(!first.replayed && second.replayed);
    assert!(matches!(
        first.result,
        Ok(ServerResponse::Session(
            SessionResponse::AgentSessionCreated(_)
        ))
    ));
    let expired_request_id = request_id_with_issued_at(
        current_unix_millis()
            .saturating_sub(IDEMPOTENCY_RETENTION.as_millis() as u64)
            .saturating_sub(1),
    );
    let expired = connection.request(RequestEnvelope::with_request_id(
        expired_request_id,
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: "must not be replayed".to_owned(),
        }),
    ));
    assert_eq!(
        expired.result.unwrap_err().code,
        ErrorCode::DeadlineExceeded
    );
    let workspaces = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::ListWorkspaces,
    )));
    assert!(matches!(
        workspaces.result,
        Ok(ServerResponse::Workspace(WorkspaceResponse::Workspaces{ workspaces })) if workspaces.len() == 1
    ));
    fs::remove_file(path).unwrap();
}

#[test]
fn retryable_mutation_save_failure_does_not_cache_success() {
    let path = std::env::temp_dir().join(format!(
        "loom-server-idempotency-failure-{}.db",
        WorkspaceId::new()
    ));
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let request_id = loom_core::RequestId::new();
    let request = ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
        name: "failure boundary".to_owned(),
    });
    backend.fail_next_state_save.store(true, Ordering::SeqCst);
    let failed = connection.request(RequestEnvelope::with_request_id(
        request_id,
        request.clone(),
    ));
    assert_eq!(failed.result.unwrap_err().code, ErrorCode::Internal);
    assert!(
        backend
            .idempotency_store
            .cached_response(request_id, &request)
            .unwrap()
            .is_none()
    );

    // Handler state can already have changed when a save fails. Fail-stop
    // prevents a retry from dispatching against that partially mutated
    // in-memory state; reopening restores the last committed disk state.
    let retried = connection.request(RequestEnvelope::with_request_id(request_id, request));
    assert_eq!(retried.result.unwrap_err().code, ErrorCode::Persistence);
    let listed = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::ListWorkspaces,
    )));
    assert_eq!(listed.result.unwrap_err().code, ErrorCode::Persistence);
    backend.shutdown().unwrap();
    drop(connection);
    drop(backend);
    let reopened = InProcessBackend::new_persistent(&path).unwrap();
    let connection = reopened.connect();
    negotiate(&connection);
    let listed = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::ListWorkspaces,
    )));
    assert!(
        matches!(listed.result, Ok(ServerResponse::Workspace(WorkspaceResponse::Workspaces{ workspaces })) if workspaces.is_empty())
    );
    drop(connection);
    drop(reopened);
    fs::remove_file(path).unwrap();
}

#[test]
fn transcript_page_content_is_bounded_and_marks_truncation() {
    let large = vec![b'x'; MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES as usize + 1];
    let (content, truncated) = bounded_transcript_content(
        &large[..MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES as usize],
        MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES as u64 + 1,
    );
    assert!(truncated);
    assert!(content.starts_with(&"x".repeat(MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES as usize)));
    assert!(content.ends_with("\n...[message truncated]"));

    let (content, truncated) = bounded_transcript_content(b"short", 5);
    assert!(!truncated);
    assert_eq!(content, "short");
    assert_eq!(bounded_transcript_content(&[], 0), (String::new(), false));
}

/// A read at a reduced `activity_detail` keeps the run's records and empties the
/// tool content the level does not render, while `full` returns everything.
#[test]
fn reduced_activity_detail_empties_tool_content_without_dropping_records() {
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate_m5(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Activity detail workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Activity detail".to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        session.result.unwrap()
    else {
        panic!("unexpected session response");
    };
    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id: session.id,
            task: "create a demo file".to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunStarted(started)) = started.result.unwrap() else {
        panic!("unexpected run response");
    };
    let run_id = started.id;
    assert_eq!(
        await_settled_run(&connection, run_id).state,
        AgentRunState::Completed
    );

    let transcript = |activity_detail| {
        let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRunTranscriptPage {
                run_id,
                before_ordinal: None,
                limit: MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE,
                activity_detail,
            },
        )));
        let Ok(ServerResponse::Run(RunResponse::AgentRunTranscriptPage { messages, .. })) =
            response.result
        else {
            panic!("unexpected transcript page response");
        };
        messages
    };
    let tool_call_keys = |messages: &[loom_protocol::AgentRunTranscriptMessage]| {
        messages
            .iter()
            .flat_map(|message| message.message.tool_calls.iter())
            .map(|call| (call.id, call.name.clone()))
            .collect::<Vec<_>>()
    };

    let full = transcript(ActivityDetail::Full);
    let replies = transcript(ActivityDetail::Replies);
    // The reduced read keeps every record at its ordinal, so a cursor or an
    // ordinal a client already holds still names the same message.
    assert_eq!(full.len(), replies.len());
    assert!(
        full.iter()
            .zip(&replies)
            .all(|(full, replies)| full.ordinal == replies.ordinal
                && full.timeline_ordinal == replies.timeline_ordinal)
    );
    assert_eq!(tool_call_keys(&full), tool_call_keys(&replies));
    assert!(
        full.iter().any(
            |message| message.message.role == loom_model::MessageRole::Tool
                && !message.message.content.is_empty()
        ),
        "the full read carries the tool result"
    );
    assert!(
        replies
            .iter()
            .filter(|message| message.message.role == loom_model::MessageRole::Tool)
            .all(|message| message.message.content.is_empty())
    );
    assert!(
        full.iter()
            .flat_map(|message| message.message.tool_calls.iter())
            .any(|call| call.arguments != serde_json::Value::Null)
    );
    assert!(
        replies
            .iter()
            .flat_map(|message| message.message.tool_calls.iter())
            .all(|call| call.arguments == serde_json::Value::Null)
    );

    let session_snapshot = |activity_detail| {
        let response = connection.request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSessionSnapshot {
                session_id: session.id,
                activity_detail,
            },
        )));
        let Ok(ServerResponse::Session(SessionResponse::AgentSessionSnapshot(snapshot))) =
            response.result
        else {
            panic!("unexpected session snapshot response");
        };
        snapshot.active_run.expect("the session carries its run")
    };
    let full = session_snapshot(ActivityDetail::Full);
    let replies = session_snapshot(ActivityDetail::Replies);
    assert_eq!(full.messages.len(), replies.messages.len());
    assert_eq!(full.activities.len(), replies.activities.len());
    assert_eq!(
        full.message_timeline_ordinals,
        replies.message_timeline_ordinals
    );
    let keeps_result = |activity: &loom_protocol::AgentActivityRecord| match &activity.data {
        loom_protocol::AgentActivityData::ModelTurn { .. } => false,
        loom_protocol::AgentActivityData::ToolCall { result, .. }
        | loom_protocol::AgentActivityData::File { result, .. }
        | loom_protocol::AgentActivityData::Search { result, .. }
        | loom_protocol::AgentActivityData::Command { result, .. } => result.is_some(),
    };
    assert!(
        full.activities.iter().any(keeps_result),
        "the full session projection carries a tool result"
    );
    assert!(
        replies
            .activities
            .iter()
            .all(|activity| !keeps_result(activity)),
        "a replies read carries no tool result"
    );
    assert!(
        replies
            .activities
            .iter()
            .all(|activity| match &activity.data {
                loom_protocol::AgentActivityData::ModelTurn { .. } => true,
                loom_protocol::AgentActivityData::ToolCall { call, .. }
                | loom_protocol::AgentActivityData::File { call, .. }
                | loom_protocol::AgentActivityData::Search { call, .. }
                | loom_protocol::AgentActivityData::Command { call, .. } =>
                    call.arguments == serde_json::Value::Null,
            })
    );
    fs::remove_dir_all(&backend.session_root_base).unwrap();
}

/// A registry exposing two models through the same scripted endpoint, so a
/// model switch can be observed in the next request without changing provider.
fn scripted_two_model_registry(
    endpoint: &str,
    first: ModelId,
    second: ModelId,
) -> ProviderRegistry {
    let provider_id = ProviderId::new("scripted-project");
    let descriptor = |id: ModelId| ModelDescriptor {
        id,
        provider: provider_id.clone(),
        display_name: "Scripted switch model".to_owned(),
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
        "Scripted switch model",
        endpoint,
        descriptor(first),
        None,
    );
    config.models.push(descriptor(second));
    let providers = ProviderRegistry::new();
    providers.register(config).unwrap();
    providers
}

fn create_model_switch_session(connection: &InProcessConnection) -> (WorkspaceId, AgentSessionId) {
    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Model switch".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        response => panic!("unexpected workspace response: {response:?}"),
    };
    let session = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Model switch".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session,
        response => panic!("unexpected session response: {response:?}"),
    };
    (workspace.id, session.id)
}

fn model_changed_events(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
    run_id: loom_core::RunId,
) -> usize {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
        response.result.unwrap()
    else {
        panic!("unexpected session events response");
    };
    events
        .iter()
        .filter(|event| {
            matches!(
                &event.event,
                ServerEvent::Agent {
                    event: AgentEvent::ModelChanged {
                        run_id: changed_run,
                        ..
                    }
                } if *changed_run == run_id
            )
        })
        .count()
}

#[test]
fn model_switch_while_a_turn_is_in_flight_applies_to_the_next_turn() {
    let model = ScriptedOpenAiEndpoint::start();
    let first_model = ModelId::new("fixture/switch-before");
    let second_model = ModelId::new("fixture/switch-after");
    let backend = InProcessBackend::with_provider_registry(scripted_two_model_registry(
        &model.endpoint,
        first_model.clone(),
        second_model.clone(),
    ));
    let connection = backend.connect();
    negotiate(&connection);
    let (_, session_id) = create_model_switch_session(&connection);

    let run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id,
                task: "Inspect the workspace.".to_owned(),
                model: first_model.clone(),
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };

    // The first request holds the turn open, so the switch is accepted and
    // queued instead of replacing the provider underneath the call.
    let first_turn = model
        .requests
        .recv_timeout(Duration::from_secs(15))
        .expect("first scripted model request did not arrive");
    assert_eq!(first_turn.request["model"], first_model.as_str());
    let queued = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::SetAgentRunModel {
            run_id,
            model: second_model.clone(),
        },
    )));
    assert!(matches!(
        queued.result,
        Ok(ServerResponse::Run(RunResponse::AgentRun(snapshot)))
            if snapshot.model == first_model
    ));

    model.respond_with_tool(first_turn, "list_files", serde_json::json!({}));
    let next_turn = model
        .requests
        .recv_timeout(Duration::from_secs(15))
        .expect("the next scripted model request did not arrive");
    assert_eq!(next_turn.request["model"], second_model.as_str());
    model.respond_with_text(next_turn, "Workspace inspected.");

    let settled = await_settled_run(&connection, run_id);
    assert_eq!(settled.state, AgentRunState::Completed);
    assert_eq!(settled.model, second_model);
    assert_eq!(model_changed_events(&connection, session_id, run_id), 1);
}

#[test]
fn a_completed_run_continues_with_the_switched_model_and_rejects_an_unknown_one() {
    let model = ScriptedOpenAiEndpoint::start();
    let first_model = ModelId::new("fixture/switch-idle-before");
    let second_model = ModelId::new("fixture/switch-idle-after");
    let backend = InProcessBackend::with_provider_registry(scripted_two_model_registry(
        &model.endpoint,
        first_model.clone(),
        second_model.clone(),
    ));
    let connection = backend.connect();
    negotiate(&connection);
    let (_, session_id) = create_model_switch_session(&connection);

    let run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id,
                task: "Say hello.".to_owned(),
                model: first_model.clone(),
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected run response: {response:?}"),
    };
    let first_turn = model
        .requests
        .recv_timeout(Duration::from_secs(15))
        .expect("first scripted model request did not arrive");
    model.respond_with_text(first_turn, "Hello.");
    let completed = await_settled_run(&connection, run_id);
    assert_eq!(completed.state, AgentRunState::Completed);
    assert_eq!(completed.model, first_model);
    assert_eq!(model_changed_events(&connection, session_id, run_id), 0);

    // An idle run switches at once, so the next message is already assembled
    // for the new model.
    let switched = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::SetAgentRunModel {
            run_id,
            model: second_model.clone(),
        },
    )));
    let Ok(ServerResponse::Run(RunResponse::AgentRun(switched))) = switched.result else {
        panic!("unexpected switch response");
    };
    assert_eq!(switched.model, second_model);
    assert_eq!(model_changed_events(&connection, session_id, run_id), 1);

    // Asking for the model the run already uses changes nothing and journals
    // no second event.
    let same = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::SetAgentRunModel {
            run_id,
            model: second_model.clone(),
        },
    )));
    assert!(matches!(
        same.result,
        Ok(ServerResponse::Run(RunResponse::AgentRun(snapshot)))
            if snapshot.model == second_model
    ));
    assert_eq!(model_changed_events(&connection, session_id, run_id), 1);

    let unknown = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::SetAgentRunModel {
            run_id,
            model: ModelId::new("fixture/unknown-model"),
        },
    )));
    assert!(unknown.result.is_err());

    let continued = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::SendAgentMessage {
            run_id,
            attempt_id: switched.attempt_id,
            expected_control_revision: switched.control_revision,
            message: "Say goodbye.".to_owned(),
        },
    )));
    assert!(matches!(
        continued.result,
        Ok(ServerResponse::Run(RunResponse::AgentRun(snapshot)))
            if snapshot.model == second_model
    ));
    let next_turn = model
        .requests
        .recv_timeout(Duration::from_secs(15))
        .expect("the follow-up scripted model request did not arrive");
    assert_eq!(next_turn.request["model"], second_model.as_str());
    model.respond_with_text(next_turn, "Goodbye.");
    let completed = await_settled_run(&connection, run_id);
    assert_eq!(completed.state, AgentRunState::Completed);
    assert_eq!(completed.model, second_model);
}

/// A full state save snapshots every run's activity, transcript and tool-call
/// rows and then commits them in one transaction. A run checkpoint that commits
/// inside that window is newer than the snapshot, so the save would write rows
/// older than the checkpoint's and (before the activity write became
/// append-only) prune the checkpoint's rows, freeing an activity ordinal for a
/// different activity. The persistence gate closes the window: the save holds
/// its exclusive side from the snapshot to the commit, and every checkpoint
/// waits on the shared side.
#[test]
fn a_run_checkpoint_cannot_commit_inside_a_full_state_save() {
    let path = std::env::temp_dir().join(format!("loom-checkpoint-gate-{}.db", WorkspaceId::new()));
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let session = {
        let mut sessions = backend.sessions().unwrap();
        sessions
            .create_in_workspace(WorkspaceId::new(), "checkpoint gate")
            .unwrap()
            .0
    };
    let root =
        std::env::temp_dir().join(format!("loom-checkpoint-gate-{}.work", WorkspaceId::new()));
    fs::create_dir_all(&root).unwrap();
    let runtime = AgentRuntime::new(
        session.id,
        AgentTask::new("checkpoint gate", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(loom_providers::DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let handle = backend.register_runtime(runtime);
    // The first checkpoint writes the run's durable summary.
    backend.persist_run_checkpoint(&handle).unwrap();

    // Stand in for a full state save that is between its snapshot and its
    // commit.
    let state_save_guard = backend.state_persist_gate.write().unwrap();
    let (started, started_rx) = std::sync::mpsc::channel();
    let (finished, finished_rx) = std::sync::mpsc::channel();
    let checkpoint = {
        let backend = std::sync::Arc::clone(&backend);
        let handle = std::sync::Arc::clone(&handle);
        thread::spawn(move || {
            started.send(()).unwrap();
            let saved = backend.persist_run_checkpoint(&handle);
            finished.send(saved.is_ok()).unwrap();
        })
    };
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the checkpoint thread did not start");
    assert!(
        finished_rx
            .recv_timeout(Duration::from_millis(250))
            .is_err(),
        "a run checkpoint committed inside a full state save"
    );
    drop(state_save_guard);
    assert!(
        finished_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the checkpoint did not resume after the state save released the gate"),
        "the checkpoint failed after the state save released the gate"
    );
    checkpoint.join().unwrap();
    fs::remove_dir_all(&root).unwrap();
    drop(backend);
    fs::remove_file(&path).unwrap();
}

#[test]
fn idle_resource_eviction_demotes_settled_runs_and_filesystems_and_rehydrates_on_demand() {
    let temp = std::env::temp_dir().join(format!("loom-idle-evict-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let db_path = temp.join("state.sqlite");
    let backend = InProcessBackend::new_persistent(&db_path).unwrap();
    let connection = backend.connect();
    negotiate(&connection);

    let workspace = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Idle eviction".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) => workspace,
        other => panic!("unexpected workspace response: {other:?}"),
    };
    let session = match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "Evictable".to_owned(),
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) => session,
        other => panic!("unexpected session response: {other:?}"),
    };
    let run_id = match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id: session.id,
                task: "Inspect workspace and summarize.".to_owned(),
                model: ModelId::new("deterministic/demo"),
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
        other => panic!("unexpected run response: {other:?}"),
    };
    let settled = await_settled_run(&connection, run_id);
    assert_eq!(settled.state, AgentRunState::Completed);

    // Ensure durable state is flushed, then evict with zero idle cutoff.
    backend.persist_state().unwrap();
    assert!(backend.runs().unwrap().contains_key(&run_id));
    assert!(
        backend
            .session_filesystems()
            .unwrap()
            .contains_key(&session.id)
    );

    // A long cutoff leaves freshly completed runs loaded in memory.
    let (runs_early, _) = backend
        .evict_idle_resources(Duration::from_secs(60 * 60))
        .unwrap();
    assert_eq!(runs_early, 0);
    assert!(backend.runs().unwrap().contains_key(&run_id));

    // Once past the cutoff, both the run handle and clean filesystem are demoted.
    let (evicted_runs, evicted_fs) = backend.evict_idle_resources(Duration::ZERO).unwrap();
    assert_eq!(evicted_runs, 1);
    assert_eq!(evicted_fs, 1);
    assert!(!backend.runs().unwrap().contains_key(&run_id));
    assert!(backend.persisted_runs().unwrap().contains_key(&run_id));
    assert!(
        !backend
            .session_filesystems()
            .unwrap()
            .contains_key(&session.id)
    );
    assert!(
        backend
            .persisted_session_filesystems()
            .unwrap()
            .contains(&session.id)
    );

    // SQLite maintenance runs cleanly against the durable database.
    backend.run_persistence_maintenance().unwrap();

    // Accessing the run transparently rehydrates both run and filesystem.
    let hydrated = connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun { run_id },
        )))
        .result
        .unwrap();
    assert!(matches!(
        hydrated,
        ServerResponse::Run(RunResponse::AgentRun(snapshot))
            if snapshot.id == run_id && snapshot.state == AgentRunState::Completed
    ));

    drop(connection);
    backend.shutdown().unwrap();
    drop(backend);
    fs::remove_dir_all(&temp).unwrap();
}

#[test]
fn memory_headroom_parser_accepts_megabytes_and_byte_suffixes() {
    use crate::backend::parse_min_available_memory_bytes;

    assert_eq!(parse_min_available_memory_bytes(""), None);
    assert_eq!(parse_min_available_memory_bytes("0"), None);
    assert_eq!(parse_min_available_memory_bytes("off"), None);
    assert_eq!(
        parse_min_available_memory_bytes("512"),
        Some(512 * 1024 * 1024)
    );
    assert_eq!(
        parse_min_available_memory_bytes("2G"),
        Some(2 * 1024 * 1024 * 1024)
    );
}
