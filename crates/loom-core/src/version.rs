use serde::{Deserialize, Serialize};

/// The protocol version current Loom builds speak. It lives in the neutral
/// domain layer so persisted event records can stamp their version without
/// depending on the protocol contract crate.
///
/// Major 12 is the binary-wire break: frames are MessagePack and no build
/// decodes the JSON form, so every client and worker on a peer must share this
/// major.
pub const CURRENT_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(12, 1);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    pub const fn is_compatible_with(self, other: Self) -> bool {
        self.major == other.major
    }
}
