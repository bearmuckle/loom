//! The checked-in wire fixtures.
//!
//! `fixtures/wire/corpus.jsonl` is a typed corpus recorded from a demo run, one
//! message per line, and `frames.hex` is how this wire format version encodes
//! it. A schema or codec change that alters the encoding of an existing message
//! fails here; when the change is intended, rewrite the frames with
//! `LOOM_UPDATE_WIRE_FIXTURES=1 cargo test -p loom-protocol --test wire_conformance`.

use std::{fmt::Debug, path::PathBuf};

use loom_protocol::{
    ClientFrame, CodecError, RequestEnvelope, ResponseEnvelope, ServerEventEnvelope,
    decode_client_frame, decode_event, decode_request, decode_response, encode_client_frame,
    encode_event, encode_request, encode_response, wire,
};
use serde::de::DeserializeOwned;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/wire")
        .join(name)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn round_trip<T: DeserializeOwned + PartialEq + Debug>(
    value: serde_json::Value,
    encode: fn(&T) -> Result<Vec<u8>, CodecError>,
    decode: fn(&[u8]) -> Result<T, CodecError>,
) -> Vec<u8> {
    let typed: T = serde_json::from_value(value).expect("a corpus line matches its type");
    let frame = encode(&typed).expect("encodes");
    assert_eq!(decode(&frame).expect("decodes"), typed);
    frame
}

fn encoded_corpus() -> Vec<String> {
    std::fs::read_to_string(fixture("corpus.jsonl"))
        .expect("the corpus")
        .lines()
        .map(|line| {
            let mut line: serde_json::Value = serde_json::from_str(line).expect("JSON");
            let value = line["value"].take();
            let frame = match line["kind"].as_str() {
                Some("request") => {
                    round_trip::<RequestEnvelope>(value, encode_request, decode_request)
                }
                Some("response") => {
                    round_trip::<ResponseEnvelope>(value, encode_response, decode_response)
                }
                Some("event") => {
                    round_trip::<ServerEventEnvelope>(value, encode_event, decode_event)
                }
                Some("client_frame") => {
                    round_trip::<ClientFrame>(value, encode_client_frame, decode_client_frame)
                }
                kind => panic!("unknown corpus kind {kind:?}"),
            };
            hex(&frame)
        })
        .collect()
}

/// A response large enough to be compressed, which the browser build must read.
fn compressed_response() -> ResponseEnvelope {
    ResponseEnvelope::failure(
        serde_json::from_value(serde_json::json!("018f0000-0000-7000-8000-000000000002"))
            .expect("a request id"),
        loom_core::LoomError::invalid_request("a repeated sentence. ".repeat(600)),
    )
}

#[test]
fn the_recorded_corpus_round_trips_and_keeps_its_encoding() {
    let frames = encoded_corpus();
    assert!(frames.len() > 10, "the corpus is not empty");
    let compressed = encode_response(&compressed_response()).expect("encodes");
    assert_eq!(compressed[1], wire::FLAG_ZSTD);
    if std::env::var_os("LOOM_UPDATE_WIRE_FIXTURES").is_some() {
        std::fs::write(fixture("frames.hex"), frames.join("\n") + "\n").expect("writes");
    }
    let recorded = std::fs::read_to_string(fixture("frames.hex")).expect("the frames");
    let recorded = recorded.lines().collect::<Vec<_>>();
    assert_eq!(recorded.len(), frames.len(), "one frame per corpus line");
    for (line, (now, before)) in frames.iter().zip(recorded).enumerate() {
        assert_eq!(
            now,
            before,
            "the encoding of corpus line {} changed",
            line + 1
        );
    }
}

/// The compressed bytes depend on the libzstd version, so only reading the
/// recorded frame is fixed.
#[test]
fn the_recorded_compressed_frame_still_reads() {
    if std::env::var_os("LOOM_UPDATE_WIRE_FIXTURES").is_some() {
        let frame = encode_response(&compressed_response()).expect("encodes");
        std::fs::write(fixture("compressed.hex"), hex(&frame) + "\n").expect("writes");
    }
    let recorded = std::fs::read_to_string(fixture("compressed.hex")).expect("the frame");
    let recorded = recorded.trim();
    let bytes = (0..recorded.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&recorded[at..at + 2], 16).expect("hex"))
        .collect::<Vec<_>>();
    assert_eq!(
        decode_response(&bytes).expect("decodes"),
        compressed_response()
    );
}
