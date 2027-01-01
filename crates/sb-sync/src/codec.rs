//! The heartbeat message codec (ADR-0053): one fixed-layout binary message per heartbeat,
//! little-endian, so peers on any architecture read the same bytes.
//!
//! Layout (128 bytes): magic `SBS1` (4), version (1), transport (1), flags (1), name
//! length (1), peer id (16), follow target id (16, zero when absent), phase sample time
//! in CLOCK_MONOTONIC microseconds (8), beat phase f32 (4), effective BPM f32 (4, NaN
//! when the peer has no tempo reading), output latency micros (8), name (32, zero-padded,
//! truncated on a char boundary), reserved zeros (32).

/// The message magic; receivers ignore anything else.
pub const MAGIC: &[u8; 4] = b"SBS1";
/// The protocol version; receivers ignore other versions.
pub const VERSION: u8 = 1;
/// The fixed message length in bytes.
pub const MESSAGE_LEN: usize = 128;
/// The longest display name on the wire, in bytes.
pub const MAX_NAME: usize = 32;

const FLAG_FOLLOWS: u8 = 1;

/// The transport state on the wire (ADR-0053).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WireTransport {
    Empty = 0,
    Paused = 1,
    Playing = 2,
    Ended = 3,
}

impl WireTransport {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Empty),
            1 => Some(Self::Paused),
            2 => Some(Self::Playing),
            3 => Some(Self::Ended),
            _ => None,
        }
    }
}

/// One decoded heartbeat message.
#[derive(Clone, Debug, PartialEq)]
pub struct Heartbeat {
    pub id: [u8; 16],
    pub name: String,
    /// The peer this peer follows; `None` when the flags bit is clear.
    pub follows: Option<[u8; 16]>,
    /// CLOCK_MONOTONIC microseconds when the phase was sampled — not the send time: the
    /// adapter re-broadcasts the last published state, so the timestamp must stay the
    /// sample time or the receiver extrapolates from the wrong anchor (ADR-0053).
    pub sample_time_micros: u64,
    /// Beat phase, `0.0..1.0`.
    pub phase: f32,
    /// Effective BPM; NaN when the peer has no tempo reading.
    pub bpm: f32,
    pub output_latency_micros: u64,
    pub transport: WireTransport,
}

/// Encodes one heartbeat into the fixed-layout message.
pub fn encode(hb: &Heartbeat) -> [u8; MESSAGE_LEN] {
    let mut out = [0u8; MESSAGE_LEN];
    out[0..4].copy_from_slice(MAGIC);
    out[4] = VERSION;
    out[5] = hb.transport as u8;
    out[6] = if hb.follows.is_some() {
        FLAG_FOLLOWS
    } else {
        0
    };
    let name = hb.name.as_bytes();
    let name_len = name.len().min(MAX_NAME);
    // Truncate on a char boundary so the name stays valid UTF-8.
    let mut boundary = name_len;
    while !hb.name.is_char_boundary(boundary) {
        boundary -= 1;
    }
    out[7] = boundary as u8;
    out[8..24].copy_from_slice(&hb.id);
    if let Some(follows) = hb.follows {
        out[24..40].copy_from_slice(&follows);
    }
    out[40..48].copy_from_slice(&hb.sample_time_micros.to_le_bytes());
    out[48..52].copy_from_slice(&hb.phase.to_le_bytes());
    out[52..56].copy_from_slice(&hb.bpm.to_le_bytes());
    out[56..64].copy_from_slice(&hb.output_latency_micros.to_le_bytes());
    out[64..64 + boundary].copy_from_slice(&name[..boundary]);
    out
}

/// Decodes one message; `None` when the bytes are not a valid heartbeat of this version
/// (wrong length, magic, version or transport byte).
pub fn decode(bytes: &[u8]) -> Option<Heartbeat> {
    if bytes.len() != MESSAGE_LEN || &bytes[0..4] != MAGIC || bytes[4] != VERSION {
        return None;
    }
    let transport = WireTransport::from_byte(bytes[5])?;
    let name_len = bytes[7] as usize;
    if name_len > MAX_NAME {
        return None;
    }
    let mut id = [0u8; 16];
    id.copy_from_slice(&bytes[8..24]);
    let follows = (bytes[6] & FLAG_FOLLOWS != 0).then(|| {
        let mut f = [0u8; 16];
        f.copy_from_slice(&bytes[24..40]);
        f
    });
    Some(Heartbeat {
        id,
        name: String::from_utf8_lossy(&bytes[64..64 + name_len]).into_owned(),
        follows,
        sample_time_micros: u64::from_le_bytes(bytes[40..48].try_into().ok()?),
        phase: f32::from_le_bytes(bytes[48..52].try_into().ok()?),
        bpm: f32::from_le_bytes(bytes[52..56].try_into().ok()?),
        output_latency_micros: u64::from_le_bytes(bytes[56..64].try_into().ok()?),
        transport,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Heartbeat {
        Heartbeat {
            id: [7u8; 16],
            name: "studio-max".to_owned(),
            follows: Some([9u8; 16]),
            sample_time_micros: 1_234_567_890,
            phase: 0.25,
            bpm: 128.0,
            output_latency_micros: 20_000,
            transport: WireTransport::Playing,
        }
    }

    #[test]
    fn round_trip_preserves_every_field() {
        let hb = sample();
        let bytes = encode(&hb);
        assert_eq!(bytes.len(), MESSAGE_LEN);
        assert_eq!(decode(&bytes), Some(hb));
    }

    #[test]
    fn absent_follows_and_bpm_round_trip() {
        let mut hb = sample();
        hb.follows = None;
        hb.bpm = f32::NAN;
        hb.transport = WireTransport::Paused;
        let decoded = decode(&encode(&hb)).unwrap();
        assert_eq!(decoded.follows, None);
        assert!(decoded.bpm.is_nan());
        assert_eq!(decoded.transport, WireTransport::Paused);
    }

    #[test]
    fn long_names_truncate_on_a_char_boundary() {
        let mut hb = sample();
        hb.name = "ä".repeat(40); // 80 bytes, 2 per char
        let decoded = decode(&encode(&hb)).unwrap();
        assert!(decoded.name.len() <= MAX_NAME);
        assert!(decoded.name.chars().count() <= MAX_NAME / 2);
        assert!(hb.name.starts_with(&decoded.name));
    }

    #[test]
    fn malformed_messages_are_rejected() {
        let bytes = encode(&sample());
        assert_eq!(decode(&bytes[..60]), None, "wrong length");
        let mut bad_magic = bytes;
        bad_magic[0] = b'X';
        assert_eq!(decode(&bad_magic), None, "wrong magic");
        let mut bad_version = bytes;
        bad_version[4] = 99;
        assert_eq!(decode(&bad_version), None, "wrong version");
        let mut bad_transport = bytes;
        bad_transport[5] = 77;
        assert_eq!(decode(&bad_transport), None, "wrong transport byte");
        let mut bad_name = bytes;
        bad_name[7] = 200;
        assert_eq!(decode(&bad_name), None, "name longer than the field");
    }
}
