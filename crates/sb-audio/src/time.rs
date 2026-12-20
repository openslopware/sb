//! Frames at the source rate <-> GStreamer nanoseconds.
//!
//! Frames become nanoseconds rounded up, and nanoseconds become frames rounded to nearest. The
//! round trip is exact at every rate up to 1 GHz: `ceil(f * 1e9 / r)` lies in
//! `[f * 1e9 / r, f * 1e9 / r + 1)` and converts back to within `r / 1e9 < 1` frame of `f`.
//! Timestamps that GStreamer elements compute themselves (they round down) also land within a
//! nanosecond of the exact value and round to the same frame.

const NS: u128 = 1_000_000_000;

pub(crate) fn frames_to_ns(frames: u64, rate: u32) -> u64 {
    let ns = (u128::from(frames) * NS).div_ceil(u128::from(rate));
    u64::try_from(ns).unwrap_or(u64::MAX)
}

pub(crate) fn ns_to_frames(ns: u64, rate: u32) -> u64 {
    let frames = (u128::from(ns) * u128::from(rate) + NS / 2) / NS;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_is_exact_at_common_rates() {
        for rate in [
            8_000, 11_025, 22_050, 44_100, 48_000, 88_200, 96_000, 192_000,
        ] {
            for frame in (0..200_000u64).chain([u64::from(rate) * 3_600 * 24 - 1]) {
                assert_eq!(
                    ns_to_frames(frames_to_ns(frame, rate), rate),
                    frame,
                    "frame {frame} at {rate} Hz"
                );
            }
        }
    }

    #[test]
    fn element_computed_timestamps_round_to_the_same_frame() {
        let rate = 44_100;
        for frame in 0..100_000u64 {
            let floor = u64::try_from(u128::from(frame) * NS / u128::from(rate)).unwrap();
            assert_eq!(ns_to_frames(floor, rate), frame, "frame {frame}");
        }
    }
}
