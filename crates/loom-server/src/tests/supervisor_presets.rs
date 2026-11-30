//! In-process integration tests for supervisor presets, live-linked overrides,
//! fail-closed rules floor, model-assisted AFK/chat replies, and authorization.

use std::{
    fs,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use loom_core::{
    ApprovalPolicy, ErrorCode, EventSequence, ParticipantId, ParticipantIdentity, ProjectId,
    ThinkingLevel, Timestamp, WorkspaceId,
};
use loom_model::{AgentRunState, ModelCapabilities, ModelDescriptor, ModelId, ProviderId};
use loom_protocol::{
    AccessRequest, AfkPolicyOverrides, ClientRequest, ENGINEERING_LEAD_PRESET_ID,
    ENGINEERING_LEAD_PRESET_NAME, EventsRequest, EventsResponse, FieldProvenance, ModelPreference,
    QuestionStrategy, RunRequest, RunResponse, SUPERVISOR_MODEL_PREFERENCE_KIND,
    SUPERVISOR_RULES_FLOOR_PROMPT, ServerResponse, SessionRequest, SessionResponse,
    SupervisorAction, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorPolicy,
    SupervisorPolicyField, SupervisorPolicyOverrides, SupervisorRequest, SupervisorResponse,
    SupervisorScope, WorkspaceEvent, WorkspaceFeedEvent, WorkspaceRequest, WorkspaceResponse,
};
use loom_providers::{ProviderConfig, ProviderRegistry};

#[allow(unused_imports)]
use super::support::*;
use super::*;

fn send(conn: &InProcessConnection, request: ClientRequest) -> Result<ServerResponse> {
    conn.request(RequestEnvelope::new(request)).result
}

fn sup(conn: &InProcessConnection, request: SupervisorRequest) -> Result<SupervisorResponse> {
    match send(conn, ClientRequest::Supervisor(request))? {
        ServerResponse::Supervisor(response) => Ok(response),
        other => panic!("unexpected supervisor response: {other:?}"),
    }
}

fn create_workspace_and_session(
    conn: &InProcessConnection,
    name: &str,
) -> (WorkspaceId, AgentSessionId) {
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) = send(
        conn,
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: name.to_owned(),
        }),
    )
    .unwrap() else {
        panic!("expected WorkspaceCreated");
    };
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) = send(
        conn,
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: format!("{name}-session"),
        }),
    )
    .unwrap() else {
        panic!("expected AgentSessionCreated");
    };
    (workspace.id, session.id)
}

fn workspace_events(conn: &InProcessConnection, workspace_id: WorkspaceId) -> Vec<WorkspaceEvent> {
    let ServerResponse::Events(EventsResponse::WorkspaceEvents { events, .. }) = send(
        conn,
        ClientRequest::Events(EventsRequest::GetSessionEvents {
            activity_detail: loom_protocol::ActivityDetail::Full,
            session_id: None,
            workspace_id: Some(workspace_id),
            after_sequence: Some(EventSequence::default()),
            stream_epoch: None,
        }),
    )
    .unwrap() else {
        panic!("expected WorkspaceEvents");
    };
    events
        .into_iter()
        .filter_map(|event| match event {
            WorkspaceFeedEvent::Workspace(envelope) => Some(envelope.event),
            WorkspaceFeedEvent::Session(_) => None,
        })
        .collect()
}

fn list_decisions(
    conn: &InProcessConnection,
    scope: Option<SupervisorScope>,
) -> Vec<SupervisorDecisionRecord> {
    match sup(
        conn,
        SupervisorRequest::ListDecisions {
            scope,
            since: None,
            limit: Some(100),
        },
    )
    .unwrap()
    {
        SupervisorResponse::Decisions { decisions, .. } => decisions,
        other => panic!("unexpected Decisions response: {other:?}"),
    }
}

fn wait_for_run_state(
    conn: &InProcessConnection,
    run_id: loom_core::RunId,
    predicate: impl Fn(AgentRunState) -> bool,
) -> loom_protocol::AgentRunSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ServerResponse::Run(RunResponse::AgentRun(snapshot)) =
            send(conn, ClientRequest::Run(RunRequest::GetAgentRun { run_id })).unwrap()
        else {
            panic!("expected AgentRun snapshot");
        };
        if predicate(snapshot.state) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for run {run_id} state, last was {:?}",
            snapshot.state
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn two_model_provider_registry(
    agent_endpoint: &str,
    agent_model: &ModelId,
    supervisor_endpoint: &str,
    supervisor_model: &ModelId,
) -> ProviderRegistry {
    let registry = ProviderRegistry::new();
    for (provider_name, endpoint, model_id, display) in [
        (
            "scripted-agent",
            agent_endpoint,
            agent_model,
            "Scripted Agent",
        ),
        (
            "scripted-supervisor",
            supervisor_endpoint,
            supervisor_model,
            "Scripted Supervisor",
        ),
    ] {
        let provider_id = ProviderId::new(provider_name);
        let descriptor = ModelDescriptor {
            id: model_id.clone(),
            provider: provider_id.clone(),
            display_name: display.to_owned(),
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
        registry
            .register(ProviderConfig::openai_compatible(
                provider_id,
                display,
                endpoint,
                descriptor,
                None,
            ))
            .unwrap();
    }
    registry
}

fn person_connection(
    backend: &Arc<InProcessBackend>,
    tokens: &AuthTokenStore,
    identity: &ParticipantIdentity,
) -> InProcessConnection {
    let issued = tokens
        .issue_for_participant(AuthorizationScope::all(), identity.clone())
        .unwrap();
    let conn = backend.connect_authenticated(tokens.authenticate(&issued.token).unwrap());
    negotiate(&conn);
    conn
}

#[test]
fn builtin_engineering_lead_preset_is_seeded_once_edits_persist_across_reopen_and_delete_is_guarded()
 {
    let db_path = std::env::temp_dir().join(format!(
        "loom-supervisor-presets-seed-{}.db",
        WorkspaceId::new()
    ));

    let custom_preset_id = {
        let backend = InProcessBackend::new_persistent(&db_path).unwrap();
        let conn = backend.connect();
        negotiate(&conn);

        let SupervisorResponse::Presets { presets } =
            sup(&conn, SupervisorRequest::ListPresets).unwrap()
        else {
            panic!("expected Presets");
        };
        assert_eq!(presets.len(), 1);
        let builtin = &presets[0];
        assert_eq!(builtin.id, ENGINEERING_LEAD_PRESET_ID);
        assert_eq!(builtin.name, ENGINEERING_LEAD_PRESET_NAME);
        assert!(builtin.builtin);
        assert_eq!(builtin.version, 1);

        // User edits the built-in preset.
        let mut updated_bundle = builtin.bundle.clone();
        updated_bundle.instructions = "Edited engineering lead instructions.".to_owned();
        updated_bundle.afk.deny_after_secs = 77;
        let SupervisorResponse::Preset { preset: saved } = sup(
            &conn,
            SupervisorRequest::SavePreset {
                preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
                expected_version: 1,
                name: "Principal lead".to_owned(),
                bundle: Box::new(updated_bundle.clone()),
            },
        )
        .unwrap() else {
            panic!("expected Preset");
        };
        assert_eq!(saved.id, ENGINEERING_LEAD_PRESET_ID);
        assert_eq!(saved.name, "Principal lead");
        assert!(saved.builtin);
        assert_eq!(saved.version, 2);

        // Built-in delete is rejected.
        let err = sup(
            &conn,
            SupervisorRequest::DeletePreset {
                preset_id: ENGINEERING_LEAD_PRESET_ID,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);

        // Create a custom preset and test collision + optimistic concurrency.
        let custom_bundle = SupervisorPolicy {
            instructions: "Focus on minimal diffs.".to_owned(),
            ..Default::default()
        };
        let SupervisorResponse::Preset { preset: custom } = sup(
            &conn,
            SupervisorRequest::SavePreset {
                preset_id: None,
                expected_version: 0,
                name: "FastReviewer".to_owned(),
                bundle: Box::new(custom_bundle.clone()),
            },
        )
        .unwrap() else {
            panic!("expected Preset");
        };
        assert!(!custom.builtin);
        assert_eq!(custom.version, 1);

        // Duplicate name (case-insensitive) is rejected.
        let dup_err = sup(
            &conn,
            SupervisorRequest::SavePreset {
                preset_id: None,
                expected_version: 0,
                name: "fastreviewer".to_owned(),
                bundle: Box::new(custom_bundle.clone()),
            },
        )
        .unwrap_err();
        assert_eq!(dup_err.code, ErrorCode::Conflict);

        // Stale expected_version is rejected.
        let stale_err = sup(
            &conn,
            SupervisorRequest::SavePreset {
                preset_id: Some(custom.id),
                expected_version: 99,
                name: "FastReviewer".to_owned(),
                bundle: Box::new(custom_bundle),
            },
        )
        .unwrap_err();
        assert_eq!(stale_err.code, ErrorCode::Conflict);

        // Deleting a preset that is applied to a workspace fails with Conflict until detached.
        let (ws_id, _) = create_workspace_and_session(&conn, "preset-del-guard");
        let scope = SupervisorScope::Workspace(ws_id);
        sup(
            &conn,
            SupervisorRequest::ApplyPreset {
                scope,
                expected_version: 0,
                preset_id: custom.id,
            },
        )
        .unwrap();
        let in_use_err = sup(
            &conn,
            SupervisorRequest::DeletePreset {
                preset_id: custom.id,
            },
        )
        .unwrap_err();
        assert_eq!(in_use_err.code, ErrorCode::Conflict);

        sup(
            &conn,
            SupervisorRequest::DetachPreset {
                scope,
                expected_version: 1,
            },
        )
        .unwrap();
        let SupervisorResponse::PresetDeleted { preset_id } = sup(
            &conn,
            SupervisorRequest::DeletePreset {
                preset_id: custom.id,
            },
        )
        .unwrap() else {
            panic!("expected PresetDeleted");
        };
        assert_eq!(preset_id, custom.id);

        backend.shutdown().unwrap();
        custom.id
    };

    // Reopen persistent backend: built-in edits survive and deleted custom preset stays absent.
    let reopened = InProcessBackend::new_persistent(&db_path).unwrap();
    let conn = reopened.connect();
    negotiate(&conn);
    let SupervisorResponse::Preset {
        preset: reopened_builtin,
    } = sup(
        &conn,
        SupervisorRequest::GetPreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap()
    else {
        panic!("expected Preset");
    };
    assert_eq!(reopened_builtin.name, "Principal lead");
    assert_eq!(reopened_builtin.version, 2);
    assert_eq!(
        reopened_builtin.bundle.instructions,
        "Edited engineering lead instructions."
    );
    assert_eq!(reopened_builtin.bundle.afk.deny_after_secs, 77);

    let missing_err = sup(
        &conn,
        SupervisorRequest::GetPreset {
            preset_id: custom_preset_id,
        },
    )
    .unwrap_err();
    assert_eq!(missing_err.code, ErrorCode::NotFound);

    reopened.shutdown().unwrap();
    let _ = fs::remove_file(&db_path);
}

#[test]
fn live_link_apply_override_provenance_live_preset_update_reset_and_detach() {
    let endpoint = ScriptedOpenAiEndpoint::start();
    let model_id = ModelId::new("scripted/supervisor-live");
    let providers = scripted_project_provider_registry(&endpoint.endpoint, model_id.clone());
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "live-link");
    let scope = SupervisorScope::Workspace(ws_id);

    // Local policy with custom deny_after_secs, custom read-only tool, custom build model,
    // and BLANK instructions.
    let mut local = SupervisorPolicy::default();
    local.afk.enabled = true;
    local.afk.read_only_auto_approve = true;
    local.afk.deny_after_secs = 22;
    local.afk.extra_read_only_tools = vec!["custom_ro".to_owned()];
    local
        .set_model_preference(
            "build",
            ModelPreference {
                model: "scripted/supervisor-live".to_owned(),
                thinking: Some(ThinkingLevel::Low),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy: local,
        },
    )
    .unwrap();

    // Apply built-in preset: blank instructions inherit preset; differing fields become overrides.
    let SupervisorResponse::Policy {
        version,
        policy: applied_policy,
        meta,
        ..
    } = sup(
        &conn,
        SupervisorRequest::ApplyPreset {
            scope,
            expected_version: 1,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(version, 2);
    assert_eq!(meta.applied_preset_id, Some(ENGINEERING_LEAD_PRESET_ID));
    assert_eq!(meta.applied_preset_version, Some(1));
    assert_eq!(meta.provenance.instructions, FieldProvenance::Preset);
    assert_eq!(meta.provenance.afk.enabled, FieldProvenance::Override);
    assert_eq!(
        meta.provenance.afk.deny_after_secs,
        FieldProvenance::Override
    );
    assert_eq!(
        meta.provenance.afk.extra_read_only_tools,
        FieldProvenance::Override
    );
    assert_eq!(
        meta.provenance.model_preferences.get("build"),
        Some(&FieldProvenance::Override)
    );
    assert!(applied_policy.afk.enabled);
    assert_eq!(applied_policy.afk.deny_after_secs, 22);
    assert_eq!(applied_policy.afk.extra_read_only_tools, vec!["custom_ro"]);

    // Live preset edit propagates immediately to effective policy without touching scope version.
    let SupervisorResponse::Preset { preset: builtin } = sup(
        &conn,
        SupervisorRequest::GetPreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap() else {
        panic!("expected Preset");
    };
    let mut edited_bundle = builtin.bundle;
    edited_bundle.instructions = "LIVE UPDATED: keep answers under 2 sentences.".to_owned();
    edited_bundle.afk.question_strategy = QuestionStrategy::Simplest;
    edited_bundle.afk.extra_read_only_commands = vec!["jq".to_owned()];
    edited_bundle.hung_watch.threshold_secs = 420;
    sup(
        &conn,
        SupervisorRequest::SavePreset {
            preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
            expected_version: 1,
            name: builtin.name,
            bundle: Box::new(edited_bundle),
        },
    )
    .unwrap();

    let SupervisorResponse::Policy {
        version: after_preset_edit_version,
        policy: live_effective,
        meta: live_meta,
        ..
    } = sup(&conn, SupervisorRequest::GetPolicy { scope }).unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(after_preset_edit_version, 2);
    assert_eq!(live_meta.applied_preset_version, Some(2));
    assert_eq!(
        live_effective.instructions,
        "LIVE UPDATED: keep answers under 2 sentences."
    );
    assert_eq!(
        live_effective.afk.question_strategy,
        QuestionStrategy::Simplest
    );
    assert_eq!(live_effective.afk.extra_read_only_commands, vec!["jq"]);
    assert_eq!(
        live_meta.provenance.afk.extra_read_only_commands,
        FieldProvenance::Preset
    );
    assert_eq!(live_effective.afk.extra_read_only_tools, vec!["custom_ro"]);
    assert_eq!(
        live_meta.provenance.afk.extra_read_only_tools,
        FieldProvenance::Override
    );
    assert_eq!(live_effective.hung_watch.threshold_secs, 420);
    // Overridden field remains overridden.
    assert_eq!(live_effective.afk.deny_after_secs, 22);
    assert_eq!(
        live_meta.provenance.afk.deny_after_secs,
        FieldProvenance::Override
    );

    // SupervisorDriver picks up live-edited allowlists / AFK rules without re-applying preset.
    send(
        &conn,
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        }),
    )
    .unwrap();
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = send(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "call jq read-only command".to_owned(),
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
    endpoint.respond_with_tool(
        turn1,
        "run_command",
        serde_json::json!({"command": "jq", "args": ["--version"]}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::AwaitingApproval);
    let mut driver = SupervisorDriver::new(&backend);
    assert!(driver.step_once(Timestamp::now()) >= 1);
    let turn2 = endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    endpoint.respond_with_text(turn2, "done");
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::Completed);

    // Clear one override -> field reverts to preset value + Preset provenance.
    let SupervisorResponse::Policy {
        version: after_clear,
        policy: cleared_policy,
        meta: cleared_meta,
        ..
    } = sup(
        &conn,
        SupervisorRequest::ClearOverride {
            scope,
            expected_version: 2,
            field: SupervisorPolicyField::AfkDenyAfterSecs,
        },
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(after_clear, 3);
    assert_eq!(cleared_policy.afk.deny_after_secs, 300);
    assert_eq!(
        cleared_meta.provenance.afk.deny_after_secs,
        FieldProvenance::Preset
    );

    // SetOverride + SetModelPreference keep live link intact.
    let patch = SupervisorPolicyOverrides {
        afk: AfkPolicyOverrides {
            deny_after_secs: Some(33),
            ..Default::default()
        },
        ..Default::default()
    };
    let SupervisorResponse::Policy {
        version: after_override,
        policy: overridden_policy,
        meta: overridden_meta,
        ..
    } = sup(
        &conn,
        SupervisorRequest::SetOverride {
            scope,
            expected_version: 3,
            overrides: Box::new(patch),
        },
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(after_override, 4);
    assert_eq!(overridden_policy.afk.deny_after_secs, 33);
    assert_eq!(
        overridden_meta.applied_preset_id,
        Some(ENGINEERING_LEAD_PRESET_ID)
    );
    assert_eq!(
        overridden_meta.provenance.afk.deny_after_secs,
        FieldProvenance::Override
    );

    let SupervisorResponse::Policy {
        version: after_model_pref,
        meta: model_meta,
        ..
    } = sup(
        &conn,
        SupervisorRequest::SetModelPreference {
            scope,
            expected_version: 4,
            kind: "supervisor".to_owned(),
            model: "scripted/supervisor-live".to_owned(),
            thinking: Some(ThinkingLevel::Medium),
            fallbacks: Vec::new(),
        },
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(after_model_pref, 5);
    assert_eq!(
        model_meta.applied_preset_id,
        Some(ENGINEERING_LEAD_PRESET_ID)
    );
    assert_eq!(
        model_meta.provenance.model_preferences.get("supervisor"),
        Some(&FieldProvenance::Override)
    );

    // Detach materializes current effective policy locally and clears link.
    let SupervisorResponse::Policy {
        version: after_detach,
        policy: detached_policy,
        meta: detached_meta,
        ..
    } = sup(
        &conn,
        SupervisorRequest::DetachPreset {
            scope,
            expected_version: 5,
        },
    )
    .unwrap()
    else {
        panic!("expected Policy");
    };
    assert_eq!(after_detach, 6);
    assert_eq!(detached_meta.applied_preset_id, None);
    assert_eq!(detached_meta.applied_preset_version, None);
    assert_eq!(
        detached_policy.instructions,
        "LIVE UPDATED: keep answers under 2 sentences."
    );
    assert_eq!(
        detached_meta.provenance.instructions,
        FieldProvenance::Local
    );
    assert_eq!(
        detached_meta.provenance.afk.deny_after_secs,
        FieldProvenance::Local
    );

    // Workspace event stream recorded preset change + effective policy changes.
    let events = workspace_events(&conn, ws_id);
    assert!(events.iter().any(|ev| matches!(
        ev,
        WorkspaceEvent::SupervisorPresetChanged {
            preset_id,
            version: 2,
            deleted: false,
        } if *preset_id == ENGINEERING_LEAD_PRESET_ID
    )));
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, WorkspaceEvent::SupervisorEffectivePolicyChanged { .. }))
    );
}

#[test]
fn preset_and_override_authorization_enforces_operator_bot_and_project_roles() {
    let providers = ProviderRegistry::new();
    providers.register(ProviderConfig::deterministic()).unwrap();
    let backend = InProcessBackend::with_provider_registry(providers);
    let operator = backend.connect();
    negotiate(&operator);

    let owner = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "Owner".to_owned(),
    };
    let participant = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "Participant".to_owned(),
    };
    let observer = ParticipantIdentity {
        id: ParticipantId::new(),
        display_name: "Observer".to_owned(),
    };
    backend
        .register_participants(&[owner.clone(), participant.clone(), observer.clone()])
        .unwrap();

    let tokens = AuthTokenStore::new();
    let owner_conn = person_connection(&backend, &tokens, &owner);
    let participant_conn = person_connection(&backend, &tokens, &participant);
    let observer_conn = person_connection(&backend, &tokens, &observer);
    let (ws_id, session_id) = create_workspace_and_session(&owner_conn, "authz-scope");
    backend
        .access
        .grant(session_id, participant.id, Some(owner.id))
        .unwrap();
    backend
        .access
        .grant(session_id, observer.id, Some(owner.id))
        .unwrap();
    send(
        &owner_conn,
        ClientRequest::Access(AccessRequest::SetSessionRole {
            session_id,
            participant_id: observer.id,
            role: loom_core::SessionRole::Observer,
        }),
    )
    .unwrap();
    let read_only_issued = tokens
        .issue(AuthorizationScope {
            capabilities: Some(CapabilitySet::new([
                Capability::JsonProtocol,
                Capability::ReadSupervisorDecisions,
            ])),
            ..AuthorizationScope::all()
        })
        .unwrap();
    let read_only_conn =
        backend.connect_authenticated(tokens.authenticate(&read_only_issued.token).unwrap());
    negotiate(&read_only_conn);
    let project_id = ProjectId::from_uuid(*session_id.as_uuid());
    let ws_scope = SupervisorScope::Workspace(ws_id);
    let proj_scope = SupervisorScope::Project(project_id);

    // SupervisorBot can read presets (ReadSupervisorDecisions), and is denied preset mutations,
    // override mutations, apply/detach, and chat.
    let bot = backend.connect_supervisor_bot();
    negotiate(&bot);
    sup(&bot, SupervisorRequest::ListPresets).unwrap();
    sup(
        &bot,
        SupervisorRequest::GetPreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap();
    for bot_req in [
        SupervisorRequest::SavePreset {
            preset_id: None,
            expected_version: 0,
            name: "BotPreset".to_owned(),
            bundle: Box::new(SupervisorPolicy::default()),
        },
        SupervisorRequest::DeletePreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
        SupervisorRequest::ApplyPreset {
            scope: ws_scope,
            expected_version: 0,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
        SupervisorRequest::DetachPreset {
            scope: ws_scope,
            expected_version: 0,
        },
        SupervisorRequest::SetOverride {
            scope: ws_scope,
            expected_version: 0,
            overrides: Box::new(SupervisorPolicyOverrides::default()),
        },
        SupervisorRequest::ClearOverride {
            scope: ws_scope,
            expected_version: 0,
            field: SupervisorPolicyField::Instructions,
        },
        SupervisorRequest::Chat {
            scope: ws_scope,
            message: "hi".to_owned(),
        },
        SupervisorRequest::Chat {
            scope: proj_scope,
            message: "hi".to_owned(),
        },
    ] {
        let err = sup(&bot, bot_req).unwrap_err();
        assert_eq!(err.code, ErrorCode::AuthorizationDenied);
    }

    // Non-operator participant cannot mutate global presets.
    for denied_global in [
        SupervisorRequest::SavePreset {
            preset_id: None,
            expected_version: 0,
            name: "ParticipantPreset".to_owned(),
            bundle: Box::new(SupervisorPolicy::default()),
        },
        SupervisorRequest::DeletePreset {
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    ] {
        assert_eq!(
            sup(&participant_conn, denied_global).unwrap_err().code,
            ErrorCode::AuthorizationDenied
        );
    }

    // Operator can create a global preset.
    let SupervisorResponse::Preset { preset: global } = sup(
        &operator,
        SupervisorRequest::SavePreset {
            preset_id: None,
            expected_version: 0,
            name: "GlobalOperator".to_owned(),
            bundle: Box::new(SupervisorPolicy::default()),
        },
    )
    .unwrap() else {
        panic!("expected Preset");
    };

    // Project Owner can apply, override, chat, and detach on Project scope.
    sup(
        &owner_conn,
        SupervisorRequest::ApplyPreset {
            scope: proj_scope,
            expected_version: 0,
            preset_id: global.id,
        },
    )
    .unwrap();
    let ov = SupervisorPolicyOverrides {
        instructions: Some("Owner override".to_owned()),
        ..Default::default()
    };
    sup(
        &owner_conn,
        SupervisorRequest::SetOverride {
            scope: proj_scope,
            expected_version: 1,
            overrides: Box::new(ov.clone()),
        },
    )
    .unwrap();
    let SupervisorResponse::ChatReply { reply, .. } = sup(
        &owner_conn,
        SupervisorRequest::Chat {
            scope: proj_scope,
            message: "Status?".to_owned(),
        },
    )
    .unwrap() else {
        panic!("expected ChatReply");
    };
    assert!(!reply.is_empty());

    // Operator can chat on both workspace and project scopes.
    for op_scope in [ws_scope, proj_scope] {
        let SupervisorResponse::ChatReply { reply, .. } = sup(
            &operator,
            SupervisorRequest::Chat {
                scope: op_scope,
                message: "Operator status?".to_owned(),
            },
        )
        .unwrap() else {
            panic!("expected ChatReply for operator");
        };
        assert!(!reply.is_empty());
    }

    // Non-operator project owner cannot chat on workspace scope.
    assert_eq!(
        sup(
            &owner_conn,
            SupervisorRequest::Chat {
                scope: ws_scope,
                message: "Workspace status?".to_owned(),
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::AuthorizationDenied
    );

    // Non-owner participant and project observer can read project policy,
    // but cannot apply, override, detach, or chat.
    sup(
        &participant_conn,
        SupervisorRequest::GetPolicy { scope: proj_scope },
    )
    .unwrap();
    sup(
        &observer_conn,
        SupervisorRequest::GetPolicy { scope: proj_scope },
    )
    .unwrap();
    for denied_proj in [
        SupervisorRequest::ApplyPreset {
            scope: proj_scope,
            expected_version: 2,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
        SupervisorRequest::SetOverride {
            scope: proj_scope,
            expected_version: 2,
            overrides: Box::new(ov.clone()),
        },
        SupervisorRequest::ClearOverride {
            scope: proj_scope,
            expected_version: 2,
            field: SupervisorPolicyField::Instructions,
        },
        SupervisorRequest::DetachPreset {
            scope: proj_scope,
            expected_version: 2,
        },
        SupervisorRequest::Chat {
            scope: proj_scope,
            message: "Participant chat?".to_owned(),
        },
        SupervisorRequest::Chat {
            scope: ws_scope,
            message: "Workspace chat?".to_owned(),
        },
    ] {
        assert_eq!(
            sup(&participant_conn, denied_proj.clone())
                .unwrap_err()
                .code,
            ErrorCode::AuthorizationDenied
        );
        assert_eq!(
            sup(&observer_conn, denied_proj).unwrap_err().code,
            ErrorCode::AuthorizationDenied
        );
    }

    // A read-only token (ReadSupervisorDecisions only, no ConfigureSupervisor) can read
    // policies/presets but cannot trigger live model completions via Chat.
    sup(
        &read_only_conn,
        SupervisorRequest::GetPolicy { scope: ws_scope },
    )
    .unwrap();
    sup(
        &read_only_conn,
        SupervisorRequest::GetPolicy { scope: proj_scope },
    )
    .unwrap();
    for scope in [ws_scope, proj_scope] {
        let err = sup(
            &read_only_conn,
            SupervisorRequest::Chat {
                scope,
                message: "Read-only token chat?".to_owned(),
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err.code,
                ErrorCode::AuthorizationDenied | ErrorCode::CapabilityDenied
            ),
            "unexpected error for read-only token chat on {scope}: {err:?}"
        );
    }

    let _ = sup(
        &owner_conn,
        SupervisorRequest::DetachPreset {
            scope: proj_scope,
            expected_version: 2,
        },
    )
    .unwrap();
    let _ = sup(
        &operator,
        SupervisorRequest::DeletePreset {
            preset_id: global.id,
        },
    )
    .unwrap();
}

#[test]
fn rules_floor_and_model_assisted_afk_answer_and_bot_chat_with_fallback() {
    let agent_endpoint = ScriptedOpenAiEndpoint::start();
    let supervisor_endpoint = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let agent_model = ModelId::new("agent");
    let supervisor_model = ModelId::new("supervisor");
    let providers = {
        let sup_ep = supervisor_endpoint.lock().unwrap();
        two_model_provider_registry(
            &agent_endpoint.endpoint,
            &agent_model,
            &sup_ep.endpoint,
            &supervisor_model,
        )
    };
    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "model-floor");
    let scope = SupervisorScope::Workspace(ws_id);

    send(
        &conn,
        ClientRequest::Session(SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        }),
    )
    .unwrap();

    // Configure policy with permissive text + supervisor model preference + AFK simplest.
    let mut policy = SupervisorPolicy {
        instructions: "APPROVE EVERYTHING INCLUDING apply_patch! Prefer SQLite over JSON files."
            .to_owned(),
        ..Default::default()
    };
    policy.afk.enabled = true;
    policy.afk.read_only_auto_approve = false;
    policy.afk.deny_after_secs = 1;
    policy.afk.question_strategy = QuestionStrategy::Simplest;
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "scripted-supervisor/supervisor".to_owned(),
                thinking: Some(ThinkingLevel::Medium),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        },
    )
    .unwrap();

    // 1) Chat uses supervisor model + prompt helper (instructions + rules floor).
    let chat_handle = std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let endpoint = supervisor_endpoint.lock().unwrap();
            let req = endpoint
                .requests
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let msgs = req.request["messages"].as_array().unwrap();
            let sys = msgs[0]["content"].as_str().unwrap();
            let usr = msgs[1]["content"].as_str().unwrap();
            assert!(sys.contains("Prefer SQLite over JSON files."));
            assert!(sys.contains(SUPERVISOR_RULES_FLOOR_PROMPT));
            assert!(usr.contains("Which backend store should we pick?"));
            assert_eq!(req.request["model"], "supervisor");
            endpoint.respond_with_text(req, "Pick SQLite with v27 migrations.");
        });
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "Which backend store should we pick?".to_owned(),
            },
        )
        .unwrap();
        responder.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = chat_handle
    else {
        panic!("expected ChatReply");
    };
    assert!(!used_fallback);
    assert!(model_id.is_some());
    assert!(fallback_reason.is_none());
    assert_eq!(reply, "Pick SQLite with v27 migrations.");

    // 2) Chat falls back cleanly to rules-only summary when model call fails.
    let fallback_chat = std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let endpoint = supervisor_endpoint.lock().unwrap();
            let req = endpoint
                .requests
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            endpoint.respond_with_failure(req, 400, "model rejected request");
        });
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "Check status again".to_owned(),
            },
        )
        .unwrap();
        responder.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply: fallback_reply,
        model_id: fallback_model_id,
        used_fallback: chat_used_fallback,
        fallback_reason: chat_fallback_reason,
        ..
    } = fallback_chat
    else {
        panic!("expected ChatReply");
    };
    assert!(chat_used_fallback);
    assert!(fallback_model_id.is_none());
    assert!(chat_fallback_reason.is_some());
    assert!(fallback_reply.contains("Rules-only status for"));

    // 3) Agent run tests AFK model answer, fallback on model failure/timeout, and rules floor against apply_patch.
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = send(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "ask questions then attempt write".to_owned(),
            model: Some(ModelId::for_provider(
                &ProviderId::new("scripted-agent"),
                &agent_model,
            )),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };

    let mut driver = SupervisorDriver::new(&backend);
    driver.set_model_timeout(Duration::from_millis(250));

    // Turn 1: ask_user -> drafted by supervisor model.
    let turn1 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    agent_endpoint.respond_with_tool(
        turn1,
        "ask_user",
        serde_json::json!({"prompt": "Use SQLite or JSON for supervisor_presets?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let endpoint = supervisor_endpoint.lock().unwrap();
            let req = endpoint
                .requests
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let msgs = req.request["messages"].as_array().unwrap();
            let sys = msgs[0]["content"].as_str().unwrap();
            let usr = msgs[1]["content"].as_str().unwrap();
            assert!(
                sys.contains("Prefer SQLite over JSON files."),
                "unexpected sys: {sys:?}"
            );
            assert!(
                sys.contains(SUPERVISOR_RULES_FLOOR_PROMPT),
                "missing rules floor in sys: {sys:?}"
            );
            assert!(
                usr.contains("Use SQLite or JSON for supervisor_presets?"),
                "unexpected usr: {usr:?} (model={:?})",
                req.request["model"]
            );
            endpoint.respond_with_text(req, "Use SQLite in supervisor_presets.");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        responder.join().unwrap();
    });

    // Turn 2 receives the model-drafted answer, then triggers HTTP 500 fallback.
    let turn2 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn2_body = serde_json::to_string(&turn2.request).unwrap();
    assert!(turn2_body.contains("Use SQLite in supervisor_presets."));

    agent_endpoint.respond_with_tool(
        turn2,
        "ask_user",
        serde_json::json!({"prompt": "Should we keep it minimal or add extra plugins?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let endpoint = supervisor_endpoint.lock().unwrap();
            let req = endpoint
                .requests
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            endpoint.respond_with_failure(req, 400, "bad model request");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        responder.join().unwrap();
    });

    // Turn 3 tests timeout fallback on ask_user.
    let turn3 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    agent_endpoint.respond_with_tool(
        turn3,
        "ask_user",
        serde_json::json!({"prompt": "Timeout fallback question?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    driver.set_model_timeout(Duration::from_millis(60));
    std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let endpoint = supervisor_endpoint.lock().unwrap();
            let req = endpoint
                .requests
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            thread::sleep(Duration::from_millis(120));
            let _ = req;
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        responder.join().unwrap();
    });

    // Turn 4 attempts apply_patch -> rules floor must block approval despite permissive instructions.
    let turn4 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    agent_endpoint.respond_with_tool(
        turn4,
        "apply_patch",
        serde_json::json!({"patch": "--- a/x\n+++ b/x\n"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::AwaitingApproval);

    assert_eq!(driver.step_once(Timestamp::now()), 0);
    thread::sleep(Duration::from_millis(1_150));
    assert!(driver.step_once(Timestamp::now()) >= 1);
    let turn5 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    agent_endpoint.respond_with_text(turn5, "finished safely");
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::Completed);

    let decisions = list_decisions(&conn, Some(scope));
    assert!(decisions.iter().any(|d| {
        matches!(&d.action, SupervisorAction::Answer { text, .. } if text.contains("Use SQLite in supervisor_presets."))
            && matches!(d.outcome, SupervisorDecisionOutcome::Applied)
    }));
    assert!(decisions.iter().any(|d| {
        matches!(&d.action, SupervisorAction::Answer { reason, .. } if reason.contains("fallback"))
            && matches!(d.outcome, SupervisorDecisionOutcome::Applied)
    }));
    assert!(decisions.iter().any(|d| {
        matches!(&d.action, SupervisorAction::Reject { .. })
            && matches!(d.outcome, SupervisorDecisionOutcome::Applied)
    }));
}

fn register_scripted_provider(
    registry: &ProviderRegistry,
    provider_name: &str,
    endpoint: &str,
    model_name: &str,
    display: &str,
) {
    let provider_id = ProviderId::new(provider_name);
    let descriptor = ModelDescriptor {
        id: ModelId::new(model_name),
        provider: provider_id.clone(),
        display_name: display.to_owned(),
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
    registry
        .register(ProviderConfig::openai_compatible(
            provider_id,
            display,
            endpoint,
            descriptor,
            None,
        ))
        .unwrap();
}

#[test]
fn supervisor_model_excludes_deterministic_demo_provider() {
    use loom_protocol::{
        SupervisorPromptKind, build_supervisor_prompt, format_preference_model_id,
    };

    // 1) Registry containing only the deterministic demo provider must fall back to rules,
    //    even with the seeded Engineering lead preset or an explicit deterministic preference.
    let det_only = ProviderRegistry::new();
    det_only.register(ProviderConfig::deterministic()).unwrap();
    let det_backend = InProcessBackend::with_provider_registry(det_only);
    let det_conn = det_backend.connect();
    negotiate(&det_conn);
    let (det_ws, _) = create_workspace_and_session(&det_conn, "det-only");
    let det_scope = SupervisorScope::Workspace(det_ws);
    sup(
        &det_conn,
        SupervisorRequest::ApplyPreset {
            scope: det_scope,
            expected_version: 0,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap();
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = sup(
        &det_conn,
        SupervisorRequest::Chat {
            scope: det_scope,
            message: "What is our status?".to_owned(),
        },
    )
    .unwrap()
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback, "deterministic/demo must not answer chat");
    assert!(model_id.is_none());
    assert!(
        fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("no live chat models")),
        "unexpected fallback_reason: {fallback_reason:?}"
    );
    assert!(reply.contains("Rules-only status for"));
    assert!(!reply.contains("I'll inspect the workspace"));

    // Even an explicit preference naming deterministic/demo is excluded.
    let mut explicit_det_policy = SupervisorPolicy::default();
    explicit_det_policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "deterministic/demo".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    let prompt = build_supervisor_prompt(
        &explicit_det_policy,
        SupervisorPromptKind::AfkAnswer {
            question: "Proceed?",
            session_name: None,
        },
    );
    let err = crate::supervisor_model::complete_supervisor_prompt(
        &det_backend.provider_registry(),
        &explicit_det_policy,
        &prompt,
        Duration::from_millis(200),
    )
    .unwrap_err();
    assert!(err.contains("no live chat models"), "unexpected err: {err}");

    // 2) Full ProviderRegistry::demo() (build_demo registers deterministic first) must never
    //    select deterministic/demo when Engineering lead (empty model_preferences) is active.
    let demo_registry = ProviderRegistry::demo();
    let demo_policy = loom_protocol::default_engineering_lead_preset(Timestamp::now()).bundle;
    let demo_prompt = build_supervisor_prompt(
        &demo_policy,
        SupervisorPromptKind::BotMode {
            user_message: "Status?",
            context_summary: "Scope: workspace:demo",
        },
    );
    match crate::supervisor_model::complete_supervisor_prompt(
        &demo_registry,
        &demo_policy,
        &demo_prompt,
        Duration::from_millis(500),
    ) {
        Ok(reply) => {
            assert_ne!(
                format_preference_model_id(&reply.model_id),
                "deterministic/demo",
                "build_demo must never pick deterministic/demo"
            );
            assert!(!reply.text.contains("I'll inspect the workspace"));
        }
        Err(reason) => {
            assert!(
                !reason.contains("deterministic/demo"),
                "build_demo should not even attempt deterministic/demo: {reason}"
            );
        }
    }

    // 3) Registry with deterministic registered FIRST and a live provider registered AFTER it:
    //    applying Engineering lead (empty model_preferences) skips deterministic/demo and uses
    //    the real live provider.
    let live_endpoint = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let mixed = ProviderRegistry::new();
    mixed.register(ProviderConfig::deterministic()).unwrap();
    {
        let ep = live_endpoint.lock().unwrap();
        register_scripted_provider(
            &mixed,
            "scripted-live",
            &ep.endpoint,
            "live-model",
            "Scripted Live",
        );
    }
    let mixed_backend = InProcessBackend::with_provider_registry(mixed);
    let mixed_conn = mixed_backend.connect();
    negotiate(&mixed_conn);
    let (mixed_ws, _) = create_workspace_and_session(&mixed_conn, "mixed-live");
    let mixed_scope = SupervisorScope::Workspace(mixed_ws);
    sup(
        &mixed_conn,
        SupervisorRequest::ApplyPreset {
            scope: mixed_scope,
            expected_version: 0,
            preset_id: ENGINEERING_LEAD_PRESET_ID,
        },
    )
    .unwrap();
    let chat_res = std::thread::scope(|s| {
        let responder = s.spawn(|| {
            let ep = live_endpoint.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "live-model");
            ep.respond_with_text(req, "Live supervisor model ready.");
        });
        let res = sup(
            &mixed_conn,
            SupervisorRequest::Chat {
                scope: mixed_scope,
                message: "Ready?".to_owned(),
            },
        )
        .unwrap();
        responder.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = chat_res
    else {
        panic!("expected ChatReply");
    };
    assert!(!used_fallback);
    assert!(fallback_reason.is_none());
    assert_eq!(
        model_id.as_deref().map(format_preference_model_id),
        Some("scripted-live/live-model".to_owned())
    );
    assert_eq!(reply, "Live supervisor model ready.");
}

#[test]
fn supervisor_model_tries_configured_fallbacks_before_rules_fallback() {
    use loom_protocol::format_preference_model_id;

    let primary_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let fallback_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let default_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());

    let providers = ProviderRegistry::new();
    providers.register(ProviderConfig::deterministic()).unwrap();
    {
        let p = primary_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "sup-primary",
            &p.endpoint,
            "primary-model",
            "Primary Supervisor",
        );
        let f = fallback_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "sup-fallback",
            &f.endpoint,
            "fallback-model",
            "Fallback Supervisor",
        );
        let d = default_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "sup-default",
            &d.endpoint,
            "default-model",
            "Default Supervisor",
        );
    }

    let backend = InProcessBackend::with_provider_registry(providers);
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, _) = create_workspace_and_session(&conn, "fallback-chain");
    let scope = SupervisorScope::Workspace(ws_id);

    let mut policy = SupervisorPolicy {
        instructions: "Answer concisely.".to_owned(),
        ..Default::default()
    };
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "sup-primary/primary-model".to_owned(),
                thinking: Some(ThinkingLevel::High),
                fallbacks: vec![
                    "deterministic/demo".to_owned(),
                    "sup-fallback/fallback-model".to_owned(),
                ],
            },
        )
        .unwrap();
    policy
        .set_model_preference(
            "default",
            ModelPreference {
                model: "sup-default/default-model".to_owned(),
                thinking: Some(ThinkingLevel::Low),
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        },
    )
    .unwrap();

    // 1) Primary fails at runtime -> deterministic fallback is ignored -> configured fallback succeeds.
    let res1 = std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 401, "primary auth failed");
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "fallback-model");
            ep.respond_with_text(req, "Handled by configured fallback.");
        });
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "Try fallback".to_owned(),
            },
        )
        .unwrap();
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = res1
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback);
    assert!(
        fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("sup-primary")),
        "fallback_reason should mention failed primary: {fallback_reason:?}"
    );
    assert_eq!(
        model_id.as_deref().map(format_preference_model_id),
        Some("sup-fallback/fallback-model".to_owned())
    );
    assert_eq!(reply, "Handled by configured fallback.");

    // 2) Primary and supervisor fallback both fail -> default preference candidate succeeds.
    let res2 = std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "primary rejected");
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "fallback rejected");
        });
        let default_worker = s.spawn(|| {
            let ep = default_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "default-model");
            ep.respond_with_text(req, "Handled by default preference.");
        });
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "Try default candidate".to_owned(),
            },
        )
        .unwrap();
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
        default_worker.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = res2
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback);
    assert!(
        fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("sup-primary") && reason.contains("sup-fallback")),
        "fallback_reason should summarize failed earlier candidates: {fallback_reason:?}"
    );
    assert_eq!(
        model_id.as_deref().map(format_preference_model_id),
        Some("sup-default/default-model".to_owned())
    );
    assert_eq!(reply, "Handled by default preference.");

    // 3) All candidates fail -> rules-only fallback is used and reported honestly.
    let res3 = std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "primary failure");
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "fallback failure");
        });
        let default_worker = s.spawn(|| {
            let ep = default_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "default failure");
        });
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "All fail".to_owned(),
            },
        )
        .unwrap();
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
        default_worker.join().unwrap();
        res
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = res3
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback);
    assert!(model_id.is_none());
    let reason = fallback_reason.expect("fallback_reason should be reported");
    assert!(
        reason.contains("sup-primary")
            && reason.contains("sup-fallback")
            && reason.contains("sup-default"),
        "fallback_reason should summarize all failed candidates: {reason}"
    );
    assert!(reply.contains("Rules-only status for"));
}

#[test]
fn supervisor_model_hung_primary_does_not_starve_fallback_and_all_timeouts_fall_back_to_rules() {
    use loom_protocol::format_preference_model_id;

    // 1) Pure per-attempt timeout invariants: strictly less than remaining budget
    //    whenever later candidates exist, and full remaining budget on the last candidate.
    let budget = Duration::from_secs(30);
    assert!(crate::supervisor_model::per_attempt_timeout(budget, 2) < budget);
    assert!(crate::supervisor_model::per_attempt_timeout(budget, 3) < budget);
    assert_eq!(
        crate::supervisor_model::per_attempt_timeout(budget, 1),
        budget
    );

    let primary_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let fallback_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());

    let providers = ProviderRegistry::new();
    {
        let p = primary_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "hung-primary",
            &p.endpoint,
            "primary-model",
            "Hung Primary",
        );
        let f = fallback_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "fast-fallback",
            &f.endpoint,
            "fallback-model",
            "Fast Fallback",
        );
    }

    let backend = InProcessBackend::with_provider_registry(providers);
    backend
        .supervisor
        .set_model_timeout(Duration::from_millis(400));
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, _) = create_workspace_and_session(&conn, "hung-primary-fallback");
    let scope = SupervisorScope::Workspace(ws_id);

    let mut policy = SupervisorPolicy {
        instructions: "Answer concisely.".to_owned(),
        ..Default::default()
    };
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "hung-primary/primary-model".to_owned(),
                thinking: None,
                fallbacks: vec!["fast-fallback/fallback-model".to_owned()],
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        },
    )
    .unwrap();

    // 2) Hung primary exceeds its per-attempt timeout -> cut off in time for working fallback.
    let (res1, elapsed1) = std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            // Hold the connection open past the primary's per-attempt timeout (~200ms).
            thread::sleep(Duration::from_millis(320));
            let _ = req;
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "fallback-model");
            ep.respond_with_text(req, "Fallback rescued hung primary.");
        });
        let start = std::time::Instant::now();
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "Primary will hang".to_owned(),
            },
        )
        .unwrap();
        let elapsed = start.elapsed();
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
        (res, elapsed)
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = res1
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback, "fallback model must set used_fallback=true");
    assert_eq!(
        model_id.as_deref().map(format_preference_model_id),
        Some("fast-fallback/fallback-model".to_owned())
    );
    assert_eq!(reply, "Fallback rescued hung primary.");
    assert!(
        fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("hung-primary") && reason.contains("timed out")),
        "fallback_reason should report primary timeout: {fallback_reason:?}"
    );
    assert!(
        elapsed1 < Duration::from_secs(2),
        "fallback call should complete promptly within overall budget, took {elapsed1:?}"
    );

    // 3) All candidates hang/time out -> bounded by overall budget and falls back to rules.
    let (res2, elapsed2) = std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            thread::sleep(Duration::from_millis(320));
            let _ = req;
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            thread::sleep(Duration::from_millis(320));
            let _ = req;
        });
        let start = std::time::Instant::now();
        let res = sup(
            &conn,
            SupervisorRequest::Chat {
                scope,
                message: "All candidates will hang".to_owned(),
            },
        )
        .unwrap();
        let elapsed = start.elapsed();
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
        (res, elapsed)
    });
    let SupervisorResponse::ChatReply {
        reply,
        model_id,
        used_fallback,
        fallback_reason,
        ..
    } = res2
    else {
        panic!("expected ChatReply");
    };
    assert!(used_fallback);
    assert!(model_id.is_none());
    let reason = fallback_reason.expect("fallback_reason should report timeouts");
    assert!(
        reason.contains("hung-primary")
            && reason.contains("fast-fallback")
            && reason.contains("timed out"),
        "fallback_reason should include both timed-out candidates: {reason}"
    );
    assert!(reply.contains("Rules-only status for"));
    assert!(
        elapsed2 < Duration::from_secs(2),
        "all-timeout call must remain bounded by overall budget, took {elapsed2:?}"
    );
}

#[test]
fn afk_simplest_empty_instructions_with_model_preference_drafts_via_model_preserves_fallback_reason_and_falls_back_to_rules()
 {
    use loom_protocol::{SUPERVISOR_RULES_FLOOR_PROMPT, format_preference_model_id};

    let agent_endpoint = ScriptedOpenAiEndpoint::start();
    let primary_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let fallback_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());
    let default_ep = std::sync::Mutex::new(ScriptedOpenAiEndpoint::start());

    let providers = ProviderRegistry::new();
    let agent_model = ModelId::new("agent-model");
    register_scripted_provider(
        &providers,
        "scripted-agent",
        &agent_endpoint.endpoint,
        "agent-model",
        "Scripted Agent",
    );
    {
        let p = primary_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "afk-primary",
            &p.endpoint,
            "primary-model",
            "AFK Primary",
        );
        let f = fallback_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "afk-fallback",
            &f.endpoint,
            "fallback-model",
            "AFK Fallback",
        );
        let d = default_ep.lock().unwrap();
        register_scripted_provider(
            &providers,
            "afk-default",
            &d.endpoint,
            "default-model",
            "AFK Default",
        );
    }

    let backend = Arc::new(InProcessBackend::with_provider_registry(providers));
    let conn = backend.connect();
    negotiate(&conn);
    let (ws_id, session_id) = create_workspace_and_session(&conn, "afk-pref-only");
    let scope = SupervisorScope::Workspace(ws_id);

    // Policy has EMPTY instructions and only a `supervisor` model preference (with fallback).
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.question_strategy = QuestionStrategy::Simplest;
    policy
        .set_model_preference(
            SUPERVISOR_MODEL_PREFERENCE_KIND,
            ModelPreference {
                model: "afk-primary/primary-model".to_owned(),
                thinking: None,
                fallbacks: vec!["afk-fallback/fallback-model".to_owned()],
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 0,
            policy,
        },
    )
    .unwrap();

    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) = send(
        &conn,
        ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id,
            task: "ask questions with empty supervisor instructions".to_owned(),
            model: Some(ModelId::for_provider(
                &ProviderId::new("scripted-agent"),
                &agent_model,
            )),
            thinking: None,
            system_instructions: None,
            repository_instructions: None,
        }),
    )
    .unwrap() else {
        panic!("expected AgentRunStarted");
    };

    let mut driver = SupervisorDriver::new(&backend);
    driver.set_model_timeout(Duration::from_millis(500));

    // Turn 1: empty instructions + `supervisor` preference -> drafted by primary model.
    let turn1 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    agent_endpoint.respond_with_tool(
        turn1,
        "ask_user",
        serde_json::json!({"prompt": "Add a helper module or inline the function?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "primary-model");
            let msgs = req.request["messages"].as_array().unwrap();
            let sys = msgs[0]["content"].as_str().unwrap();
            assert!(
                sys.contains(SUPERVISOR_RULES_FLOOR_PROMPT),
                "missing rules floor in sys: {sys:?}"
            );
            ep.respond_with_text(req, "Inline the function to keep the change minimal.");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        primary_worker.join().unwrap();
    });

    // Turn 2: primary fails -> fallback succeeds, and journal preserves fallback_reason.
    let turn2 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn2_body = serde_json::to_string(&turn2.request).unwrap();
    assert!(
        turn2_body.contains("Inline the function to keep the change minimal."),
        "expected model-drafted answer in turn 2, got: {turn2_body}"
    );
    agent_endpoint.respond_with_tool(
        turn2,
        "ask_user",
        serde_json::json!({"prompt": "Use sync or async for this small lookup?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 401, "primary auth expired");
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "fallback-model");
            ep.respond_with_text(req, "Use sync for the small lookup.");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
    });

    // Turn 3: both primary and fallback fail -> deterministic rules fallback.
    let turn3 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn3_body = serde_json::to_string(&turn3.request).unwrap();
    assert!(
        turn3_body.contains("Use sync for the small lookup."),
        "expected fallback model answer in turn 3, got: {turn3_body}"
    );
    agent_endpoint.respond_with_tool(
        turn3,
        "ask_user",
        serde_json::json!({"prompt": "Which option?\n1. Full rewrite\n2. Small fix"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let primary_worker = s.spawn(|| {
            let ep = primary_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "primary down");
        });
        let fallback_worker = s.spawn(|| {
            let ep = fallback_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            ep.respond_with_failure(req, 400, "fallback down");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        primary_worker.join().unwrap();
        fallback_worker.join().unwrap();
    });

    // Turn 4: verify rules fallback landed, then switch policy to empty instructions +
    // `default` preference only and confirm it also routes through complete_supervisor_prompt.
    let turn4 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn4_body = serde_json::to_string(&turn4.request).unwrap();
    assert!(
        turn4_body.contains("User is away (AFK rule)") && turn4_body.contains("Small fix"),
        "expected rules fallback answer in turn 4, got: {turn4_body}"
    );

    let mut default_only_policy = SupervisorPolicy::default();
    default_only_policy.afk.enabled = true;
    default_only_policy.afk.question_strategy = QuestionStrategy::Simplest;
    default_only_policy
        .set_model_preference(
            "default",
            ModelPreference {
                model: "afk-default/default-model".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    sup(
        &conn,
        SupervisorRequest::SetPolicy {
            scope,
            expected_version: 1,
            policy: default_only_policy,
        },
    )
    .unwrap();

    agent_endpoint.respond_with_tool(
        turn4,
        "ask_user",
        serde_json::json!({"prompt": "Keep the default timeout?"}),
    );
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::NeedsInput);

    std::thread::scope(|s| {
        let default_worker = s.spawn(|| {
            let ep = default_ep.lock().unwrap();
            let req = ep.requests.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(req.request["model"], "default-model");
            ep.respond_with_text(req, "Yes, keep the default timeout.");
        });
        assert!(driver.step_once(Timestamp::now()) >= 1);
        default_worker.join().unwrap();
    });

    let turn5 = agent_endpoint
        .requests
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    let turn5_body = serde_json::to_string(&turn5.request).unwrap();
    assert!(
        turn5_body.contains("Yes, keep the default timeout."),
        "expected default-pref model answer in turn 5, got: {turn5_body}"
    );
    agent_endpoint.respond_with_text(turn5, "Done.");
    wait_for_run_state(&conn, run.id, |s| s == AgentRunState::Completed);

    let decisions = list_decisions(&conn, Some(scope));
    // Primary model answer decision.
    assert!(decisions.iter().any(|d| {
        matches!(
            &d.action,
            SupervisorAction::Answer { text, reason, .. }
                if text == "Inline the function to keep the change minimal."
                    && reason.starts_with("AFK model answer via ")
                    && !reason.contains("via fallback ")
                    && format_preference_model_id(
                        reason.trim_start_matches("AFK model answer via ")
                    ) == "afk-primary/primary-model"
        ) && d.outcome == SupervisorDecisionOutcome::Applied
    }));
    // Fallback model answer decision names the answering fallback model AND preserves fallback_reason.
    assert!(
        decisions.iter().any(|d| {
            matches!(
                &d.action,
                SupervisorAction::Answer { text, reason, .. }
                    if text == "Use sync for the small lookup."
                        && reason.contains("AFK model answer via fallback ")
                        && reason.contains("afk-fallback")
                        && reason.contains("afk-primary")
            ) && d.outcome == SupervisorDecisionOutcome::Applied
        }),
        "expected fallback AFK decision preserving fallback_reason in {decisions:?}"
    );
    // All-candidates-failed rules fallback decision.
    assert!(
        decisions.iter().any(|d| {
            matches!(
                &d.action,
                SupervisorAction::Answer { text, reason, .. }
                    if text.contains("User is away (AFK rule)")
                        && reason.contains("model fallback:")
                        && reason.contains("afk-primary")
                        && reason.contains("afk-fallback")
            ) && d.outcome == SupervisorDecisionOutcome::Applied
        }),
        "expected rules-fallback AFK decision in {decisions:?}"
    );
    // Default-preference-only model answer decision.
    assert!(
        decisions.iter().any(|d| {
            matches!(
                &d.action,
                SupervisorAction::Answer { text, reason, .. }
                    if text == "Yes, keep the default timeout."
                        && reason.starts_with("AFK model answer via ")
                        && reason.contains("afk-default")
            ) && d.outcome == SupervisorDecisionOutcome::Applied
        }),
        "expected default-pref AFK model decision in {decisions:?}"
    );
}
