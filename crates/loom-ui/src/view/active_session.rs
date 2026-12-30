//! Session-scoped view state for the currently open session.
//!
//! Grouping per-session transcript, disclosure, GitHub reference, and
//! in-flight composer/approval flags into one struct guarantees that switching
//! sessions or resetting a projection clears every transient field atomically
//! instead of relying on manual per-field resets across multiple call sites.

use super::*;

/// A prompt submitted while an earlier send is still in flight for the active
/// session, waiting for the in-flight response to update the run revision
/// before dispatching so rapid back-to-back messages never collide on a stale
/// revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingSend {
    pub(crate) text: String,
    pub(crate) queued_in_strip: bool,
}

/// Transient and projection state owned by the currently open session.
#[derive(Default)]
pub(crate) struct ActiveSessionState {
    pub(crate) transcript_before_ordinal: Option<u64>,
    pub(crate) transcript_loaded_ordinals: BTreeSet<u64>,
    pub(crate) transcript_messages: BTreeMap<u64, (u64, ModelMessage)>,
    pub(crate) transcript_has_older: bool,
    pub(crate) transcript_loading: bool,
    pub(crate) transcript_generation: u64,
    pub(crate) transcript_prepend_count: usize,
    pub(crate) older_activities_before: Option<u64>,
    pub(crate) pending_page_activities: Vec<AgentActivityRecord>,
    pub(crate) expanded_tools: BTreeMap<ToolCallId, bool>,
    pub(crate) tool_details: BTreeMap<ToolCallId, ToolDetail>,
    pub(crate) expanded_tool_groups: BTreeMap<u64, bool>,
    pub(crate) expanded_tool_usage: BTreeMap<u64, bool>,
    pub(crate) expanded_reasoning: BTreeMap<u64, bool>,
    pub(crate) latest_write_reference: Option<SessionReference>,
    pub(crate) latest_read_reference: Option<SessionReference>,
    pub(crate) pending_reference_calls: BTreeMap<ToolCallId, ReferenceCandidate>,
    pub(crate) context_inspection: Option<loom_protocol::ContextInspection>,
    pub(crate) event_stream_epoch: Option<String>,
    pub(crate) plan_collapsed: bool,
    pub(crate) sending_message: bool,
    pub(crate) pending_sends: std::collections::VecDeque<PendingSend>,
    pub(crate) approval_settings_request_in_flight: bool,
    pub(crate) composer_completion: Option<ComposerCompletion>,
}

/// Subset of [`ActiveSessionState`] preserved in [`SessionCache`] when
/// switching away from a loaded session and restored upon reopening it.
pub(crate) struct CachedActiveSessionState {
    pub(crate) transcript_before_ordinal: Option<u64>,
    pub(crate) transcript_loaded_ordinals: BTreeSet<u64>,
    pub(crate) transcript_messages: BTreeMap<u64, (u64, ModelMessage)>,
    pub(crate) transcript_has_older: bool,
    pub(crate) older_activities_before: Option<u64>,
    pub(crate) expanded_tools: BTreeMap<ToolCallId, bool>,
    pub(crate) tool_details: BTreeMap<ToolCallId, ToolDetail>,
    pub(crate) expanded_tool_groups: BTreeMap<u64, bool>,
    pub(crate) expanded_tool_usage: BTreeMap<u64, bool>,
    pub(crate) expanded_reasoning: BTreeMap<u64, bool>,
    pub(crate) latest_write_reference: Option<SessionReference>,
    pub(crate) latest_read_reference: Option<SessionReference>,
    pub(crate) context_inspection: Option<loom_protocol::ContextInspection>,
    pub(crate) plan_collapsed: bool,
}

impl ActiveSessionState {
    /// Clears state that belongs to a single run when adopting a different run
    /// ID within the same session.
    pub(crate) fn reset_for_new_run(&mut self) {
        self.transcript_generation = self.transcript_generation.wrapping_add(1);
        self.transcript_before_ordinal = None;
        self.transcript_loaded_ordinals.clear();
        self.transcript_messages.clear();
        self.transcript_has_older = false;
        self.transcript_loading = false;
        self.transcript_prepend_count = 0;
        self.tool_details.clear();
        self.older_activities_before = None;
        self.pending_page_activities.clear();
        self.plan_collapsed = false;
        self.context_inspection = None;
    }

    /// Clears projection, transcript, disclosure, and derived reference state
    /// when rebuilding the active session from a snapshot/event stream while
    /// keeping the session's stream epoch and in-flight composer flags.
    pub(crate) fn reset_for_projection(&mut self) {
        let next_generation = self.transcript_generation.wrapping_add(1);
        let event_stream_epoch = self.event_stream_epoch.take();
        let sending_message = self.sending_message;
        let pending_sends = std::mem::take(&mut self.pending_sends);
        let approval_settings_request_in_flight = self.approval_settings_request_in_flight;
        let composer_completion = self.composer_completion.take();
        *self = Self {
            transcript_generation: next_generation,
            event_stream_epoch,
            sending_message,
            pending_sends,
            approval_settings_request_in_flight,
            composer_completion,
            ..Self::default()
        };
    }

    /// Resets every session-scoped field atomically when switching to another
    /// session, advancing `transcript_generation` so any in-flight page load
    /// from the outgoing session is discarded on arrival.
    pub(crate) fn reset_for_session_switch(&mut self) {
        let next_generation = self.transcript_generation.wrapping_add(1);
        *self = Self {
            transcript_generation: next_generation,
            ..Self::default()
        };
    }

    /// Moves cacheable session projection state out into [`SessionCache`].
    pub(crate) fn take_for_cache(&mut self) -> CachedActiveSessionState {
        // A tool read still in flight is answered for a view that is gone, so
        // reopening asks again instead of waiting on it.
        self.tool_details
            .retain(|_, detail| !matches!(detail, ToolDetail::Loading));
        CachedActiveSessionState {
            transcript_before_ordinal: self.transcript_before_ordinal.take(),
            transcript_loaded_ordinals: std::mem::take(&mut self.transcript_loaded_ordinals),
            transcript_messages: std::mem::take(&mut self.transcript_messages),
            transcript_has_older: self.transcript_has_older,
            older_activities_before: self.older_activities_before.take(),
            expanded_tools: std::mem::take(&mut self.expanded_tools),
            tool_details: std::mem::take(&mut self.tool_details),
            expanded_tool_groups: std::mem::take(&mut self.expanded_tool_groups),
            expanded_tool_usage: std::mem::take(&mut self.expanded_tool_usage),
            expanded_reasoning: std::mem::take(&mut self.expanded_reasoning),
            latest_write_reference: self.latest_write_reference.take(),
            latest_read_reference: self.latest_read_reference.take(),
            context_inspection: self.context_inspection.take(),
            plan_collapsed: self.plan_collapsed,
        }
    }

    /// Restores cached session projection state after [`Self::reset_for_session_switch`].
    pub(crate) fn restore_from_cache(
        &mut self,
        cached: CachedActiveSessionState,
        stream_epoch: Option<String>,
    ) {
        self.transcript_before_ordinal = cached.transcript_before_ordinal;
        self.transcript_loaded_ordinals = cached.transcript_loaded_ordinals;
        self.transcript_messages = cached.transcript_messages;
        self.transcript_has_older = cached.transcript_has_older;
        self.older_activities_before = cached.older_activities_before;
        self.expanded_tools = cached.expanded_tools;
        self.tool_details = cached.tool_details;
        self.expanded_tool_groups = cached.expanded_tool_groups;
        self.expanded_tool_usage = cached.expanded_tool_usage;
        self.expanded_reasoning = cached.expanded_reasoning;
        self.latest_write_reference = cached.latest_write_reference;
        self.latest_read_reference = cached.latest_read_reference;
        self.context_inspection = cached.context_inspection;
        self.plan_collapsed = cached.plan_collapsed;
        self.event_stream_epoch = stream_epoch;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_for_session_switch_clears_all_transient_fields_and_bumps_generation() {
        let mut state = ActiveSessionState {
            transcript_before_ordinal: Some(42),
            transcript_has_older: true,
            transcript_loading: true,
            transcript_generation: 7,
            transcript_prepend_count: 5,
            older_activities_before: Some(12),
            plan_collapsed: true,
            sending_message: true,
            approval_settings_request_in_flight: true,
            event_stream_epoch: Some("epoch-a".to_owned()),
            ..ActiveSessionState::default()
        };
        state.expanded_tool_groups.insert(1, true);
        state.expanded_tool_usage.insert(2, true);
        state.expanded_reasoning.insert(3, true);

        state.reset_for_session_switch();

        assert_eq!(state.transcript_generation, 8);
        assert_eq!(state.transcript_before_ordinal, None);
        assert!(!state.transcript_has_older);
        assert!(!state.transcript_loading);
        assert_eq!(state.transcript_prepend_count, 0);
        assert_eq!(state.older_activities_before, None);
        assert!(!state.plan_collapsed);
        assert!(!state.sending_message);
        assert!(!state.approval_settings_request_in_flight);
        assert_eq!(state.event_stream_epoch, None);
        assert!(state.expanded_tool_groups.is_empty());
        assert!(state.expanded_tool_usage.is_empty());
        assert!(state.expanded_reasoning.is_empty());
    }

    #[test]
    fn cache_round_trip_drops_loading_tool_details_and_preserves_resolved_state() {
        let mut state = ActiveSessionState::default();
        let loading_id = ToolCallId::new();
        let ready_id = ToolCallId::new();
        state.tool_details.insert(loading_id, ToolDetail::Loading);
        state.tool_details.insert(ready_id, ToolDetail::Unavailable);
        state.transcript_before_ordinal = Some(10);
        state.transcript_has_older = true;
        state.plan_collapsed = true;
        state.expanded_tool_groups.insert(4, true);

        let cached = state.take_for_cache();
        assert!(!cached.tool_details.contains_key(&loading_id));
        assert!(cached.tool_details.contains_key(&ready_id));

        let mut restored = ActiveSessionState::default();
        restored.restore_from_cache(cached, Some("epoch-b".to_owned()));
        assert_eq!(restored.transcript_before_ordinal, Some(10));
        assert!(restored.transcript_has_older);
        assert!(restored.plan_collapsed);
        assert_eq!(restored.expanded_tool_groups.get(&4), Some(&true));
        assert_eq!(restored.event_stream_epoch.as_deref(), Some("epoch-b"));
        assert!(!restored.tool_details.contains_key(&loading_id));
        assert!(restored.tool_details.contains_key(&ready_id));
    }
}
