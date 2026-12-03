use super::*;

fn round_trip<T>(value: &T) -> Vec<u8>
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let body = rmp_serde::to_vec_named(value).unwrap();
    let frame = pack(&body).unwrap();
    assert_eq!(declared_body_len(&frame), Some(body.len()));
    assert_eq!(unpack(&frame).unwrap(), body);
    assert_eq!(
        &rmp_serde::from_slice::<T>(&unpack(&frame).unwrap()).unwrap(),
        value
    );
    frame
}

#[test]
fn every_token_width_round_trips() {
    let text = |length: usize| "x".repeat(length);
    let value = serde_json::json!({
        "small": [0, 127, -1, -32, -33, 200, 60_000, 4_000_000_000u64, u64::MAX],
        "negative": [-200, -40_000, -3_000_000_000i64],
        "float": 1.5,
        "flags": [true, false, null],
        "strings": [text(0), text(1), text(31), text(32), text(64), text(65), text(300), text(70_000)],
        "long": (0..40).collect::<Vec<u32>>(),
        "huge": (0..70_000).map(|_| 0).collect::<Vec<u32>>(),
        "wide": (0..20).map(|i| (format!("k{i}"), i)).collect::<std::collections::BTreeMap<_, _>>(),
    });
    round_trip(&value);
}

#[test]
fn binary_values_of_every_width_round_trip() {
    for length in [1usize, 16, 64, 300, 70_000] {
        let mut body = vec![0xc6];
        body.extend_from_slice(&(length as u32).to_be_bytes());
        body.extend(std::iter::repeat_n(7, length));
        assert_eq!(unpack(&pack(&body).unwrap()).unwrap(), body);
    }
}

#[test]
fn extension_values_are_copied() {
    let mut body = vec![0x99];
    body.extend_from_slice(&[0xd4, 1, 0, 0xd5, 1, 0, 0, 0xd6, 1, 0, 0, 0, 0]);
    body.extend_from_slice(&[0xd7, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    body.push(0xd8);
    body.extend_from_slice(&[0; 17]);
    body.extend_from_slice(&[0xc7, 1, 9, 0, 0xc8, 0, 1, 9, 0, 0xc9, 0, 0, 0, 1, 9, 0]);
    body.push(0xc0);
    assert_eq!(unpack(&pack(&body).unwrap()).unwrap(), body);
}

#[test]
fn repeats_and_published_strings_become_references() {
    let rows: Vec<serde_json::Value> = (0..50)
        .map(|_| serde_json::json!({"session_id": "an unpublished value", "type": "agent"}))
        .collect();
    let frame = round_trip(&rows);
    assert!(frame.len() < 50 * 12, "{}", frame.len());
}

#[test]
fn a_full_dictionary_keeps_writing_literals() {
    let mut rows: Vec<String> = (0..MAX_DICTIONARY_ENTRIES + 10)
        .map(|index| format!("value-{index}"))
        .collect();
    rows.extend(rows.clone());
    round_trip(&rows);
}

#[test]
fn published_entries_are_unique_and_shareable() {
    assert_eq!(static_indices().len(), STATIC_STRINGS.len());
    assert!(
        STATIC_STRINGS
            .iter()
            .all(|s| SHARED_LENGTHS.contains(&s.len()))
    );
}

#[test]
fn malformed_frames_are_refused() {
    let frame = pack(&rmp_serde::to_vec_named("type").unwrap()).unwrap();
    assert_eq!(unpack(&frame[..3]), Err(FrameError::Truncated));
    let changed = |index: usize, byte: u8| {
        let mut copy = frame.clone();
        copy[index] = byte;
        unpack(&copy)
    };
    assert_eq!(changed(0, 9), Err(FrameError::Version(9)));
    assert_eq!(changed(1, 0x80), Err(FrameError::Flags(0x80)));
    assert_eq!(changed(1, FLAG_ZSTD), Err(FrameError::Compression));
    assert_eq!(changed(2, 0xff), Err(FrameError::TooLarge(0xff00_0005)));
    assert_eq!(changed(5, 4), Err(FrameError::Length));
    assert_eq!(changed(5, 6), Err(FrameError::Length));
    assert_eq!(declared_body_len(b"{}"), None);
    let header = |body: &[u8]| {
        let mut copy = vec![FORMAT_VERSION, 0, 0, 0, 0, 9];
        copy.extend_from_slice(body);
        unpack(&copy)
    };
    assert_eq!(
        header(&[0xc1, 0xff, 0x1f]),
        Err(FrameError::Reference(4095))
    );
    assert_eq!(header(&[0xc1, 0x80]), Err(FrameError::Truncated));
    assert_eq!(header(&[0xa5, b'a']), Err(FrameError::Truncated));
    assert_eq!(pack(&[0xc1]), Err(FrameError::Reserved));
    assert_eq!(pack(&[0xcd]), Err(FrameError::Truncated));
}

#[test]
fn large_compressible_bodies_are_compressed_within_their_declared_length() {
    let value: Vec<String> = (0..400)
        .map(|index| format!("a line of prose that repeats itself, number {index:>60}"))
        .collect();
    let frame = round_trip(&value);
    assert_eq!(frame[1], FLAG_ZSTD);
    assert!(frame.len() < declared_body_len(&frame).unwrap() / 4);
    // A declaration smaller than what the body expands to is refused.
    let mut lying = frame.clone();
    lying[2..HEADER_BYTES].copy_from_slice(&16u32.to_be_bytes());
    assert_eq!(unpack(&lying), Err(FrameError::Compression));
}

#[test]
fn small_and_incompressible_bodies_are_sent_as_they_are() {
    assert_eq!(round_trip(&"x".repeat(100))[1], 0);
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let noise: Vec<u64> = (0..4_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        })
        .collect();
    assert_eq!(round_trip(&noise)[1], 0);
}
