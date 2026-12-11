#[cfg(not(target_family = "wasm"))]
use super::transport_failure_stage;
use super::{
    ACTIVE_BACKEND_NODE_ENTRY_ID, SessionSourceChoice, SessionSourceDialogPurpose,
    WorkerConnectionStage, WorkerConnectionState, WorkerNodeEntry, adjusted_cpu_pulse_threshold,
    adjusted_project_agent_concurrency, assigned_node_id, classify_connectivity_failure,
    connection_placeholder, endpoint_is_remote, format_worker_node_resources,
    format_worker_node_resources_compact, initial_worker_nodes, is_ssh_worker_url,
    local_source_available, mark_worker_connection_failed, merge_node_sessions,
    next_severe_load_streak, order_session_nodes, project_child_control_actions,
    project_snapshot_has_unloaded_agent_sessions, remove_worker_node_entry, safe_worker_url_label,
    session_id_for_request, session_status_pill, source_choice_is_allowed,
    source_dialog_initial_state, transition_worker_connection_to_connecting, uncovered_session_ids,
    update_worker_node_status, validate_model_for_node, worker_connection_failure_detail,
    worker_node_display_name, worker_url_embeds_credential,
};
use loom_core::{
    AgentSessionId, AgentSessionSnapshot, AgentSessionState, CapabilitySet, EventSequence, RunId,
    Timestamp, WorkspaceId,
};
use loom_core::{ErrorCode, LoomError};
use loom_model::ModelId;
use loom_protocol::{
    ClientRequest, EventsRequest, FilesystemRequest, ProjectChildControlAction, RepositoryRequest,
    RunRequest, SessionRequest, TaskRequest, TerminalRequest, UsageRequest, WorkerNodeResources,
    WorkerNodeStatus, WorkspaceRequest,
};
use std::collections::BTreeMap;

fn node(id: u64, is_local: bool) -> WorkerNodeEntry {
    WorkerNodeEntry {
        id,
        status: WorkerNodeStatus {
            node_id: format!("node-{id}"),
            name: format!("Node {id}"),
            online: true,
            capabilities: CapabilitySet::default(),
            resources: WorkerNodeResources {
                cpu_count: 0,
                cpu_usage_percent: None,
                memory_usage_percent: None,
                memory_total_bytes: None,
                memory_available_bytes: None,
                disk_total_bytes: None,
                disk_available_bytes: None,
            },
        },
        is_local,
        remote_startup: false,
        url: (!is_local).then(|| format!("ws://worker-{id}/ws")),
        connection: None,
        connection_state: if is_local {
            WorkerConnectionState::Connected
        } else {
            WorkerConnectionState::Disconnected
        },
        connection_detail: None,
        severe_load_streak: 0,
    }
}

#[test]
fn connection_error_details_are_actionable_and_do_not_echo_tokens() {
    let invalid_url = worker_connection_failure_detail(
        WorkerConnectionStage::Transport,
        &LoomError::invalid_request("invalid url with secret-token"),
        Some("secret-token"),
    );
    assert!(invalid_url.contains("Invalid worker URL"));
    assert!(!invalid_url.contains("secret-token"));

    let refused = worker_connection_failure_detail(
        WorkerConnectionStage::Transport,
        &LoomError::new(ErrorCode::Internal, "connection refused", true),
        None,
    );
    assert!(refused.contains("server is running"));

    let timeout = worker_connection_failure_detail(
        WorkerConnectionStage::Transport,
        &LoomError::new(ErrorCode::DeadlineExceeded, "timeout", true),
        None,
    );
    assert!(timeout.contains("timed out"));

    let authentication = worker_connection_failure_detail(
        WorkerConnectionStage::Transport,
        &LoomError::new(ErrorCode::AuthenticationFailed, "denied", false),
        None,
    );
    assert!(authentication.contains("access token"));

    let negotiation = worker_connection_failure_detail(
        WorkerConnectionStage::Negotiation,
        &LoomError::new(ErrorCode::UnsupportedProtocol, "mismatch", false),
        None,
    );
    assert!(negotiation.contains("protocol negotiation failed"));

    let status = worker_connection_failure_detail(
        WorkerConnectionStage::Status,
        &LoomError::new(ErrorCode::Internal, "bad status", false),
        None,
    );
    assert!(status.contains("status request failed"));

    let credential = worker_connection_failure_detail(
        WorkerConnectionStage::CredentialSave,
        &LoomError::new(
            ErrorCode::Persistence,
            "could not persist secret%2Fvalue",
            false,
        ),
        Some("secret/value"),
    );
    assert!(credential.contains("could not save reconnect credentials"));
    assert!(!credential.contains("secret/value"));
    assert!(!credential.contains("secret%2Fvalue"));

    let credential_read = worker_connection_failure_detail(
        WorkerConnectionStage::CredentialRead,
        &LoomError::new(ErrorCode::AuthenticationRequired, "missing", false),
        None,
    );
    assert!(credential_read.contains("OS credential store"));

    let bootstrap_save = worker_connection_failure_detail(
        WorkerConnectionStage::BootstrapSave,
        &LoomError::new(ErrorCode::Persistence, "failed with secret", false),
        Some("secret"),
    );
    assert!(bootstrap_save.contains("browser could not save"));
    assert!(!bootstrap_save.contains("secret"));

    let input = worker_connection_failure_detail(
        WorkerConnectionStage::InputValidation,
        &LoomError::invalid_request("empty input"),
        None,
    );
    assert!(input.contains("Enter the worker URL"));
    let cancelled = worker_connection_failure_detail(
        WorkerConnectionStage::Negotiation,
        &LoomError::new(ErrorCode::RequestCancelled, "closed", false),
        None,
    );
    assert!(cancelled.contains("before negotiation completed"));
    let cancelled_status = worker_connection_failure_detail(
        WorkerConnectionStage::Status,
        &LoomError::new(ErrorCode::RequestCancelled, "closed", false),
        None,
    );
    assert!(cancelled_status.contains("before returning status"));
    let token = worker_connection_failure_detail(
        WorkerConnectionStage::Transport,
        &LoomError::invalid_request("invalid bearer token"),
        None,
    );
    assert!(token.contains("unsupported characters"));
    let timeout_text = worker_connection_failure_detail(
        WorkerConnectionStage::Negotiation,
        &LoomError::new(ErrorCode::Internal, "gateway timeout", false),
        None,
    );
    assert!(timeout_text.contains("timed out"));
    #[cfg(target_family = "wasm")]
    let bootstrap_stage = worker_connection_failure_detail(
        WorkerConnectionStage::Bootstrap,
        &LoomError::new(ErrorCode::Internal, "failed with secret", false),
        Some("secret"),
    );
    #[cfg(target_family = "wasm")]
    {
        assert!(bootstrap_stage.contains("could not open its workspace"));
        assert!(!bootstrap_stage.contains("secret"));
    }

    let local_install = worker_connection_failure_detail(
        WorkerConnectionStage::LocalProvision,
        &LoomError::new(
            ErrorCode::ProviderUnavailable,
            "download of 'https://example/loom-server' failed with HTTP 500",
            true,
        ),
        None,
    );
    assert!(
        local_install.contains("Installing a worker on this machine failed"),
        "{local_install}"
    );
    assert!(local_install.contains("HTTP 500"), "{local_install}");
    assert!(!local_install.contains("WebSocket"), "{local_install}");
}

/// An SSH worker fails while Loom provisions the host or opens the tunnel, so
/// the reason `ssh` printed reaches the settings pane instead of the
/// WebSocket-oriented copy. `Connection refused` must not be rewritten as a
/// worker that is not running: on this path it is an unreachable SSH host.
#[cfg(not(target_family = "wasm"))]
#[test]
fn ssh_worker_failures_report_the_ssh_reason() {
    assert_eq!(
        transport_failure_stage("ssh://bjorn@localhost"),
        WorkerConnectionStage::SshProvision
    );
    assert_eq!(
        transport_failure_stage("wss://worker.example/ws"),
        WorkerConnectionStage::Transport
    );
    let error = LoomError::new(
        ErrorCode::ProviderUnavailable,
        "Probing the host on bjorn@localhost failed: bjorn@localhost is not reachable over SSH \
         (ssh: connect to host localhost port 22: Connection refused)",
        false,
    );
    let detail = worker_connection_failure_detail(
        transport_failure_stage("ssh://bjorn@localhost"),
        &error,
        None,
    );
    assert!(detail.contains("SSH worker setup failed"), "{detail}");
    assert!(
        detail.contains("bjorn@localhost is not reachable over SSH"),
        "{detail}"
    );
    assert!(!detail.contains("server is running"), "{detail}");
    assert!(!detail.contains("WebSocket"), "{detail}");
}

/// The status banner's connectivity copy is the worker-connection detail the
/// settings pane already uses, so the same failure reads the same way in both
/// places, and the internal code never reaches the headline.
#[test]
fn connectivity_copy_reuses_the_worker_connection_vocabulary_without_codes() {
    let error = LoomError::new(ErrorCode::ProviderUnavailable, "connection refused", true);
    let failure = classify_connectivity_failure(&error).expect("a transport failure");
    let detail = failure.detail(&error);
    assert!(
        detail.starts_with(&worker_connection_failure_detail(
            WorkerConnectionStage::Transport,
            &error,
            None
        )),
        "the banner invented its own wording: {detail}"
    );
    assert!(detail.ends_with("Loom is reconnecting automatically."));
    assert!(!detail.contains(&error.code.to_string()));
    assert!(!detail.contains("connection refused"));
}

#[test]
fn ssh_worker_urls_are_deploy_targets_not_transports() {
    assert!(is_ssh_worker_url("ssh://dev@box"));
    assert!(is_ssh_worker_url("ssh://dev@box:2222"));
    assert!(!is_ssh_worker_url("wss://worker.example/ws"));
    assert!(!is_ssh_worker_url("ws://127.0.0.1:8765/ws"));
    assert!(!is_ssh_worker_url("dev@box"));
}

#[test]
fn duplicate_connection_attempts_are_blocked_and_url_labels_hide_credentials() {
    let mut state = WorkerConnectionState::Connecting;
    assert!(transition_worker_connection_to_connecting(&mut state, false).is_err());
    assert_eq!(state, WorkerConnectionState::Connecting);

    state = WorkerConnectionState::Failed;
    assert!(transition_worker_connection_to_connecting(&mut state, false).is_ok());
    assert_eq!(state, WorkerConnectionState::Connecting);

    state = WorkerConnectionState::Connected;
    assert!(transition_worker_connection_to_connecting(&mut state, true).is_err());
    assert_eq!(state, WorkerConnectionState::Connected);

    assert!(worker_url_embeds_credential(
        "wss://user:password@worker.example/ws?access_token=sample"
    ));
    assert_eq!(
        safe_worker_url_label(
            "wss://user:password@worker.example/ws?access_token=sample&keep=hidden"
        ),
        "wss://worker.example/ws"
    );
    assert_eq!(
        safe_worker_url_label("user@host/path?secret=value"),
        "host/path"
    );
    assert_eq!(
        safe_worker_url_label("wss://user:pass@worker.example"),
        "wss://worker.example"
    );
    assert_eq!(
        safe_worker_url_label("wss://worker.example/ws#secret"),
        "wss://worker.example/ws"
    );
    assert!(!worker_url_embeds_credential(
        "worker.example/ws?token=hidden"
    ));
    // The user in an ssh URL is a login name; a token query still is a secret.
    assert!(!worker_url_embeds_credential("ssh://dev@box.example:2222"));
    assert!(worker_url_embeds_credential("ssh://box?token=hidden"));
    for key in [
        "token",
        "access_token",
        "auth",
        "authorization",
        "bearer",
        "key",
        "api_key",
        "password",
        "secret",
        "client_secret",
    ] {
        assert!(
            worker_url_embeds_credential(&format!("wss://worker.example/ws?{key}=hidden")),
            "{key}"
        );
    }
    assert!(!worker_url_embeds_credential(
        "wss://worker.example/ws?theme=dark"
    ));

    // Shared URL validation covers empty input, pasted `URL token`, embedded
    // credentials, invalid schemes, and browser-side SSH rejection.
    assert!(
        super::validate_worker_connect_url("", true)
            .unwrap_err()
            .contains("Enter the worker URL")
    );
    assert!(
        super::validate_worker_connect_url("ws://127.0.0.1:9999/ws dummy-token", true)
            .unwrap_err()
            .contains("its own field")
    );
    assert!(
        super::validate_worker_connect_url("ws://user:dummy@127.0.0.1:9999/ws", true)
            .unwrap_err()
            .contains("Do not include credentials")
    );
    let native_bad = super::validate_worker_connect_url("not-a-url", true).unwrap_err();
    assert!(native_bad.contains("ws:// or wss://"));
    assert!(native_bad.contains("ssh://"));
    let wasm_bad = super::validate_worker_connect_url("not-a-url", false).unwrap_err();
    assert!(wasm_bad.contains("ws:// or wss://"));
    assert!(!wasm_bad.contains("ssh://"));
    assert!(super::validate_worker_connect_url("ssh://dev@box", true).is_ok());
    assert!(
        super::validate_worker_connect_url("ssh://dev@box", false)
            .unwrap_err()
            .contains("native client")
    );
    assert!(super::validate_worker_connect_url("ws://127.0.0.1:9999/ws", true).is_ok());
    assert!(super::validate_worker_connect_url("wss://worker.example/ws", false).is_ok());
}

#[test]
fn worker_node_fixtures_preserve_local_connection_and_hide_url_credentials() {
    let placeholder = connection_placeholder(
        7,
        "wss://user:secret@worker.example/ws?token=hidden".to_owned(),
        WorkerConnectionState::Disconnected,
        Some("offline".to_owned()),
    );
    assert_eq!(placeholder.status.name, "wss://worker.example/ws");
    assert_eq!(
        placeholder.status.node_id,
        "wss://user:secret@worker.example/ws?token=hidden"
    );
    assert!(!placeholder.status.online);
    assert_eq!(placeholder.connection_detail.as_deref(), Some("offline"));

    let local_status = node(ACTIVE_BACKEND_NODE_ENTRY_ID, true).status;
    let local_connection = super::ClientConnection::InProcess(Box::new(
        crate::local_backend::OwnedBackend::new().connect(),
    ));
    let config = loom_protocol::WorkspaceConfig {
        worker_nodes: vec![
            loom_protocol::WorkerNodeConfig {
                url: "ws://local-worker/ws".to_owned(),
            },
            loom_protocol::WorkerNodeConfig {
                url: "wss://remote-worker/ws".to_owned(),
            },
            // A legacy shared config could carry an ssh:// deploy target; it is
            // not a worker node and must not be restored as one.
            loom_protocol::WorkerNodeConfig {
                url: "ssh://deploy@host".to_owned(),
            },
        ],
        ..loom_protocol::WorkspaceConfig::default()
    };
    let nodes = initial_worker_nodes(
        local_status,
        local_connection,
        &config,
        Some("ws://local-worker/ws"),
    );
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|node| {
        node.url
            .as_deref()
            .is_none_or(|url| !url.starts_with("ssh://"))
    }));
    assert!(nodes[0].is_local);
    assert!(nodes[0].remote_startup);
    assert_eq!(nodes[0].connection_state, WorkerConnectionState::Connected);
    assert_eq!(nodes[1].id, 1);
    assert_eq!(nodes[1].url.as_deref(), Some("wss://remote-worker/ws"));
    assert_eq!(
        nodes[1].connection_state,
        WorkerConnectionState::Disconnected
    );
    assert!(nodes[1].connection.is_none());
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn failed_connection_state_clears_transport_and_keeps_node_url() {
    let mut node = node(7, false);
    let backend = crate::local_backend::OwnedBackend::new();
    node.connection = Some(super::ClientConnection::InProcess(Box::new(
        backend.connect(),
    )));
    node.status.online = true;
    node.connection_state = WorkerConnectionState::Connected;

    let cleanup_failed =
        mark_worker_connection_failed(&mut node, "protocol negotiation failed".to_owned());

    assert!(!cleanup_failed);
    assert!(node.connection.is_none());
    assert_eq!(node.connection_state, WorkerConnectionState::Failed);
    assert!(!node.status.online);
    assert_eq!(node.url.as_deref(), Some("ws://worker-7/ws"));
    assert_eq!(
        node.connection_detail.as_deref(),
        Some("protocol negotiation failed")
    );
}

fn session(id: AgentSessionId, name: &str) -> AgentSessionSnapshot {
    AgentSessionSnapshot {
        id,
        workspace_id: WorkspaceId::new(),
        name: name.to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(1),
        title_source: loom_core::SessionTitleSource::Auto,
        backend: None,
    }
}

#[test]
fn project_snapshot_has_unloaded_agent_sessions_detects_missing_agent_sessions() {
    let root_id = AgentSessionId::new();
    let child_id = AgentSessionId::new();
    let grandchild_id = AgentSessionId::new();
    let other_id = AgentSessionId::new();
    let sessions = vec![
        session(root_id, "Project"),
        session(child_id, "Researcher"),
        session(grandchild_id, "Analyst"),
        session(other_id, "Other session"),
    ];
    let project_id = loom_core::ProjectId::from_uuid(*root_id.as_uuid());
    let project = loom_core::ProjectSnapshot {
        project_id,
        root_session_id: root_id,
        parent_project_id: None,
        agents: vec![
            loom_core::ProjectAgentRecord {
                session_id: root_id,
                project_id,
                parent_session_id: None,
                depth: 1,
                state: AgentSessionState::Idle,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: Timestamp::from_unix_millis(1),
            },
            loom_core::ProjectAgentRecord {
                session_id: child_id,
                project_id,
                parent_session_id: Some(root_id),
                depth: 2,
                state: AgentSessionState::Executing,
                task_summary: Some("Review protocol changes".to_owned()),
                output_cursor: EventSequence::default(),
                updated_at: Timestamp::from_unix_millis(2),
            },
            loom_core::ProjectAgentRecord {
                session_id: grandchild_id,
                project_id,
                parent_session_id: Some(child_id),
                depth: 3,
                state: AgentSessionState::Queued,
                task_summary: Some("Check one detail".to_owned()),
                output_cursor: EventSequence::default(),
                updated_at: Timestamp::from_unix_millis(3),
            },
        ],
        tasks: vec![
            loom_core::DelegatedTaskRecord {
                task_id: loom_core::TaskId::new(),
                project_id,
                requester_session_id: root_id,
                target_session_id: child_id,
                child_name: "Researcher".to_owned(),
                intent: "Review protocol changes".to_owned(),
                model_id: "test-model".to_owned(),
                context_references: Vec::new(),
                dependencies: Vec::new(),
                code_change: false,
                permissions: loom_core::ProjectAgentPermissions::default(),
                status: loom_core::DelegatedTaskStatus::Blocked,
                created_at: Timestamp::from_unix_millis(1),
                updated_at: Timestamp::from_unix_millis(2),
            },
            loom_core::DelegatedTaskRecord {
                task_id: loom_core::TaskId::new(),
                project_id,
                requester_session_id: child_id,
                target_session_id: grandchild_id,
                child_name: "Analyst".to_owned(),
                intent: "Check one detail".to_owned(),
                model_id: "test-model".to_owned(),
                context_references: Vec::new(),
                dependencies: Vec::new(),
                code_change: false,
                permissions: loom_core::ProjectAgentPermissions::default(),
                status: loom_core::DelegatedTaskStatus::Queued,
                created_at: Timestamp::from_unix_millis(2),
                updated_at: Timestamp::from_unix_millis(3),
            },
        ],
        worktrees: vec![],
    };

    assert!(project_snapshot_has_unloaded_agent_sessions(
        &project,
        &sessions[..1]
    ));
    assert!(!project_snapshot_has_unloaded_agent_sessions(
        &project, &sessions
    ));
}

#[test]
fn uncovered_session_ids_skip_sessions_captured_by_a_known_project() {
    let root = AgentSessionId::new();
    let child = AgentSessionId::new();
    let other_root = AgentSessionId::new();
    let other_child = AgentSessionId::new();
    let sessions = vec![
        session(root, "Project"),
        session(child, "Agent"),
        session(other_root, "Other project"),
        session(other_child, "Other agent"),
    ];
    let project_id = loom_core::ProjectId::from_uuid(*root.as_uuid());
    let agent = |session_id, parent| loom_core::ProjectAgentRecord {
        session_id,
        project_id,
        parent_session_id: parent,
        depth: 1,
        state: AgentSessionState::Idle,
        task_summary: None,
        output_cursor: EventSequence::default(),
        updated_at: Timestamp::from_unix_millis(1),
    };
    let project = loom_core::ProjectSnapshot {
        project_id,
        root_session_id: root,
        parent_project_id: None,
        agents: vec![agent(root, None), agent(child, Some(root))],
        tasks: Vec::new(),
        worktrees: Vec::new(),
    };

    // A fetched project covers its root and every delegated agent, so only the
    // still-unknown project's sessions are reported.
    assert_eq!(
        uncovered_session_ids(&sessions, std::slice::from_ref(&project)),
        vec![other_root, other_child]
    );
    assert_eq!(
        uncovered_session_ids(&sessions, &[]),
        vec![root, child, other_root, other_child]
    );
}

#[test]
fn task_status_pills_cover_every_delegated_task_state() {
    use loom_core::DelegatedTaskStatus as Task;
    for (task, label) in [
        (Task::Queued, "Queued"),
        (Task::Running, "Running"),
        (Task::Blocked, "Blocked"),
        (Task::Completed, "Done"),
        (Task::Failed, "Failed"),
        (Task::Cancelled, "Cancelled"),
    ] {
        assert_eq!(
            session_status_pill(AgentSessionState::Executing, Some(task)).label,
            label
        );
    }
    // A durable task takes precedence over the session state.
    assert_eq!(
        session_status_pill(AgentSessionState::Executing, Some(Task::Blocked)).label,
        "Blocked"
    );
}

#[test]
fn project_child_controls_follow_run_and_task_state() {
    use AgentSessionState as SessionState;
    use ProjectChildControlAction as Action;
    use loom_core::DelegatedTaskStatus as TaskStatus;

    assert_eq!(
        project_child_control_actions(SessionState::Executing, TaskStatus::Running),
        vec![Action::Pause, Action::Interrupt, Action::Cancel]
    );
    assert_eq!(
        project_child_control_actions(SessionState::Paused, TaskStatus::Blocked),
        vec![Action::Continue, Action::Cancel]
    );
    assert_eq!(
        project_child_control_actions(SessionState::Queued, TaskStatus::Queued),
        vec![Action::Continue, Action::Cancel]
    );
    assert_eq!(
        project_child_control_actions(SessionState::Failed, TaskStatus::Failed),
        vec![Action::RetryFailedStep, Action::Cancel]
    );
    // A completed child still offers one action: closing its result as failed,
    // which releases the manager's completion guard when the work cannot be
    // landed.
    assert_eq!(
        project_child_control_actions(SessionState::Completed, TaskStatus::Completed),
        vec![Action::Abandon]
    );
    assert!(
        project_child_control_actions(SessionState::Cancelled, TaskStatus::Cancelled).is_empty()
    );
}

#[test]
fn source_dialog_initial_choice_tracks_purpose_and_local_availability() {
    assert_eq!(
        source_dialog_initial_state(SessionSourceDialogPurpose::StartSession, true),
        SessionSourceChoice::Empty
    );
    assert_eq!(
        source_dialog_initial_state(SessionSourceDialogPurpose::AddToSession, true),
        SessionSourceChoice::LocalDirectory
    );
    assert_eq!(
        source_dialog_initial_state(SessionSourceDialogPurpose::AddToSession, false),
        SessionSourceChoice::GitHub
    );
}

#[test]
fn local_source_availability_requires_the_local_target() {
    assert!(local_source_available(true, "local", "local"));
    assert!(!local_source_available(false, "local", "local"));
    assert!(!local_source_available(true, "remote", "local"));
    assert!(!local_source_available(false, "remote", "local"));
}

#[test]
fn source_choice_validation_rejects_empty_additions_and_unavailable_local_sources() {
    use SessionSourceChoice::{Empty, GitHub, LocalDirectory};
    use SessionSourceDialogPurpose::{AddToSession, StartSession};

    assert!(source_choice_is_allowed(StartSession, false, Empty));
    assert!(!source_choice_is_allowed(AddToSession, true, Empty));
    assert!(source_choice_is_allowed(AddToSession, true, LocalDirectory));
    assert!(!source_choice_is_allowed(
        AddToSession,
        false,
        LocalDirectory
    ));
    assert!(source_choice_is_allowed(AddToSession, false, GitHub));
}

#[test]
fn local_worker_node_cannot_be_removed() {
    let mut nodes = vec![node(0, true)];

    assert!(remove_worker_node_entry(&mut nodes, 0).is_none());
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].is_local());
}

#[test]
fn configured_worker_node_can_be_removed_without_removing_local_node() {
    let mut nodes = vec![node(0, true), node(1, false)];

    let removed = remove_worker_node_entry(&mut nodes, 1).unwrap();

    assert_eq!(removed.id, 1);
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].is_local());
    assert!(remove_worker_node_entry(&mut nodes, 999).is_none());
}

#[test]
fn resource_summary_keeps_cpu_cores_and_total_ram_across_samples() {
    let initial = WorkerNodeResources {
        cpu_count: 8,
        cpu_usage_percent: None,
        memory_usage_percent: None,
        memory_total_bytes: Some(16 << 30),
        memory_available_bytes: Some(8 << 30),
        disk_total_bytes: Some(1 << 30),
        disk_available_bytes: Some(512 << 20),
    };
    let initial_summary = format_worker_node_resources(&initial);
    assert!(initial_summary.contains("CPU n/a of 8 cores"));
    assert!(initial_summary.contains("RAM n/a of 16.0 GiB"));
    assert!(initial_summary.contains("disk 512.0 MiB available"));

    let updated = WorkerNodeResources {
        cpu_usage_percent: Some(31),
        memory_usage_percent: Some(50),
        ..initial
    };
    let updated_summary = format_worker_node_resources(&updated);
    assert!(updated_summary.contains("CPU 31% of 8 cores"));
    assert!(updated_summary.contains("RAM 50% of 16.0 GiB"));
    assert!(updated_summary.contains("disk 512.0 MiB available"));

    // The pane's line drops the totals and core count to fit the sidebar, and
    // keeps the live usage and free disk.
    let compact = format_worker_node_resources_compact(&updated);
    assert_eq!(compact, "CPU 31% · RAM 50% · 512 MiB free");
    assert!(compact.chars().count() < updated_summary.chars().count());
    assert!(
        format_worker_node_resources(&WorkerNodeResources {
            cpu_count: 0,
            cpu_usage_percent: None,
            memory_usage_percent: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            disk_total_bytes: None,
            disk_available_bytes: None,
        })
        .starts_with("CPU n/a · RAM")
    );
}

#[test]
fn refreshed_worker_status_replaces_initial_unavailable_percentages() {
    let mut nodes = vec![node(1, false)];
    nodes[0].status.resources = WorkerNodeResources {
        cpu_count: 4,
        cpu_usage_percent: None,
        memory_usage_percent: None,
        memory_total_bytes: Some(8 << 30),
        memory_available_bytes: Some(4 << 30),
        disk_total_bytes: Some(100 << 30),
        disk_available_bytes: Some(50 << 30),
    };
    assert!(
        format_worker_node_resources(&nodes[0].status.resources)
            .contains("CPU n/a of 4 cores · RAM n/a of 8.0 GiB")
    );

    let mut refreshed = nodes[0].status.clone();
    refreshed.resources.cpu_usage_percent = Some(25);
    refreshed.resources.memory_usage_percent = Some(50);
    assert_eq!(
        update_worker_node_status(&mut nodes, 1, refreshed.clone()),
        None
    );

    let summary = format_worker_node_resources(&nodes[0].status.resources);
    assert!(summary.contains("CPU 25% of 4 cores · RAM 50% of 8.0 GiB"));
    assert!(summary.contains("disk 50.0 GiB available"));
    assert_eq!(update_worker_node_status(&mut nodes, 999, refreshed), None);
}

#[test]
fn a_refresh_without_a_capability_list_keeps_the_held_one() {
    let mut nodes = vec![node(1, false)];
    nodes[0].status.capabilities =
        loom_core::CapabilitySet::new([loom_core::Capability::ReadAgentSession]);
    let held = nodes[0].status.capabilities.clone();
    let mut refreshed = nodes[0].status.clone();
    refreshed.capabilities = loom_core::CapabilitySet::default();
    update_worker_node_status(&mut nodes, 1, refreshed);
    assert_eq!(nodes[0].status.capabilities, held);
}

#[test]
fn session_snapshot_request_targets_its_session() {
    let session_id = AgentSessionId::new();
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Session(SessionRequest::GetAgentSessionSnapshot {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id
            }),
            AgentSessionId::new()
        ),
        Some(session_id)
    );
}

#[test]
fn run_requests_route_to_the_active_session_owner() {
    let active_session_id = AgentSessionId::new();
    let owners = BTreeMap::from([(active_session_id, "peer-node".to_owned())]);
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Run(RunRequest::SendAgentMessage {
                run_id: RunId::new(),
                attempt_id: loom_core::RunAttemptId::new(),
                expected_control_revision: 0,
                message: "hello".to_owned(),
            }),
            active_session_id
        ),
        Some(active_session_id)
    );
    assert_eq!(
        assigned_node_id(&owners, active_session_id),
        Ok("peer-node")
    );
    assert!(assigned_node_id(&BTreeMap::new(), active_session_id).is_err());
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces),
            active_session_id
        ),
        None
    );
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Filesystem(FilesystemRequest::CreateSessionCheckpoint {
                session_id: active_session_id,
                label: "checkpoint".to_owned(),
            }),
            AgentSessionId::new()
        ),
        Some(active_session_id)
    );
}

#[test]
fn session_request_routing_covers_explicit_active_and_non_session_requests() {
    let session = AgentSessionId::new();
    let active = AgentSessionId::new();
    let repository = loom_core::RepositoryId::new();
    let terminal = loom_core::TerminalId::new();
    let task = loom_core::TaskId::new();
    let checkpoint = loom_core::CheckpointId::new();
    let explicit_requests = vec![
        ClientRequest::Session(SessionRequest::GetAgentSession {
            session_id: session,
        }),
        ClientRequest::Session(SessionRequest::GetAgentSessionSnapshot {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: session,
        }),
        ClientRequest::Session(SessionRequest::RenameAgentSession {
            session_id: session,
            name: "renamed".into(),
        }),
        ClientRequest::Session(SessionRequest::ArchiveAgentSession {
            session_id: session,
        }),
        ClientRequest::Events(EventsRequest::GetRecentSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: session,
            limit: 5,
        }),
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: session,
            task: "task".into(),
            model: ModelId::new("model"),
            system_instructions: None,
            repository_instructions: None,
        }),
        ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions {
            session_id: session,
            task: "task".into(),
            model: ModelId::new("model"),
            system_instructions: None,
            repository_instructions: None,
            limits: loom_core::SessionLimits::default(),
            context: loom_protocol::ContextAssemblyOptions::default(),
        }),
        ClientRequest::Repository(RepositoryRequest::AttachSessionRepository {
            session_id: session,
            source: "/repo".into(),
            path: "repo".into(),
            revision: None,
            reuse_local: false,
        }),
        ClientRequest::Filesystem(FilesystemRequest::AttachSessionDirectory {
            session_id: session,
            source: "/folder".into(),
            path: "folder".into(),
        }),
        ClientRequest::Filesystem(FilesystemRequest::ListSessionDirectories {
            session_id: session,
        }),
        ClientRequest::Filesystem(FilesystemRequest::DetachSessionDirectory {
            session_id: session,
            path: "folder".into(),
        }),
        ClientRequest::Repository(RepositoryRequest::ListSessionRepositories {
            session_id: session,
        }),
        ClientRequest::Repository(RepositoryRequest::DetachSessionRepository {
            session_id: session,
            repository_id: repository,
        }),
        ClientRequest::Filesystem(FilesystemRequest::GetSessionFilesystemSnapshot {
            session_id: session,
        }),
        ClientRequest::Filesystem(FilesystemRequest::GetSessionFilesystemChanges {
            session_id: session,
            after_sequence: None,
        }),
        ClientRequest::Filesystem(FilesystemRequest::ReadSessionFile {
            session_id: session,
            path: "file".into(),
        }),
        ClientRequest::Filesystem(FilesystemRequest::ApplySessionFilesystemEdit {
            session_id: session,
            edit: loom_protocol::WorkspaceEdit {
                path: "file".into(),
                old_text: "old".into(),
                new_text: "new".into(),
                expected_revision: None,
            },
        }),
        ClientRequest::Filesystem(FilesystemRequest::TakeSessionFilesystemControl {
            session_id: session,
            control: loom_protocol::WorkspaceControl::Agent,
        }),
        ClientRequest::Filesystem(FilesystemRequest::CreateSessionCheckpoint {
            session_id: session,
            label: "checkpoint".into(),
        }),
        ClientRequest::Filesystem(FilesystemRequest::RevertSessionCheckpoint {
            session_id: session,
            checkpoint_id: checkpoint,
        }),
        ClientRequest::Filesystem(FilesystemRequest::UndoSessionEdit {
            session_id: session,
        }),
        ClientRequest::Filesystem(FilesystemRequest::GetSessionContextFiles {
            session_id: session,
        }),
        ClientRequest::Repository(RepositoryRequest::GetSessionVcsStatus {
            session_id: session,
            repository_id: repository,
        }),
        ClientRequest::Repository(RepositoryRequest::GetSessionVcsDiff {
            session_id: session,
            repository_id: repository,
            path: None,
            staged: false,
        }),
        ClientRequest::Repository(RepositoryRequest::GetSessionVcsBranches {
            session_id: session,
            repository_id: repository,
        }),
        ClientRequest::Repository(RepositoryRequest::GetSessionVcsConflicts {
            session_id: session,
            repository_id: repository,
        }),
        ClientRequest::Terminal(TerminalRequest::OpenSessionTerminal {
            session_id: session,
            command: "sh".into(),
            args: Vec::new(),
            cwd: None,
        }),
        ClientRequest::Terminal(TerminalRequest::WriteSessionTerminalInput {
            session_id: session,
            terminal_id: terminal,
            input: "exit".into(),
        }),
        ClientRequest::Terminal(TerminalRequest::ResizeSessionTerminal {
            session_id: session,
            terminal_id: terminal,
            rows: 24,
            columns: 80,
        }),
        ClientRequest::Terminal(TerminalRequest::GetSessionTerminalEvents {
            session_id: session,
            terminal_id: terminal,
            after_sequence: None,
        }),
        ClientRequest::Terminal(TerminalRequest::CancelSessionTerminal {
            session_id: session,
            terminal_id: terminal,
        }),
        ClientRequest::Task(TaskRequest::StartSessionTask {
            session_id: session,
            spec: loom_protocol::TaskSpec {
                kind: loom_protocol::TaskKind::Test,
                label: "test".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                cwd: None,
                output_limit_bytes: None,
                artifact_paths: Vec::new(),
            },
        }),
        ClientRequest::Task(TaskRequest::ListSessionTasks {
            session_id: session,
        }),
        ClientRequest::Task(TaskRequest::GetSessionTask {
            session_id: session,
            task_id: task,
        }),
        ClientRequest::Task(TaskRequest::GetSessionTaskEvents {
            session_id: session,
            task_id: task,
            after_sequence: None,
        }),
        ClientRequest::Task(TaskRequest::CancelSessionTask {
            session_id: session,
            task_id: task,
        }),
        ClientRequest::Task(TaskRequest::GetSessionTaskEvidence {
            session_id: session,
            task_id: task,
        }),
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id: session,
            policy: loom_core::ApprovalPolicy::default(),
            auto_approve_actions: None,
        }),
        ClientRequest::Session(SessionRequest::ForkAgentSession {
            session_id: session,
            name: "fork".into(),
        }),
        ClientRequest::Usage(UsageRequest::GetSessionUsage {
            session_id: session,
        }),
    ];
    assert!(
        explicit_requests
            .iter()
            .all(|request| { session_id_for_request(request, active) == Some(session) })
    );

    assert_eq!(
        session_id_for_request(
            &ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: None,
                workspace_id: None,
                after_sequence: None,
                stream_epoch: None,
            }),
            active
        ),
        Some(active)
    );
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Events(EventsRequest::GetSessionEvents {
                activity_detail: loom_protocol::ActivityDetail::Full,
                session_id: Some(session),
                workspace_id: None,
                after_sequence: None,
                stream_epoch: None,
            }),
            active
        ),
        Some(session)
    );
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Run(RunRequest::GetAgentRun {
                run_id: RunId::new()
            }),
            active
        ),
        Some(active)
    );
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Usage(UsageRequest::GetRunUsage {
                run_id: RunId::new()
            }),
            active
        ),
        Some(active)
    );
    assert_eq!(
        session_id_for_request(
            &ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces),
            active
        ),
        None
    );
}

#[test]
fn session_aggregation_tracks_node_owners_and_preserves_disconnected_sessions() {
    let primary_id = AgentSessionId::new();
    let peer_id = AgentSessionId::new();
    let disconnected_id = AgentSessionId::new();
    let primary_session = session(primary_id, "Primary");
    let peer_session = session(peer_id, "Peer");
    let disconnected_session = session(disconnected_id, "Disconnected");
    let current = vec![primary_session.clone(), disconnected_session.clone()];
    let owners = BTreeMap::from([
        (primary_id, "node-0".to_owned()),
        (disconnected_id, "removed-node".to_owned()),
    ]);

    let (sessions, owners) = merge_node_sessions(
        &current,
        &owners,
        vec![
            ("node-0".to_owned(), vec![primary_session]),
            ("node-1".to_owned(), vec![peer_session]),
        ],
    );

    assert_eq!(sessions.len(), 3);
    assert_eq!(owners.get(&primary_id).map(String::as_str), Some("node-0"));
    assert_eq!(owners.get(&peer_id).map(String::as_str), Some("node-1"));
    assert_eq!(
        owners.get(&disconnected_id).map(String::as_str),
        Some("removed-node")
    );
}

#[test]
fn session_aggregation_rebinds_returned_sessions_to_a_restarted_node_identity() {
    let session_id = AgentSessionId::new();
    let current = vec![session(session_id, "Existing")];
    let current_owners = BTreeMap::from([(session_id, "old-node-id".to_owned())]);

    let (sessions, owners) = merge_node_sessions(
        &current,
        &current_owners,
        vec![(
            "new-node-id".to_owned(),
            vec![session(session_id, "Existing")],
        )],
    );

    assert_eq!(sessions.len(), 1);
    assert_eq!(
        owners.get(&session_id).map(String::as_str),
        Some("new-node-id")
    );
}

#[test]
fn new_session_node_choices_keep_the_default_backend_first() {
    let nodes = vec![
        ("peer".to_owned(), "External worker".to_owned()),
        ("default".to_owned(), "Local backend".to_owned()),
    ];
    let ordered = order_session_nodes(nodes, "default");

    assert_eq!(ordered[0].0, "default");
    assert_eq!(ordered[1].0, "peer");
}

#[test]
fn model_selection_uses_the_chosen_workers_catalog() {
    let local_model = ModelId::new("local/provider-model");
    let worker_model = ModelId::new("worker/provider-model");
    let catalogs = BTreeMap::from([
        ("local".to_owned(), vec![local_model.clone()]),
        ("worker".to_owned(), vec![worker_model.clone()]),
    ]);

    assert!(validate_model_for_node(&catalogs, "local", &local_model).is_ok());
    assert!(validate_model_for_node(&catalogs, "worker", &local_model).is_err());
    assert!(validate_model_for_node(&catalogs, "worker", &worker_model).is_ok());
    assert_eq!(
        validate_model_for_node(&catalogs, "missing", &worker_model),
        Err("model availability has not been checked".to_owned())
    );
}

#[test]
fn pulse_threshold_adjustment_is_bounded_and_uses_five_percent_by_default() {
    assert_eq!(
        loom_protocol::WorkspaceConfig::default().cpu_pulse_threshold_percent,
        5
    );
    assert_eq!(adjusted_cpu_pulse_threshold(5, -1), 4);
    assert_eq!(adjusted_cpu_pulse_threshold(0, -1), 0);
    assert_eq!(adjusted_cpu_pulse_threshold(100, 1), 100);
    assert_eq!(adjusted_cpu_pulse_threshold(99, 1), 100);
    assert_eq!(adjusted_cpu_pulse_threshold(255, 0), 100);
}

#[test]
fn project_agent_concurrency_adjustment_is_bounded() {
    assert_eq!(
        loom_protocol::WorkspaceConfig::default().project_agent_concurrency,
        4
    );
    assert_eq!(adjusted_project_agent_concurrency(4, -1), 3);
    assert_eq!(
        adjusted_project_agent_concurrency(loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY, -1),
        loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY
    );
    assert_eq!(
        adjusted_project_agent_concurrency(loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY, 1),
        loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY
    );
}

#[test]
fn severe_load_streak_requires_three_consecutive_dual_threshold_samples() {
    let mut status = node(1, false).status;
    status.resources.cpu_usage_percent = Some(91);
    status.resources.memory_usage_percent = Some(91);

    let first = next_severe_load_streak(0, &status.resources);
    let second = next_severe_load_streak(first, &status.resources);
    assert_eq!(second, 2);
    let third = next_severe_load_streak(second, &status.resources);
    assert_eq!(third, 3);
    assert_eq!(next_severe_load_streak(u8::MAX, &status.resources), u8::MAX);

    status.resources.cpu_usage_percent = Some(90);
    assert_eq!(next_severe_load_streak(third, &status.resources), 0);
    status.resources.cpu_usage_percent = Some(91);
    status.resources.memory_usage_percent = None;
    assert_eq!(next_severe_load_streak(third, &status.resources), 0);
}

#[test]
fn worker_names_are_short_and_do_not_collide() {
    let mut local = node(ACTIVE_BACKEND_NODE_ENTRY_ID, true);
    local.status.name = "Loom backend · 1a2b3c4d".to_owned();
    // The worker on this machine reads as the machine, never as its generated
    // name, and the node id stays out of the pane.
    assert_eq!(worker_node_display_name(&local), "This machine");

    // A startup connection to another machine reads as that worker.
    local.remote_startup = true;
    local.status.name = "hetzner-box · 1a2b3c4d".to_owned();
    assert_eq!(worker_node_display_name(&local), "hetzner-box");

    let mut derived = node(1, false);
    derived.status.name = "build-box · 1a2b3c4d".to_owned();
    assert_eq!(worker_node_display_name(&derived), "build-box");

    let mut named = node(2, false);
    named.status.name = "prod builder".to_owned();
    assert_eq!(worker_node_display_name(&named), "prod builder");

    // A name whose last segment is not the generated id is left alone.
    named.status.name = "prod · builder".to_owned();
    assert_eq!(worker_node_display_name(&named), "prod · builder");
}

#[test]
fn only_non_loopback_startup_endpoints_count_as_remote() {
    for local in [
        "ws://127.0.0.1:8765/ws",
        "ws://localhost:8765/ws",
        "ws://[::1]:8765/ws",
        "ws://user@127.0.0.1:1/ws",
        "not a url",
    ] {
        assert!(!endpoint_is_remote(local), "{local}");
    }
    for remote in [
        "wss://static.example.de/ws",
        "ws://10.0.0.5:8765/ws",
        "wss://host.example/ws?x=1",
    ] {
        assert!(endpoint_is_remote(remote), "{remote}");
    }
}

#[cfg(not(target_family = "wasm"))]
mod ssh_persistence {
    use gpui_kit::{TestAppContext, prelude::*};

    use crate::connection::ClientConnection;
    use crate::view::{LoomView, WorkerConnectionState};

    /// An SSH worker is not part of the shared workspace config, so the client has
    /// to remember it for the next start itself.
    #[gpui_kit::test]
    fn an_ssh_worker_is_remembered_across_a_restart_until_removed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let backend = crate::local_backend::OwnedBackend::new();
        let connection = ClientConnection::InProcess(Box::new(backend.connect()));
        crate::connection::negotiate(&connection).unwrap();
        let status = crate::connection::worker_node_status(&connection, None).unwrap();
        let url = "ssh://dev@box";

        let first = cx.new(|cx| LoomView::new_for_test(cx.focus_handle()));
        first.update(cx, |view, cx| {
            view.add_worker_node(connection.clone(), status, url.to_owned(), None, cx);
            assert!(
                view.workspace_config.worker_nodes.is_empty(),
                "browser clients are never handed an SSH address"
            );
        });
        assert_eq!(crate::ssh_worker::remembered(), [url]);

        // The next start lists it again, once, ready to be connected.
        let restarted = cx.new(|cx| LoomView::new_for_test(cx.focus_handle()));
        let id = restarted.update(cx, |view, _| {
            view.restore_ssh_workers();
            view.restore_ssh_workers();
            let restored = view
                .worker_nodes
                .iter()
                .filter(|node| node.url.as_deref() == Some(url))
                .collect::<Vec<_>>();
            assert_eq!(restored.len(), 1);
            assert_eq!(
                restored[0].connection_state,
                WorkerConnectionState::Disconnected
            );
            restored[0].id
        });

        restarted.update(cx, |view, cx| view.remove_worker_node(id, cx));
        assert!(crate::ssh_worker::remembered().is_empty());
    }

    /// Startup actually tries a remembered SSH worker, where it used to skip it.
    #[gpui_kit::test]
    fn startup_reconnects_a_remembered_ssh_worker(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // Refused while parsing, so no `ssh` process is ever started.
        let url = "ssh://-oProxyCommand=x";
        crate::ssh_worker::remember(url);
        let view = cx.new(|cx| LoomView::new_for_test(cx.focus_handle()));
        view.update(cx, |view, cx| view.reconnect_configured_worker_nodes(cx));
        cx.run_until_parked();

        view.read_with(cx, |view, _| {
            let node = view
                .worker_nodes
                .iter()
                .find(|node| node.url.as_deref() == Some(url))
                .expect("the remembered worker is listed");
            assert_eq!(node.connection_state, WorkerConnectionState::Failed);
        });
        crate::ssh_worker::forget(url);
    }
}
