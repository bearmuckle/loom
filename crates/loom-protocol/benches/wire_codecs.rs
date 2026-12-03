//! Replays recorded event frames through every candidate codec and prints
//! bytes and CPU time. Not run by CI.
//!
//! `LOOM_WIRE_CORPUS` names a file with one JSON event envelope per line, such
//! as an export of a worker's event journal. Without it a synthetic corpus is
//! used.

use std::time::{Duration, Instant};

use loom_core::{AgentSessionId, EventSequence, RequestId, RunId};
use loom_model::{AgentEvent, ServerEvent, ServerEventEnvelope, merge_adjacent_deltas};
use loom_protocol::{EventsResponse, ResponseEnvelope, ServerResponse};

const EVENTS_PER_FRAME: usize = 64;
const ROUNDS: u32 = 5;

fn recorded() -> Option<Vec<ServerEventEnvelope>> {
    let path = std::env::var_os("LOOM_WIRE_CORPUS")?;
    let text = std::fs::read_to_string(path).expect("readable corpus");
    Some(
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
    )
}

fn synthetic() -> Vec<ServerEventEnvelope> {
    let session_id = AgentSessionId::new();
    let run_id = RunId::new();
    (1..=4096u64)
        .map(|sequence| ServerEventEnvelope {
            sequence: EventSequence::new(sequence),
            session_id,
            event: ServerEvent::Agent {
                event: AgentEvent::AssistantMessageDelta {
                    run_id,
                    message_id: 1,
                    text: "a few words ".repeat((sequence % 5) as usize + 1),
                },
            },
        })
        .collect()
}

/// Session event frames as a worker answers them.
fn frames(mut events: Vec<ServerEventEnvelope>) -> Vec<ResponseEnvelope> {
    for envelope in &mut events {
        if let ServerEvent::Agent {
            event: AgentEvent::ContextInspected { inspection, .. },
        } = &mut envelope.event
        {
            inspection.items.clear();
        }
    }
    let mut by_session = std::collections::BTreeMap::<_, Vec<_>>::new();
    for envelope in events {
        by_session
            .entry(envelope.session_id)
            .or_default()
            .push(envelope);
    }
    by_session
        .into_values()
        .flat_map(|events| {
            events
                .chunks(EVENTS_PER_FRAME)
                .map(|chunk| {
                    ResponseEnvelope::success(
                        RequestId::new(),
                        ServerResponse::Events(EventsResponse::SessionEvents {
                            events: merge_adjacent_deltas(chunk.to_vec()),
                            stream_epoch: None,
                            next_after_sequence: None,
                        }),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

type Encode = fn(&ResponseEnvelope) -> Option<Vec<u8>>;
type Decode = fn(&[u8]) -> Option<ResponseEnvelope>;

fn measure(
    name: &str,
    frames: &[ResponseEnvelope],
    encode: Encode,
    decode: Decode,
    baseline: usize,
) {
    let mut bytes = 0;
    let (mut encoding, mut decoding) = (Duration::ZERO, Duration::ZERO);
    for round in 0..ROUNDS {
        for frame in frames {
            let start = Instant::now();
            let Some(encoded) = encode(frame) else {
                println!("{name:<20} cannot encode these types");
                return;
            };
            encoding += start.elapsed();
            let start = Instant::now();
            let decoded = decode(&encoded);
            decoding += start.elapsed();
            if decoded.as_ref() != Some(frame) {
                println!("{name:<20} does not round-trip these types");
                return;
            }
            if round == 0 {
                bytes += encoded.len();
            }
        }
    }
    println!(
        "{name:<20} {bytes:>11} B {:>6.1}% smaller  encode {:>8.1?}  decode {:>8.1?}",
        100.0 - bytes as f64 * 100.0 / baseline as f64,
        encoding / ROUNDS,
        decoding / ROUNDS,
    );
}

fn main() {
    let (events, source) = match recorded() {
        Some(events) => (events, "recorded"),
        None => (synthetic(), "synthetic"),
    };
    let count = events.len();
    // Records written by older builds carry state that is never serialized, so
    // the comparison starts from what one JSON pass preserves.
    let frames: Vec<ResponseEnvelope> = frames(events)
        .iter()
        .map(|frame| {
            serde_json::from_slice(&serde_json::to_vec(frame).expect("JSON")).expect("JSON")
        })
        .collect();
    let baseline: usize = frames
        .iter()
        .map(|frame| serde_json::to_vec(frame).expect("JSON").len())
        .sum();
    println!(
        "{source} corpus: {count} events, {} frames, {baseline} B as JSON",
        frames.len()
    );
    let run = |name, encode, decode| measure(name, &frames, encode, decode, baseline);
    run(
        "json",
        |f| serde_json::to_vec(f).ok(),
        |b| serde_json::from_slice(b).ok(),
    );
    run(
        "msgpack (named)",
        |f| rmp_serde::to_vec_named(f).ok(),
        |b| rmp_serde::from_slice(b).ok(),
    );
    run(
        "msgpack (positional)",
        |f| rmp_serde::to_vec(f).ok(),
        |b| rmp_serde::from_slice(b).ok(),
    );
    run(
        "cbor",
        |f| {
            let mut out = Vec::new();
            ciborium::into_writer(f, &mut out).ok()?;
            Some(out)
        },
        |b| ciborium::from_reader(b).ok(),
    );
    run(
        "postcard",
        |f| postcard::to_allocvec(f).ok(),
        |b| postcard::from_bytes(b).ok(),
    );
    run(
        "loom wire",
        |f| loom_protocol::encode_response(f).ok(),
        |b| loom_protocol::decode_response(b).ok(),
    );
}
