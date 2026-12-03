//! Wire form of a session-scoped event list: the session id is written once for
//! the frame, and per event only when an entry belongs to another session.
//!
//! Workspace feeds mix sessions and keep the id on every event.

use loom_core::{AgentSessionId, EventSequence};
use loom_model::{ServerEvent, ServerEventEnvelope};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeSeq};

#[derive(Serialize)]
struct FrameRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<AgentSessionId>,
    items: EntriesRef<'a>,
}

struct EntriesRef<'a> {
    shared: Option<AgentSessionId>,
    events: &'a [ServerEventEnvelope],
}

#[derive(Serialize)]
struct EntryRef<'a> {
    sequence: EventSequence,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<AgentSessionId>,
    event: &'a ServerEvent,
}

impl Serialize for EntriesRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.events.len()))?;
        for envelope in self.events {
            seq.serialize_element(&EntryRef {
                sequence: envelope.sequence,
                session_id: (Some(envelope.session_id) != self.shared)
                    .then_some(envelope.session_id),
                event: &envelope.event,
            })?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    session_id: Option<AgentSessionId>,
    items: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    sequence: EventSequence,
    #[serde(default)]
    session_id: Option<AgentSessionId>,
    event: ServerEvent,
}

pub(crate) fn serialize<S: Serializer>(
    events: &[ServerEventEnvelope],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let shared = events.first().map(|envelope| envelope.session_id);
    FrameRef {
        session_id: shared,
        items: EntriesRef { shared, events },
    }
    .serialize(serializer)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ServerEventEnvelope>, D::Error> {
    let frame = Frame::deserialize(deserializer)?;
    frame
        .items
        .into_iter()
        .map(|entry| {
            let session_id = entry
                .session_id
                .or(frame.session_id)
                .ok_or_else(|| serde::de::Error::missing_field("session_id"))?;
            Ok(ServerEventEnvelope {
                sequence: entry.sequence,
                session_id,
                event: entry.event,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use loom_core::AgentSessionId;

    use super::*;
    use crate::{
        EventsResponse, ResponseEnvelope, ServerResponse, decode_response, encode_response,
    };

    fn event(session_id: AgentSessionId, sequence: u64) -> ServerEventEnvelope {
        ServerEventEnvelope {
            sequence: EventSequence::new(sequence),
            session_id,
            event: ServerEvent::AgentSessionArchived { session_id },
        }
    }

    fn response(events: Vec<ServerEventEnvelope>) -> ResponseEnvelope {
        ResponseEnvelope::success(
            loom_core::RequestId::new(),
            ServerResponse::Events(EventsResponse::SessionEvents {
                events,
                stream_epoch: None,
                next_after_sequence: None,
            }),
        )
    }

    #[test]
    fn the_session_id_is_written_once_for_a_single_session() {
        let session_id = AgentSessionId::new();
        let envelope = response(vec![event(session_id, 1), event(session_id, 2)]);
        let json = serde_json::to_value(&envelope).unwrap();
        let events = &json["result"]["Ok"]["data"]["data"]["events"];
        assert_eq!(
            events["session_id"],
            serde_json::to_value(session_id).unwrap()
        );
        assert!(events["items"][0].get("session_id").is_none(), "{json}");
        assert_eq!(
            decode_response(&encode_response(&envelope).unwrap()).unwrap(),
            envelope
        );
    }

    #[test]
    fn mixed_and_empty_lists_round_trip() {
        let (first, second) = (AgentSessionId::new(), AgentSessionId::new());
        for events in [
            vec![],
            vec![event(first, 1), event(second, 2), event(first, 3)],
        ] {
            let envelope = response(events);
            assert_eq!(
                decode_response(&encode_response(&envelope).unwrap()).unwrap(),
                envelope
            );
        }
    }

    #[test]
    fn an_entry_without_any_session_id_is_refused() {
        let value = serde_json::json!({"items": [{"sequence": 1, "event": serde_json::to_value(
            event(AgentSessionId::new(), 1).event).unwrap()}]});
        assert!(deserialize(value).is_err());
    }
}
