use loom_core::{
    ActivityId, AgentSessionId, AgentSessionSnapshot, AgentSessionState, Capability, CapabilitySet,
    EventSequence, GitHubSignInStatus, InteractionId, ParticipantId, ParticipantIdentity,
    ProtocolVersion, RunId, SessionLimits, StepId, Timestamp, WorkspaceId,
};
use loom_model::{ModelId, ToolCall};
use loom_protocol::{
    AccessResponse, AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus,
    AgentEvent, AgentPlanStep, AgentRunSnapshot, AgentRunState, ArchiveRetentionPolicy,
    CURRENT_PROTOCOL_VERSION, ClientFrame, ClientRequest, ContextAssemblyOptions, ControlRequest,
    ControlResponse, FileActivityOperation, FilesystemRequest, FilesystemResponse,
    GitHubCopilotLoginStatus, ProviderRequest, ProviderResponse, RequestEnvelope, ResponseEnvelope,
    RunRequest, RunResponse, ServerEvent, ServerEventEnvelope, ServerFrame, ServerResponse,
    SessionFilesystemSnapshot, SessionRequest, SessionResponse, TaskKind, TaskRequest,
    TaskResponse, TaskSpec, ToolResult, WorkerNodeResources, WorkerNodeStatus, WorkspaceConfig,
    WorkspaceEdit, WorkspaceRecord, WorkspaceRequest, WorkspaceResponse, decode_client_frame,
    decode_event, decode_request, decode_response, decode_server_frame, encode_client_frame,
    encode_event, encode_request, encode_response, encode_server_frame,
};

#[test]
fn request_json_round_trip_preserves_typed_envelope() {
    let request = RequestEnvelope::new(ClientRequest::Control(ControlRequest::Negotiate {
        client_version: CURRENT_PROTOCOL_VERSION,
        capabilities: CapabilitySet::new([
            Capability::CreateAgentSession,
            Capability::SubscribeSessionEvents,
        ]),
    }));

    let encoded = encode_request(&request).unwrap();
    let decoded = decode_request(&encoded).unwrap();

    assert_eq!(decoded, request);

    let approval_settings = RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id: AgentSessionId::new(),
            policy: loom_core::ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        },
    ));
    assert_eq!(
        decode_request(&encode_request(&approval_settings).unwrap()).unwrap(),
        approval_settings
    );
}

#[test]
fn response_json_round_trip_preserves_structured_errors() {
    let response = ResponseEnvelope::failure(
        loom_core::RequestId::new(),
        loom_core::LoomError::invalid_request("name is required"),
    );

    let encoded = encode_response(&response).unwrap();
    let decoded = decode_response(&encoded).unwrap();

    assert_eq!(decoded, response);
}

#[test]
fn browser_copilot_login_round_trips_without_access_tokens() {
    let request = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::StartGitHubCopilotLogin,
    ));
    assert_eq!(
        request.request.required_capability(),
        Some(Capability::ConfigureProviders)
    );
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );

    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::GitHubCopilotLoginStarted {
            login_id: "login-1".to_owned(),
            user_code: "ABCD-EFGH".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
            expires_in: 900,
            interval: 5,
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );

    let status_request = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::GetGitHubCopilotLoginStatus {
            login_id: "login-1".to_owned(),
        },
    ));
    assert_eq!(
        status_request.request.required_capability(),
        Some(Capability::ConfigureProviders)
    );
    assert_eq!(
        decode_request(&encode_request(&status_request).unwrap()).unwrap(),
        status_request
    );
    let status_response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::GitHubCopilotLoginStatus {
            status: GitHubCopilotLoginStatus::Configured,
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&status_response).unwrap()).unwrap(),
        status_response
    );
}

#[test]
fn browser_repository_login_round_trips_without_access_tokens() {
    let request = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::StartGitHubRepositoryLogin,
    ));
    assert_eq!(
        request.request.required_capability(),
        Some(Capability::ConfigureProviders)
    );
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );

    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::GitHubRepositoryLoginStarted {
            login_id: "login-2".to_owned(),
            user_code: "IJKL-MNOP".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
            expires_in: 900,
            interval: 5,
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );

    let status_request = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::GetGitHubRepositoryLoginStatus {
            login_id: "login-2".to_owned(),
        },
    ));
    assert_eq!(
        status_request.request.required_capability(),
        Some(Capability::ConfigureProviders)
    );
    assert_eq!(
        decode_request(&encode_request(&status_request).unwrap()).unwrap(),
        status_request
    );
    let status_response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::GitHubRepositoryLoginStatus {
            status: GitHubCopilotLoginStatus::Configured,
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&status_response).unwrap()).unwrap(),
        status_response
    );

    let access_request = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::GetGitHubRepositoryAccess,
    ));
    assert_eq!(
        access_request.request.required_capability(),
        Some(Capability::ListProviders)
    );
    assert_eq!(
        decode_request(&encode_request(&access_request).unwrap()).unwrap(),
        access_request
    );
    let access_response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::GitHubRepositoryAccess { connected: true }),
    );
    assert_eq!(
        decode_response(&encode_response(&access_response).unwrap()).unwrap(),
        access_response
    );

    let configure = RequestEnvelope::new(ClientRequest::Provider(
        ProviderRequest::ConfigureGitHubRepository {
            access_token: "gho_secret".to_owned(),
        },
    ));
    assert_eq!(
        configure.request.required_capability(),
        Some(Capability::ConfigureProviders)
    );
    // This fallback request carries a raw access token, so it must not enter
    // the durable idempotency journal that persists the full request payload.
    assert!(!configure.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&configure).unwrap()).unwrap(),
        configure
    );
}

#[test]
fn github_sign_in_status_carries_an_optional_person_credential() {
    let participant = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "bjornharrtell".to_owned(),
    };
    let signed_in = ServerResponse::Access(AccessResponse::GitHubSignInStatus {
        status: GitHubSignInStatus::SignedIn {
            participant: participant.clone(),
        },
        resume_token: Some("loom-person-credential".to_owned()),
    });

    // A poll that reports `signed_in` may carry the person's own credential,
    // and the response round-trips with it.
    let encoded = serde_json::to_value(&signed_in).unwrap();
    assert_eq!(
        encoded["data"]["data"]["resume_token"],
        serde_json::json!("loom-person-credential")
    );
    // The credential is not a provider or GitHub token: the status payload
    // carries no such secret.
    let payload = encoded.to_string();
    for secret in ["gho_", "ghu_", "access_token", "provider"] {
        assert!(
            !payload.contains(secret),
            "a sign-in status must not carry {secret}"
        );
    }
    assert_eq!(
        serde_json::from_value::<ServerResponse>(encoded).unwrap(),
        signed_in
    );

    // A `None` credential is absent from the JSON entirely, and a status with
    // no field decodes as `None`, which is the shape an older worker sends.
    let without_credential = ServerResponse::Access(AccessResponse::GitHubSignInStatus {
        status: GitHubSignInStatus::SignedIn { participant },
        resume_token: None,
    });
    let encoded = serde_json::to_value(&without_credential).unwrap();
    assert!(encoded["data"]["data"].get("resume_token").is_none());
    assert_eq!(
        serde_json::from_value::<ServerResponse>(encoded).unwrap(),
        without_credential
    );
}

#[test]
fn workspace_config_defaults_the_pulse_threshold_for_older_saved_configs() {
    let old_config: WorkspaceConfig =
        serde_json::from_str(r#"{"revision":7,"worker_nodes":[]}"#).unwrap();

    assert_eq!(old_config.cpu_pulse_threshold_percent, 5);

    let mut config = old_config;
    config.cpu_pulse_threshold_percent = 23;
    let encoded = serde_json::to_string(&config).unwrap();
    let decoded: WorkspaceConfig = serde_json::from_str(&encoded).unwrap();

    assert_eq!(decoded.cpu_pulse_threshold_percent, 23);
}

#[test]
fn event_json_round_trip_preserves_sequence_and_session() {
    let session_id = AgentSessionId::new();
    let snapshot = AgentSessionSnapshot {
        id: session_id,
        workspace_id: loom_core::WorkspaceId::new(),
        name: "Protocol fixture".to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(1),
        title_source: loom_core::SessionTitleSource::Auto,
        intended_model: None,
        intended_thinking: None,
    };
    let event = ServerEventEnvelope {
        protocol_version: ProtocolVersion::new(1, 0),
        sequence: EventSequence::new(7),
        session_id,
        event: ServerEvent::AgentSessionCreated { snapshot },
    };

    let encoded = encode_event(&event).unwrap();
    let decoded = decode_event(&encoded).unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn response_can_carry_model_list_without_provider_specific_types() {
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::Models { models: Vec::new() }),
    );

    let encoded = encode_response(&response).unwrap();
    let decoded = decode_response(&encoded).unwrap();

    assert_eq!(decoded, response);
}

#[test]
fn older_provider_summaries_default_api_key_setup_to_unsupported() {
    let health = serde_json::to_value(loom_model::ProviderHealth::default()).unwrap();
    let summary: loom_model::ProviderSummary = serde_json::from_value(serde_json::json!({
        "id": "openai-compatible",
        "kind": "open_ai_compatible",
        "display_name": "OpenAI-compatible",
        "models": [],
        "credential_id": null,
        "health": health
    }))
    .unwrap();
    assert!(!summary.api_key_configurable);
}

#[test]
fn worker_status_response_round_trip_preserves_resource_samples() {
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Control(ControlResponse::WorkerNodeStatus(WorkerNodeStatus {
            node_id: "worker-1".to_owned(),
            name: "Worker one".to_owned(),
            online: true,
            capabilities: CapabilitySet::default(),
            resources: WorkerNodeResources {
                cpu_count: 8,
                cpu_usage_percent: Some(31),
                memory_usage_percent: Some(50),
                memory_total_bytes: Some(16 << 30),
                memory_available_bytes: Some(8 << 30),
                disk_total_bytes: Some(1 << 40),
                disk_available_bytes: Some(1 << 39),
            },
        })),
    );

    let encoded = encode_response(&response).unwrap();
    let decoded = decode_response(&encoded).unwrap();

    assert_eq!(decoded, response);
}

#[test]
fn agent_event_json_round_trip_preserves_run_identity() {
    let run = AgentRunSnapshot {
        id: RunId::new(),
        attempt_id: loom_core::RunAttemptId::new(),
        control_revision: 0,
        session_id: AgentSessionId::new(),
        task: "inspect the workspace".to_owned(),
        jev: None,
        model: ModelId::new("deterministic/demo"),
        thinking: None,
        state: AgentRunState::Executing,
        started_at: Timestamp::from_unix_millis(2),
        updated_at: Timestamp::from_unix_millis(3),
        completed_at: None,
        summary: None,
        evidence: Vec::new(),
        approval_policy: None,
    };
    let event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(8),
        session_id: run.session_id,
        event: ServerEvent::Agent {
            event: AgentEvent::RunStarted {
                snapshot: run.clone(),
            },
        },
    };

    let encoded = encode_event(&event).unwrap();
    let decoded = decode_event(&encoded).unwrap();

    assert_eq!(decoded, event);
    assert_eq!(run.state, AgentRunState::Executing);
}

#[test]
fn approval_interaction_event_round_trip_preserves_revision_identity() {
    let run_id = RunId::new();
    let attempt_id = loom_core::RunAttemptId::new();
    let interaction_id = InteractionId::new();
    let tool_call_id = loom_core::ToolCallId::new();
    let event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(9),
        session_id: AgentSessionId::new(),
        event: ServerEvent::Agent {
            event: AgentEvent::ToolApprovalRequired {
                run_id,
                attempt_id,
                control_revision: 4,
                interaction_id,
                call: ToolCall {
                    id: tool_call_id,
                    name: "write_file".to_owned(),
                    arguments: serde_json::json!({"path": "src/lib.rs"}),
                },
            },
        },
    };

    let encoded = encode_event(&event).unwrap();
    let decoded = decode_event(&encoded).unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn activity_event_round_trip_preserves_typed_work_and_relationships() {
    let session_id = AgentSessionId::new();
    let run_id = RunId::new();
    let step_id = StepId::new();
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "read_file".to_owned(),
        arguments: serde_json::json!({ "path": "src/lib.rs" }),
    };
    let activity = AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: 0,
        parent_id: Some(ActivityId::new()),
        step_id: Some(step_id),
        kind: AgentActivityKind::File,
        status: AgentActivityStatus::Completed,
        started_at: Timestamp::from_unix_millis(10),
        completed_at: Some(Timestamp::from_unix_millis(12)),
        elapsed_ms: Some(2),
        data: AgentActivityData::File {
            call: call.clone(),
            operation: FileActivityOperation::Read,
            path: Some("src/lib.rs".to_owned()),
            result: Some(ToolResult::success(&call, "contents".to_owned())),
        },
    };
    let event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(9),
        session_id,
        event: ServerEvent::Agent {
            event: AgentEvent::ActivityRecorded {
                run_id,
                activity: activity.clone(),
            },
        },
    };

    assert_eq!(decode_event(&encode_event(&event).unwrap()).unwrap(), event);
    assert!(activity.parent_id.is_some());
}

#[test]
fn m2_workspace_and_task_requests_round_trip_without_untyped_envelopes() {
    let request = RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::ApplySessionFilesystemEdit {
            session_id: AgentSessionId::new(),
            edit: WorkspaceEdit {
                path: "src/lib.rs".to_owned(),
                old_text: "old".to_owned(),
                new_text: "new".to_owned(),
                expected_revision: Some("revision".to_owned()),
            },
        },
    ));
    let decoded = decode_request(&encode_request(&request).unwrap()).unwrap();
    assert_eq!(decoded, request);

    let task = TaskSpec {
        kind: TaskKind::Test,
        label: "contract task".to_owned(),
        command: "printf".to_owned(),
        args: vec!["ok".to_owned()],
        cwd: None,
        output_limit_bytes: Some(128),
        artifact_paths: vec!["target/result.txt".to_owned()],
    };
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Filesystem(FilesystemResponse::SessionFilesystemSnapshot(
            SessionFilesystemSnapshot {
                session_id: AgentSessionId::new(),
                root: "/workspace".to_owned(),
                captured_at: Timestamp::from_unix_millis(4),
                entries: Vec::new(),
            },
        )),
    );
    let decoded_response = decode_response(&encode_response(&response).unwrap()).unwrap();
    assert_eq!(decoded_response, response);
    assert_eq!(task.kind, TaskKind::Test);
}

#[test]
fn m3_run_options_provider_and_context_contracts_round_trip() {
    let request = RequestEnvelope::new(ClientRequest::Run(
        RunRequest::StartSessionAgentRunWithOptions {
            session_id: AgentSessionId::new(),
            task: "durable task".to_owned(),
            model: Some(ModelId::new("deterministic/demo")),
            thinking: None,
            system_instructions: Some("system".to_owned()),
            repository_instructions: Some("repository".to_owned()),
            limits: SessionLimits {
                max_tool_calls: Some(3),
                max_cost_micros: Some(10_000),
                ..Default::default()
            },
            context: ContextAssemblyOptions {
                context_window: Some(4_096),
                max_input_tokens: Some(2_048),
                reserved_output_tokens: Some(512),
            },
        },
    ));
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );

    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Provider(ProviderResponse::Providers {
            providers: Vec::new(),
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );
}

#[test]
fn archived_session_deletion_and_retention_policy_contracts_round_trip() {
    let session_id = AgentSessionId::new();
    let delete_request =
        RequestEnvelope::new(ClientRequest::Session(SessionRequest::DeleteAgentSession {
            session_id,
            force: true,
        }));
    assert_eq!(
        delete_request.request.required_capability(),
        Some(Capability::DeleteAgentSession)
    );
    // Deletion is journaled as a retryable mutation so a reconnect cannot
    // apply the request twice.
    assert!(delete_request.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&delete_request).unwrap()).unwrap(),
        delete_request
    );

    let policy_request = RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::GetArchiveRetentionPolicy,
    ));
    assert_eq!(
        policy_request.request.required_capability(),
        Some(Capability::ReadWorkerNodeStatus)
    );
    assert!(!policy_request.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&policy_request).unwrap()).unwrap(),
        policy_request
    );

    // Changing the policy is a separate, retryable mutation behind its own
    // capability, so a client that may only read the worker status cannot turn
    // automatic deletion on.
    let set_policy_request = RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::SetArchiveRetentionPolicy {
            policy: ArchiveRetentionPolicy {
                retention_ms: Some(86_400_000),
                force_discard_worktrees: true,
                sub_agent_retention_ms: Some(600_000),
            },
        },
    ));
    assert_eq!(
        set_policy_request.request.required_capability(),
        Some(Capability::ConfigureArchiveRetention)
    );
    assert!(set_policy_request.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&set_policy_request).unwrap()).unwrap(),
        set_policy_request
    );
    // A zero or absent window is what disables retention; the field defaults
    // so a request may carry an explicit zero.
    let disabled_policy: ArchiveRetentionPolicy =
        serde_json::from_str(r#"{"retention_ms":0}"#).unwrap();
    assert!(!disabled_policy.is_enabled());

    let deleted = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Session(SessionResponse::AgentSessionDeleted { session_id }),
    );
    assert_eq!(
        decode_response(&encode_response(&deleted).unwrap()).unwrap(),
        deleted
    );

    let policy = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Control(ControlResponse::ArchiveRetentionPolicy(
            ArchiveRetentionPolicy {
                retention_ms: Some(86_400_000),
                force_discard_worktrees: true,
                sub_agent_retention_ms: Some(600_000),
            },
        )),
    );
    assert_eq!(
        decode_response(&encode_response(&policy).unwrap()).unwrap(),
        policy
    );
    assert_eq!(
        serde_json::from_str::<ArchiveRetentionPolicy>("{}").unwrap(),
        ArchiveRetentionPolicy::disabled()
    );
}

#[test]
fn archived_session_restore_contract_round_trips() {
    let session_id = AgentSessionId::new();
    let request = RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::RestoreAgentSession { session_id },
    ));
    // Restoring is session control, so it is capability-gated and owner-only.
    assert_eq!(
        request.request.required_capability(),
        Some(Capability::ControlAgentSession)
    );
    assert_eq!(
        request.request.required_session_role(),
        Some(loom_core::SessionRole::Owner)
    );
    assert_eq!(
        request.request.access_target(),
        Some(loom_protocol::AccessTarget::Session(session_id))
    );
    // A restore is journaled as a retryable mutation so a reconnect cannot
    // apply the request twice.
    assert!(request.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );

    let snapshot = AgentSessionSnapshot {
        id: session_id,
        workspace_id: WorkspaceId::new(),
        name: "Restored session".to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(2),
        title_source: loom_core::SessionTitleSource::Auto,
        intended_model: None,
        intended_thinking: None,
    };
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Session(SessionResponse::AgentSessionRestored(snapshot)),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );

    let event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(13),
        session_id,
        event: ServerEvent::AgentSessionRestored { session_id },
    };
    assert_eq!(decode_event(&encode_event(&event).unwrap()).unwrap(), event);
}

#[test]
fn session_goal_contract_carries_a_durable_text_field() {
    let session_id = AgentSessionId::new();
    let request = RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetAgentSessionGoal {
            session_id,
            goal: Some("Ship the durable session goal".to_owned()),
        },
    ));
    // Setting a goal is session control, so it is capability-gated, owner-only
    // and deduplicated by request ID like a rename.
    assert_eq!(
        request.request.required_capability(),
        Some(Capability::ControlAgentSession)
    );
    assert_eq!(
        request.request.required_session_role(),
        Some(loom_core::SessionRole::Owner)
    );
    assert_eq!(
        request.request.access_target(),
        Some(loom_protocol::AccessTarget::Session(session_id))
    );
    assert!(request.request.is_retryable_mutation());
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );

    let snapshot = AgentSessionSnapshot {
        id: session_id,
        workspace_id: WorkspaceId::new(),
        name: "Goal project".to_owned(),
        goal: Some("Ship the durable session goal".to_owned()),
        state: AgentSessionState::Idle,
        created_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(1),
        title_source: loom_core::SessionTitleSource::Auto,
        intended_model: None,
        intended_thinking: None,
    };
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Session(SessionResponse::AgentSessionGoalChanged(snapshot.clone())),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );

    let event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(11),
        session_id,
        event: ServerEvent::AgentSessionGoalChanged {
            session_id,
            goal: Some("Ship the durable session goal".to_owned()),
        },
    };
    assert_eq!(decode_event(&encode_event(&event).unwrap()).unwrap(), event);

    // Clearing is the same request with no goal, and its journaled event carries
    // none, so a connected client removes the goal line instead of refetching.
    let clear = RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetAgentSessionGoal {
            session_id,
            goal: None,
        },
    ));
    assert_eq!(
        decode_request(&encode_request(&clear).unwrap()).unwrap(),
        clear
    );
    let cleared_event = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(12),
        session_id,
        event: ServerEvent::AgentSessionGoalChanged {
            session_id,
            goal: None,
        },
    };
    assert_eq!(
        decode_event(&encode_event(&cleared_event).unwrap()).unwrap(),
        cleared_event
    );

    // A snapshot written before the field existed still decodes, as no goal.
    let mut older = serde_json::to_value(&snapshot).unwrap();
    older
        .as_object_mut()
        .expect("a session snapshot encodes as an object")
        .remove("goal");
    let decoded: AgentSessionSnapshot = serde_json::from_value(older).unwrap();
    assert_eq!(decoded.goal, None);
    assert_eq!(decoded.name, snapshot.name);
}

#[test]
fn capability_discovery_accepts_current_major_and_rejects_old_major() {
    let request = RequestEnvelope::with_version(
        CURRENT_PROTOCOL_VERSION,
        ClientRequest::Control(ControlRequest::DiscoverCapabilities),
    );
    assert_eq!(
        decode_request(&encode_request(&request).unwrap()).unwrap(),
        request
    );
    assert!(
        request
            .protocol_version
            .is_compatible_with(CURRENT_PROTOCOL_VERSION)
    );
    assert!(!ProtocolVersion::new(5, 0).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(6, 0).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(7, 0).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(7, 99).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(8, 0).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(9, 0).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(9, 99).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(10, 99).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(ProtocolVersion::new(11, 99).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(4, 1).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(3, 9).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(2, 9).is_compatible_with(CURRENT_PROTOCOL_VERSION));
    assert!(!ProtocolVersion::new(1, 7).is_compatible_with(CURRENT_PROTOCOL_VERSION));
}

#[test]
fn m4_transport_frames_preserve_typed_envelopes() {
    let request = ClientFrame::Request(Box::new(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::DiscoverCapabilities,
    ))));
    assert_eq!(
        decode_client_frame(&encode_client_frame(&request).unwrap()).unwrap(),
        request
    );

    let response = ServerFrame::Response(Box::new(ResponseEnvelope::failure(
        loom_core::RequestId::new(),
        loom_core::LoomError::malformed_payload("fixture"),
    )));
    assert_eq!(
        decode_server_frame(&encode_server_frame(&response).unwrap()).unwrap(),
        response
    );
}

#[test]
fn m5_session_run_review_and_evidence_contracts_round_trip() {
    let workspace_id = WorkspaceId::new();
    let sessions = RequestEnvelope::new(ClientRequest::Workspace(
        WorkspaceRequest::ListWorkspaceSessions {
            workspace_id,
            include_archived: false,
        },
    ));
    assert_eq!(
        decode_request(&encode_request(&sessions).unwrap()).unwrap(),
        sessions
    );
    let message = RequestEnvelope::new(ClientRequest::Run(RunRequest::SendAgentMessage {
        run_id: RunId::new(),
        attempt_id: loom_core::RunAttemptId::new(),
        expected_control_revision: 3,
        message: "continue with validation".to_owned(),
    }));
    assert_eq!(
        decode_request(&encode_request(&message).unwrap()).unwrap(),
        message
    );
    let changes = RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::GetSessionFilesystemChanges {
            session_id: AgentSessionId::new(),
            after_sequence: Some(EventSequence::new(4)),
        },
    ));
    assert_eq!(
        decode_request(&encode_request(&changes).unwrap()).unwrap(),
        changes
    );
    let tasks = RequestEnvelope::new(ClientRequest::Task(TaskRequest::ListSessionTasks {
        session_id: AgentSessionId::new(),
    }));
    assert_eq!(
        decode_request(&encode_request(&tasks).unwrap()).unwrap(),
        tasks
    );
    let response = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Workspace(WorkspaceResponse::Workspaces {
            workspaces: vec![WorkspaceRecord {
                id: workspace_id,
                name: "workspace".to_owned(),
                created_at: Timestamp::from_unix_millis(5),
                updated_at: Timestamp::from_unix_millis(5),
            }],
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&response).unwrap()).unwrap(),
        response
    );
    let run = AgentRunSnapshot {
        id: RunId::new(),
        attempt_id: loom_core::RunAttemptId::new(),
        control_revision: 0,
        session_id: AgentSessionId::new(),
        task: "review".to_owned(),
        jev: None,
        model: ModelId::new("deterministic/demo"),
        thinking: None,
        state: AgentRunState::Completed,
        started_at: Timestamp::from_unix_millis(6),
        updated_at: Timestamp::from_unix_millis(7),
        completed_at: Some(Timestamp::from_unix_millis(8)),
        summary: Some("done".to_owned()),
        evidence: Vec::new(),
        approval_policy: Some(loom_core::ApprovalPolicy::auto_approve()),
    };
    let run_snapshot = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Run(RunResponse::AgentRunSnapshot(Box::new(
            loom_protocol::AgentRunSnapshotProjection {
                run,
                plan: vec![AgentPlanStep {
                    id: "validate".to_owned(),
                    description: "Validate the change".to_owned(),
                }],
                plan_progress: loom_protocol::AgentPlanProgress {
                    completed: vec![0],
                    active: Some(1),
                },
                messages: Vec::new(),
                pending_approval: None,
                pending_input: None,
                usage: Default::default(),
                activities: Vec::new(),
                message_timeline_ordinals: Vec::new(),
            },
        ))),
    );
    assert_eq!(
        decode_response(&encode_response(&run_snapshot).unwrap()).unwrap(),
        run_snapshot
    );
    let evidence = ResponseEnvelope::success(
        loom_core::RequestId::new(),
        ServerResponse::Task(TaskResponse::TaskEvidence {
            evidence: Vec::new(),
        }),
    );
    assert_eq!(
        decode_response(&encode_response(&evidence).unwrap()).unwrap(),
        evidence
    );
}

/// A run snapshot written before it recorded a policy or the Jev switches
/// stays loadable and reports neither instead of failing to decode.
#[test]
fn a_run_snapshot_without_an_approval_policy_still_decodes() {
    let snapshot = AgentRunSnapshot {
        id: RunId::new(),
        attempt_id: loom_core::RunAttemptId::new(),
        control_revision: 0,
        session_id: AgentSessionId::new(),
        task: "older snapshot".to_owned(),
        jev: None,
        model: ModelId::new("deterministic/demo"),
        thinking: None,
        state: AgentRunState::Executing,
        started_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(2),
        completed_at: None,
        summary: None,
        evidence: Vec::new(),
        approval_policy: Some(loom_core::ApprovalPolicy::auto_approve()),
    };
    let serialized = serde_json::to_value(&snapshot).unwrap();
    let mut older = serialized
        .as_object()
        .expect("a run snapshot encodes as an object")
        .clone();
    older.remove("approval_policy");
    older.remove("jev");

    let decoded: AgentRunSnapshot = serde_json::from_value(serde_json::Value::Object(older))
        .expect("a snapshot without the fields stays loadable");

    assert_eq!(decoded.approval_policy, None);
    assert_eq!(decoded.jev, None);
    assert_eq!(decoded.state, snapshot.state);
}

/// A client that reads only the policy keeps working: the payload encodes as
/// the bare policy object plus the apply scope, and a body without the scope
/// reads as the next run, which is what a backend that predates the field did
/// with a running run.
#[test]
fn an_approval_policy_payload_stays_readable_without_the_apply_scope() {
    let policy = loom_core::ApprovalPolicy::default();
    let update = loom_protocol::SessionApprovalPolicyUpdate::new(
        policy.clone(),
        loom_protocol::ApprovalPolicyApplyScope::NextRun,
    );

    let encoded = serde_json::to_value(&update).unwrap();
    assert_eq!(
        encoded["write"],
        serde_json::to_value(policy.write).unwrap()
    );
    assert_eq!(encoded["applies_from"], serde_json::json!("next_run"));
    // A reader that only needs the policy reads it through the payload.
    assert_eq!(update.destructive, policy.destructive);

    let mut older = encoded.clone();
    older
        .as_object_mut()
        .expect("the payload encodes as an object")
        .remove("applies_from");
    assert_eq!(
        serde_json::from_value::<loom_core::ApprovalPolicy>(older.clone()).unwrap(),
        policy,
        "a client that predates the scope still reads the policy"
    );
    assert_eq!(
        serde_json::from_value::<loom_protocol::SessionApprovalPolicyUpdate>(older).unwrap(),
        update
    );
}
