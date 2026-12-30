use super::{project_child_check_environment, project_child_outcome};
use crate::ProjectChildPauseReason;
use loom_core::{
    AgentSessionId, DelegatedTaskRecord, DelegatedTaskStatus, ProjectId, TaskId, Timestamp,
};

fn task(status: DelegatedTaskStatus) -> DelegatedTaskRecord {
    DelegatedTaskRecord {
        task_id: TaskId::new(),
        project_id: ProjectId::new(),
        requester_session_id: AgentSessionId::new(),
        target_session_id: AgentSessionId::new(),
        child_name: "child".to_owned(),
        intent: "do the work".to_owned(),
        model_id: "deterministic/demo".to_owned(),
        context_references: Vec::new(),
        dependencies: Vec::new(),
        code_change: false,
        permissions: loom_core::ProjectAgentPermissions::default(),
        status,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

#[test]
fn a_result_states_which_optional_dependencies_its_checks_reached() {
    // The three lines are read in any order and with either spelling of
    // each key, and an unrecognised value leaves the dependency unstated.
    let stated = project_child_check_environment(Some(
        "All checks passed.\nlive-db: yes\nkeychain: no\nnetwork: false\n",
    ));
    assert_eq!(stated.live_db, "yes");
    assert_eq!(stated.keychain, "no");
    assert_eq!(stated.network, "no");
    assert!(stated.is_stated());
    assert_eq!(stated.warning("child"), None);

    let bulleted = project_child_check_environment(Some("- **database:** yes (postgres)\n"));
    assert_eq!(bulleted.live_db, "yes");
    assert!(!bulleted.is_stated());
    assert_eq!(bulleted.to_json()["stated"], false);

    // A silent or missing result is unstated, not `no`.
    for body in [None, Some("All green."), Some("live-db: maybe\n")] {
        let unstated = project_child_check_environment(body);
        assert_eq!(unstated.live_db, "not_stated");
        assert_eq!(unstated.keychain, "not_stated");
        assert_eq!(unstated.network, "not_stated");
        assert!(!unstated.is_stated());
        let warning = unstated.warning("stalled child").unwrap();
        assert!(
            warning.starts_with("stalled child did not state"),
            "{warning}"
        );
        assert!(warning.contains("live-db"), "{warning}");
    }
}

#[test]
fn only_a_queued_child_that_has_not_started_reads_as_queued() {
    let queued = task(DelegatedTaskStatus::Queued);
    assert_eq!(project_child_outcome(Some(&queued), true, None), "queued");
    // A queued record that already has a run is a started child whose stored
    // status lags its run, so its run-derived outcome is reported instead.
    assert_eq!(project_child_outcome(Some(&queued), false, None), "running");

    // A running child is not queued, and a parked or failed one keeps its
    // own outcome even when a stale reason is supplied.
    let running = task(DelegatedTaskStatus::Running);
    assert_eq!(project_child_outcome(Some(&running), true, None), "running");
    assert_eq!(
        project_child_outcome(Some(&running), false, None),
        "running"
    );
    let blocked = task(DelegatedTaskStatus::Blocked);
    assert_eq!(
        project_child_outcome(
            Some(&blocked),
            false,
            Some(&ProjectChildPauseReason::Unknown)
        ),
        "needs_attention"
    );
    let failed = task(DelegatedTaskStatus::Failed);
    assert_eq!(
        project_child_outcome(
            Some(&failed),
            false,
            Some(&ProjectChildPauseReason::Unknown)
        ),
        "needs_attention"
    );
    let cancelled = task(DelegatedTaskStatus::Cancelled);
    assert_eq!(
        project_child_outcome(Some(&cancelled), false, None),
        "terminal"
    );
}
