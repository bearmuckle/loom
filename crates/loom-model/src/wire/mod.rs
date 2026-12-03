//! The binary frame format: MessagePack with named fields, in which repeated
//! strings are written once. It lives in the neutral domain layer because the
//! protocol sends it and the event journal stores it.
//!
//! Stored frames outlive the build that wrote them: a later format version must
//! keep reading version 1.
//!
//! ```text
//! byte 0     format version
//! byte 1     flags: [`FLAG_ZSTD`]
//! bytes 2-5  decoded body length, big endian
//! body       MessagePack with back-references, zstd compressed when flagged
//! ```
//!
//! The dictionary starts as [`table::STATIC_STRINGS`]. Every string or binary
//! value of [`SHARED_LENGTHS`] bytes written literally is appended to it, up to
//! [`MAX_DICTIONARY_ENTRIES`], and a repeat is written as the byte `0xc1`
//! (which MessagePack never uses) followed by the entry's index as a LEB128
//! integer. Encoder and decoder apply the same rule, so the dictionary is never
//! transmitted. See `docs/wire-optimization-plan.md`.

use std::{collections::HashMap, ops::RangeInclusive};

use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

mod compression;
mod table;

pub use compression::COMPRESSION_THRESHOLD_BYTES;
pub use table::STATIC_STRINGS;

/// The frame format this build writes and reads.
pub const FORMAT_VERSION: u8 = 1;
/// Bytes before the body.
pub const HEADER_BYTES: usize = 6;
/// Payload lengths that enter the dictionary. Shorter values cost no more than
/// a reference; longer ones are content that rarely repeats.
pub const SHARED_LENGTHS: RangeInclusive<usize> = 2..=64;
/// The most entries a frame's dictionary holds, static ones included.
pub const MAX_DICTIONARY_ENTRIES: usize = 4096;
/// The largest body any frame may declare, whatever a transport's own limit.
pub const MAX_DECODED_BODY_BYTES: usize = 256 * 1024 * 1024;

/// The body is a zstd frame.
pub const FLAG_ZSTD: u8 = 0x01;

const REFERENCE: u8 = 0xc1;

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum FrameError {
    #[error("the frame is shorter than its header or ends inside a value")]
    Truncated,
    #[error("unknown wire format version {0}")]
    Version(u8),
    #[error("unknown frame flags {0:#04x}")]
    Flags(u8),
    #[error("the frame declares a body of {0} bytes, which is too large")]
    TooLarge(usize),
    #[error("the frame's body does not match its declared length")]
    Length,
    #[error("the frame refers to dictionary entry {0}, which does not exist")]
    Reference(u64),
    #[error("the body holds a byte MessagePack does not define")]
    Reserved,
    #[error("the compressed body cannot be decompressed within its declared length")]
    Compression,
}

/// One MessagePack token: a scalar, a whole string, binary or extension value,
/// or a container header. Container children follow as their own tokens, so a
/// body is read front to back without recursion.
struct Token {
    /// Bytes the token occupies.
    length: usize,
    /// Bytes before the payload, for strings and binary values.
    shared_header: Option<usize>,
}

fn token(bytes: &[u8]) -> Result<Token, FrameError> {
    let marker = *bytes.first().ok_or(FrameError::Truncated)?;
    let big = |width: usize| -> Result<usize, FrameError> {
        let field = bytes.get(1..1 + width).ok_or(FrameError::Truncated)?;
        Ok(field
            .iter()
            .fold(0usize, |value, byte| (value << 8) | usize::from(*byte)))
    };
    let plain = |length| {
        Ok(Token {
            length,
            shared_header: None,
        })
    };
    let shared = |header: usize, payload: usize| {
        Ok(Token {
            length: header.checked_add(payload).ok_or(FrameError::Truncated)?,
            shared_header: Some(header),
        })
    };
    let token: Result<Token, FrameError> = match marker {
        0x00..=0x9f | 0xc0 | 0xc2 | 0xc3 | 0xe0..=0xff => plain(1),
        0xa0..=0xbf => shared(1, usize::from(marker & 0x1f)),
        0xc1 => Err(FrameError::Reserved),
        0xc4 | 0xd9 => shared(2, big(1)?),
        0xc5 | 0xda => shared(3, big(2)?),
        0xc6 | 0xdb => shared(5, big(4)?),
        0xc7 => plain(3 + big(1)?),
        0xc8 => plain(4 + big(2)?),
        0xc9 => plain(6usize.saturating_add(big(4)?)),
        0xcc | 0xd0 => plain(2),
        0xcd | 0xd1 | 0xd4 => plain(3),
        0xd5 => plain(4),
        0xca | 0xce | 0xd2 => plain(5),
        0xd6 => plain(6),
        0xcb | 0xcf | 0xd3 => plain(9),
        0xd7 => plain(10),
        0xd8 => plain(18),
        0xdc | 0xde => plain(3),
        0xdd | 0xdf => plain(5),
    };
    let token = token?;
    if token.length > bytes.len() {
        return Err(FrameError::Truncated);
    }
    Ok(token)
}

fn enters_dictionary(token: &Token) -> bool {
    token
        .shared_header
        .is_some_and(|header| SHARED_LENGTHS.contains(&(token.length - header)))
}

/// A static entry as the MessagePack string token it stands for. Every entry is
/// short enough for the `str8` form at most.
fn static_token(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 2);
    if text.len() < 32 {
        out.push(0xa0 | text.len() as u8);
    } else {
        out.extend_from_slice(&[0xd9, text.len() as u8]);
    }
    out.extend_from_slice(text.as_bytes());
    out
}

fn static_tokens() -> &'static [Vec<u8>] {
    static TOKENS: std::sync::OnceLock<Vec<Vec<u8>>> = std::sync::OnceLock::new();
    TOKENS.get_or_init(|| STATIC_STRINGS.iter().map(|s| static_token(s)).collect())
}

fn static_indices() -> &'static HashMap<&'static [u8], usize> {
    static INDICES: std::sync::OnceLock<HashMap<&'static [u8], usize>> = std::sync::OnceLock::new();
    INDICES.get_or_init(|| {
        static_tokens()
            .iter()
            .enumerate()
            .map(|(index, token)| (token.as_slice(), index))
            .collect()
    })
}

fn push_reference(out: &mut Vec<u8>, mut index: u64) {
    out.push(REFERENCE);
    loop {
        let byte = (index & 0x7f) as u8;
        index >>= 7;
        if index == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn read_reference(bytes: &[u8]) -> Result<(u64, usize), FrameError> {
    let mut index = 0u64;
    for (position, byte) in bytes.iter().enumerate().take(4) {
        index |= u64::from(byte & 0x7f) << (7 * position);
        if byte & 0x80 == 0 {
            return Ok((index, position + 1));
        }
    }
    Err(FrameError::Truncated)
}

/// Frames a MessagePack body.
pub fn pack(body: &[u8]) -> Result<Vec<u8>, FrameError> {
    if body.len() > MAX_DECODED_BODY_BYTES {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(HEADER_BYTES + body.len());
    out.extend_from_slice(&[FORMAT_VERSION, 0]);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let fixed = static_indices();
    let mut seen: HashMap<&[u8], usize> = HashMap::new();
    let mut rest = body;
    while !rest.is_empty() {
        let next = token(rest)?;
        let (whole, tail) = rest.split_at(next.length);
        rest = tail;
        if !enters_dictionary(&next) {
            out.extend_from_slice(whole);
        } else if let Some(index) = fixed.get(whole).or_else(|| seen.get(whole)) {
            push_reference(&mut out, *index as u64);
        } else {
            out.extend_from_slice(whole);
            let index = STATIC_STRINGS.len() + seen.len();
            if index < MAX_DICTIONARY_ENTRIES {
                seen.insert(whole, index);
            }
        }
    }
    if let Some(compressed) = compression::compress(&out[HEADER_BYTES..]) {
        out.truncate(HEADER_BYTES);
        out[1] = FLAG_ZSTD;
        out.extend_from_slice(&compressed);
    }
    Ok(out)
}

/// The decoded body length a frame declares, which is what a transport's frame
/// limit applies to. `None` when the bytes carry no readable header.
pub fn declared_body_len(frame: &[u8]) -> Option<usize> {
    if frame.first() != Some(&FORMAT_VERSION) {
        return None;
    }
    let field: [u8; 4] = frame.get(2..HEADER_BYTES)?.try_into().ok()?;
    Some(u32::from_be_bytes(field) as usize)
}

/// Restores the MessagePack body of a frame. The output never exceeds the
/// declared length, so a transport that checks the declaration bounds the
/// allocation.
pub fn unpack(frame: &[u8]) -> Result<Vec<u8>, FrameError> {
    let header = frame.get(..HEADER_BYTES).ok_or(FrameError::Truncated)?;
    if header[0] != FORMAT_VERSION {
        return Err(FrameError::Version(header[0]));
    }
    let flags = header[1];
    if flags & !FLAG_ZSTD != 0 {
        return Err(FrameError::Flags(flags));
    }
    let declared = declared_body_len(frame).ok_or(FrameError::Truncated)?;
    if declared > MAX_DECODED_BODY_BYTES {
        return Err(FrameError::TooLarge(declared));
    }
    let mut out = Vec::with_capacity(declared.min(1024 * 1024));
    let fixed = static_tokens();
    let mut seen: Vec<&[u8]> = Vec::new();
    let decompressed;
    // References only shorten a body, so the declared length also bounds the
    // decompression.
    let mut rest = if flags & FLAG_ZSTD == 0 {
        &frame[HEADER_BYTES..]
    } else {
        decompressed = compression::decompress(&frame[HEADER_BYTES..], declared)?;
        &decompressed[..]
    };
    while let Some(&marker) = rest.first() {
        let value: &[u8] = if marker == REFERENCE {
            let (index, width) = read_reference(&rest[1..])?;
            rest = &rest[1 + width..];
            let position = usize::try_from(index).map_err(|_| FrameError::Reference(index))?;
            match fixed.get(position) {
                Some(entry) => entry,
                None => seen
                    .get(position - fixed.len())
                    .ok_or(FrameError::Reference(index))?,
            }
        } else {
            let next = token(rest)?;
            let (whole, tail) = rest.split_at(next.length);
            rest = tail;
            if enters_dictionary(&next)
                && !static_indices().contains_key(whole)
                && fixed.len() + seen.len() < MAX_DICTIONARY_ENTRIES
            {
                seen.push(whole);
            }
            whole
        };
        if out.len() + value.len() > declared {
            return Err(FrameError::Length);
        }
        out.extend_from_slice(value);
    }
    if out.len() != declared {
        return Err(FrameError::Length);
    }
    Ok(out)
}

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("MessagePack encode error: {0}")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("MessagePack decode error: {0}")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("the frame body is not a known Loom message")]
    Unrecognized,
    #[error("wire frame error: {0}")]
    Frame(#[from] FrameError),
}

/// Encodes one value as a frame.
///
/// The body is MessagePack with named maps: named rather than positional so a
/// field added later decodes through `#[serde(default)]` instead of shifting
/// every following field.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, CodecError> {
    Ok(pack(&rmp_serde::to_vec_named(value)?)?)
}

/// Decodes one frame.
pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, CodecError> {
    Ok(rmp_serde::from_slice(&unpack(frame)?)?)
}

#[cfg(test)]
mod tests;
