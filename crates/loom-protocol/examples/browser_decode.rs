//! Decodes the wire fixtures inside a WebAssembly engine, where large frames
//! are read by a different zstd implementation than the one that wrote them.
//! `scripts/wire-decode.test.mjs` builds and runs it.

use loom_protocol::{decode_client_frame, decode_event, decode_request, decode_response};

const FRAMES: &str = include_str!("../tests/fixtures/wire/frames.hex");
const COMPRESSED: &str = include_str!("../tests/fixtures/wire/compressed.hex");

fn bytes(hex: &str) -> Option<Vec<u8>> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect()
}

fn reads(frame: &[u8]) -> bool {
    decode_response(frame).is_ok()
        || decode_request(frame).is_ok()
        || decode_event(frame).is_ok()
        || decode_client_frame(frame).is_ok()
}

/// The number of fixture frames decoded, or zero if any of them failed.
#[unsafe(no_mangle)]
pub extern "C" fn loom_decode_fixtures() -> u32 {
    let mut count = 0;
    for line in FRAMES.lines().chain(COMPRESSED.lines()) {
        if !bytes(line.trim()).is_some_and(|frame| reads(&frame)) {
            return 0;
        }
        count += 1;
    }
    count
}
