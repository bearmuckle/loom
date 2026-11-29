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
