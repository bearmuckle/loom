//! Provider-neutral server and workspace event records.
//!
//! These are the durable event shapes persisted by the backend and streamed to
//! clients. They live in the neutral domain layer so storage and the agent
//! runtime do not depend on the protocol contract crate.

use loom_core::{
    AgentMessageRecord, AgentSessionId, AgentSessionSnapshot, CURRENT_PROTOCOL_VERSION,
    DelegatedTaskRecord, EventSequence, ProjectAgentRecord, ProjectWorktreeRecord, ProtocolVersion,
    SessionEvent, SessionEventRecord, SessionFilesystemChange, TaskEventRecord,
    TerminalEventRecord, WorkspaceId,
};
use serde::{Deserialize, Serialize};

use crate::{AgentEvent, ProviderHealth, ProviderId};

pub const MAX_AGENT_RUN_MESSAGE_PAGE_SIZE: u32 = 100;
pub const MAX_AGENT_RUN_MESSAGE_CONTENT_RANGE_BYTES: u32 = 256 * 1024;
pub const MAX_AGENT_RUN_TRANSCRIPT_PAGE_SIZE: u32 = 32;
pub const MAX_AGENT_RUN_TRANSCRIPT_MESSAGE_BYTES: u32 = 32 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServerEventEnvelope {
    pub protocol_version: ProtocolVersion,
    pub sequence: EventSequence,
    pub session_id: AgentSessionId,
    pub event: ServerEvent,
}

/// A change to workspace catalog or configuration state. Workspace events have
/// their own scope and never borrow a session ID.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkspaceEventEnvelope {
    pub protocol_version: ProtocolVersion,
    pub sequence: EventSequence,
    pub workspace_id: WorkspaceId,
    pub event: WorkspaceEvent,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WorkspaceEvent {
    Renamed { name: String },
    ConfigChanged { revision: u64 },
}

/// Unified entries in a workspace reconnect stream.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum WorkspaceFeedEvent {
    Session(ServerEventEnvelope),
    Workspace(WorkspaceEventEnvelope),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerEvent {
    ProjectChildWorktreeUpdated {
        worktree: ProjectWorktreeRecord,
    },
    ProjectTaskUpdated {
        task: DelegatedTaskRecord,
    },
    ProjectAgentMessageAccepted {
        message: AgentMessageRecord,
    },
    ProjectAgentCreated {
        agent: ProjectAgentRecord,
    },
    ProjectAgentUpdated {
        agent: ProjectAgentRecord,
    },
    AgentSessionCreated {
        snapshot: AgentSessionSnapshot,
    },
    AgentSessionStateChanged {
        previous: loom_core::AgentSessionState,
        current: loom_core::AgentSessionState,
    },
    AgentSessionForked {
        source_session_id: AgentSessionId,
        snapshot: AgentSessionSnapshot,
    },
    AgentSessionRenamed {
        session_id: AgentSessionId,
        name: String,
        /// Who chose the new name. Absent in older payloads, which read as
        /// `auto`.
        #[serde(default)]
        source: loom_core::SessionTitleSource,
    },
    AgentSessionGoalChanged {
        session_id: AgentSessionId,
        /// The new goal, or `None` when the goal was cleared.
        goal: Option<String>,
    },
    AgentSessionTitleSourceChanged {
        session_id: AgentSessionId,
        source: loom_core::SessionTitleSource,
    },
    AgentSessionArchived {
        session_id: AgentSessionId,
    },
    /// The session left the archive and returned to `Idle`. Protocol 11.15.
    AgentSessionRestored {
        session_id: AgentSessionId,
    },
    /// The session's backend metadata was updated (for example after an ACP
    /// harness completed `initialize` and `session/new`).
    AgentSessionBackendUpdated {
        session_id: AgentSessionId,
        backend: loom_core::SessionBackendDescriptor,
    },
    Agent {
        event: AgentEvent,
    },
    SessionFilesystemChanged {
        change: SessionFilesystemChange,
    },
    Terminal {
        event: TerminalEventRecord,
    },
    Task {
        event: TaskEventRecord,
    },
    ProviderHealthChanged {
        provider_id: ProviderId,
        health: ProviderHealth,
    },
    /// An attributed peer chat message, agent direction, answer, run control
    /// action, or access change. Persisted in the session history; peer chat
    /// entries are never assembled into model context.
    Collaboration {
        entry: loom_core::CollaborationEntry,
    },
    /// The session roster changed: someone connected, disconnected, or had
    /// their role granted, changed, or revoked. Carries the full roster so
    /// clients replace their copy instead of polling.
    SessionRosterChanged {
        entries: Vec<loom_core::RosterEntry>,
    },
    /// A person asked for access to the session, or replaced their pending
    /// request. Delivered only to the session's owners. Protocol 11.5.
    SessionAccessRequested {
        request: loom_core::SessionAccessRequest,
    },
    /// A pending access request was approved, denied, or withdrawn.
    /// Delivered to the session's owners and to the requester. Protocol 11.5.
    SessionAccessRequestResolved {
        request: loom_core::SessionAccessRequest,
        decision: loom_core::AccessRequestDecision,
    },
}

impl From<SessionEventRecord> for ServerEventEnvelope {
    fn from(record: SessionEventRecord) -> Self {
        Self::from_session_event(record.sequence, record.session_id, record.event)
    }
}

impl ServerEventEnvelope {
    pub fn from_session_event(
        sequence: EventSequence,
        session_id: AgentSessionId,
        event: SessionEvent,
    ) -> Self {
        let event = match event {
            SessionEvent::AgentSessionCreated { snapshot } => {
                ServerEvent::AgentSessionCreated { snapshot }
            }
            SessionEvent::AgentSessionStateChanged {
                previous, current, ..
            } => ServerEvent::AgentSessionStateChanged { previous, current },
            SessionEvent::AgentSessionForked {
                source_session_id,
                snapshot,
            } => ServerEvent::AgentSessionForked {
                source_session_id,
                snapshot,
            },
            SessionEvent::AgentSessionRenamed {
                session_id,
                name,
                source,
            } => ServerEvent::AgentSessionRenamed {
                session_id,
                name,
                source,
            },
            SessionEvent::AgentSessionGoalChanged { session_id, goal } => {
                ServerEvent::AgentSessionGoalChanged { session_id, goal }
            }
            SessionEvent::AgentSessionTitleSourceChanged { session_id, source } => {
                ServerEvent::AgentSessionTitleSourceChanged { session_id, source }
            }
            SessionEvent::AgentSessionArchived { session_id } => {
                ServerEvent::AgentSessionArchived { session_id }
            }
            SessionEvent::AgentSessionRestored { session_id } => {
                ServerEvent::AgentSessionRestored { session_id }
            }
            SessionEvent::AgentSessionBackendUpdated {
                session_id,
                backend,
            } => ServerEvent::AgentSessionBackendUpdated {
                session_id,
                backend,
            },
        };
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            sequence,
            session_id,
            event,
        }
    }

    pub fn from_agent_event(
        sequence: EventSequence,
        session_id: AgentSessionId,
        event: AgentEvent,
    ) -> Self {
        Self {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            sequence,
            session_id,
            event: ServerEvent::Agent { event },
        }
    }
}

/// The most text one merged delta event carries.
///
/// A merged event has to stay far below a response frame's budget: an event that
/// alone exceeds it makes the frame undeliverable, and the reader would be told
/// to raise its limit instead of receiving the run.
pub const MAX_MERGED_DELTA_TEXT_BYTES: usize = 16 * 1024;

/// Rewrites each run of adjacent deltas of one message into a single event
/// carrying their concatenated text.
///
/// Every delta is its own journal record, and a page of them is mostly
/// envelope: on a real journal a delta averages about 280 bytes for about 11
/// bytes of text. A client appends deltas in order, so merging them at the
/// response boundary changes nothing it applies, while a page carries far more
/// text and a subscription sends far fewer frames. The journal itself stays
/// faithful.
///
/// Only deltas of the same session, protocol version, run, and message merge,
/// and only while the merged text stays within
/// [`MAX_MERGED_DELTA_TEXT_BYTES`]. A merged event keeps the last
/// constituent's sequence, so the cursor a client resumes from names the end of
/// what it received.
pub fn merge_adjacent_deltas(events: Vec<ServerEventEnvelope>) -> Vec<ServerEventEnvelope> {
    let mut merged: Vec<ServerEventEnvelope> = Vec::with_capacity(events.len());
    for event in events {
        if let Some(previous) = merged.last_mut()
            && append_delta(previous, &event)
        {
            continue;
        }
        merged.push(event);
    }
    merged
}

/// Appends `next`'s text to `previous` when they are adjacent deltas of one
/// message that still fit together, and reports whether it did.
fn append_delta(previous: &mut ServerEventEnvelope, next: &ServerEventEnvelope) -> bool {
    if previous.session_id != next.session_id || previous.protocol_version != next.protocol_version
    {
        return false;
    }
    let Some((kept, text)) = delta_text(&mut previous.event, &next.event) else {
        return false;
    };
    if kept.len().saturating_add(text.len()) > MAX_MERGED_DELTA_TEXT_BYTES {
        return false;
    }
    kept.push_str(text);
    previous.sequence = next.sequence;
    true
}

/// The text `previous` would gain from `next` when both are deltas of the same
/// message.
fn delta_text<'a, 'b>(
    previous: &'a mut ServerEvent,
    next: &'b ServerEvent,
) -> Option<(&'a mut String, &'b str)> {
    match (previous, next) {
        (
            ServerEvent::Agent {
                event:
                    AgentEvent::AssistantMessageDelta {
                        run_id,
                        message_id,
                        text: kept,
                    },
            },
            ServerEvent::Agent {
                event:
                    AgentEvent::AssistantMessageDelta {
                        run_id: next_run,
                        message_id: next_message,
                        text,
                    },
            },
        )
        | (
            ServerEvent::Agent {
                event:
                    AgentEvent::ReasoningDelta {
                        run_id,
                        message_id,
                        text: kept,
                    },
            },
            ServerEvent::Agent {
                event:
                    AgentEvent::ReasoningDelta {
                        run_id: next_run,
                        message_id: next_message,
                        text,
                    },
            },
        ) if run_id == next_run && message_id == next_message => Some((kept, text)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loom_core::{AgentSessionId, EventSequence, RunId};

    fn message_delta(
        sequence: u64,
        session_id: AgentSessionId,
        run_id: RunId,
        message_id: u64,
        text: &str,
    ) -> ServerEventEnvelope {
        ServerEventEnvelope::from_agent_event(
            EventSequence::new(sequence),
            session_id,
            AgentEvent::AssistantMessageDelta {
                run_id,
                message_id,
                text: text.to_owned(),
            },
        )
    }

    fn reasoning_delta(
        sequence: u64,
        session_id: AgentSessionId,
        run_id: RunId,
        message_id: u64,
        text: &str,
    ) -> ServerEventEnvelope {
        ServerEventEnvelope::from_agent_event(
            EventSequence::new(sequence),
            session_id,
            AgentEvent::ReasoningDelta {
                run_id,
                message_id,
                text: text.to_owned(),
            },
        )
    }

    fn other_event(sequence: u64, session_id: AgentSessionId) -> ServerEventEnvelope {
        ServerEventEnvelope {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            sequence: EventSequence::new(sequence),
            session_id,
            event: ServerEvent::AgentSessionArchived { session_id },
        }
    }

    fn message_text(envelope: &ServerEventEnvelope) -> Option<&str> {
        match &envelope.event {
            ServerEvent::Agent {
                event: AgentEvent::AssistantMessageDelta { text, .. },
            } => Some(text),
            _ => None,
        }
    }

    /// A page of deltas is mostly envelope; merging keeps the text and the end
    /// of what the client received.
    #[test]
    fn adjacent_deltas_of_one_message_merge_into_the_last_sequence() {
        let session = AgentSessionId::new();
        let run = RunId::new();
        let merged = merge_adjacent_deltas(vec![
            message_delta(1, session, run, 7, "one "),
            message_delta(2, session, run, 7, "two "),
            message_delta(3, session, run, 7, "three"),
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(message_text(&merged[0]), Some("one two three"));
        assert_eq!(merged[0].sequence, EventSequence::new(3));
    }

    #[test]
    fn deltas_of_another_message_run_kind_or_session_do_not_merge() {
        let session = AgentSessionId::new();
        let run = RunId::new();
        let other_run = RunId::new();
        let other_session = AgentSessionId::new();
        let merged = merge_adjacent_deltas(vec![
            message_delta(1, session, run, 7, "a"),
            // Another message of the same run.
            message_delta(2, session, run, 8, "b"),
            // Reasoning is not the reply.
            reasoning_delta(3, session, run, 8, "c"),
            // Another run.
            message_delta(4, session, other_run, 8, "d"),
            // Another session.
            message_delta(5, other_session, run, 8, "e"),
        ]);
        assert_eq!(merged.len(), 5);
        assert!(
            merged
                .iter()
                .all(|envelope| message_text(envelope).is_none_or(|text| text.len() == 1))
        );
    }

    #[test]
    fn another_event_between_deltas_keeps_them_apart() {
        let session = AgentSessionId::new();
        let run = RunId::new();
        let merged = merge_adjacent_deltas(vec![
            message_delta(1, session, run, 7, "a"),
            other_event(2, session),
            message_delta(3, session, run, 7, "b"),
            reasoning_delta(4, session, run, 7, "c"),
            reasoning_delta(5, session, run, 7, "d"),
        ]);
        assert_eq!(merged.len(), 4);
        assert_eq!(message_text(&merged[0]), Some("a"));
        assert_eq!(message_text(&merged[2]), Some("b"));
        assert_eq!(merged[2].sequence, EventSequence::new(3));
        match &merged[3].event {
            ServerEvent::Agent {
                event: AgentEvent::ReasoningDelta { text, .. },
            } => assert_eq!(text, "cd"),
            other => panic!("expected merged reasoning, got {other:?}"),
        }
        assert_eq!(merged[3].sequence, EventSequence::new(5));
    }

    /// A merged event must stay small enough that a frame can carry it, so a
    /// long stretch of deltas becomes several events.
    #[test]
    fn a_merged_event_stays_within_the_text_bound() {
        let session = AgentSessionId::new();
        let run = RunId::new();
        let half = "x".repeat(MAX_MERGED_DELTA_TEXT_BYTES / 2);
        let merged = merge_adjacent_deltas(
            (1..=4)
                .map(|sequence| message_delta(sequence, session, run, 7, &half))
                .collect(),
        );
        assert_eq!(
            merged.len(),
            2,
            "two deltas fit together, the next two do not"
        );
        for (index, envelope) in merged.iter().enumerate() {
            assert_eq!(message_text(envelope).map(str::len), Some(half.len() * 2));
            assert_eq!(envelope.sequence, EventSequence::new(index as u64 * 2 + 2));
        }
    }
}
