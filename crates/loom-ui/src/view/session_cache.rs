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

/// How long a kept session is trusted. State that reaches a client only by
/// reading it, rather than through the session's events, is reread after this.
pub(crate) const SESSION_CACHE_TTL_MILLIS: u64 = 10 * 60 * 1000;

/// Everything a session load would otherwise rebuild.
pub(crate) struct SessionView {
    timeline: Vec<TimelineItem>,
    optimistic_messages: Vec<String>,
    plan: Option<PlanState>,
    plan_collapsed: bool,
    transcript_before_ordinal: Option<u64>,
    transcript_loaded_ordinals: BTreeSet<u64>,
    transcript_messages: BTreeMap<u64, (u64, ModelMessage)>,
    transcript_has_older: bool,
    activity_records: BTreeMap<ActivityId, AgentActivityRecord>,
    latest_write_reference: Option<SessionReference>,
    latest_read_reference: Option<SessionReference>,
    expanded_tools: BTreeMap<ToolCallId, bool>,
    tool_details: BTreeMap<ToolCallId, ToolDetail>,
    older_activities_before: Option<u64>,
    expanded_tool_usage: BTreeMap<u64, bool>,
    expanded_reasoning: BTreeMap<u64, bool>,
    pending_approval: Option<ToolCall>,
    pending_input: Option<String>,
    active_run: Option<AgentRunSnapshot>,
    active_run_id: Option<RunId>,
    context_inspection: Option<loom_protocol::ContextInspection>,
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
}

struct Entry {
    session_id: AgentSessionId,
    node_id: String,
    detail: ActivityDetail,
    stream_epoch: Option<String>,
    stored_at: u64,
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

    /// Takes a session's entry when it is still usable as it is.
    fn take(
        &mut self,
        session_id: AgentSessionId,
        node_id: &str,
        detail: ActivityDetail,
        now: u64,
    ) -> Option<Entry> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.session_id == session_id)?;
        let entry = self.entries.remove(index)?;
        let fresh = now.saturating_sub(entry.stored_at) < SESSION_CACHE_TTL_MILLIS;
        (fresh && entry.node_id == node_id && entry.detail == detail).then_some(entry)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

fn now_millis() -> u64 {
    Timestamp::now().as_unix_millis()
}

impl LoomView {
    /// Keeps the open session's view state when it is complete: loaded, not
    /// mid-rebuild, and at a known cursor.
    pub(crate) fn stash_active_session(&mut self) {
        let Some(after_sequence) = self.after_sequence else {
            return;
        };
        if self.conversation_opening || self.transcript_loading || self.timeline.is_empty() {
            return;
        }
        // A tool read still in flight is answered for a view that is gone, so
        // reopening asks again instead of waiting on it.
        self.tool_details
            .retain(|_, detail| !matches!(detail, ToolDetail::Loading));
        let view = SessionView {
            timeline: std::mem::take(&mut self.timeline),
            optimistic_messages: std::mem::take(&mut self.optimistic_messages),
            plan: self.plan.take(),
            plan_collapsed: self.plan_collapsed,
            transcript_before_ordinal: self.transcript_before_ordinal.take(),
            transcript_loaded_ordinals: std::mem::take(&mut self.transcript_loaded_ordinals),
            transcript_messages: std::mem::take(&mut self.transcript_messages),
            transcript_has_older: self.transcript_has_older,
            activity_records: std::mem::take(&mut self.activity_records),
            latest_write_reference: self.latest_write_reference.take(),
            latest_read_reference: self.latest_read_reference.take(),
            expanded_tools: std::mem::take(&mut self.expanded_tools),
            tool_details: std::mem::take(&mut self.tool_details),
            older_activities_before: self.older_activities_before.take(),
            expanded_tool_usage: std::mem::take(&mut self.expanded_tool_usage),
            expanded_reasoning: std::mem::take(&mut self.expanded_reasoning),
            pending_approval: self.pending_approval.take(),
            pending_input: self.pending_input.take(),
            active_run: self.active_run.take(),
            active_run_id: self.active_run_id.take(),
            context_inspection: self.context_inspection.take(),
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
        };
        self.session_cache.insert(Entry {
            session_id: self.active_session.id,
            node_id: self.active_node_id().to_owned(),
            detail: self.output_detail.activity_detail(self.show_reasoning),
            stream_epoch: self.event_stream_epoch.clone(),
            stored_at: now_millis(),
            view,
        });
    }

    /// Puts a kept session's view state back after
    /// [`Self::activate_session`] reset it, and reports whether there was one.
    /// The caller then follows the session's events from the kept cursor.
    pub(crate) fn restore_active_session(&mut self) -> bool {
        let detail = self.output_detail.activity_detail(self.show_reasoning);
        let node_id = self.active_node_id().to_owned();
        let Some(entry) =
            self.session_cache
                .take(self.active_session.id, &node_id, detail, now_millis())
        else {
            return false;
        };
        let view = entry.view;
        self.timeline = view.timeline;
        self.optimistic_messages = view.optimistic_messages;
        self.plan = view.plan;
        self.plan_collapsed = view.plan_collapsed;
        self.transcript_before_ordinal = view.transcript_before_ordinal;
        self.transcript_loaded_ordinals = view.transcript_loaded_ordinals;
        self.transcript_messages = view.transcript_messages;
        self.transcript_has_older = view.transcript_has_older;
        self.activity_records = view.activity_records;
        self.latest_write_reference = view.latest_write_reference;
        self.latest_read_reference = view.latest_read_reference;
        self.expanded_tools = view.expanded_tools;
        self.tool_details = view.tool_details;
        self.older_activities_before = view.older_activities_before;
        self.expanded_tool_usage = view.expanded_tool_usage;
        self.expanded_reasoning = view.expanded_reasoning;
        self.pending_approval = view.pending_approval;
        self.pending_input = view.pending_input;
        self.active_run = view.active_run;
        self.active_run_id = view.active_run_id;
        self.context_inspection = view.context_inspection;
        self.run_state = view.run_state;
        self.after_sequence = Some(view.after_sequence);
        self.event_stream_epoch = entry.stream_epoch;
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
        let limits = self.review.usage.limits.take();
        self.review.usage = UsageState {
            limits,
            ..view.usage
        };
        self.collaboration.restore_session(view.collaboration);
        true
    }
}

#[cfg(test)]
mod tests;
