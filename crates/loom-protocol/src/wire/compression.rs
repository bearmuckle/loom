//! zstd for large frame bodies.
//!
//! Native builds compress and decompress with libzstd. The browser build only
//! has to read what a worker sends, which a pure-Rust decoder does, so it sends
//! its own, mostly small, frames uncompressed.

use super::FrameError;

/// Bodies below this size are sent as they are: a request, a delta or a status
/// read gains little and pays the CPU on every message.
pub const COMPRESSION_THRESHOLD_BYTES: usize = 4 * 1024;

/// The fastest level: the frames are interactive.
#[cfg(not(target_family = "wasm"))]
const LEVEL: i32 = 1;

/// The compressed form of `body`, or `None` when it is small or does not shrink
/// by at least a tenth, as already compressed content does not.
#[cfg(not(target_family = "wasm"))]
pub(super) fn compress(body: &[u8]) -> Option<Vec<u8>> {
    if body.len() < COMPRESSION_THRESHOLD_BYTES {
        return None;
    }
    let compressed = zstd::bulk::compress(body, LEVEL).ok()?;
    (compressed.len() < body.len() - body.len() / 10).then_some(compressed)
}

#[cfg(target_family = "wasm")]
pub(super) fn compress(_body: &[u8]) -> Option<Vec<u8>> {
    None
}

/// Decompresses `body`, never producing more than `limit` bytes.
#[cfg(not(target_family = "wasm"))]
pub(super) fn decompress(body: &[u8], limit: usize) -> Result<Vec<u8>, FrameError> {
    zstd::bulk::decompress(body, limit).map_err(|_| FrameError::Compression)
}

#[cfg(target_family = "wasm")]
pub(super) fn decompress(body: &[u8], limit: usize) -> Result<Vec<u8>, FrameError> {
    use ruzstd::io::Read;

    // A whole-body zstd frame needs no window larger than its content, so a
    // frame declaring more is refused before anything is allocated for it.
    let window = (limit as u64).max(1024);
    let decoder = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(body, window)
        .map_err(|_| FrameError::Compression)?;
    let mut out = Vec::new();
    decoder
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| FrameError::Compression)?;
    if out.len() > limit {
        return Err(FrameError::Compression);
    }
    Ok(out)
}
