//! The view state of recently open sessions.
//!
//! Opening a session rebuilds its conversation from the worker: the durable
//! projection, the events after it, and the newest transcript page, plus the
//! session's sources, project, roster and credential. Returning to a session
//! that was open moments ago does not need any of that again. Its view state is
//! kept here when another session opens, put back when it is reopened, and
//! brought up to date by following its events from the cursor it was left at;
//! a cursor the worker no longer serves answers with a snapshot, which rebuilds
//! the session as a first open does.

use std::collections::VecDeque;

use super::*;
use crate::collaboration::SessionCollaboration;
use crate::state::UsageState;

/// How many sessions are kept besides the open one.
pub(crate) const SESSION_CACHE_CAPACITY: usize = 8;

/// Everything a session load would otherwise rebuild.
pub(crate) struct SessionView {
    timeline: Vec<TimelineItem>,
    optimistic_messages: Vec<String>,
    plan: Option<PlanState>,
    activity_records: BTreeMap<ActivityId, AgentActivityRecord>,
    pending_approval: Option<ToolCall>,
    pending_input: Option<String>,
    active_run: Option<AgentRunSnapshot>,
    active_run_id: Option<RunId>,
    run_state: Option<AgentRunState>,
    after_sequence: EventSequence,
    session_repositories: Vec<SessionRepository>,
    session_directories: Vec<SessionDirectory>,
    selected_repository_id: Option<RepositoryId>,
    project_snapshot: Option<loom_core::ProjectSnapshot>,
    model: ModelId,
    changes: Vec<loom_core::SessionFilesystemChange>,
    vcs: Option<loom_core::GitRepositoryStatus>,
    repositories_loaded: bool,
    usage: UsageState,
    collaboration: SessionCollaboration,
    active: active_session::CachedActiveSessionState,
}

struct Entry {
    session_id: AgentSessionId,
    node_id: String,
    detail: ActivityDetail,
    stream_epoch: Option<String>,
    view: SessionView,
}

/// Recently open sessions, most recent last.
#[derive(Default)]
pub(crate) struct SessionCache {
    entries: VecDeque<Entry>,
}

impl SessionCache {
    fn insert(&mut self, entry: Entry) {
        self.entries
            .retain(|kept| kept.session_id != entry.session_id);
        self.entries.push_back(entry);
        while self.entries.len() > SESSION_CACHE_CAPACITY {
            self.entries.pop_front();
        }
    }

    /// Takes a session's entry when it belongs to the same worker and detail.
    ///
    /// Age is not a reason to drop it: what changes after the session was left
    /// arrives as its events, and a cursor the worker no longer serves answers
    /// with a snapshot that rebuilds it.
    fn take(
        &mut self,
        session_id: AgentSessionId,
        node_id: &str,
        detail: ActivityDetail,
    ) -> Option<Entry> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.session_id == session_id)?;
        let entry = self.entries.remove(index)?;
        (entry.node_id == node_id && entry.detail == detail).then_some(entry)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

impl LoomView {
    /// Keeps the open session's view state when it is complete: loaded, not
    /// mid-rebuild, and at a known cursor.
    pub(crate) fn stash_active_session(&mut self) {
        let Some(after_sequence) = self.after_sequence else {
            return;
        };
        if self.conversation_opening || self.session.transcript_loading || self.timeline.is_empty()
        {
            return;
        }
        let active = self.session.take_for_cache();
        let view = SessionView {
            timeline: std::mem::take(&mut self.timeline),
            optimistic_messages: std::mem::take(&mut self.optimistic_messages),
            plan: self.plan.take(),
            activity_records: std::mem::take(&mut self.activity_records),
            pending_approval: self.pending_approval.take(),
            pending_input: self.pending_input.take(),
            active_run: self.active_run.take(),
            active_run_id: self.active_run_id.take(),
            run_state: self.run_state.take(),
            after_sequence,
            session_repositories: std::mem::take(&mut self.session_repositories),
            session_directories: std::mem::take(&mut self.session_directories),
            selected_repository_id: self.selected_repository_id.take(),
            project_snapshot: self.project_snapshot.take(),
            model: self.model.clone(),
            changes: std::mem::take(&mut self.review.changes),
            vcs: self.review.vcs.take(),
            repositories_loaded: self.review.repositories_loaded,
            usage: UsageState {
                session: self.review.usage.session.take(),
                run: self.review.usage.run.take(),
                session_provider: self.review.usage.session_provider.take(),
                run_provider: self.review.usage.run_provider.take(),
                ..UsageState::default()
            },
            collaboration: self.collaboration.take_session(),
            active,
        };
        self.session_cache.insert(Entry {
            session_id: self.active_session.id,
            node_id: self.active_node_id().to_owned(),
            detail: self.output_detail.activity_detail(self.show_reasoning),
            stream_epoch: self.session.event_stream_epoch.clone(),
            view,
        });
    }

    /// Puts a kept session's view state back after
    /// [`Self::activate_session`] reset it, and reports whether there was one.
    /// The caller then follows the session's events from the kept cursor.
    pub(crate) fn restore_active_session(&mut self) -> bool {
        let detail = self.output_detail.activity_detail(self.show_reasoning);
        let node_id = self.active_node_id().to_owned();
        let Some(entry) = self
            .session_cache
            .take(self.active_session.id, &node_id, detail)
        else {
            return false;
        };
        let view = entry.view;
        self.timeline = view.timeline;
        self.optimistic_messages = view.optimistic_messages;
        self.plan = view.plan;
        self.activity_records = view.activity_records;
        self.pending_approval = view.pending_approval;
        self.pending_input = view.pending_input;
        self.active_run = view.active_run;
        self.active_run_id = view.active_run_id;
        self.run_state = view.run_state;
        self.after_sequence = Some(view.after_sequence);
        self.session_repositories = view.session_repositories;
        self.session_directories = view.session_directories;
        self.selected_repository_id = view.selected_repository_id;
        if view.project_snapshot.is_some() {
            self.project_snapshot = view.project_snapshot;
        }
        self.model = view.model;
        self.review.changes = view.changes;
        self.review.vcs = view.vcs;
        self.review.repositories_loaded = view.repositories_loaded;
        self.review.usage = self.review.usage.carry_account_limits_into(view.usage);
        self.collaboration.restore_session(view.collaboration);
        self.session
            .restore_from_cache(view.active, entry.stream_epoch);
        true
    }
}

#[cfg(test)]
mod tests;
