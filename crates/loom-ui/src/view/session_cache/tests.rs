use super::*;

fn view(cursor: u64) -> SessionView {
    SessionView {
        timeline: Vec::new(),
        optimistic_messages: Vec::new(),
        plan: None,
        plan_collapsed: false,
        transcript_before_ordinal: None,
        transcript_loaded_ordinals: BTreeSet::new(),
        transcript_messages: BTreeMap::new(),
        transcript_has_older: false,
        activity_records: BTreeMap::new(),
        latest_write_reference: None,
        latest_read_reference: None,
        expanded_tools: BTreeMap::new(),
        tool_details: BTreeMap::new(),
        older_activities_before: None,
        expanded_tool_usage: BTreeMap::new(),
        expanded_reasoning: BTreeMap::new(),
        pending_approval: None,
        pending_input: None,
        active_run: None,
        active_run_id: None,
        context_inspection: None,
        run_state: None,
        after_sequence: EventSequence::new(cursor),
        session_repositories: Vec::new(),
        session_directories: Vec::new(),
        selected_repository_id: None,
        project_snapshot: None,
        model: ModelId::new("deterministic/demo"),
        changes: Vec::new(),
        vcs: None,
        repositories_loaded: false,
        usage: UsageState::default(),
        collaboration: SessionCollaboration::default(),
    }
}

fn entry(session_id: AgentSessionId, stored_at: u64) -> Entry {
    Entry {
        session_id,
        node_id: "node".to_owned(),
        detail: ActivityDetail::Activity,
        stream_epoch: None,
        stored_at,
        view: view(stored_at),
    }
}

#[test]
fn a_kept_session_is_returned_once_and_only_for_the_same_worker_and_detail() {
    let mut cache = SessionCache::default();
    let session = AgentSessionId::new();
    cache.insert(entry(session, 5));
    assert!(
        cache
            .take(session, "other", ActivityDetail::Activity, 6)
            .is_none()
    );
    // A miss for another worker drops the entry: it can never be used again.
    assert_eq!(cache.len(), 0);
    cache.insert(entry(session, 5));
    assert!(
        cache
            .take(session, "node", ActivityDetail::Full, 6)
            .is_none()
    );
    cache.insert(entry(session, 5));
    let taken = cache
        .take(session, "node", ActivityDetail::Activity, 6)
        .expect("a fresh entry for the same worker and detail");
    assert_eq!(taken.view.after_sequence, EventSequence::new(5));
    assert!(
        cache
            .take(session, "node", ActivityDetail::Activity, 6)
            .is_none()
    );
}

#[test]
fn entries_expire_and_the_oldest_give_way() {
    let mut cache = SessionCache::default();
    let stale = AgentSessionId::new();
    cache.insert(entry(stale, 0));
    assert!(
        cache
            .take(
                stale,
                "node",
                ActivityDetail::Activity,
                SESSION_CACHE_TTL_MILLIS
            )
            .is_none()
    );

    let sessions: Vec<_> = (0..=SESSION_CACHE_CAPACITY)
        .map(|_| AgentSessionId::new())
        .collect();
    for (index, session) in sessions.iter().enumerate() {
        cache.insert(entry(*session, index as u64));
    }
    assert_eq!(cache.len(), SESSION_CACHE_CAPACITY);
    assert!(
        cache
            .take(sessions[0], "node", ActivityDetail::Activity, 10)
            .is_none()
    );
    // Storing a session again moves it to the newest end instead of adding it.
    cache.insert(entry(sessions[1], 20));
    assert_eq!(cache.len(), SESSION_CACHE_CAPACITY);
    cache.clear();
    assert_eq!(cache.len(), 0);
}
