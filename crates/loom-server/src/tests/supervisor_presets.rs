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
    AfkPolicyOverrides, ClientRequest, ENGINEERING_LEAD_PRESET_ID, ENGINEERING_LEAD_PRESET_NAME,
    EventsRequest, EventsResponse, FieldProvenance, ModelPreference, QuestionStrategy, RunRequest,
    RunResponse, SUPERVISOR_MODEL_PREFERENCE_KIND, SUPERVISOR_RULES_FLOOR_PROMPT, ServerResponse,
    SessionRequest, SessionResponse, SupervisorAction, SupervisorDecisionOutcome,
    SupervisorDecisionRecord, SupervisorPolicy, SupervisorPolicyField, SupervisorPolicyOverrides,
    SupervisorRequest, SupervisorResponse, SupervisorScope, WorkspaceEvent, WorkspaceFeedEvent,
    WorkspaceRequest, WorkspaceResponse,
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
    let backend = InProcessBackend::new();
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
    backend
        .register_participants(&[owner.clone(), participant.clone()])
        .unwrap();

    let tokens = AuthTokenStore::new();
    let owner_conn = person_connection(&backend, &tokens, &owner);
    let participant_conn = person_connection(&backend, &tokens, &participant);
    let (ws_id, session_id) = create_workspace_and_session(&owner_conn, "authz-scope");
    backend
        .access
        .grant(session_id, participant.id, Some(owner.id))
        .unwrap();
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

    // Non-owner participant can read project policy, but cannot apply, override, or detach.
    sup(
        &participant_conn,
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
            overrides: Box::new(ov),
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
    ] {
        assert_eq!(
            sup(&participant_conn, denied_proj).unwrap_err().code,
            ErrorCode::AuthorizationDenied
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
