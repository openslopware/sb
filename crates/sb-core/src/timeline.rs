//! The canonical timeline (ADR-0008): positions are sample frames at the source file's native rate.
//!
//! Frame 0 is the first decoded sample after the decoder has removed encoder delay (priming).
//! Every [`Player`](crate::Player) and [`Decoder`](crate::Decoder) numbers frames identically for
//! the same file; the `conformance` feature holds the fixtures and checks that prove it. A frame is
//! never a device frame or a resampled frame. `Duration` is for display only and never flows back
//! into a position.

use serde::{Deserialize, Serialize};

/// A sample frame at the source rate: one sample per channel.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Frame(pub u64);

/// A non-empty, half-open frame range `[start, end)`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawRegion")]
pub struct Region {
    start: Frame,
    end: Frame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("region end {end} must be greater than start {start}")]
pub struct InvalidRegion {
    pub start: u64,
    pub end: u64,
}

impl Region {
    /// Rejects `end <= start`: a region always covers at least one frame.
    pub fn new(start: Frame, end: Frame) -> Result<Self, InvalidRegion> {
        if end > start {
            Ok(Self { start, end })
        } else {
            Err(InvalidRegion {
                start: start.0,
                end: end.0,
            })
        }
    }

    /// The whole file `[0, frames)`; `None` for an empty file.
    pub fn whole(frames: u64) -> Option<Self> {
        Self::new(Frame(0), Frame(frames)).ok()
    }

    pub fn start(self) -> Frame {
        self.start
    }

    /// Exclusive.
    pub fn end(self) -> Frame {
        self.end
    }

    /// Number of frames; always at least 1.
    pub fn frames(self) -> u64 {
        self.end.0 - self.start.0
    }

    pub fn contains(self, frame: Frame) -> bool {
        self.start <= frame && frame < self.end
    }
}

#[derive(Deserialize)]
struct RawRegion {
    start: Frame,
    end: Frame,
}

impl TryFrom<RawRegion> for Region {
    type Error = InvalidRegion;

    fn try_from(raw: RawRegion) -> Result<Self, Self::Error> {
        Region::new(raw.start, raw.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_rejects_empty_and_inverted_ranges() {
        assert!(Region::new(Frame(5), Frame(5)).is_err(), "empty");
        assert!(Region::new(Frame(6), Frame(5)).is_err(), "inverted");
        let r = Region::new(Frame(5), Frame(8)).expect("valid");
        assert_eq!(r.frames(), 3);
        assert!(r.contains(Frame(5)) && r.contains(Frame(7)));
        assert!(!r.contains(Frame(8)), "end is exclusive");
        assert_eq!(
            Region::whole(0),
            None,
            "empty file has no whole-file region"
        );
    }

    #[test]
    fn region_deserialization_validates() {
        let ok: Region = serde_json::from_str(r#"{"start":1,"end":4}"#).expect("valid region");
        assert_eq!(ok, Region::new(Frame(1), Frame(4)).unwrap());
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"start":1,"end":4}"#
        );
        assert!(serde_json::from_str::<Region>(r#"{"start":4,"end":1}"#).is_err());
    }
}
