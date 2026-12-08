use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::*;

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Unit;

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Wrapper(u32);

#[derive(Debug, Deserialize, PartialEq, Serialize)]
enum External {
    Unit,
    Newtype(String),
    Tuple(u8, i8),
    Struct { a: Option<u16>, b: Vec<bool> },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum Adjacent {
    Plain,
    Carrying { id: uuid::Uuid, name: String },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind")]
enum Internal {
    First { id: uuid::Uuid },
    Second { value: f64 },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
enum Untagged {
    Id { id: uuid::Uuid },
    Text { text: String },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Everything {
    unit: Unit,
    unit_value: (),
    wrapper: Wrapper,
    external: Vec<External>,
    adjacent: Vec<Adjacent>,
    internal: Vec<Internal>,
    untagged: Vec<Untagged>,
    numbers: (u8, u16, u32, u64, i8, i16, i32, i64, f32, f64),
    #[serde(with = "serde_bytes")]
    bytes: Vec<u8>,
    long_text: String,
    long_list: Vec<u16>,
    map: BTreeMap<String, Option<char>>,
    absent: Option<String>,
    defaulted: Option<u8>,
}

fn same_as_rmp<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
    let body = rmp_serde::to_vec_named(value).unwrap();
    assert_eq!(&from_slice::<T>(&body).unwrap(), value);
    assert_eq!(
        from_slice::<T>(&body).unwrap(),
        rmp_serde::from_slice::<T>(&body).unwrap()
    );
}

#[test]
fn every_shape_the_encoder_writes_decodes_as_rmp_serde_decodes_it() {
    let id = uuid::Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    same_as_rmp(&Everything {
        unit: Unit,
        unit_value: (),
        wrapper: Wrapper(7),
        external: vec![
            External::Unit,
            External::Newtype("n".to_owned()),
            External::Tuple(255, -128),
            External::Struct {
                a: Some(65_535),
                b: vec![true, false],
            },
        ],
        adjacent: vec![
            Adjacent::Plain,
            Adjacent::Carrying {
                id,
                name: "x".to_owned(),
            },
        ],
        internal: vec![Internal::First { id }, Internal::Second { value: -0.5 }],
        untagged: vec![
            Untagged::Id { id },
            Untagged::Text {
                text: "t".to_owned(),
            },
        ],
        numbers: (
            u8::MAX,
            u16::MAX,
            u32::MAX,
            u64::MAX,
            -33,
            i16::MIN,
            i32::MIN,
            i64::MIN,
            1.5,
            -2.25,
        ),
        bytes: (0..=255).collect(),
        long_text: "é".repeat(40_000),
        long_list: (0..70_000u32).map(|n| n as u16).collect(),
        map: (0..20)
            .map(|n| (format!("k{n}"), char::from_u32(0x61 + n)))
            .collect(),
        absent: None,
        defaulted: Some(0),
    });
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Newer {
    kept: u8,
    added: Vec<BTreeMap<String, Vec<u8>>>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Older {
    kept: u8,
}

#[test]
fn unknown_fields_are_skipped() {
    let body = rmp_serde::to_vec_named(&Newer {
        kept: 3,
        added: vec![BTreeMap::from([("a".to_owned(), vec![1, 2])])],
    })
    .unwrap();
    assert_eq!(from_slice::<Older>(&body).unwrap(), Older { kept: 3 });
}

#[test]
fn malformed_bodies_are_refused() {
    let body = rmp_serde::to_vec_named(&"text").unwrap();
    assert!(from_slice::<String>(&body[..body.len() - 1]).is_err());
    let mut trailing = body.clone();
    trailing.push(0xc0);
    assert!(from_slice::<String>(&trailing).is_err());
    assert!(from_slice::<String>(&[]).is_err());
    assert!(
        from_slice::<String>(&[0xa2, 0xff, 0xfe]).is_err(),
        "invalid UTF-8"
    );
    assert!(from_slice::<u8>(&[0xc1]).is_err(), "reserved marker");
    assert!(from_slice::<u8>(&[0xd4, 0, 0]).is_err(), "extension type");
    assert!(from_slice::<()>(&[0x91, 0xc0]).is_err());
    assert!(from_slice::<External>(&[0x82, 0xa1, b'a', 0xc0, 0xa1, b'b', 0xc0]).is_err());
    assert!(from_slice::<External>(&[0x07]).is_err());
    // A long container declaration does not reserve memory it cannot fill.
    assert!(from_slice::<Vec<u8>>(&[0xdd, 0xff, 0xff, 0xff, 0xff]).is_err());
    assert!(from_slice::<de::IgnoredAny>(&[0xdf, 0xff, 0xff, 0xff, 0xff]).is_err());
}

#[test]
fn nesting_is_bounded() {
    let deep = |levels: usize| {
        let mut body = vec![0x91; levels];
        body.push(0xc0);
        body
    };
    type Nested = Vec<Vec<Vec<()>>>;
    assert!(from_slice::<Nested>(&deep(3)).is_ok());
    assert!(from_slice::<de::IgnoredAny>(&deep(MAX_DEPTH + 10)).is_ok());
    assert!(from_slice::<serde_json::Value>(&deep(MAX_DEPTH)).is_ok());
    assert!(from_slice::<serde_json::Value>(&deep(MAX_DEPTH + 1)).is_err());
}
