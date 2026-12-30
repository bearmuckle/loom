use super::*;

impl LoomView {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn collect_events_since(
        &mut self,
        mut after_sequence: Option<EventSequence>,
        mut durable_latest_sequence: Option<EventSequence>,
        mut durable_session_state: Option<AgentSessionState>,
        mut fallback: Option<AgentRunSnapshotProjection>,
    ) -> Result<(), LoomError> {
        let session_id = self.active_session.id;
        let activity_detail = self.output_detail.activity_detail(self.show_reasoning);
        for resync_attempt in 0..=1 {
            // The backend bounds an events batch to one response frame, so the
            // pages of a larger backlog are followed here and the rebuild below
            // sees one complete batch.
            let response = collect_session_events_sync(
                &self.connection,
                session_id,
                after_sequence,
                self.session.event_stream_epoch.clone(),
                activity_detail,
            );
            match response.result? {
                ServerResponse::Events(EventsResponse::SessionEvents {
                    events,
                    stream_epoch,
                    ..
                }) => {
                    self.session.event_stream_epoch = stream_epoch;
                    self.rebuild_projection_from_events_after(
                        events,
                        Self::rebuild_cursor_floor(after_sequence, durable_latest_sequence),
                        durable_latest_sequence,
                        durable_session_state,
                        fallback,
                    );
                    return Ok(());
                }
                ServerResponse::Events(EventsResponse::SessionEventsSnapshot {
                    session,
                    events,
                    latest_sequence,
                    stream_epoch,
                    ..
                }) if resync_attempt == 0 => {
                    self.session.event_stream_epoch = stream_epoch;
                    self.active_session = session;
                    self.session_state = self.active_session.state;
                    let refreshed =
                        self.connection
                            .request(RequestEnvelope::new(ClientRequest::Session(
                                SessionRequest::GetAgentSessionInitialState {
                                    session_id,
                                    activity_detail,
                                },
                            )));
                    if let Ok(ServerResponse::Session(SessionResponse::AgentSessionInitialState(
                        initial,
                    ))) = refreshed.result
                    {
                        after_sequence = Some(initial.cursor);
                        durable_latest_sequence = Some(initial.projection.latest_sequence);
                        durable_session_state = Some(initial.projection.session.state);
                        fallback = initial.projection.active_run;
                        self.active_session = initial.projection.session;
                        self.session_state = self.active_session.state;
                        self.auto_approve_actions = initial.projection.auto_approve_actions;
                        self.session_auto_approve_actions
                            .insert(session_id, initial.projection.auto_approve_actions);
                        self.ask_before_destructive_actions = destructive_actions_require_approval(
                            initial.projection.approval_policy.destructive,
                        );
                        self.session_ask_before_destructive_actions
                            .insert(session_id, self.ask_before_destructive_actions);
                        let _ = events;
                        continue;
                    }
                    let snapshot_state = self.active_session.state;
                    self.apply_event_snapshot_with_durable(
                        events,
                        latest_sequence,
                        durable_latest_sequence,
                        durable_session_state,
                        fallback,
                        Some(snapshot_state),
                    );
                    return Ok(());
                }
                ServerResponse::Events(EventsResponse::SessionEventsSnapshot {
                    session,
                    events,
                    latest_sequence,
                    stream_epoch,
                    ..
                }) => {
                    let snapshot_state = session.state;
                    self.active_session = session;
                    self.session_state = snapshot_state;
                    self.session.event_stream_epoch = stream_epoch;
                    self.apply_event_snapshot_with_durable(
                        events,
                        latest_sequence,
                        durable_latest_sequence,
                        durable_session_state,
                        fallback,
                        Some(snapshot_state),
                    );
                    return Ok(());
                }
                response => return Err(unexpected_response("session event stream", response)),
            }
        }
        Ok(())
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn apply_event_snapshot(
        &mut self,
        events: Vec<loom_protocol::ServerEventEnvelope>,
        latest_sequence: EventSequence,
        fallback: Option<AgentRunSnapshotProjection>,
    ) {
        // A snapshot's window is not necessarily the whole conversation, so
        // the events are applied in full and the cursor is raised to the
        // snapshot's head afterwards instead of being adopted before them.
        // Anything older than the window is recovered by the durable rebuild
        // this snapshot triggered.
        self.apply_event_snapshot_with_durable(events, latest_sequence, None, None, fallback, None);
    }

    pub(crate) fn apply_event_snapshot_with_durable(
        &mut self,
        events: Vec<loom_protocol::ServerEventEnvelope>,
        latest_sequence: EventSequence,
        durable_sequence: Option<EventSequence>,
        durable_session_state: Option<AgentSessionState>,
        fallback: Option<AgentRunSnapshotProjection>,
        snapshot_session_state: Option<AgentSessionState>,
    ) {
        let _ = self.rebuild_projection_from_events_after(
            events,
            Some(latest_sequence),
            durable_sequence,
            durable_session_state,
            fallback,
        );
        // `SessionEventsSnapshot.session.state` is captured atomically at
        // `latest_sequence` (the head of `events`). Whenever the snapshot is
        // strictly newer than the durable baseline (or there was no durable
        // baseline, or the session is in a non-run state such as Idle, Queued,
        // or Archived at head), reconcile with the snapshot's session state so
        // a transition that aged out of the tail window is not lost even when
        // newer non-state events were replayed.
        if let Some(state) = snapshot_session_state
            && durable_sequence.is_none_or(|durable| {
                latest_sequence > durable
                    || (latest_sequence == durable && run_state_for_session(state).is_none())
            })
            && self.after_sequence.is_none_or(|seq| seq <= latest_sequence)
            && self.session_state != state
        {
            self.replaying_events = true;
            self.sync_session_state(state);
            self.replaying_events = false;
            if self
                .effective_run_state()
                .is_some_and(run_state_is_terminal)
            {
                finish_assistant_turn(&mut self.timeline);
            }
        }
    }

    /// The cursor a rebuilt projection must not end below.
    ///
    /// A rebuild resumes from the durable projection that was read and then
    /// applies the events after it, so the cursor is the request cursor
    /// (`request_cursor`) raised to the durable projection's `latest_sequence`
    /// when one was read. The synchronous and asynchronous rebuild paths used
    /// to pick one or the other, so the same resync could end at two different
    /// cursors; both derive the floor here.
    pub(crate) fn rebuild_cursor_floor(
        request_cursor: Option<EventSequence>,
        durable_latest_sequence: Option<EventSequence>,
    ) -> Option<EventSequence> {
        match (request_cursor, durable_latest_sequence) {
            (Some(request), Some(durable)) => Some(request.max(durable)),
            (None, floor) | (floor, None) => floor,
        }
    }

    /// Rebuilds the projection from a reset plus a batch of journaled events,
    /// falling back to the durable run projection the rebuild started from.
    ///
    /// This is the one resync ladder: the startup bootstrap, the interactive
    /// session load and the poll-driven snapshot rebuild all call it, so the
    /// reset order, the cursor floor and the fallback order cannot drift apart
    /// between the synchronous and asynchronous paths.
    #[cfg(test)]
    pub(crate) fn rebuild_projection_from_events(
        &mut self,
        events: Vec<loom_protocol::ServerEventEnvelope>,
        floor: Option<EventSequence>,
        fallback: Option<AgentRunSnapshotProjection>,
    ) {
        self.rebuild_projection_from_events_after(events, floor, None, None, fallback);
    }

    /// Rebuilds from a durable run projection at `durable_sequence` and replays
    /// only events strictly newer than `durable_sequence` (when known).
    ///
    /// When `durable_session_state` is a non-run session state (`Idle`,
    /// `Queued`, `Archived`), it is re-applied right after adopting the
    /// historical fallback run so restoring or queueing a session with a prior
    /// persisted run does not clobber the session state before newer events
    /// replay.
    pub(crate) fn rebuild_projection_from_events_after(
        &mut self,
        events: Vec<loom_protocol::ServerEventEnvelope>,
        floor: Option<EventSequence>,
        durable_sequence: Option<EventSequence>,
        durable_session_state: Option<AgentSessionState>,
        fallback: Option<AgentRunSnapshotProjection>,
    ) -> usize {
        // The projection is empty again, so apply the durable run baseline at
        // the snapshot cursor first and then replay the newer events journaled
        // after it. Seeding `after_sequence` with `durable_sequence` prevents a
        // snapshot tail window from replaying events already covered by the
        // durable projection.
        self.reset_projection();
        if let Some(projection) = fallback {
            self.apply_run_projection(projection);
            if let Some(state) = durable_session_state
                && run_state_for_session(state).is_none()
            {
                self.sync_session_state(state);
            }
            self.after_sequence = durable_sequence;
        }
        self.replaying_events = true;
        let applied = self.apply_event_batch(events, floor);
        self.replaying_events = false;
        if self
            .effective_run_state()
            .is_some_and(run_state_is_terminal)
        {
            finish_assistant_turn(&mut self.timeline);
        }
        applied
    }

    /// Applies a batch of journaled events in sequence order.
    ///
    /// The per-event global sequence makes application idempotent: an event
    /// whose sequence is not greater than the cursor has already been applied,
    /// so a re-delivered or overlapping batch is a no-op. `floor` is a sequence
    /// the cursor must not end below (a snapshot's `latest_sequence`, or the
    /// cursor the request was made with), so the cursor is always the maximum
    /// of where it was, the floor, and the applied events, and never moves
    /// backwards.
    ///
    /// A caller that rebuilds from scratch must reset the projection first,
    /// which clears the cursor so every event in the batch is applied.
    pub(crate) fn apply_event_batch(
        &mut self,
        events: impl IntoIterator<Item = loom_protocol::ServerEventEnvelope>,
        floor: Option<EventSequence>,
    ) -> usize {
        let mut applied = 0;
        for event in events {
            if self
                .after_sequence
                .is_some_and(|applied_through| event.sequence <= applied_through)
            {
                continue;
            }
            self.after_sequence = Some(event.sequence);
            self.consume_event(&event.event);
            applied += 1;
        }
        if let Some(floor) = floor {
            self.after_sequence = Some(
                self.after_sequence
                    .map_or(floor, |current| current.max(floor)),
            );
        }
        applied
    }

    pub(crate) fn consume_event(&mut self, event: &ServerEvent) {
        match event {
            ServerEvent::ProjectTaskUpdated { .. }
            | ServerEvent::ProjectChildWorktreeUpdated { .. }
            | ServerEvent::ProjectAgentCreated { .. }
            | ServerEvent::ProjectAgentUpdated { .. } => {
                self.project_snapshot_stale = true;
            }
            ServerEvent::ProjectAgentMessageAccepted { .. } => {}
            ServerEvent::AgentSessionCreated { snapshot } => {
                self.active_session = snapshot.clone();
                self.sync_session_state(snapshot.state);
            }
            ServerEvent::AgentSessionStateChanged { current, .. } => {
                self.sync_session_state(*current);
            }
            ServerEvent::AgentSessionForked { .. } => {}
            ServerEvent::AgentSessionTitleSourceChanged { session_id, source } => {
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.title_source = *source;
                }
                if self.active_session.id == *session_id {
                    self.active_session.title_source = *source;
                }
            }
            ServerEvent::AgentSessionRenamed {
                session_id,
                name,
                source,
            } => {
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.name = name.clone();
                    session.title_source = *source;
                }
                if self.active_session.id == *session_id {
                    self.active_session.name = name.clone();
                    self.active_session.title_source = *source;
                    self.update_session_list();
                }
            }
            ServerEvent::AgentSessionGoalChanged { session_id, goal } => {
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.goal = goal.clone();
                }
                if self.active_session.id == *session_id {
                    self.active_session.goal = goal.clone();
                    self.update_session_list();
                }
            }
            ServerEvent::AgentSessionArchived { session_id } => {
                // The event can refer to a descendant archived as part of a
                // project cascade, so only apply it to the session it names.
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.state = AgentSessionState::Archived;
                }
                if self.active_session.id == *session_id {
                    self.sync_session_state(AgentSessionState::Archived);
                }
            }
            ServerEvent::AgentSessionRestored { session_id } => {
                // The event can refer to a descendant restored as part of a
                // project cascade, so only apply it to the session it names.
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.state = AgentSessionState::Idle;
                }
                if self.active_session.id == *session_id {
                    self.sync_session_state(AgentSessionState::Idle);
                }
            }
            ServerEvent::AgentSessionBackendUpdated {
                session_id,
                backend,
            } => {
                if let Some(session) = self
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == *session_id)
                {
                    session.backend = Some(backend.clone());
                }
                if self.active_session.id == *session_id {
                    self.active_session.backend = Some(backend.clone());
                }
            }
            ServerEvent::Agent { event } => self.consume_agent_event(event),
            ServerEvent::SessionFilesystemChanged { change } => {
                // The Changes tab renders a fetched snapshot, so a change newer
                // than that snapshot is unviewed content even while the tab is
                // displayed. `consume_event` has no `Context`, so it cannot
                // refetch the snapshot; the user refreshes by re-selecting the
                // tab.
                if self.review.changes_newer_than_snapshot(change.sequence) {
                    self.review.mark_changes_unread_from_event();
                }
            }
            ServerEvent::Terminal { .. } | ServerEvent::Task { .. } => {}
            ServerEvent::SessionAccessRequested { request } => self
                .collaboration
                .apply_access_requested(self.active_session.id, request),
            ServerEvent::SessionAccessRequestResolved { request, decision } => self
                .collaboration
                .apply_access_resolved(self.active_session.id, request, decision),
            ServerEvent::Collaboration { entry } => self.consume_collaboration_entry(entry),
            ServerEvent::SessionRosterChanged { entries } => {
                self.collaboration
                    .replace_roster(self.active_session.id, entries.clone());
            }
            ServerEvent::ProviderHealthChanged {
                provider_id,
                health,
            } => self.record_status(format!(
                "Provider {} health: {:?}",
                provider_id.as_str(),
                health.state
            )),
        }
    }

    /// Applies a batch of the workspace session lifecycle feed to the tree.
    ///
    /// The feed is the only source that tells this client about work another
    /// client did: a session `loom-cli` created, renamed, re-stated, archived, or
    /// restored, and the project records a delegated child changed. A local
    /// action and a remote one therefore land in the same state, because both
    /// end up applying the same events.
    ///
    /// Returns whether the session list has to be read in full, which is only
    /// the case for a restored session: the event names the session but carries
    /// no snapshot, and this client dropped the row when it was archived.
    pub(crate) fn apply_workspace_lifecycle_events(
        &mut self,
        node_id: &str,
        events: Vec<loom_protocol::ServerEventEnvelope>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut reload = false;
        let mut state_changes = std::collections::BTreeMap::new();
        for envelope in events {
            let session_id = envelope.session_id;
            // The open session's own event stream and durable projection own
            // its state through `after_sequence`. Replaying older workspace
            // lifecycle events (for example on a fresh client's initial
            // `after_sequence: None` workspace poll after reopening a completed
            // session) must not regress the active session's state or wipe
            // `completed_at` / `summary` / `updated_at`.
            let stale_for_active = session_id == self.active_session.id
                && self
                    .after_sequence
                    .is_some_and(|applied| envelope.sequence <= applied);
            match envelope.event {
                ServerEvent::AgentSessionCreated { snapshot }
                | ServerEvent::AgentSessionForked { snapshot, .. } => {
                    if self.remember_workspace_session(node_id, snapshot) {
                        // A session the tree has never listed may belong to a
                        // project, so read it: a delegated child has to nest
                        // under the project that delegated it instead of
                        // appearing as a project of its own.
                        self.refresh_missing_project_snapshots(cx);
                    }
                }
                ServerEvent::AgentSessionStateChanged { previous, current } => {
                    if previous != current {
                        state_changes.insert(session_id, current);
                    }
                    if !stale_for_active {
                        self.apply_workspace_session_state(session_id, current);
                    }
                }
                ServerEvent::AgentSessionRenamed {
                    session_id,
                    name,
                    source,
                } => {
                    if !stale_for_active {
                        self.update_workspace_session(session_id, &|session| {
                            session.name = name.clone();
                            session.title_source = source;
                        });
                    }
                }
                ServerEvent::AgentSessionTitleSourceChanged { session_id, source } => {
                    if !stale_for_active {
                        self.update_workspace_session(session_id, &|session| {
                            session.title_source = source;
                        });
                    }
                }
                ServerEvent::AgentSessionGoalChanged { session_id, goal } => {
                    if !stale_for_active {
                        self.update_workspace_session(session_id, &|session| {
                            session.goal = goal.clone();
                        });
                    }
                }
                ServerEvent::AgentSessionArchived { session_id } => {
                    // A cascade archives a project's descendants as well, and
                    // every one of them arrives as its own event, so each is
                    // applied to the session it names.
                    if session_id == self.active_session.id {
                        if !stale_for_active {
                            self.sync_session_state(AgentSessionState::Archived);
                        }
                    } else {
                        self.forget_archived_session(session_id);
                    }
                }
                // The event names the session but carries no snapshot, and the
                // row was dropped when it was archived, so the catalog is read
                // again rather than guessed at.
                ServerEvent::AgentSessionRestored { .. } => reload = true,
                ServerEvent::AgentSessionBackendUpdated {
                    session_id,
                    backend,
                } => {
                    if let Some(session) = self
                        .sessions
                        .iter_mut()
                        .find(|session| session.id == session_id)
                    {
                        session.backend = Some(backend.clone());
                    }
                    if self.active_session.id == session_id {
                        self.active_session.backend = Some(backend);
                    }
                }
                ServerEvent::ProjectAgentCreated { agent }
                | ServerEvent::ProjectAgentUpdated { agent } => {
                    self.invalidate_project_snapshot(agent.project_id);
                }
                ServerEvent::ProjectTaskUpdated { task } => {
                    self.invalidate_project_snapshot(task.project_id);
                }
                ServerEvent::ProjectChildWorktreeUpdated { worktree } => {
                    self.invalidate_project_snapshot(worktree.project_id);
                }
                // The rest of the workspace feed is run content: it belongs to
                // the session-scoped stream of the one session that renders it.
                _ => {}
            }
        }
        self.refresh_stale_project_snapshots(cx);
        if self.workspace_feed_live {
            self.notify_session_changes(state_changes, cx);
        }
        reload
    }

    /// Inserts or replaces one session of the workspace catalog.
    ///
    /// The feed is workspace-scoped and the node that reported it owns the
    /// session it names, so the owner is recorded with the row: a session the
    /// tree has never seen has to be routable to the worker that reported it.
    /// Returns whether the row was added or changed.
    pub(crate) fn remember_workspace_session(
        &mut self,
        node_id: &str,
        mut snapshot: AgentSessionSnapshot,
    ) -> bool {
        // The catalog the tree renders excludes archived sessions, and an
        // archive arrives as its own event, so a created session that is
        // already archived was archived before this client ever saw it.
        if snapshot.state == AgentSessionState::Archived {
            return false;
        }
        if snapshot.id == self.active_session.id {
            // The open session's own event stream owns its state, so an older
            // catalog entry must not regress it.
            snapshot.state = self.active_session.state;
        }
        self.session_node_ids
            .insert(snapshot.id, node_id.to_owned());
        match self
            .sessions
            .iter_mut()
            .find(|session| session.id == snapshot.id)
        {
            Some(existing) => {
                let changed = *existing != snapshot;
                *existing = snapshot;
                changed
            }
            None => {
                self.sessions.push(snapshot);
                true
            }
        }
    }

    /// Applies `change` to the catalog entry of one session, and to the open
    /// session when it is that session.
    ///
    /// Reading the catalog and reading the open session are two copies of the
    /// same session, so an event has to reach both or the sidebar row and the
    /// open pane would disagree. Returns whether anything changed.
    pub(crate) fn update_workspace_session(
        &mut self,
        session_id: AgentSessionId,
        change: &dyn Fn(&mut AgentSessionSnapshot),
    ) -> bool {
        let mut changed = false;
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
        {
            let before = session.clone();
            change(session);
            changed = *session != before;
        }
        if self.active_session.id == session_id {
            let before = self.active_session.clone();
            change(&mut self.active_session);
            if self.active_session != before {
                if self.active_session.state != before.state {
                    self.sync_session_state(self.active_session.state);
                } else {
                    self.update_session_list();
                }
                changed = true;
            }
        }
        changed
    }

    /// Applies a session state the feed reports, in the catalog and in the
    /// project snapshots that name the session as a delegated agent.
    ///
    /// A project row summarises its agents from the snapshot, so updating only
    /// the sessions would leave the row reporting the state it held when the
    /// snapshot was read.
    pub(crate) fn apply_workspace_session_state(
        &mut self,
        session_id: AgentSessionId,
        state: AgentSessionState,
    ) -> bool {
        let changed = self.update_workspace_session(session_id, &|session| session.state = state);
        let mut snapshot_changed = false;
        for project in self
            .project_tree_snapshots
            .iter_mut()
            .chain(self.project_snapshot.iter_mut())
        {
            for agent in project
                .agents
                .iter_mut()
                .filter(|agent| agent.session_id == session_id)
            {
                if agent.state != state {
                    agent.state = state;
                    snapshot_changed = true;
                }
            }
        }
        changed || snapshot_changed
    }

    /// Replaces one worker workspace's rows with the catalog the feed reported.
    ///
    /// A catalog arrives when this client cannot be brought up to date from
    /// events alone: on the first poll, after the worker restarted under a new
    /// instance identity, and after retention carried the cursor's window away.
    /// It is authoritative for the workspace it names, so a session another
    /// client archived or deleted disappears here — including a deletion, which
    /// has no event of its own.
    ///
    /// Only the sessions of that one workspace on that one node are replaced:
    /// the tree lists several workers and several workspaces, and the catalog of
    /// one must not drop the rows of another.
    pub(crate) fn apply_workspace_session_catalog(
        &mut self,
        node_id: &str,
        workspace_id: WorkspaceId,
        catalog: Vec<AgentSessionSnapshot>,
    ) -> bool {
        let signature = |sessions: &[AgentSessionSnapshot]| {
            sessions
                .iter()
                .map(|session| {
                    (
                        session.id,
                        session.name.clone(),
                        session.state,
                        session.updated_at,
                        session.goal.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let before = signature(&self.sessions);
        let previous = std::mem::take(&mut self.sessions);
        for session in previous {
            let in_scope = session.workspace_id == workspace_id
                && self.session_node_ids.get(&session.id).map(String::as_str) == Some(node_id);
            if !in_scope {
                self.sessions.push(session);
            }
        }
        // Archived sessions are not listed in this client's tree; the archive
        // has either an event of its own or a catalog that omits the row.
        let active_session = self.active_session.clone();
        for session in catalog
            .into_iter()
            .filter(|session| session.state != AgentSessionState::Archived)
            .map(|mut session| {
                if session.id == active_session.id {
                    // The open session's stream owns its state.
                    session.state = active_session.state;
                }
                session
            })
        {
            self.session_node_ids.insert(session.id, node_id.to_owned());
            self.sessions.push(session);
        }
        let present = self
            .sessions
            .iter()
            .map(|session| session.id)
            .collect::<BTreeSet<_>>();
        self.session_node_ids
            .retain(|session_id, _| present.contains(session_id));
        *signature(&self.sessions) != before
    }

    pub(crate) fn consume_agent_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::RunStarted { snapshot } => {
                let stale_replay = self
                    .active_run
                    .as_ref()
                    .is_some_and(|existing| existing.id == snapshot.id);
                if !stale_replay {
                    self.adopt_active_run(snapshot.clone());
                }
                // The run's task is the prompt that started it. The client that
                // sent the prompt already shows it, but a run this client only
                // observes arrives as events and its durable messages are not
                // read, so the transcript of everyone else watching the session
                // would show the answer without the question. Adding it when the
                // timeline does not carry it keeps a rebuild from showing it
                // twice.
                if !self
                    .timeline
                    .iter()
                    .any(|item| matches!(item, TimelineItem::User(text) if text == &snapshot.task))
                {
                    self.timeline
                        .push(TimelineItem::User(snapshot.task.clone()));
                }
                self.session.context_inspection = None;
                // A new run streams its own conversation into the open session,
                // so the transcript below owns the timeline from here; holding
                // it behind the opening placeholder would only blank the live
                // frames.
                self.conversation_opening = false;
            }
            AgentEvent::ModelChanged { run_id, model } => {
                if let Some(run) = self.active_run.as_mut().filter(|run| run.id == *run_id) {
                    run.model = model.clone();
                }
                if self.active_run_id == Some(*run_id) {
                    self.model = model.clone();
                    self.session_models
                        .insert(self.active_session.id, model.clone());
                }
            }
            AgentEvent::PlanProposed { run_id, plan } => {
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    let steps = plan
                        .steps
                        .iter()
                        .map(|step| step.description.clone())
                        .collect::<Vec<_>>();
                    self.plan = Some(PlanState::new(steps));
                    self.session.plan_collapsed = false;
                    self.review.mark_plan_unread();
                }
            }
            AgentEvent::UserMessage {
                run_id,
                attempt_id,
                control_revision,
                text,
                ..
            } => {
                self.update_active_run_control(*run_id, *attempt_id, *control_revision);
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.pending_input = None;
                }
                // Match the oldest optimistic copy of this text, not only the
                // head: an earlier entry whose event never matched must not
                // make every later message show twice.
                if let Some(index) = self
                    .optimistic_messages
                    .iter()
                    .position(|pending| pending == text)
                {
                    self.optimistic_messages.remove(index);
                } else {
                    // A direction held for a busy run lands in the transcript
                    // now, where the agent read it.
                    let session_id = self.active_session.id;
                    self.settle_queued_direction(session_id, text);
                    self.timeline.push(TimelineItem::User(text.clone()));
                }
            }
            AgentEvent::AssistantMessageDelta { text, .. } => {
                push_assistant_text(&mut self.timeline, text);
            }
            AgentEvent::ReasoningDelta { text, .. } => {
                push_assistant_reasoning(&mut self.timeline, text);
            }
            AgentEvent::StepStarted { run_id, index, .. } => {
                if self.active_run_id.is_none_or(|id| id == *run_id)
                    && let Some(plan) = self.plan.as_mut()
                {
                    plan.active = Some(*index);
                    self.review.mark_plan_unread();
                }
            }
            AgentEvent::StepCompleted { run_id, index, .. } => {
                if self.active_run_id.is_none_or(|id| id == *run_id)
                    && let Some(plan) = self.plan.as_mut()
                {
                    plan.completed.insert(*index);
                    if plan.active == Some(*index) {
                        plan.active = None;
                    }
                    self.review.mark_plan_unread();
                }
            }
            AgentEvent::ContextInspected { run_id, inspection } => {
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.session.context_inspection = Some(inspection.clone());
                }
            }
            AgentEvent::ProviderError { error, .. } | AgentEvent::ContextError { error, .. } => {
                self.timeline.push(TimelineItem::System(SystemNote {
                    tone: SystemTone::Error,
                    heading: Some(format!("agent · {}", error.code)),
                    text: match crate::collaboration::provider_auth_recovery(error) {
                        Some(hint) => format!("{}\n\n{hint}", error.message),
                        None => error.message.clone(),
                    },
                    // The provider's own retry policy owns this failure, and the
                    // note has no control to offer, so it stays a message.
                    details: Some(error.to_string()),
                    progress: None,
                    retryable: error.retryable,
                }));
            }
            AgentEvent::ToolCallRequested { call, .. } => {
                self.capture_session_reference(call);
                upsert_tool_part(
                    &mut self.timeline,
                    tool_part_from_call(call, ToolPartStatus::Queued),
                );
            }
            AgentEvent::ToolApprovalRequired {
                run_id,
                attempt_id,
                control_revision,
                call,
                ..
            } => {
                self.update_active_run_control(*run_id, *attempt_id, *control_revision);
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.pending_approval = Some(call.clone());
                }
                self.capture_session_reference(call);
                upsert_tool_part(
                    &mut self.timeline,
                    tool_part_from_call(call, ToolPartStatus::AwaitingApproval),
                );
            }
            AgentEvent::ToolPolicyEvaluated {
                call, evaluation, ..
            } => {
                // The decision is recorded against the call as soon as it
                // arrives: a denial is then already a policy decision while the
                // run is still completing the call, and the failed result the
                // backend sends for it cannot present the refusal as a failure.
                self.capture_session_reference(call);
                upsert_tool_part(&mut self.timeline, tool_part_from_policy(call, evaluation));
            }
            AgentEvent::ToolApprovalDecided {
                run_id,
                attempt_id,
                control_revision,
                tool_call_id,
                decision,
                ..
            } => {
                self.update_active_run_control(*run_id, *attempt_id, *control_revision);
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.pending_approval = None;
                    self.approval_request_in_flight = false;
                }
                let status = if *decision == loom_protocol::ApprovalDecision::Approved {
                    ToolPartStatus::Running
                } else {
                    ToolPartStatus::Failed
                };
                upsert_tool_part(
                    &mut self.timeline,
                    ToolPart {
                        id: *tool_call_id,
                        name: String::new(),
                        title: String::new(),
                        status,
                        detail: None,
                        output: None,
                        elapsed_ms: None,
                        approval_pending: false,
                        policy: None,
                    },
                );
            }
            AgentEvent::ToolCallStarted { call, .. } => {
                // Re-stating the same call is harmless: the candidate insert is
                // keyed by the call id, so a client that joined mid-run records
                // the candidate it missed no earlier event for.
                self.capture_session_reference(call);
                upsert_tool_part(
                    &mut self.timeline,
                    tool_part_from_call(call, ToolPartStatus::Running),
                );
            }
            AgentEvent::ToolOutputChunk {
                tool_call_id,
                chunk,
                ..
            } => {
                upsert_tool_part(
                    &mut self.timeline,
                    ToolPart {
                        id: *tool_call_id,
                        name: String::new(),
                        title: String::new(),
                        status: ToolPartStatus::Running,
                        detail: None,
                        output: Some(bounded(chunk)),
                        elapsed_ms: None,
                        approval_pending: false,
                        policy: None,
                    },
                );
            }
            AgentEvent::ToolCallCompleted { result, .. } => {
                self.complete_session_reference(result);
                // A record read while the call ran lacks its result.
                self.session.tool_details.remove(&result.tool_call_id);
                let status = if result.success {
                    ToolPartStatus::Completed
                } else {
                    ToolPartStatus::Failed
                };
                let call = loom_model::ToolCall {
                    id: result.tool_call_id,
                    name: result.name.clone(),
                    arguments: serde_json::Value::Null,
                };
                let mut part = tool_part_from_call(&call, status);
                part.output = (!result.output.is_empty())
                    .then(|| bounded(&humanize_tool_output(&result.name, &result.output)));
                upsert_tool_part(&mut self.timeline, part);
            }
            AgentEvent::ActivityRecorded { activity, .. } => {
                self.activity_records.insert(activity.id, activity.clone());
                let activity_at = activity.completed_at.unwrap_or(activity.started_at);
                if let Some(run) = self
                    .active_run
                    .as_mut()
                    .filter(|run| run.id == activity.run_id)
                    && activity_at > run.updated_at
                {
                    run.updated_at = activity_at;
                }
                if let Some(part) = tool_part_from_activity(activity) {
                    upsert_tool_part(&mut self.timeline, part);
                }
            }
            AgentEvent::NeedsInput {
                run_id,
                attempt_id,
                control_revision,
                prompt,
                ..
            } => {
                self.update_active_run_control(*run_id, *attempt_id, *control_revision);
                // The question itself renders from the `ask_user` call that asked
                // it, so the event only marks the run as waiting on the user.
                // Nothing is added to the transcript here, or the same question
                // would be presented twice.
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.pending_input = Some(prompt.clone());
                }
            }
            AgentEvent::RunUsage { run_id, usage } => {
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    let run = self
                        .review
                        .usage
                        .run
                        .get_or_insert_with(UsageSnapshot::default);
                    run.input_tokens = usage.input_tokens;
                    run.output_tokens = usage.output_tokens;
                    run.cached_input_tokens = usage.cached_input_tokens;
                }
            }
            AgentEvent::RunUsageUpdated { run_id, usage } => {
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.review.usage.run = Some(usage.clone());
                }
            }
            AgentEvent::RunLimitReached { status, .. } => {
                self.record_status(format!("Limit reached: {:?}", status.exceeded));
            }
            AgentEvent::UsageLimitsReported { run_id, limits } => {
                let node_id = self
                    .session_node_ids
                    .get(&self.active_session.id)
                    .cloned()
                    .unwrap_or_else(|| self.default_backend_node_id.clone());
                let model = self
                    .active_run
                    .as_ref()
                    .filter(|run| run.id == *run_id)
                    .map(|run| &run.model)
                    .unwrap_or(&self.model);
                let provider_names = self.node_model_provider_names.get(&node_id);
                let (provider_id, provider_name) =
                    if let Some((provider, _)) = model.provider_model() {
                        let name = provider_names
                            .and_then(|names| names.get(model))
                            .cloned()
                            .unwrap_or_else(|| {
                                crate::connection::provider_name_for_id(provider.as_str())
                            });
                        (provider.as_str().to_owned(), name)
                    } else if model.as_str().starts_with("antigravity:") {
                        ("antigravity".to_owned(), "Antigravity".to_owned())
                    } else if model.as_str().starts_with("claude-code:") {
                        ("claude-code".to_owned(), "Claude Code".to_owned())
                    } else {
                        let name = provider_names
                            .and_then(|names| names.get(model))
                            .cloned()
                            .unwrap_or_else(|| "Provider".to_owned());
                        (String::new(), name)
                    };
                self.review.usage.record_live_limits(
                    &node_id,
                    provider_id,
                    provider_name,
                    limits.clone(),
                );
            }
            AgentEvent::RecoveryRequired { reason, .. } => {
                self.record_status(format!("Recovery required: {reason}"));
            }
            AgentEvent::RunStateChanged { run_id, state } => {
                if self.active_run_id.is_none_or(|id| id == *run_id) {
                    self.set_run_state(*state);
                    if run_state_is_terminal(*state) {
                        finish_assistant_turn(&mut self.timeline);
                    }
                }
            }
            AgentEvent::RunCompleted { snapshot } => {
                let stale_other_run = self.active_run.as_ref().is_some_and(|existing| {
                    existing.id != snapshot.id
                        && (existing.started_at > snapshot.started_at
                            || (existing.started_at == snapshot.started_at
                                && !run_state_is_terminal(existing.state)))
                });
                if !stale_other_run {
                    self.adopt_active_run(snapshot.clone());
                    // The run is over, so stop the streaming cursor even when no
                    // completion summary is rendered.
                    finish_assistant_turn(&mut self.timeline);
                }
                if let Some(summary) = &snapshot.summary
                    && !is_redundant_completion_summary(summary)
                    && !summary.trim().is_empty()
                    && !assistant_turn_matches(
                        &self.timeline,
                        |part| matches!(part, AssistantPart::Text(text) if text == summary),
                    )
                {
                    push_assistant_text(&mut self.timeline, summary);
                    finish_assistant_turn(&mut self.timeline);
                }
                if !assistant_turn_matches(&self.timeline, |part| {
                    matches!(part, AssistantPart::Evidence(_))
                }) {
                    push_assistant_evidence(
                        &mut self.timeline,
                        snapshot
                            .evidence
                            .iter()
                            .map(|link| EvidenceText {
                                label: link.label.clone(),
                                uri: link.uri.clone(),
                            })
                            .collect(),
                    );
                }
            }
        }
    }

    /// Captures the reference a GitHub call names, when it is first seen.
    ///
    /// Nothing is promoted here: only a completed call counts, so a failed or
    /// abandoned one never reaches the header. A create call keeps its
    /// candidate pending because its number only arrives with the result.
    fn capture_session_reference(&mut self, call: &ToolCall) {
        if let Some(candidate) = ReferenceCandidate::from_call(call) {
            self.session
                .pending_reference_calls
                .insert(call.id, candidate);
        }
    }

    /// Promotes a completed GitHub call, and drops it either way.
    ///
    /// A failed call leaves the slots alone. A create whose result is truncated
    /// or unparseable resolves to nothing, which is intended: the header shows
    /// no reference rather than a wrong one.
    fn complete_session_reference(&mut self, result: &ToolResult) {
        let Some(candidate) = self
            .session
            .pending_reference_calls
            .remove(&result.tool_call_id)
        else {
            return;
        };
        if !result.success {
            return;
        }
        let Some(reference) = candidate.resolved(&result.output) else {
            return;
        };
        if candidate.is_write() {
            self.session.latest_write_reference = Some(reference);
        } else {
            self.session.latest_read_reference = Some(reference);
        }
    }

    /// The reference the session header links to, if any.
    ///
    /// The write slot outranks the read slot, and the kind filter is applied
    /// here rather than at derivation so flipping a preference takes effect
    /// without re-deriving. A disabled kind renders no chip, not a placeholder.
    pub(crate) fn header_session_reference(&self) -> Option<&SessionReference> {
        preferred_reference(
            self.session.latest_write_reference.as_ref(),
            self.session.latest_read_reference.as_ref(),
        )
        .filter(|reference| {
            reference.kind.enabled(
                self.show_issue_references,
                self.show_pull_request_references,
            )
        })
    }

    pub(crate) fn update_active_run_control(
        &mut self,
        run_id: RunId,
        attempt_id: loom_core::RunAttemptId,
        control_revision: u64,
    ) {
        if let Some(run) = self.active_run.as_mut().filter(|run| run.id == run_id) {
            run.attempt_id = attempt_id;
            run.control_revision = control_revision;
        }
    }

    /// Mirrors the server's interaction-clearing rules (`run_handle.rs`) when a
    /// run transitions into `state`: pending approvals survive only while
    /// awaiting approval or paused, and pending input survives only while
    /// needing input or paused.
    fn reconcile_pending_for_run_state(&mut self, state: AgentRunState) {
        if !matches!(
            state,
            AgentRunState::AwaitingApproval | AgentRunState::Paused
        ) {
            self.pending_approval = None;
        }
        if !matches!(state, AgentRunState::NeedsInput | AgentRunState::Paused) {
            self.pending_input = None;
        }
    }

    /// Applies a run state to the run and derives the session state from it.
    ///
    /// The session state mirrors the run state (the backend keeps them in step
    /// the same way), so the session label the inspector shows, the sidebar
    /// pills, the footer row, and the run controls cannot report different
    /// states.
    pub(crate) fn set_run_state(&mut self, state: AgentRunState) {
        let was_active = self.run_state.is_some_and(run_state_is_active);
        self.run_state = Some(state);
        if let Some(run) = self
            .active_run
            .as_mut()
            .filter(|run| self.active_run_id.is_none_or(|id| run.id == id))
        {
            run.state = state;
            if !run_state_is_terminal(state) {
                run.completed_at = None;
                run.summary = None;
            }
            if was_active && !run_state_is_active(state) && !self.replaying_events {
                let now = Timestamp::now();
                if now > run.updated_at {
                    run.updated_at = now;
                }
            }
        }
        self.reconcile_pending_for_run_state(state);
        self.session_state = session_state_for_run(state);
        self.active_session.state = self.session_state;
        self.update_session_list();
        self.sync_active_session_in_project_snapshots();
    }

    /// Applies a session state change and reconciles the active run state,
    /// sidebar row, and project snapshots with it so they never contradict
    /// each other.
    pub(crate) fn sync_session_state(&mut self, state: AgentSessionState) {
        self.session_state = state;
        self.active_session.state = state;
        match run_state_for_session(state) {
            Some(run_state) => {
                if self.active_run_id.is_some() || self.run_state.is_some() {
                    let was_active = self.run_state.is_some_and(run_state_is_active);
                    self.run_state = Some(run_state);
                    if let Some(run) = self
                        .active_run
                        .as_mut()
                        .filter(|run| self.active_run_id.is_none_or(|id| run.id == id))
                    {
                        run.state = run_state;
                        if !run_state_is_terminal(run_state) {
                            run.completed_at = None;
                            run.summary = None;
                        }
                        if was_active && !run_state_is_active(run_state) && !self.replaying_events {
                            let now = Timestamp::now();
                            if now > run.updated_at {
                                run.updated_at = now;
                            }
                        }
                    }
                }
                self.reconcile_pending_for_run_state(run_state);
            }
            None => {
                self.run_state = None;
                self.pending_approval = None;
                self.pending_input = None;
                self.approval_request_in_flight = false;
                if matches!(state, AgentSessionState::Archived | AgentSessionState::Idle)
                    && let Some(run) = self
                        .active_run
                        .as_mut()
                        .filter(|run| self.active_run_id.is_none_or(|id| run.id == id))
                    && !run_state_is_terminal(run.state)
                {
                    run.state = AgentRunState::Cancelled;
                }
            }
        }
        self.update_session_list();
        self.sync_active_session_in_project_snapshots();
    }

    /// Keeps cached project snapshots in step with the active session's state.
    pub(crate) fn sync_active_session_in_project_snapshots(&mut self) {
        let session_id = self.active_session.id;
        let state = self.active_session.state;
        for project in self
            .project_tree_snapshots
            .iter_mut()
            .chain(self.project_snapshot.iter_mut())
        {
            for agent in project
                .agents
                .iter_mut()
                .filter(|agent| agent.session_id == session_id)
            {
                agent.state = state;
            }
        }
    }

    /// Seeds the active plan from a run snapshot when the event stream has not
    /// already established one. Progress comes from the backend so a reopened
    /// session keeps its completed and active markers.
    pub(crate) fn seed_plan_from_projection(&mut self, projection: &AgentRunSnapshotProjection) {
        if self.plan.is_some() {
            return;
        }
        self.plan = PlanState::from_projection(
            projection
                .plan
                .iter()
                .map(|step| step.description.clone())
                .collect(),
            &projection.plan_progress,
        );
        if self.plan.is_some() {
            self.review.mark_plan_unread();
        }
    }

    pub(crate) fn apply_run_projection(&mut self, projection: AgentRunSnapshotProjection) {
        let was_archived = self.session_state == AgentSessionState::Archived;
        self.adopt_active_run(projection.run.clone());
        self.seed_plan_from_projection(&projection);
        if was_archived {
            self.sync_session_state(AgentSessionState::Archived);
        } else {
            let adopted_state = self.run_state.unwrap_or(projection.run.state);
            if matches!(
                adopted_state,
                AgentRunState::AwaitingApproval | AgentRunState::Paused
            ) {
                self.pending_approval = projection.pending_approval;
            }
            if matches!(
                adopted_state,
                AgentRunState::NeedsInput | AgentRunState::Paused
            ) {
                self.pending_input = projection.pending_input;
            }
        }
        self.review.usage.run =
            (projection.usage != UsageSnapshot::default()).then_some(projection.usage);
        self.session.older_activities_before = projection.older_activities_before;
        let activity_records = projection.activities;
        for activity in &activity_records {
            let activity_at = activity.completed_at.unwrap_or(activity.started_at);
            if let Some(run) = self
                .active_run
                .as_mut()
                .filter(|run| run.id == activity.run_id)
                && activity_at > run.updated_at
            {
                run.updated_at = activity_at;
            }
            self.activity_records.insert(activity.id, activity.clone());
        }
        // Derive the baseline session reference from the projection's messages.
        // During a rebuild, newer events replayed afterward can supersede it;
        // when called directly over an already-derived reference, empty slots
        // are filled without overwriting newer calls.
        let derived_references = references_from_messages(&projection.messages);
        if self.session.latest_write_reference.is_none() {
            self.session.latest_write_reference = derived_references.write;
        }
        if self.session.latest_read_reference.is_none() {
            self.session.latest_read_reference = derived_references.read;
        }
        let message_timeline_ordinals = projection.message_timeline_ordinals;
        self.session.transcript_messages.clear();
        self.session.transcript_loaded_ordinals.clear();
        let message_orders_match = message_timeline_ordinals.len() == projection.messages.len();
        if !message_orders_match && !projection.messages.is_empty() {
            log::warn!(
                "run snapshot has {} messages but {} timeline ordinals; waiting for the transcript page",
                projection.messages.len(),
                message_timeline_ordinals.len()
            );
        }
        let messages = projection
            .messages
            .into_iter()
            .enumerate()
            .filter_map(|(index, message)| {
                if !message_orders_match {
                    return None;
                }
                let ordinal = u64::try_from(index).ok()?;
                let timeline_ordinal = *message_timeline_ordinals.get(index)?;
                self.session
                    .transcript_messages
                    .insert(ordinal, (timeline_ordinal, message.clone()));
                Some((ordinal, timeline_ordinal, message))
            })
            .collect::<Vec<_>>();
        if self.timeline.is_empty() {
            let timeline = timeline_items_from_messages(messages, activity_records.clone());
            self.timeline = timeline;
        } else if !messages.is_empty() {
            // The projection carries the run's durable messages, so it is
            // authoritative for the message portion of the timeline exactly like
            // the first transcript page: the non-message items the applied events
            // produced stay in place and the durable messages are spliced in.
            // Merging only the activities would leave the event window the
            // rebuild applied as the whole conversation, which is how a reopened
            // session collapsed to the events the backend happened to deliver
            // (GitHub issue #261). Rebuilding from the projection keeps this
            // stable if it runs twice.
            log::warn!(
                "durable projection with {} messages applied over a timeline of {} items",
                messages.len(),
                self.timeline.len()
            );
            self.timeline
                .retain(|item| !matches!(item, TimelineItem::User(_) | TimelineItem::Assistant(_)));
            let ordered_items = timeline_items_from_messages(
                messages,
                self.activity_records.values().cloned().collect(),
            );
            let insertion_index = self.transcript_insertion_index();
            self.timeline
                .splice(insertion_index..insertion_index, ordered_items);
        } else {
            for activity in &activity_records {
                if let Some(part) = tool_part_from_activity(activity) {
                    upsert_tool_part(&mut self.timeline, part);
                }
            }
        }
        let has_summary = assistant_turn_matches(&self.timeline, |part| {
            matches!(part, AssistantPart::Evidence(_))
        }) || projection.run.summary.as_deref().is_some_and(|summary| {
            assistant_turn_matches(
                &self.timeline,
                |part| matches!(part, AssistantPart::Text(text) if text == summary),
            )
        });
        if !has_summary
            && let Some(summary) = &projection.run.summary
            && !is_redundant_completion_summary(summary)
            && !summary.trim().is_empty()
        {
            push_assistant_text(&mut self.timeline, summary);
            finish_assistant_turn(&mut self.timeline);
            push_assistant_evidence(
                &mut self.timeline,
                projection
                    .run
                    .evidence
                    .iter()
                    .map(|link| EvidenceText {
                        label: link.label.clone(),
                        uri: link.uri.clone(),
                    })
                    .collect(),
            );
        }
        self.settle_queued_directions_against_timeline(self.active_session.id);
    }
}
