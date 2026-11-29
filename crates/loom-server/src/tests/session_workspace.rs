//! In-process tests: session workspace.

#[allow(unused_imports)]
use super::support::*;
use super::*;
use loom_agent::{AgentRuntime, AgentTask};
use loom_core::{AgentSessionState, LoomError};
use loom_model::{AgentRunState, MessageRole, ModelMessage};
use loom_tools::ToolExecutor;

#[test]
fn workspace_config_is_persisted_and_excludes_access_tokens() {
    let path =
        std::env::temp_dir().join(format!("loom-sessionfs-config-{}.db", WorkspaceId::new()));
    let workspace_id;
    let config = WorkspaceConfig {
        revision: 1,
        cpu_pulse_threshold_percent: 37,
        project_agent_concurrency: 2,
        auto_archive_completed_agents: false,
        run_admission_timeout_secs: 900,
        auto_title_projects: true,
        jev: loom_protocol::JevSettings::default(),
        worker_nodes: vec![WorkerNodeConfig {
            url: "wss://worker.example/ws".to_owned(),
        }],
    };
    {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let connection = backend.connect();
        negotiate_m5(&connection);
        let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Config test".to_owned(),
            },
        )));
        let Ok(ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace))) =
            created.result
        else {
            panic!("expected workspace creation");
        };
        workspace_id = workspace.id;
        let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                workspace_id: workspace.id,
                config: config.clone(),
            },
        )));
        assert!(matches!(
            response.result,
            Ok(ServerResponse::Workspace(
                WorkspaceResponse::WorkspaceConfigUpdated
            ))
        ));
        backend.shutdown().unwrap();
    }

    {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let connection = backend.connect();
        negotiate_m5(&connection);
        let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::GetWorkspaceConfigForWorkspace { workspace_id },
        )));
        assert!(matches!(
            response.result,
            Ok(ServerResponse::Workspace(WorkspaceResponse::WorkspaceConfig(saved))) if saved == config
        ));
        let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                workspace_id,
                config: WorkspaceConfig {
                    revision: 0,
                    cpu_pulse_threshold_percent: 5,
                    project_agent_concurrency: 4,
                    auto_archive_completed_agents: false,
                    run_admission_timeout_secs: 1800,
                    auto_title_projects: true,
                    jev: loom_protocol::JevSettings::default(),
                    worker_nodes: vec![WorkerNodeConfig {
                        url: "wss://stale.example/ws".to_owned(),
                    }],
                },
            },
        )));
        assert!(matches!(
            response.result,
            Ok(ServerResponse::Workspace(
                WorkspaceResponse::WorkspaceConfigUpdated
            ))
        ));
        let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::GetWorkspaceConfigForWorkspace { workspace_id },
        )));
        assert!(matches!(
            response.result,
            Ok(ServerResponse::Workspace(WorkspaceResponse::WorkspaceConfig(saved))) if saved == config
        ));
        for url in [
            "wss://worker.example/ws?%61ccess_token=secret",
            "wss://user:secret@worker.example/ws",
        ] {
            let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                    workspace_id,
                    config: WorkspaceConfig {
                        revision: 2,
                        cpu_pulse_threshold_percent: 5,
                        project_agent_concurrency: 4,
                        auto_archive_completed_agents: false,
                        run_admission_timeout_secs: 1800,
                        auto_title_projects: true,
                        jev: loom_protocol::JevSettings::default(),
                        worker_nodes: vec![WorkerNodeConfig {
                            url: url.to_owned(),
                        }],
                    },
                },
            )));
            assert!(response.result.is_err());
        }
        let invalid_concurrency = connection.request(RequestEnvelope::new(
            ClientRequest::Workspace(WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                workspace_id,
                config: WorkspaceConfig {
                    revision: 2,
                    project_agent_concurrency: 0,
                    ..WorkspaceConfig::default()
                },
            }),
        ));
        assert!(matches!(
            invalid_concurrency.result,
            Err(error) if error.code == ErrorCode::InvalidRequest
        ));
        for run_admission_timeout_secs in [
            loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS - 1,
            loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS + 1,
        ] {
            let invalid_timeout = connection.request(RequestEnvelope::new(
                ClientRequest::Workspace(WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                    workspace_id,
                    config: WorkspaceConfig {
                        revision: 2,
                        run_admission_timeout_secs,
                        ..WorkspaceConfig::default()
                    },
                }),
            ));
            assert!(matches!(
                invalid_timeout.result,
                Err(error) if error.code == ErrorCode::InvalidRequest
            ));
        }
        backend.shutdown().unwrap();
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn run_queue_timeout_uses_the_workspace_config() {
    let backend = InProcessBackend::new();
    let workspace_id = WorkspaceId::new();
    let session = {
        let mut sessions = backend.sessions().unwrap();
        sessions
            .create_in_workspace(workspace_id, "timeout")
            .unwrap()
            .0
    };
    assert_eq!(
        backend.run_admission_timeout(session.id),
        Duration::from_secs(u64::from(loom_protocol::DEFAULT_RUN_ADMISSION_TIMEOUT_SECS))
    );
    backend
        .set_workspace_config(
            workspace_id,
            WorkspaceConfig {
                revision: 1,
                run_admission_timeout_secs: 600,
                ..WorkspaceConfig::default()
            },
        )
        .unwrap();
    assert_eq!(
        backend.run_admission_timeout(session.id),
        Duration::from_secs(600)
    );
}

#[test]
fn rejected_run_is_recorded_as_failed_with_its_reason() {
    let backend = InProcessBackend::new();
    let workspace_id = WorkspaceId::new();
    let session = {
        let mut sessions = backend.sessions().unwrap();
        sessions
            .create_in_workspace(workspace_id, "rejected")
            .unwrap()
            .0
    };
    let root = std::env::temp_dir().join(format!("loom-rejected-run-{}", WorkspaceId::new()));
    fs::create_dir_all(&root).unwrap();
    let runtime = AgentRuntime::new(
        session.id,
        AgentTask::new("wait for a slot", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(loom_providers::DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let handle = backend.register_runtime(runtime);
    backend.settle_rejected_run(
        &handle,
        LoomError::new(
            ErrorCode::DeadlineExceeded,
            "loom-run waited 30 minutes for a free run slot and was rejected",
            true,
        ),
    );

    let snapshot = handle.snapshot();
    assert_eq!(snapshot.state, AgentRunState::Failed);
    let summary = snapshot.summary.expect("a failed run carries a summary");
    assert!(summary.contains("waited 30 minutes for a free run slot"));
    assert_eq!(
        backend.sessions().unwrap().get(session.id).unwrap().state,
        AgentSessionState::Failed
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_checkpoint_that_consolidates_fragments_resets_the_fragment_cursor() {
    let path = std::env::temp_dir().join(format!(
        "loom-fragment-consolidation-{}.db",
        WorkspaceId::new()
    ));
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let workspace_id = WorkspaceId::new();
    let session = {
        let mut sessions = backend.sessions().unwrap();
        sessions
            .create_in_workspace(workspace_id, "fragments")
            .unwrap()
            .0
    };
    let root = std::env::temp_dir().join(format!("loom-fragments-{}", WorkspaceId::new()));
    fs::create_dir_all(&root).unwrap();
    let runtime = AgentRuntime::new(
        session.id,
        AgentTask::new("fragments", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(loom_providers::DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let handle = backend.register_runtime(runtime);
    let persistence = backend.persistence.as_ref().unwrap().clone();

    // Create the run summary without a transcript row.
    backend.persist_run_checkpoint(&handle).unwrap();

    // Stream "first" as a fragment: the message row starts with no base
    // content and holds only the fragment descriptor.
    handle.append_message_delta(&*persistence, "first").unwrap();
    handle.flush_message_fragments(&*persistence).unwrap();

    // Cache the completed message text, as `refresh` does after a step.
    {
        let mut state = handle.locked_state();
        state
            .messages
            .push(ModelMessage::new(MessageRole::Assistant, "first"));
        state.message_timeline_ordinals.push(0);
    }

    // The checkpoint consolidates the matching fragment into the message
    // content and deletes the fragment descriptor.
    backend.persist_run_checkpoint(&handle).unwrap();

    // The same assistant message continues. The append must re-read the
    // committed position instead of reusing the deleted fragment's cursor.
    handle
        .append_message_delta(&*persistence, "second")
        .unwrap();
    handle.flush_message_fragments(&*persistence).unwrap();

    let messages = persistence.load_run_messages(handle.run_id).unwrap();
    let assistant = messages
        .iter()
        .find(|message| message.role == MessageRole::Assistant)
        .expect("the streamed assistant message");
    assert_eq!(assistant.content, "firstsecond");

    backend.shutdown().unwrap();
    std::fs::remove_file(path).ok();
    fs::remove_dir_all(root).ok();
}

#[test]
fn exposes_workspace_terminal_task_and_checkpoint_controls() {
    let root = git_repository();
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate_m2(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Filesystem controls".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Filesystem controls".to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        created.result.unwrap()
    else {
        panic!("unexpected session response");
    };
    let session_id = session.id;
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: root.display().to_string(),
            path: "repo".to_owned(),
            revision: None,
            reuse_local: false,
        },
    )));
    assert!(matches!(
        attached.result,
        Ok(ServerResponse::Repository(
            RepositoryResponse::SessionRepositoryAttached(_)
        ))
    ));
    let snapshot = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::GetSessionFilesystemSnapshot { session_id },
    )));
    let ServerResponse::Filesystem(FilesystemResponse::SessionFilesystemSnapshot(snapshot)) =
        snapshot.result.unwrap()
    else {
        panic!("unexpected filesystem snapshot");
    };
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.path == "repo/README.md")
    );
    let file = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::ReadSessionFile {
            session_id,
            path: "repo/README.md".to_owned(),
        },
    )));
    let revision = match file.result.unwrap() {
        ServerResponse::Filesystem(FilesystemResponse::SessionFilesystemFile(file)) => {
            file.revision
        }
        response => panic!("unexpected response: {response:?}"),
    };
    let checkpoint = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::CreateSessionCheckpoint {
            session_id,
            label: "before user edit".to_owned(),
        },
    )));
    let checkpoint_id = match checkpoint.result.unwrap() {
        ServerResponse::Filesystem(FilesystemResponse::CheckpointCreated(checkpoint)) => {
            checkpoint.id
        }
        response => panic!("unexpected response: {response:?}"),
    };
    let edit = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::ApplySessionFilesystemEdit {
            session_id,
            edit: WorkspaceEdit {
                path: "repo/README.md".to_owned(),
                old_text: "source".to_owned(),
                new_text: "user".to_owned(),
                expected_revision: Some(revision),
            },
        },
    )));
    assert!(matches!(
        edit.result,
        Ok(ServerResponse::Filesystem(
            FilesystemResponse::WorkspaceEditApplied(_)
        ))
    ));
    let changes = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::GetSessionFilesystemChanges {
            session_id,
            after_sequence: None,
        },
    )));
    let ServerResponse::Filesystem(FilesystemResponse::SessionFilesystemChanges {
        changes, ..
    }) = changes.result.unwrap()
    else {
        panic!("unexpected filesystem changes response");
    };
    assert!(changes.iter().any(|event| event.path == "repo/README.md"));
    let revert = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::RevertSessionCheckpoint {
            session_id,
            checkpoint_id,
        },
    )));
    assert_eq!(
        revert.result.unwrap_err().code,
        ErrorCode::Conflict,
        "checkpoint revert must preserve the intervening user edit"
    );
    let file = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::ReadSessionFile {
            session_id,
            path: "repo/README.md".to_owned(),
        },
    )));
    assert!(matches!(
        file.result,
        Ok(ServerResponse::Filesystem(FilesystemResponse::SessionFilesystemFile(file))) if file.content == "user\n"
    ));

    let terminal_command = if cfg!(windows) {
        (
            "cmd".to_owned(),
            vec!["/C".to_owned(), "echo terminal".to_owned()],
        )
    } else {
        ("printf".to_owned(), vec!["terminal".to_owned()])
    };
    let terminal = connection.request(RequestEnvelope::new(ClientRequest::Terminal(
        TerminalRequest::OpenSessionTerminal {
            session_id,
            command: terminal_command.0,
            args: terminal_command.1,
            cwd: None,
        },
    )));
    let terminal_id = match terminal.result.unwrap() {
        ServerResponse::Terminal(TerminalResponse::TerminalOpened(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let mut terminal_done = false;
    for _ in 0..100 {
        let events = connection.request(RequestEnvelope::new(ClientRequest::Terminal(
            TerminalRequest::GetSessionTerminalEvents {
                session_id,
                terminal_id,
                after_sequence: None,
            },
        )));
        let ServerResponse::Terminal(TerminalResponse::TerminalEvents { events }) =
            events.result.unwrap()
        else {
            panic!("unexpected terminal event response");
        };
        if events.iter().any(|event| {
            matches!(
                event.event,
                TerminalEvent::Exited {
                    status: loom_process::TerminalStatus::Exited,
                    ..
                }
            )
        }) {
            terminal_done = true;
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(terminal_done);

    let task_command = if cfg!(windows) {
        (
            "cmd".to_owned(),
            vec!["/C".to_owned(), "echo artifact>artifact.txt".to_owned()],
        )
    } else {
        (
            "sh".to_owned(),
            vec!["-c".to_owned(), "printf artifact > artifact.txt".to_owned()],
        )
    };
    let task = connection.request(RequestEnvelope::new(ClientRequest::Task(
        TaskRequest::StartSessionTask {
            session_id,
            spec: TaskSpec {
                kind: TaskKind::Test,
                label: "M2 task".to_owned(),
                command: task_command.0,
                args: task_command.1,
                cwd: Some("repo".to_owned()),
                output_limit_bytes: Some(4096),
                artifact_paths: vec!["repo/artifact.txt".to_owned()],
            },
        },
    )));
    let task_id = match task.result.unwrap() {
        ServerResponse::Task(TaskResponse::TaskStarted(snapshot)) => snapshot.id,
        response => panic!("unexpected response: {response:?}"),
    };
    let mut task_done = false;
    for _ in 0..100 {
        let current = connection.request(RequestEnvelope::new(ClientRequest::Task(
            TaskRequest::GetSessionTask {
                session_id,
                task_id,
            },
        )));
        let ServerResponse::Task(TaskResponse::Task(snapshot)) = current.result.unwrap() else {
            panic!("unexpected task response");
        };
        if matches!(
            snapshot.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        ) {
            assert!(snapshot.artifacts[0].exists);
            task_done = true;
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(task_done);
    let listed = connection.request(RequestEnvelope::new(ClientRequest::Task(
        TaskRequest::ListSessionTasks { session_id },
    )));
    let ServerResponse::Task(TaskResponse::Tasks { tasks }) = listed.result.unwrap() else {
        panic!("unexpected task list response");
    };
    assert!(tasks.iter().any(|task| task.id == task_id));
    let task_events = connection.request(RequestEnvelope::new(ClientRequest::Task(
        TaskRequest::GetSessionTaskEvents {
            session_id,
            task_id,
            after_sequence: None,
        },
    )));
    let ServerResponse::Task(TaskResponse::TaskEvents { events }) = task_events.result.unwrap()
    else {
        panic!("unexpected task event response");
    };
    assert!(
        events
            .iter()
            .any(|event| matches!(event.event, TaskEvent::Completed { .. }))
    );

    let control = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::TakeSessionFilesystemControl {
            session_id,
            control: WorkspaceControl::User,
        },
    )));
    assert!(matches!(
        control.result,
        Ok(ServerResponse::Filesystem(
            FilesystemResponse::WorkspaceControl(WorkspaceControl::User)
        ))
    ));
    fs::remove_dir_all(&backend.session_root_base).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn persistent_backend_recovers_transcript_workspace_and_pending_approval() {
    let persistence =
        std::env::temp_dir().join(format!("loom-server-state-{}.db", WorkspaceId::new()));
    let session_root_base;
    let (session_id, run_id, approval) = {
        let backend = InProcessBackend::new_persistent(&persistence).unwrap();
        session_root_base = backend.session_root_base.clone();
        let connection = backend.connect();
        negotiate_m3(&connection);
        let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Durable workspace".to_owned(),
            },
        )));
        let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
            created.result.unwrap()
        else {
            panic!("unexpected workspace response");
        };
        let session = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: "durable run".to_owned(),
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
        let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRunWithOptions {
                session_id,
                task: "create a demo file".to_owned(),
                model: Some(ModelId::new("deterministic/demo")),
                thinking: None,
                system_instructions: Some("Be concise.".to_owned()),
                repository_instructions: Some("Keep changes focused.".to_owned()),
                limits: loom_core::SessionLimits {
                    max_tool_calls: Some(20),
                    ..Default::default()
                },
                context: ContextAssemblyOptions {
                    context_window: Some(8_192),
                    // A project manager's tool surface (delegation, review,
                    // control, and the exact child file read) leaves too little
                    // of a 4096-token input budget for a second exchange, so the
                    // test pins a budget that still leaves the window bounded.
                    max_input_tokens: Some(6_000),
                    reserved_output_tokens: Some(1_024),
                },
            },
        )));
        let run_id = match started.result.unwrap() {
            ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
            response => panic!("unexpected response: {response:?}"),
        };
        await_settled_run(&connection, run_id);
        backend.flush().unwrap();
        let persisted = FilePersistence::open(&persistence).unwrap();
        let runtime_config = persisted.load_run_runtime_config(run_id).unwrap().unwrap();
        let system_instructions = runtime_config.system_instructions.unwrap();
        assert!(system_instructions.starts_with("Be concise."));
        assert!(system_instructions.contains("project manager for this project"));
        assert_eq!(
            runtime_config.repository_instructions.as_deref(),
            Some("Keep changes focused.")
        );
        assert_eq!(runtime_config.context_options.context_window, Some(8_192));
        assert_eq!(runtime_config.limits.max_tool_calls, Some(20));
        let events = match connection
            .request(RequestEnvelope::new(ClientRequest::Events(
                EventsRequest::GetSessionEvents {
                    activity_detail: loom_protocol::ActivityDetail::Full,
                    session_id: Some(session_id),
                    workspace_id: None,
                    after_sequence: None,
                    stream_epoch: None,
                },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) => events,
            response => panic!("unexpected response: {response:?}"),
        };
        let approval = events
            .iter()
            .find_map(|event| match &event.event {
                ServerEvent::Agent {
                    event:
                        AgentEvent::ToolApprovalRequired {
                            call,
                            attempt_id,
                            control_revision,
                            ..
                        },
                } => Some((call.id, *attempt_id, *control_revision)),
                _ => None,
            })
            .unwrap();
        backend.shutdown().unwrap();
        (session_id, run_id, approval)
    };
    assert!(persistence.is_file());

    let backend = InProcessBackend::new_persistent(&persistence).unwrap();
    assert!(backend.journal().unwrap().events.is_empty());
    assert!(backend.runs().unwrap().is_empty());
    assert!(backend.persisted_runs().unwrap().contains_key(&run_id));
    let connection = backend.connect();
    negotiate_m3(&connection);
    let recovered_session = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(recovered_session)) =
        recovered_session.result.unwrap()
    else {
        panic!("unexpected recovered session snapshot response");
    };
    assert!(!recovered_session.auto_approve_actions);
    assert_eq!(recovered_session.approval_policy, ApprovalPolicy::default());
    let detail = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunSnapshot(detail)) = detail.result.unwrap() else {
        panic!("unexpected run snapshot response");
    };
    assert_eq!(detail.run.id, run_id);
    assert!(detail.messages.iter().any(|message| {
        message.role == loom_model::MessageRole::User
            && message.content.contains("create a demo file")
    }));
    assert!(detail.messages.iter().any(|message| {
        message.role == loom_model::MessageRole::Assistant && !message.tool_calls.is_empty()
    }));
    assert!(
        detail
            .activities
            .iter()
            .any(|activity| { activity.status == AgentActivityStatus::AwaitingApproval })
    );
    assert!(backend.runs().unwrap().is_empty());
    let recovered = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(snapshot)) = recovered.result.unwrap() else {
        panic!("unexpected run response");
    };
    assert_eq!(snapshot.state, AgentRunState::AwaitingApproval);
    assert_eq!(snapshot.attempt_id, approval.1);
    assert_eq!(snapshot.control_revision, approval.2);
    let reconstructed_state = connection.run_handle(run_id).unwrap().state();
    let system_instructions = reconstructed_state.task.system_instructions.unwrap();
    assert!(system_instructions.starts_with("Be concise."));
    assert!(system_instructions.contains("project manager for this project"));
    assert_eq!(
        reconstructed_state.options.context.context_window,
        Some(8_192)
    );
    assert_eq!(reconstructed_state.options.limits.max_tool_calls, Some(20));
    let recovered_interactions = backend
        .persistence
        .as_ref()
        .unwrap()
        .load_run_interactions(run_id)
        .unwrap();
    assert!(recovered_interactions.iter().any(|interaction| {
        interaction.attempt_id == approval.1
            && interaction.control_revision == approval.2
            && interaction.tool_call_id == Some(approval.0)
            && interaction.status == AgentInteractionStatus::Pending
    }));
    let recovered_snapshot = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunSnapshot(projection)) =
        recovered_snapshot.result.unwrap()
    else {
        panic!("unexpected run snapshot response");
    };
    assert!(!projection.activities.is_empty());
    assert!(
        projection
            .activities
            .iter()
            .any(|activity| activity.status == AgentActivityStatus::AwaitingApproval)
    );
    let page = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: None,
            limit: MAX_AGENT_RUN_MESSAGE_PAGE_SIZE,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessagePage {
        run_id: page_run_id,
        messages,
    }) = page.result.unwrap()
    else {
        panic!("unexpected run message page response");
    };
    assert_eq!(page_run_id, run_id);
    assert!(!messages.is_empty());
    assert!(
        messages
            .windows(2)
            .all(|pair| pair[0].ordinal > pair[1].ordinal),
        "message page must be in descending keyset order"
    );
    let oversized_page = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: None,
            limit: MAX_AGENT_RUN_MESSAGE_PAGE_SIZE + 1,
        },
    )));
    assert_eq!(
        oversized_page.result.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let message_header = messages
        .iter()
        .find(|message| message.content_bytes > 0)
        .unwrap();
    let range = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal: message_header.ordinal,
            byte_offset: 0,
            length: message_header.content_bytes.min(32) as u32,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessageContentRange {
        run_id: range_run_id,
        message_ordinal,
        byte_offset,
        content,
    }) = range.result.unwrap()
    else {
        panic!("unexpected run message content response");
    };
    assert_eq!(range_run_id, run_id);
    assert_eq!(message_ordinal, message_header.ordinal);
    assert_eq!(byte_offset, 0);
    assert!(!content.is_empty());
    let expected_content = projection.messages[message_ordinal as usize]
        .content
        .as_bytes();
    assert_eq!(content, expected_content[..content.len()]);
    let oversized_range = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal,
            byte_offset: 0,
            length: MAX_AGENT_RUN_MESSAGE_CONTENT_RANGE_BYTES + 1,
        },
    )));
    assert_eq!(
        oversized_range.result.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let legacy_connection = backend.connect();
    let legacy_negotiation = legacy_connection.request(RequestEnvelope::new(
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(2, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        legacy_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_3_connection = backend.connect();
    let protocol_3_negotiation = protocol_3_connection.request(RequestEnvelope::new(
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(3, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_3_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_4_connection = backend.connect();
    let protocol_4_negotiation = protocol_4_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(4, 1),
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(4, 1),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_4_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_5_connection = backend.connect();
    let protocol_5_negotiation = protocol_5_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(5, 0),
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(5, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_5_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_6_connection = backend.connect();
    let protocol_6_negotiation = protocol_6_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(6, 0),
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(6, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_6_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_7_connection = backend.connect();
    let protocol_7_negotiation = protocol_7_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(7, 0),
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(7, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_7_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_8_connection = backend.connect();
    let protocol_8_discovery = protocol_8_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(8, 0),
        ClientRequest::Control(ControlRequest::DiscoverCapabilities),
    ));
    assert_eq!(
        protocol_8_discovery.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_8_negotiation = protocol_8_connection.request(RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(8, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_8_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_9_connection = backend.connect();
    let protocol_9_discovery = protocol_9_connection.request(RequestEnvelope::with_version(
        ProtocolVersion::new(9, 0),
        ClientRequest::Control(ControlRequest::DiscoverCapabilities),
    ));
    assert_eq!(
        protocol_9_discovery.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );
    let protocol_9_negotiation = protocol_9_connection.request(RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: ProtocolVersion::new(9, 0),
            capabilities: backend.supported_capabilities.clone(),
        }),
    ));
    assert_eq!(
        protocol_9_negotiation.result.unwrap_err().code,
        ErrorCode::UnsupportedProtocol
    );

    let capability_limited_connection = backend.connect();
    let capability_limited = CapabilitySet::new(
        backend
            .supported_capabilities
            .iter()
            .copied()
            .filter(|capability| *capability != Capability::ReadAgentRunMessages),
    );
    let current_negotiation = capability_limited_connection.request(RequestEnvelope::new(
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: capability_limited,
        }),
    ));
    assert!(matches!(
        current_negotiation.result,
        Ok(ServerResponse::Control(ControlResponse::Negotiated(_)))
    ));
    let unsupported_page = capability_limited_connection.request(RequestEnvelope::new(
        ClientRequest::Run(RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: None,
            limit: MAX_AGENT_RUN_MESSAGE_PAGE_SIZE,
        }),
    ));
    assert_eq!(
        unsupported_page.result.unwrap_err().code,
        ErrorCode::CapabilityDenied
    );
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
        panic!("unexpected events response");
    };
    assert!(events.len() >= 5);
    let checkpoint = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetRunCheckpoint { run_id },
    )));
    let ServerResponse::Run(RunResponse::RunCheckpoint(checkpoint)) = checkpoint.result.unwrap()
    else {
        panic!("unexpected checkpoint response");
    };
    assert_eq!(checkpoint.session_id, session_id);

    let wrong_attempt = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::ApproveAgentAction {
            run_id,
            attempt_id: loom_core::RunAttemptId::new(),
            expected_control_revision: approval.2,
            tool_call_id: approval.0,
        },
    )));
    assert_eq!(wrong_attempt.result.unwrap_err().code, ErrorCode::Conflict);
    let stale_revision = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::ApproveAgentAction {
            run_id,
            attempt_id: approval.1,
            expected_control_revision: approval.2.saturating_sub(1),
            tool_call_id: approval.0,
        },
    )));
    assert_eq!(stale_revision.result.unwrap_err().code, ErrorCode::Conflict);

    let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::ApproveAgentAction {
            run_id,
            attempt_id: approval.1,
            expected_control_revision: approval.2,
            tool_call_id: approval.0,
        },
    )));
    assert!(response.result.is_ok());
    await_settled_run(&connection, run_id);
    let resolved_interactions = backend
        .persistence
        .as_ref()
        .unwrap()
        .load_run_interactions(run_id)
        .unwrap();
    assert!(resolved_interactions.iter().any(|interaction| {
        interaction.tool_call_id == Some(approval.0)
            && interaction.status == AgentInteractionStatus::Approved
            && interaction.decision == Some(ApprovalDecision::Approved)
    }));
    let command_approval = (0..1_000)
        .find_map(|_| {
            let events = match connection
                .request(RequestEnvelope::new(ClientRequest::Events(
                    EventsRequest::GetSessionEvents {
                        activity_detail: loom_protocol::ActivityDetail::Full,
                        session_id: Some(session_id),
                        workspace_id: None,
                        after_sequence: None,
                        stream_epoch: None,
                    },
                )))
                .result
                .unwrap()
            {
                ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) => events,
                response => panic!("unexpected events response: {response:?}"),
            };
            let approval = events.iter().find_map(|event| match &event.event {
                ServerEvent::Agent {
                    event:
                        AgentEvent::ToolApprovalRequired {
                            call,
                            attempt_id,
                            control_revision,
                            ..
                        },
                } if call.name == "run_command" => Some((call.id, *attempt_id, *control_revision)),
                _ => None,
            });
            approval.or_else(|| {
                thread::sleep(Duration::from_millis(1));
                None
            })
        })
        .expect("run_command approval did not arrive");
    let response = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::ApproveAgentAction {
            run_id,
            attempt_id: command_approval.1,
            expected_control_revision: command_approval.2,
            tool_call_id: command_approval.0,
        },
    )));
    assert!(response.result.is_ok());
    let mut usage = match connection
        .request(RequestEnvelope::new(ClientRequest::Usage(
            UsageRequest::GetRunUsage { run_id },
        )))
        .result
        .unwrap()
    {
        ServerResponse::Usage(UsageResponse::RunUsage { usage, .. }) => usage,
        response => panic!("unexpected usage response: {response:?}"),
    };
    for _ in 0..1_000 {
        if usage.input_tokens > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
        usage = match connection
            .request(RequestEnvelope::new(ClientRequest::Usage(
                UsageRequest::GetRunUsage { run_id },
            )))
            .result
            .unwrap()
        {
            ServerResponse::Usage(UsageResponse::RunUsage { usage, .. }) => usage,
            response => panic!("unexpected usage response: {response:?}"),
        };
    }
    assert_eq!(usage.input_tokens, 240);
    assert_eq!(usage.output_tokens, 52);
    assert_eq!(usage.tool_calls, 3);
    let filesystem = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::GetSessionFilesystemSnapshot { session_id },
    )));
    assert!(matches!(
        filesystem.result,
        Ok(ServerResponse::Filesystem(
            FilesystemResponse::SessionFilesystemSnapshot(_)
        ))
    ));
    backend.shutdown().unwrap();
    backend.shutdown().unwrap();
    assert_eq!(
        connection
            .request(RequestEnvelope::new(ClientRequest::Usage(
                UsageRequest::GetRunUsage { run_id }
            )))
            .result
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    drop(connection);
    drop(backend);
    let reopened = InProcessBackend::new_persistent(&persistence).unwrap();
    let reopened_connection = reopened.connect();
    negotiate_m3(&reopened_connection);
    let recovered_usage = reopened_connection.request(RequestEnvelope::new(ClientRequest::Usage(
        UsageRequest::GetRunUsage { run_id },
    )));
    let ServerResponse::Usage(UsageResponse::RunUsage { usage, .. }) =
        recovered_usage.result.unwrap()
    else {
        panic!("unexpected recovered usage response");
    };
    assert_eq!(usage.input_tokens, 240);
    assert_eq!(usage.output_tokens, 52);
    let before_retry = reopened_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(before_retry)) = before_retry.result.unwrap()
    else {
        panic!("unexpected run response before checkpoint retry");
    };
    let prior_attempts = reopened
        .persistence
        .as_ref()
        .unwrap()
        .load_run_attempts(run_id)
        .unwrap();
    assert_eq!(prior_attempts.len(), 1);
    assert_eq!(prior_attempts[0].id, before_retry.attempt_id);
    let retried = reopened_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::RetryAgentFromCheckpoint {
            run_id,
            checkpoint_id: checkpoint.id,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(retried)) = retried.result.unwrap() else {
        panic!("unexpected checkpoint retry response");
    };
    assert_ne!(retried.attempt_id, before_retry.attempt_id);
    assert_eq!(
        await_settled_run(&reopened_connection, run_id).state,
        AgentRunState::AwaitingApproval
    );
    let after_retry = reopened_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRun { run_id },
    )));
    let ServerResponse::Run(RunResponse::AgentRun(after_retry)) = after_retry.result.unwrap()
    else {
        panic!("unexpected run response after checkpoint retry");
    };
    assert_eq!(after_retry.attempt_id, retried.attempt_id);
    let mut attempts = Vec::new();
    for _ in 0..1_000 {
        attempts = reopened
            .persistence
            .as_ref()
            .unwrap()
            .load_run_attempts(run_id)
            .unwrap();
        if attempts
            .last()
            .is_some_and(|attempt| attempt.state == AgentRunState::AwaitingApproval)
        {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].id, before_retry.attempt_id);
    assert_eq!(attempts[0].number, 1);
    assert_eq!(attempts[1].id, retried.attempt_id);
    assert_eq!(attempts[1].number, 2);
    assert_eq!(attempts[1].state, AgentRunState::AwaitingApproval);
    reopened.shutdown().unwrap();
    drop(reopened_connection);
    drop(reopened);

    // Model a crash after execution started but before the runtime could
    // persist its paused recovery state.
    let persistence_store = FilePersistence::open(&persistence).unwrap();
    let mut summary = persistence_store.load_run_summary(run_id).unwrap().unwrap();
    summary.snapshot.state = AgentRunState::Executing;
    summary.snapshot.completed_at = None;
    let mut execution = persistence_store
        .load_run_execution_state(run_id)
        .unwrap()
        .unwrap();
    execution.state = AgentRunState::Executing;
    execution.pending_approval = None;
    execution.pending_input = None;
    summary.execution_state = Some(execution);
    let mut attempts = persistence_store.load_run_attempts(run_id).unwrap();
    let current_attempt = attempts.last_mut().unwrap();
    current_attempt.state = AgentRunState::Executing;
    current_attempt.completed_at = None;
    summary.attempts = Some(attempts);
    let summaries = BTreeMap::from([(run_id, summary)]);
    let sessions = persistence_store.load_sessions().unwrap().unwrap();
    persistence_store
        .save_state(DurableStateWrite {
            sessions: &sessions,
            workspaces: None,
            settings: None,
            workspace_configs: None,
            providers: None,
            usage: None,
            idempotency: None,
            run_summaries: Some(&summaries),
            run_runtime_configs: None,
            run_context_checkpoints: None,
            run_plans: None,
            run_messages: None,
            run_activities: None,
            filesystem_records: None,
            feed: None,
        })
        .unwrap();
    drop(persistence_store);

    let restored = InProcessBackend::new_persistent(&persistence).unwrap();
    assert!(restored.runs().unwrap().is_empty());
    assert_eq!(
        restored
            .persisted_runs()
            .unwrap()
            .get(&run_id)
            .unwrap()
            .snapshot
            .state,
        AgentRunState::Paused
    );
    let recovery_session_id = restored
        .persisted_runs()
        .unwrap()
        .get(&run_id)
        .unwrap()
        .snapshot
        .session_id;
    let restored_connection = restored.connect();
    negotiate_m3(&restored_connection);
    let metadata = restored_connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionSnapshotMetadata {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: recovery_session_id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionSnapshot(metadata)) =
        metadata.result.unwrap()
    else {
        panic!("unexpected metadata session snapshot response");
    };
    assert!(
        metadata
            .active_run
            .as_ref()
            .is_some_and(|projection| projection.messages.is_empty())
    );
    let initial = restored_connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::GetAgentSessionInitialState {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: recovery_session_id,
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionInitialState(initial)) =
        initial.result.unwrap()
    else {
        panic!("unexpected initial session state response");
    };
    assert_eq!(initial.cursor, initial.projection.latest_sequence);
    assert!(
        initial
            .projection
            .active_run
            .as_ref()
            .is_some_and(|projection| projection.messages.is_empty())
    );
    assert!(restored.runs().unwrap().is_empty());
    let page = restored_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessagePage {
            run_id,
            before_ordinal: None,
            limit: 10,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessagePage { messages, .. }) =
        page.result.unwrap()
    else {
        panic!("unexpected transcript page response");
    };
    assert!(!messages.is_empty());
    let first = messages.first().unwrap();
    assert!(first.content_bytes > 0);
    let content = restored_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunMessageContentRange {
            run_id,
            message_ordinal: first.ordinal,
            byte_offset: 0,
            length: u32::try_from(first.content_bytes.min(128)).unwrap(),
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunMessageContentRange { content, .. }) =
        content.result.unwrap()
    else {
        panic!("unexpected transcript content response");
    };
    assert!(!content.is_empty());
    let invalid_page = restored_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunTranscriptPage {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
            before_ordinal: None,
            limit: 0,
        },
    )));
    assert_eq!(
        invalid_page.result.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let transcript_page = restored_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunTranscriptPage {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
            before_ordinal: None,
            limit: MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
        messages,
        next_before,
        has_older,
        ..
    }) = transcript_page.result.unwrap()
    else {
        panic!("unexpected bounded transcript page response");
    };
    assert!(!messages.is_empty());
    assert!(
        messages
            .windows(2)
            .all(|pair| pair[0].ordinal < pair[1].ordinal)
    );
    assert_eq!(next_before, messages.first().map(|message| message.ordinal));
    assert!(!has_older);

    let projection = restored_connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::GetAgentRunSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            run_id,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunSnapshot(projection)) = projection.result.unwrap()
    else {
        panic!("unexpected lazily restored run snapshot response");
    };
    assert_eq!(projection.run.state, AgentRunState::Paused);
    assert!(!projection.messages.is_empty());
    assert!(restored.runs().unwrap().is_empty());
    let execution = restored
        .persistence
        .as_ref()
        .unwrap()
        .load_run_execution_state(run_id)
        .unwrap()
        .unwrap();
    assert_eq!(execution.state, AgentRunState::Paused);
    assert!(execution.pending_tool_execution.is_none());
    let events = restored_connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(recovery_session_id),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::SessionEvents { events, .. }) =
        events.result.unwrap()
    else {
        panic!("unexpected recovery event response");
    };
    assert!(events.iter().any(|event| matches!(
        &event.event,
        ServerEvent::Agent {
            event: AgentEvent::RunStateChanged {
                run_id: event_run_id,
                state: AgentRunState::Paused,
            }
        } if *event_run_id == run_id
    )));
    drop(restored);
    fs::remove_file(persistence).unwrap();
    fs::remove_dir_all(session_root_base).unwrap();
}

#[test]
fn m5_workspace_context_vcs_and_task_evidence_are_authoritative() {
    let root = workspace();
    fs::write(root.join("README.md"), "fn answer() {\n TODO\n}\n").unwrap();
    let git = |arguments: &[&str]| {
        assert!(
            Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .args(arguments)
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "loom@example.test"]);
    git(&["config", "user.name", "Loom Test"]);
    git(&["add", "--", "README.md"]);
    git(&["commit", "-qm", "initial"]);

    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate_m5(&connection);
    let workspace = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Context workspace".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        workspace.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Context session".to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        created.result.unwrap()
    else {
        panic!("unexpected session response");
    };
    let session_id = session.id;
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: root.display().to_string(),
            path: "repo".to_owned(),
            revision: None,
            reuse_local: false,
        },
    )));
    assert!(matches!(
        attached.result,
        Ok(ServerResponse::Repository(
            RepositoryResponse::SessionRepositoryAttached(_)
        ))
    ));
    let context = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::GetSessionContextFiles { session_id },
    )));
    assert!(matches!(
        context.result,
        Ok(ServerResponse::Filesystem(
            FilesystemResponse::ContextFiles { .. }
        ))
    ));
    let repositories = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::ListSessionRepositories { session_id },
    )));
    let ServerResponse::Repository(RepositoryResponse::SessionRepositories { repositories }) =
        repositories.result.unwrap()
    else {
        panic!("unexpected session repositories");
    };
    let vcs = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::GetSessionVcsStatus {
            session_id,
            repository_id: repositories[0].id,
        },
    )));
    assert!(matches!(
        vcs.result,
        Ok(ServerResponse::Repository(RepositoryResponse::VcsStatus(_)))
    ));

    let task = connection.request(RequestEnvelope::new(ClientRequest::Task(
        TaskRequest::StartSessionTask {
            session_id,
            spec: TaskSpec {
                kind: TaskKind::Test,
                label: "evidence fixture".to_owned(),
                command: if cfg!(windows) {
                    "cmd".to_owned()
                } else {
                    "printf".to_owned()
                },
                args: if cfg!(windows) {
                    vec!["/C".to_owned(), "ok".to_owned()]
                } else {
                    vec!["ok".to_owned()]
                },
                cwd: None,
                output_limit_bytes: Some(128),
                artifact_paths: Vec::new(),
            },
        },
    )));
    let task_id = match task.result.unwrap() {
        ServerResponse::Task(TaskResponse::TaskStarted(task)) => task.id,
        response => panic!("unexpected task response: {response:?}"),
    };
    for _ in 0..100 {
        let current = connection.request(RequestEnvelope::new(ClientRequest::Task(
            TaskRequest::GetSessionTask {
                session_id,
                task_id,
            },
        )));
        if let Ok(ServerResponse::Task(TaskResponse::Task(snapshot))) = current.result
            && matches!(
                snapshot.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            )
        {
            let evidence = connection.request(RequestEnvelope::new(ClientRequest::Task(
                TaskRequest::GetSessionTaskEvidence {
                    session_id,
                    task_id,
                },
            )));
            assert!(matches!(
                evidence.result,
                Ok(ServerResponse::Task(TaskResponse::TaskEvidence { .. }))
            ));
            fs::remove_dir_all(&backend.session_root_base).unwrap();
            fs::remove_dir_all(root).unwrap();
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("task evidence fixture did not finish");
}

#[test]
fn workspace_reconnect_feed_isolated_and_pruned_cursors_resync_to_workspace_snapshot() {
    let path = std::env::temp_dir().join(format!(
        "loom-server-workspace-feed-{}.db",
        WorkspaceId::new()
    ));
    let (workspace_a, workspace_b, session_a, session_b, previous_epoch) = {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        backend.set_event_retention(1).unwrap();
        let connection = backend.connect();
        negotiate(&connection);
        let create_workspace = |name: &str| {
            let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateWorkspace {
                    name: name.to_owned(),
                },
            )));
            let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
                response.result.unwrap()
            else {
                panic!("unexpected workspace response");
            };
            workspace.id
        };
        let workspace_a = create_workspace("Workspace feed A");
        let workspace_b = create_workspace("Workspace feed B");
        let create_session = |workspace_id, name: &str| {
            let response = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id,
                    name: name.to_owned(),
                },
            )));
            let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
                response.result.unwrap()
            else {
                panic!("unexpected session response");
            };
            session.id
        };
        let session_a = create_session(workspace_a, "A");
        let session_b = create_session(workspace_b, "B");
        for (session_id, label) in [(session_a, "A"), (session_b, "B")] {
            for revision in 1..=2 {
                connection
                    .request(RequestEnvelope::new(ClientRequest::Session(
                        SessionRequest::RenameAgentSession {
                            session_id,
                            name: format!("{label} {revision}"),
                        },
                    )))
                    .result
                    .unwrap();
            }
        }

        for workspace_id in [workspace_a, workspace_b] {
            let response = connection.request(RequestEnvelope::new(ClientRequest::Events(
                EventsRequest::GetSessionEvents {
                    activity_detail: loom_protocol::ActivityDetail::Full,
                    session_id: None,
                    workspace_id: Some(workspace_id),
                    after_sequence: None,
                    stream_epoch: None,
                },
            )));
            let ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
                workspace_id: returned_workspace,
                sessions,
                events,
                ..
            }) = response.result.unwrap()
            else {
                panic!("expected a snapshot after in-memory feed pruning");
            };
            assert_eq!(returned_workspace, workspace_id);
            assert_eq!(sessions.len(), 1);
            assert!(events.iter().all(|event| matches!(event,
                        WorkspaceFeedEvent::Session(event) if event.session_id == sessions[0].id)));
        }

        let ambiguous = connection.request(RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: Some(session_a),
                workspace_id: Some(workspace_a),
                after_sequence: None,
                stream_epoch: None,
            },
        )));
        assert!(ambiguous.result.is_err());
        let unknown = connection.request(RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: None,
                workspace_id: Some(WorkspaceId::new()),
                after_sequence: None,
                stream_epoch: None,
            },
        )));
        assert!(unknown.result.is_err());

        backend.flush().unwrap();
        let recovered = (
            workspace_a,
            workspace_b,
            session_a,
            session_b,
            backend.node_id.clone(),
        );
        backend.shutdown().unwrap();
        recovered
    };

    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let stale = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace_a),
            after_sequence: Some(EventSequence::new(1)),
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
        workspace_id,
        sessions,
        events,
        oldest_sequence,
        latest_sequence,
        stream_epoch: Some(current_epoch),
    }) = stale.result.unwrap()
    else {
        panic!("expected a workspace snapshot after persisted pruning");
    };
    assert_eq!(workspace_id, workspace_a);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session_a);
    assert!(events.iter().all(|event| matches!(event,
        WorkspaceFeedEvent::Session(event) if event.session_id == session_a)));
    assert!(!events.iter().any(|event| matches!(event,
        WorkspaceFeedEvent::Session(event) if event.session_id == session_b)));
    assert!(oldest_sequence <= latest_sequence);
    assert_ne!(current_epoch, previous_epoch);

    let events_b = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace_b),
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::WorkspaceEventsSnapshot {
        sessions,
        events,
        latest_sequence: global_cursor,
        stream_epoch: Some(current_epoch),
        ..
    }) = events_b.result.unwrap()
    else {
        panic!("expected a workspace snapshot after persisted pruning");
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session_b);
    assert!(events.iter().all(|event| matches!(event,
        WorkspaceFeedEvent::Session(event) if event.session_id == session_b)));

    let advanced_cursor = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace_a),
            after_sequence: Some(global_cursor),
            stream_epoch: Some(current_epoch),
        },
    )));
    assert!(matches!(
        advanced_cursor.result.unwrap(),
        ServerResponse::Events(EventsResponse::WorkspaceEvents{ events, .. }) if events.is_empty()
    ));

    fs::remove_file(path).unwrap();
}

#[test]
fn workspace_rename_and_config_changes_are_durable_workspace_events() {
    let path = std::env::temp_dir().join(format!(
        "loom-server-workspace-mutations-{}.db",
        WorkspaceId::new()
    ));
    let workspace_id = {
        let backend = InProcessBackend::new_persistent(&path).unwrap();
        let connection = backend.connect();
        negotiate(&connection);
        let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "Before rename".to_owned(),
            },
        )));
        let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
            created.result.unwrap()
        else {
            panic!("unexpected workspace response");
        };
        connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::RenameWorkspace {
                    workspace_id: workspace.id,
                    name: "After rename".to_owned(),
                },
            )))
            .result
            .unwrap();
        let config = WorkspaceConfig {
            revision: 7,
            ..WorkspaceConfig::default()
        };
        connection
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::SetWorkspaceConfigForWorkspace {
                    workspace_id: workspace.id,
                    config,
                },
            )))
            .result
            .unwrap();
        backend.flush().unwrap();
        let workspace_id = workspace.id;
        backend.shutdown().unwrap();
        workspace_id
    };

    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let response = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace_id),
            after_sequence: Some(EventSequence::default()),
            stream_epoch: None,
        },
    )));
    let ServerResponse::Events(EventsResponse::WorkspaceEvents {
        workspace_id: returned,
        events,
        ..
    }) = response.result.unwrap()
    else {
        panic!("expected workspace event batch");
    };
    assert_eq!(returned, workspace_id);
    assert_eq!(events.len(), 2);
    assert!(
        matches!(events[0], WorkspaceFeedEvent::Workspace(WorkspaceEventEnvelope {
        event: WorkspaceEvent::Renamed { ref name }, ..
    }) if name == "After rename")
    );
    assert!(matches!(
        events[1],
        WorkspaceFeedEvent::Workspace(WorkspaceEventEnvelope {
            event: WorkspaceEvent::ConfigChanged { revision: 7 },
            ..
        })
    ));
    fs::remove_file(path).unwrap();
}

#[test]
fn workspace_event_requests_require_workspace_event_capability() {
    let path = std::env::temp_dir().join(format!(
        "loom-server-workspace-feed-capability-{}.db",
        WorkspaceId::new()
    ));
    let backend = InProcessBackend::new_persistent(&path).unwrap();
    let writer = backend.connect();
    negotiate(&writer);
    let created = writer.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Before".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        created.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    writer
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::RenameWorkspace {
                workspace_id: workspace.id,
                name: "After".to_owned(),
            },
        )))
        .result
        .unwrap();

    let limited = backend.connect();
    let limited_capabilities = CapabilitySet::new([Capability::SubscribeSessionEvents]);
    let negotiated = limited.request(RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: limited_capabilities,
        }),
    ));
    assert!(matches!(
        negotiated.result,
        Ok(ServerResponse::Control(ControlResponse::Negotiated(_)))
    ));
    let unsupported_events = limited.request(RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace.id),
            after_sequence: Some(EventSequence::default()),
            stream_epoch: None,
        }),
    ));
    assert_eq!(
        unsupported_events.result.unwrap_err().code,
        ErrorCode::CapabilityDenied
    );

    let current = backend.connect();
    negotiate(&current);
    let current_events = current.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace.id),
            after_sequence: Some(EventSequence::default()),
            stream_epoch: None,
        },
    )));
    assert!(matches!(current_events.result.unwrap(),
        ServerResponse::Events(EventsResponse::WorkspaceEvents{ events, .. })
            if matches!(events.as_slice(), [WorkspaceFeedEvent::Workspace(_)])));
    fs::remove_file(path).unwrap();
}

/// A session whose single attached repository is a clone of a bare `origin`, so
/// a test can advance the remote after the clone and read what the next run
/// reports about the base it is pinned to.
struct SessionCheckoutFixture {
    temp: PathBuf,
    source: PathBuf,
    origin: PathBuf,
    branch: String,
    checkout: PathBuf,
    backend: Arc<InProcessBackend>,
    connection: InProcessConnection,
    session_id: AgentSessionId,
}

impl SessionCheckoutFixture {
    fn shutdown(self) {
        let session_root_base = self.backend.session_root_base.clone();
        self.backend.shutdown().unwrap();
        fs::remove_dir_all(&session_root_base).unwrap();
        fs::remove_dir_all(&self.temp).unwrap();
        fs::remove_dir_all(&self.source).unwrap();
    }

    /// Adds one commit to the default branch of the bare origin through a
    /// second clone, so the checkout falls behind by exactly one commit without
    /// any network access.
    fn advance_origin(&self) {
        let work = self.temp.join("upstream");
        git_in(
            &self.temp,
            &[
                "clone",
                "-q",
                self.origin.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        commit_file(
            &work,
            "upstream.txt",
            "upstream change\n",
            "upstream change",
        );
        git_in(&work, &["push", "-q", "origin", &self.branch]);
    }

    /// Attaches the same bare origin a second time, so the session no longer
    /// exposes exactly one repository.
    fn attach_second_repository(&self) {
        let attached = self
            .connection
            .request(RequestEnvelope::new(ClientRequest::Repository(
                RepositoryRequest::AttachSessionRepository {
                    session_id: self.session_id,
                    source: self.origin.display().to_string(),
                    path: "repo-again".to_owned(),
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
    }

    /// Starts one agent run and returns the repository instructions it was
    /// persisted with.
    fn run_repository_instructions(&self) -> String {
        let started = self
            .connection
            .request(RequestEnvelope::new(ClientRequest::Run(
                RunRequest::StartSessionAgentRun {
                    session_id: self.session_id,
                    task: "report the base".to_owned(),
                    model: Some(ModelId::new("deterministic/demo")),
                    thinking: None,
                    system_instructions: None,
                    repository_instructions: Some("Keep changes focused.".to_owned()),
                },
            )));
        let run_id = match started.result.unwrap() {
            ServerResponse::Run(RunResponse::AgentRunStarted(snapshot)) => snapshot.id,
            response => panic!("unexpected run response: {response:?}"),
        };
        self.backend
            .persistence
            .as_ref()
            .unwrap()
            .load_run_runtime_config(run_id)
            .unwrap()
            .expect("the started run should be persisted with its runtime config")
            .repository_instructions
            .expect("the run should carry repository instructions")
    }
}

fn session_checkout_fixture() -> SessionCheckoutFixture {
    let temp = workspace();
    let source = git_repository();
    let branch = git_output(&source, &["branch", "--show-current"]);
    let origin = temp.join("origin.git");
    git_in(&temp, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git_in(
        &source,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git_in(&source, &["push", "-q", "origin", &branch]);
    // Record the remote default branch the way a clone would, so the refresh
    // resolves it from the first fetch onwards.
    git_in(
        &origin,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );

    let backend = InProcessBackend::new_persistent(temp.join("state.sqlite")).unwrap();
    let connection = backend.connect();
    negotiate(&connection);
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Pinned base".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        created.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "Pinned base".to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        created.result.unwrap()
    else {
        panic!("unexpected session response");
    };
    let session_id = session.id;
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: origin.display().to_string(),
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
    let checkout = connection
        .session_filesystem(session_id)
        .unwrap()
        .root()
        .join("repo");

    SessionCheckoutFixture {
        temp,
        source,
        origin,
        branch,
        checkout,
        backend,
        connection,
        session_id,
    }
}

#[test]
fn run_repository_instructions_report_how_far_the_checkout_fell_behind() {
    let fixture = session_checkout_fixture();
    fixture.advance_origin();

    let instructions = fixture.run_repository_instructions();

    assert!(
        instructions.contains("Keep changes focused."),
        "the client instructions should be preserved: {instructions}"
    );
    assert!(
        instructions.contains(&format!("origin/{} is 1 commit ahead at", fixture.branch)),
        "the run should be told how stale its pinned base is: {instructions}"
    );
    fixture.shutdown();
}

#[test]
fn run_repository_instructions_report_an_unknown_base_when_the_refresh_fails() {
    let fixture = session_checkout_fixture();
    // The remote the session checkout was cloned from is no longer reachable,
    // so the bounded refresh cannot resolve the default-branch tip.
    git_in(
        &fixture.checkout,
        &["remote", "set-url", "origin", "/nonexistent/loom-origin"],
    );

    let instructions = fixture.run_repository_instructions();

    assert!(
        instructions.contains("Keep changes focused."),
        "the run must still start with its instructions: {instructions}"
    );
    assert!(
        instructions.contains(
            "could not be refreshed, so the base's drift from its default branch is unknown"
        ),
        "an unreachable remote should be reported as unknown drift: {instructions}"
    );
    fixture.shutdown();
}

#[test]
fn run_repository_instructions_omit_the_base_note_for_several_repositories() {
    let fixture = session_checkout_fixture();
    fixture.advance_origin();
    fixture.attach_second_repository();

    let instructions = fixture.run_repository_instructions();

    assert_eq!(instructions, "Keep changes focused.");
    fixture.shutdown();
}

#[test]
fn run_repository_instructions_omit_the_base_note_without_an_origin() {
    let fixture = session_checkout_fixture();
    fixture.advance_origin();
    // Without an `origin` there is no default branch to be pinned against, so
    // the run starts without a freshness note.
    git_in(&fixture.checkout, &["remote", "remove", "origin"]);

    let instructions = fixture.run_repository_instructions();

    assert_eq!(instructions, "Keep changes focused.");
    fixture.shutdown();
}

/// Creates a workspace with one session in it and returns the session id.
fn cached_clone_session(connection: &InProcessConnection, name: &str) -> AgentSessionId {
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: name.to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(space)) =
        created.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: space.id,
            name: name.to_owned(),
        },
    )));
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
        created.result.unwrap()
    else {
        panic!("unexpected session response");
    };
    session.id
}

/// Attaches `source` to `session_id` as a cached clone and returns the response.
fn attach_cached_clone(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
    source: &str,
    path: &str,
    revision: Option<&str>,
) -> Result<SessionRepository> {
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id,
            source: source.to_owned(),
            path: path.to_owned(),
            revision: revision.map(str::to_owned),
            reuse_local: true,
        },
    )));
    match attached.result {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositoryAttached(
            repository,
        ))) => Ok(repository),
        Ok(other) => panic!("unexpected attach response: {other:?}"),
        Err(error) => Err(error),
    }
}

/// A session whose node clone cache holds a mirror of a GitHub-shaped clone URL.
struct CachedCloneFixture {
    temp: PathBuf,
    source: PathBuf,
    origin: PathBuf,
    branch: String,
    url: String,
    mirror: PathBuf,
    backend: Arc<InProcessBackend>,
    connection: InProcessConnection,
    session_id: AgentSessionId,
}

/// `mirror_origin` is the URL the mirror's own `origin` is set to, or `None` for
/// the local bare repository the fixture creates: the local one is reachable, so
/// a reuse of the mirror can be refreshed without the network.
fn cached_clone_fixture(url: &str, mirror_origin: Option<&str>) -> CachedCloneFixture {
    let temp = workspace();
    let source = git_repository();
    let branch = git_output(&source, &["branch", "--show-current"]);
    let origin = temp.join("origin.git");
    git_in(&temp, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git_in(
        &source,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git_in(&source, &["push", "-q", "origin", &branch]);
    // Record the remote default branch the way a clone does, so the mirror
    // refresh resolves it from the first fetch onwards.
    git_in(
        &origin,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );

    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let mirror = backend.repository_mirror_path(url).unwrap();
    GitService::create_mirror(
        &source,
        &mirror,
        &mirror_origin.map_or_else(|| origin.display().to_string(), str::to_owned),
    )
    .unwrap();
    backend
        .register_cloned_repository(&ClonedRepository {
            full_name: "owner/cached".to_owned(),
            clone_url: url.to_owned(),
            branch: Some(branch.clone()),
            last_used_at: Timestamp::from_unix_millis(1),
        })
        .unwrap();
    let session_id = cached_clone_session(&connection, "Cached clone");

    CachedCloneFixture {
        temp,
        source,
        origin,
        branch,
        url: url.to_owned(),
        mirror,
        backend,
        connection,
        session_id,
    }
}

impl CachedCloneFixture {
    /// Revision the mirror's own head points at, which is the tip a checkout
    /// cloned from the mirror starts at.
    fn mirror_revision(&self) -> String {
        git_output(&self.mirror, &["rev-parse", "HEAD"])
    }

    /// Commits one more file on the bare origin through a second clone, so the
    /// remote advances after the mirror was created, without any network access.
    fn advance_origin(&self) -> String {
        let work = self.temp.join("upstream");
        git_in(
            &self.temp,
            &[
                "clone",
                "-q",
                self.origin.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        commit_file(
            &work,
            "upstream.txt",
            "upstream change\n",
            "upstream change",
        );
        git_in(&work, &["push", "-q", "origin", &self.branch]);
        git_output(&work, &["rev-parse", "HEAD"])
    }

    fn checkout(&self, path: &str) -> PathBuf {
        self.connection
            .session_filesystem(self.session_id)
            .unwrap()
            .root()
            .join(path)
    }

    fn recorded_refresh(&self) -> Option<CachedMirrorRefresh> {
        self.backend.mirror_refresh(&self.url).unwrap()
    }

    fn shutdown(self) {
        self.backend.shutdown().unwrap();
        fs::remove_dir_all(&self.temp).unwrap();
        fs::remove_dir_all(&self.source).unwrap();
        let _ = fs::remove_dir_all(&self.mirror);
    }
}

#[test]
fn reusing_a_cached_clone_refreshes_the_mirror_before_the_checkout_is_created() {
    let fixture = cached_clone_fixture("https://github.com/owner/cached.git", None);
    let frozen = fixture.mirror_revision();
    // The remote advances after the mirror was created, which is exactly the tip
    // a frozen mirror would hand to this session.
    let advanced = fixture.advance_origin();
    assert_ne!(advanced, frozen);

    let repository = attach_cached_clone(
        &fixture.connection,
        fixture.session_id,
        &fixture.url,
        "repo",
        None,
    )
    .expect("reusing a mirror should attach the session repository");

    assert_eq!(
        repository.revision.as_deref(),
        Some(advanced.as_str()),
        "the checkout should start from the refreshed tip"
    );
    assert_eq!(
        git_output(&fixture.checkout("repo"), &["rev-parse", "HEAD"]),
        advanced
    );
    // The mirror itself moved too, so the next session does not fall back to the
    // tip the mirror was created from either.
    assert_eq!(fixture.mirror_revision(), advanced);

    let recorded = fixture
        .recorded_refresh()
        .expect("a successful refresh is recorded beside the mirror");
    assert_eq!(recorded.revision.as_deref(), Some(advanced.as_str()));
    assert_eq!(
        recorded.default_branch.as_deref(),
        Some(fixture.branch.as_str())
    );
    assert!(
        recorded.age_millis(Timestamp::now()) < 60_000,
        "the recorded refresh should be the one this attach performed"
    );

    fixture.shutdown();
}

#[test]
fn a_failed_mirror_refresh_still_attaches_and_reports_unknown_freshness() {
    let fixture = cached_clone_fixture(
        "https://github.com/owner/cached.git",
        Some("/nonexistent/loom-origin"),
    );
    let frozen = fixture.mirror_revision();

    // A revision the mirror already holds, so a refresh that did not run still
    // leaves the mirror usable.
    let repository = attach_cached_clone(
        &fixture.connection,
        fixture.session_id,
        &fixture.url,
        "repo",
        Some(&frozen),
    )
    .expect("an unreachable mirror remote must not fail the attach");
    assert_eq!(repository.revision.as_deref(), Some(frozen.as_str()));

    // A refresh that failed records no freshness, so nothing claims the mirror's
    // cached tip is the current upstream tip.
    assert_eq!(fixture.recorded_refresh(), None);
    let resolved = fixture
        .connection
        .resolve_reusable_mirror(&fixture.url, "cached", None)
        .unwrap()
        .expect("the mirror is still reusable");
    assert!(resolved.freshness.is_unknown());
    assert!(
        resolved
            .freshness
            .summary(Timestamp::now())
            .contains("reused, freshness unknown"),
        "{resolved:?}"
    );

    fixture.shutdown();
}

#[test]
fn a_stale_cached_mirror_is_not_reused_for_the_next_session() {
    let source = git_repository();
    let branch = git_output(&source, &["branch", "--show-current"]);
    let url = source.display().to_string();

    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let mirror = backend.repository_mirror_path(&url).unwrap();
    GitService::create_mirror(&source, &mirror, "/nonexistent/loom-origin").unwrap();
    let frozen = git_output(&mirror, &["rev-parse", "HEAD"]);
    // The mirror is recorded as last refreshed beyond the reuse limit.
    let stale = Timestamp::from_unix_millis(
        Timestamp::now()
            .as_unix_millis()
            .saturating_sub(25 * 60 * 60 * 1000),
    );
    backend
        .record_mirror_refresh(&CachedMirrorRefresh {
            clone_url: url.clone(),
            refreshed_at: stale,
            default_branch: Some(branch.clone()),
            revision: Some(frozen.clone()),
        })
        .unwrap();
    backend
        .register_cloned_repository(&ClonedRepository {
            full_name: "cached".to_owned(),
            clone_url: url.clone(),
            branch: Some(branch),
            last_used_at: stale,
        })
        .unwrap();
    // The repository advances after the mirror was created, so a checkout cloned
    // from the mirror would start from the older tip.
    commit_file(&source, "later.txt", "later\n", "later change");
    let advanced = git_output(&source, &["rev-parse", "HEAD"]);
    assert_ne!(advanced, frozen);
    let session_id = cached_clone_session(&connection, "Stale clone");

    let repository = attach_cached_clone(&connection, session_id, &url, "repo", None)
        .expect("the attach should clone from the source instead");

    assert_eq!(repository.revision.as_deref(), Some(advanced.as_str()));
    let checkout = connection
        .session_filesystem(session_id)
        .unwrap()
        .root()
        .join("repo");
    assert_eq!(git_output(&checkout, &["rev-parse", "HEAD"]), advanced);
    // The stale mirror was not used, so its record still describes the refresh
    // that happened a day and an hour ago: the refresh this attach runs for the
    // mirror itself cannot reach its origin either.
    assert_eq!(
        backend.mirror_refresh(&url).unwrap().unwrap().refreshed_at,
        stale
    );

    backend.shutdown().unwrap();
    fs::remove_dir_all(&source).unwrap();
    let _ = fs::remove_dir_all(&mirror);
}

/// One workspace with two sessions, as a lifecycle feed client sees it.
fn lifecycle_feed_fixture() -> (
    Arc<InProcessBackend>,
    InProcessConnection,
    WorkspaceId,
    AgentSessionId,
    AgentSessionId,
) {
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::CreateWorkspace {
            name: "Lifecycle feed".to_owned(),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) =
        created.result.unwrap()
    else {
        panic!("unexpected workspace response");
    };
    let create_session = |name: &str| {
        let created = connection.request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: workspace.id,
                name: name.to_owned(),
            },
        )));
        let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) =
            created.result.unwrap()
        else {
            panic!("unexpected session response");
        };
        session.id
    };
    let first = create_session("First");
    let second = create_session("Second");
    (backend, connection, workspace.id, first, second)
}

/// Reads the lifecycle feed the way the project tree does.
type LifecycleFeedPage = (
    Vec<loom_protocol::ServerEventEnvelope>,
    Option<Vec<loom_core::AgentSessionSnapshot>>,
    EventSequence,
);

fn read_lifecycle_feed(
    connection: &InProcessConnection,
    workspace_id: WorkspaceId,
    after_sequence: Option<EventSequence>,
    stream_epoch: Option<String>,
) -> LifecycleFeedPage {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetWorkspaceSessionEvents {
            workspace_id,
            after_sequence,
            stream_epoch,
        },
    )));
    match response.result {
        Ok(ServerResponse::Events(EventsResponse::WorkspaceSessionEvents {
            workspace_id: returned,
            events,
            sessions,
            latest_sequence,
            next_after_sequence,
            stream_epoch,
        })) => {
            assert_eq!(returned, workspace_id);
            assert_eq!(next_after_sequence, None, "a small feed fits one page");
            assert!(stream_epoch.is_some(), "the answer names the epoch it read");
            assert!(
                events.iter().all(|event| event.sequence <= latest_sequence),
                "the head is behind an event the page carries"
            );
            (events, sessions, latest_sequence)
        }
        Err(error) => panic!("the lifecycle feed failed: {error}"),
        Ok(response) => panic!("unexpected response: {response:?}"),
    }
}

/// The lifecycle feed follows a workspace's catalog: a first read carries it,
/// and later reads carry only the changes another client made.
#[test]
fn workspace_lifecycle_feed_reports_catalog_changes_only() {
    let (backend, connection, workspace_id, first, second) = lifecycle_feed_fixture();

    let (events, catalog, cursor) = read_lifecycle_feed(&connection, workspace_id, None, None);
    let catalog = catalog.expect("a first read carries the catalog");
    assert_eq!(catalog.len(), 2, "the catalog lists both sessions");
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            loom_protocol::ServerEvent::AgentSessionCreated { snapshot } if snapshot.id == first
        )),
        "the first read carries the session creation events: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| lifecycle_event_is_reported(&event.event)),
        "a first read carries an event no catalog reader renders: {events:?}"
    );

    // A rename another client makes is the only thing the next page carries.
    connection
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::RenameAgentSession {
                session_id: first,
                name: "Renamed elsewhere".to_owned(),
            },
        )))
        .result
        .unwrap();
    let (events, catalog, next_cursor) =
        read_lifecycle_feed(&connection, workspace_id, Some(cursor), None);
    assert!(catalog.is_none(), "an incremental page carries no catalog");
    assert_eq!(events.len(), 1, "unexpected events: {events:?}");
    assert!(
        matches!(
            &events[0].event,
            loom_protocol::ServerEvent::AgentSessionRenamed { session_id, name, .. }
                if *session_id == first && name == "Renamed elsewhere"
        ),
        "the page did not carry the rename: {events:?}"
    );
    assert!(next_cursor > cursor);

    // Archiving is reported so the client can drop the row, and a resync reports
    // the same session as archived instead of hiding it.
    connection
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::ArchiveAgentSession { session_id: second },
        )))
        .result
        .unwrap();
    let (events, _, after_archive) =
        read_lifecycle_feed(&connection, workspace_id, Some(next_cursor), None);
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            loom_protocol::ServerEvent::AgentSessionArchived { session_id } if *session_id == second
        )),
        "the archive was not reported: {events:?}"
    );
    let (_, catalog, _) = read_lifecycle_feed(&connection, workspace_id, Some(after_archive), None);
    assert!(catalog.is_none(), "an up-to-date read carries no catalog");
    let (_, catalog, _) = read_lifecycle_feed(&connection, workspace_id, None, None);
    let catalog = catalog.expect("a first read carries the catalog");
    assert!(
        catalog
            .iter()
            .any(|session| session.id == second && session.state == AgentSessionState::Archived),
        "a resync must report the archived session as archived: {catalog:?}"
    );

    backend.shutdown().unwrap();
}

/// A run streams its transcript into the workspace feed, but the lifecycle feed
/// a session tree reads carries none of it.
#[test]
fn workspace_lifecycle_feed_omits_run_content() {
    let (backend, connection, workspace_id, first, _) = lifecycle_feed_fixture();
    let (_, _, cursor) = read_lifecycle_feed(&connection, workspace_id, None, None);

    let started = connection.request(RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRun {
            session_id: first,
            task: "say something".to_owned(),
            model: Some(ModelId::new("deterministic/demo")),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        },
    )));
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = started.result.unwrap() else {
        panic!("unexpected run response");
    };
    await_settled_run(&connection, run.id);

    // The session's own stream carries the run's events, which is what the
    // lifecycle feed has to leave out.
    let session_events = connection.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: Some(first),
            workspace_id: None,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    let session_event_count = match session_events.result.unwrap() {
        ServerResponse::Events(EventsResponse::SessionEvents { events, .. })
        | ServerResponse::Events(EventsResponse::SessionEventsSnapshot { events, .. }) => {
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event.event, loom_protocol::ServerEvent::Agent { .. })),
                "the run produced no session events to filter"
            );
            events.len()
        }
        response => panic!("unexpected response: {response:?}"),
    };
    let (events, _, _) = read_lifecycle_feed(&connection, workspace_id, Some(cursor), None);
    assert!(
        session_event_count > events.len(),
        "the lifecycle feed carried as much as the session stream"
    );
    assert!(
        events
            .iter()
            .all(|event| lifecycle_event_is_reported(&event.event)),
        "the lifecycle feed carried run content: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            loom_protocol::ServerEvent::AgentSessionStateChanged { .. }
        )),
        "the run's session state changes belong in the feed: {events:?}"
    );

    backend.shutdown().unwrap();
}

/// A client that cannot reach the cursor it holds is given the catalog instead,
/// and a connection without the workspace event capability is refused.
#[test]
fn workspace_lifecycle_feed_resynchronizes_and_requires_the_capability() {
    let (backend, connection, workspace_id, first, _) = lifecycle_feed_fixture();
    let (_, _, cursor) = read_lifecycle_feed(&connection, workspace_id, None, None);

    // A worker under a new instance identity: the cursor describes another
    // stream, so the answer is the catalog the client rebuilds its tree from.
    let (events, catalog, head) = read_lifecycle_feed(
        &connection,
        workspace_id,
        Some(cursor),
        Some("a-previous-node".to_owned()),
    );
    assert!(events.is_empty(), "a resync repeats no events: {events:?}");
    let catalog = catalog.expect("a resync carries the catalog");
    assert!(catalog.iter().any(|session| session.id == first));
    assert!(head >= cursor);

    // A connection that did not negotiate the workspace event capability may
    // not read the feed at all.
    let limited = backend.connect();
    let negotiated = limited.request(RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Control(ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: CapabilitySet::new([Capability::SubscribeSessionEvents]),
        }),
    ));
    assert!(negotiated.result.is_ok());
    let refused = limited.request(RequestEnvelope::new(ClientRequest::Events(
        EventsRequest::GetWorkspaceSessionEvents {
            workspace_id,
            after_sequence: None,
            stream_epoch: None,
        },
    )));
    assert_eq!(
        refused.result.unwrap_err().code,
        ErrorCode::CapabilityDenied,
        "the lifecycle feed must need the workspace event capability"
    );

    backend.shutdown().unwrap();
}

/// The events a session tree is built from, as the feed reports them.
fn lifecycle_event_is_reported(event: &loom_protocol::ServerEvent) -> bool {
    matches!(
        event,
        loom_protocol::ServerEvent::AgentSessionCreated { .. }
            | loom_protocol::ServerEvent::AgentSessionStateChanged { .. }
            | loom_protocol::ServerEvent::AgentSessionForked { .. }
            | loom_protocol::ServerEvent::AgentSessionRenamed { .. }
            | loom_protocol::ServerEvent::AgentSessionGoalChanged { .. }
            | loom_protocol::ServerEvent::AgentSessionTitleSourceChanged { .. }
            | loom_protocol::ServerEvent::AgentSessionArchived { .. }
            | loom_protocol::ServerEvent::AgentSessionRestored { .. }
            | loom_protocol::ServerEvent::ProjectAgentCreated { .. }
            | loom_protocol::ServerEvent::ProjectAgentUpdated { .. }
            | loom_protocol::ServerEvent::ProjectTaskUpdated { .. }
            | loom_protocol::ServerEvent::ProjectChildWorktreeUpdated { .. }
    )
}
