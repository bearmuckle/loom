use loom_supervisor::{QuestionStrategy, SupervisorPolicy, SupervisorScope};

use super::*;

#[test]
fn supervisor_policy_persists_across_reopen_and_enforces_optimistic_version() {
    let dir = std::env::temp_dir().join(format!("loom-supervisor-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");
    let persistence = FilePersistence::new(&db_path).unwrap();

    let ws_scope = SupervisorScope::Workspace(WorkspaceId::new());
    let proj_scope = SupervisorScope::Project(ProjectId::new());

    assert_eq!(persistence.load_supervisor_policy(ws_scope).unwrap(), None);
    assert!(
        persistence
            .load_all_supervisor_policies()
            .unwrap()
            .is_empty()
    );

    // Creating with non-zero expected_version fails with Conflict.
    let err = persistence
        .save_supervisor_policy(
            ws_scope,
            1,
            &SupervisorPolicy::default(),
            Timestamp::from_unix_millis(100),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);

    // Creating with expected_version 0 stores version 1.
    let mut policy = SupervisorPolicy::default();
    policy.afk.enabled = true;
    policy.afk.deny_after_secs = 42;
    policy.afk.question_strategy = QuestionStrategy::Simplest;
    let saved = persistence
        .save_supervisor_policy(ws_scope, 0, &policy, Timestamp::from_unix_millis(1000))
        .unwrap();
    assert_eq!(saved.version, 1);
    assert_eq!(saved.policy, policy);

    // Stale expected_version 0 now fails with Conflict.
    let err = persistence
        .save_supervisor_policy(ws_scope, 0, &policy, Timestamp::from_unix_millis(1500))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);

    // Updating with expected_version 1 advances to version 2.
    policy.hung_watch.threshold_secs = 120;
    let updated = persistence
        .save_supervisor_policy(ws_scope, 1, &policy, Timestamp::from_unix_millis(2000))
        .unwrap();
    assert_eq!(updated.version, 2);

    // Project scope is independent.
    let proj_saved = persistence
        .save_supervisor_policy(
            proj_scope,
            0,
            &SupervisorPolicy::default(),
            Timestamp::from_unix_millis(2500),
        )
        .unwrap();
    assert_eq!(proj_saved.version, 1);

    // Reopen from disk and verify both policies survived.
    drop(persistence);
    let reopened = FilePersistence::new(&db_path).unwrap();
    assert_eq!(
        reopened.load_supervisor_policy(ws_scope).unwrap(),
        Some(updated)
    );
    assert_eq!(
        reopened.load_supervisor_policy(proj_scope).unwrap(),
        Some(proj_saved)
    );
    assert_eq!(reopened.load_all_supervisor_policies().unwrap().len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn supervisor_presets_seed_once_enforce_concurrency_and_block_builtin_or_applied_delete() {
    use loom_core::SupervisorPresetId;
    use loom_supervisor::{
        AfkPolicyOverrides, ENGINEERING_LEAD_PRESET_ID, SupervisorPolicyDocument,
        SupervisorPolicyOverrides,
    };

    let dir = std::env::temp_dir().join(format!("loom-supervisor-presets-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");
    let persistence = FilePersistence::new(&db_path).unwrap();
    persistence
        .seed_builtin_supervisor_presets(Timestamp::from_unix_millis(1_000))
        .unwrap();

    // Built-in Engineering lead is seeded on initial DB creation.
    let seeded = persistence
        .load_supervisor_preset(ENGINEERING_LEAD_PRESET_ID)
        .unwrap()
        .expect("built-in Engineering lead preset must be seeded");
    assert!(seeded.builtin);
    assert_eq!(seeded.version, 1);

    // Edit the built-in preset and verify second boot/seed does not overwrite edits.
    let mut edited_bundle = seeded.bundle.clone();
    edited_bundle.instructions = "Edited lead instructions".to_owned();
    let edited = persistence
        .save_supervisor_preset(
            ENGINEERING_LEAD_PRESET_ID,
            1,
            "Engineering lead",
            &edited_bundle,
            true,
            Timestamp::from_unix_millis(seeded.created_at.as_unix_millis() + 1_000),
        )
        .unwrap();
    assert_eq!(edited.version, 2);
    assert_eq!(edited.bundle.instructions, "Edited lead instructions");

    persistence
        .seed_builtin_supervisor_presets(Timestamp::from_unix_millis(3_000))
        .unwrap();
    drop(persistence);
    let reopened = FilePersistence::open(&db_path).unwrap();
    let after_reopen = reopened
        .load_supervisor_preset(ENGINEERING_LEAD_PRESET_ID)
        .unwrap()
        .unwrap();
    assert_eq!(after_reopen.version, 2);
    assert_eq!(after_reopen.bundle.instructions, "Edited lead instructions");

    // Deleting built-in preset is rejected.
    let err = reopened
        .delete_supervisor_preset(ENGINEERING_LEAD_PRESET_ID)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);

    // Create a custom preset; duplicate name is rejected with Conflict.
    let custom_id = SupervisorPresetId::new();
    let custom_bundle = SupervisorPolicy {
        instructions: "Fast reviewer".to_owned(),
        ..Default::default()
    };
    let custom = reopened
        .save_supervisor_preset(
            custom_id,
            0,
            "Fast reviewer",
            &custom_bundle,
            false,
            Timestamp::from_unix_millis(4_000),
        )
        .unwrap();
    assert!(!custom.builtin);
    assert_eq!(custom.version, 1);

    let dup_err = reopened
        .save_supervisor_preset(
            SupervisorPresetId::new(),
            0,
            "fast reviewer",
            &custom_bundle,
            false,
            Timestamp::from_unix_millis(4_500),
        )
        .unwrap_err();
    assert_eq!(dup_err.code, ErrorCode::Conflict);

    // Store unrelated local and preset-linked policies alongside the target scope.
    let other_ws_scope = SupervisorScope::Workspace(WorkspaceId::new());
    reopened
        .save_supervisor_policy(
            other_ws_scope,
            0,
            &SupervisorPolicy::default(),
            Timestamp::from_unix_millis(4_800),
        )
        .unwrap();
    let other_proj_scope = SupervisorScope::Project(ProjectId::new());
    let other_preset_doc = SupervisorPolicyDocument {
        policy: SupervisorPolicy::default(),
        applied_preset_id: Some(ENGINEERING_LEAD_PRESET_ID),
        overrides: SupervisorPolicyOverrides::default(),
    };
    reopened
        .save_supervisor_policy_document(
            other_proj_scope,
            0,
            &other_preset_doc,
            Timestamp::from_unix_millis(4_900),
        )
        .unwrap();

    // Apply custom preset to a workspace policy and save document.
    let ws_scope = SupervisorScope::Workspace(WorkspaceId::new());
    let doc = SupervisorPolicyDocument {
        policy: SupervisorPolicy::default(),
        applied_preset_id: Some(custom_id),
        overrides: SupervisorPolicyOverrides {
            afk: AfkPolicyOverrides {
                enabled: Some(true),
                ..Default::default()
            },
            ..Default::default()
        },
    };
    let stored_policy = reopened
        .save_supervisor_policy_document(ws_scope, 0, &doc, Timestamp::from_unix_millis(5_000))
        .unwrap();
    assert_eq!(stored_policy.applied_preset_id, Some(custom_id));
    assert_eq!(stored_policy.overrides.afk.enabled, Some(true));

    // Deleting a preset while applied is rejected with Conflict naming the scope.
    let in_use_err = reopened.delete_supervisor_preset(custom_id).unwrap_err();
    assert_eq!(in_use_err.code, ErrorCode::Conflict);
    assert!(
        in_use_err.message.contains(&ws_scope.to_string()),
        "conflict message should name applied scope: {}",
        in_use_err.message
    );

    // Detach and verify delete succeeds cleanly even while other policies remain.
    let detached_doc = SupervisorPolicyDocument {
        policy: custom_bundle.clone(),
        applied_preset_id: None,
        overrides: SupervisorPolicyOverrides::default(),
    };
    reopened
        .save_supervisor_policy_document(
            ws_scope,
            1,
            &detached_doc,
            Timestamp::from_unix_millis(6_000),
        )
        .unwrap();
    reopened.delete_supervisor_preset(custom_id).unwrap();
    assert_eq!(reopened.load_supervisor_preset(custom_id).unwrap(), None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delete_supervisor_preset_fails_closed_when_policy_json_is_malformed() {
    use loom_core::SupervisorPresetId;

    let dir = std::env::temp_dir().join(format!(
        "loom-supervisor-malformed-delete-{}",
        Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");
    let persistence = FilePersistence::new(&db_path).unwrap();

    let custom_id = SupervisorPresetId::new();
    persistence
        .save_supervisor_preset(
            custom_id,
            0,
            "Disposable preset",
            &SupervisorPolicy::default(),
            false,
            Timestamp::from_unix_millis(1_000),
        )
        .unwrap();

    // Corrupt a supervisor_policies row directly in SQLite so json_extract sees malformed JSON.
    let malformed_scope = SupervisorScope::Workspace(WorkspaceId::new());
    let raw = Connection::open(&db_path).unwrap();
    raw.execute(
        "INSERT INTO supervisor_policies(scope_kind, scope_id, version, policy_json, updated_at)
         VALUES (?1, ?2, 1, ?3, 2000)",
        params![
            malformed_scope.kind_str(),
            malformed_scope.id_bytes().as_slice(),
            "{not-valid-json",
        ],
    )
    .unwrap();
    drop(raw);

    let err = persistence
        .delete_supervisor_preset(custom_id)
        .expect_err("delete_supervisor_preset must fail closed on malformed policy_json");
    assert!(
        err.message
            .contains("could not check supervisor policies before preset delete"),
        "unexpected error: {err:?}"
    );
    assert!(
        persistence
            .load_supervisor_preset(custom_id)
            .unwrap()
            .is_some(),
        "preset must remain stored after fail-closed delete error"
    );

    let _ = fs::remove_dir_all(&dir);
}
