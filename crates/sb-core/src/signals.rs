//! Deterministic test signals and an [`Analyzer`] driver (feature `test-signals`).
//!
//! Generators return a [`Signal`]: interleaved `f32` samples with their rate and channel count.
//! [`drive`] feeds a signal to an analyzer in fixed-size blocks, exactly as the engine would.

use std::f64::consts::TAU;

use crate::analysis::{Analyzer, AudioProps, Codec, FacetValue};

/// Interleaved samples, `samples.len() == frames * channels`.
#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl Signal {
    pub fn frames(&self) -> u64 {
        (self.samples.len() / usize::from(self.channels)) as u64
    }

    /// Source properties as a decoder would report them for this signal (WAV, 32-bit float).
    pub fn props(&self) -> AudioProps {
        AudioProps {
            sample_rate: self.sample_rate,
            channels: self.channels,
            bit_depth: Some(32),
            frames: Some(self.frames()),
            codec: Codec::Wav,
        }
    }

    /// Downmix to one channel (mean of all channels), as `Channels::Mono` specifies.
    pub fn to_mono(&self) -> Signal {
        let ch = usize::from(self.channels);
        Signal {
            samples: self
                .samples
                .chunks_exact(ch)
                .map(|frame| frame.iter().sum::<f32>() / ch as f32)
                .collect(),
            sample_rate: self.sample_rate,
            channels: 1,
        }
    }

    fn from_mono(mono: impl Iterator<Item = f32>, sample_rate: u32, channels: u16) -> Signal {
        let samples = mono
            .flat_map(|s| std::iter::repeat_n(s, usize::from(channels)))
            .collect();
        Signal {
            samples,
            sample_rate,
            channels,
        }
    }
}

/// A sine of `freq` Hz and peak `amplitude`, starting at phase 0, identical on every channel.
pub fn sine(freq: f64, amplitude: f32, sample_rate: u32, channels: u16, frames: u64) -> Signal {
    let step = TAU * freq / f64::from(sample_rate);
    Signal::from_mono(
        (0..frames).map(|n| amplitude * (step * n as f64).sin() as f32),
        sample_rate,
        channels,
    )
}

pub fn silence(sample_rate: u32, channels: u16, frames: u64) -> Signal {
    Signal::from_mono((0..frames).map(|_| 0.0), sample_rate, channels)
}

/// Uniform white noise in `[-amplitude, amplitude)` from a seeded LCG: the same seed always
/// yields the same samples, and every channel gets an independent value.
pub fn noise(seed: u64, amplitude: f32, sample_rate: u32, channels: u16, frames: u64) -> Signal {
    let mut lcg = Lcg(seed);
    let len = frames as usize * usize::from(channels);
    Signal {
        samples: (0..len).map(|_| amplitude * lcg.next_unit()).collect(),
        sample_rate,
        channels,
    }
}

/// Silence with a single full-scale (`1.0`) sample at frame `at` on every channel.
pub fn impulse(at: u64, sample_rate: u32, channels: u16, frames: u64) -> Signal {
    Signal::from_mono(
        (0..frames).map(|n| if n == at { 1.0 } else { 0.0 }),
        sample_rate,
        channels,
    )
}

struct Lcg(u64);

impl Lcg {
    /// A value in `[-1, 1)` from the top 24 bits, so it is exact in `f32`.
    fn next_unit(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = (self.0 >> 40) as u32;
        bits as f32 / (1u32 << 23) as f32 - 1.0
    }
}

/// Runs `analyzer` over `signal` like the engine does: `begin(props)`, then `process` with
/// blocks of `block_frames` frames (the last one may be shorter), then `finish`.
///
/// `signal` must already have the analyzer's input shape; `props` describe the source and may
/// deliberately disagree with the signal (for example a wrong `frames` hint).
pub fn drive(
    analyzer: &mut dyn Analyzer,
    props: &AudioProps,
    signal: &Signal,
    block_frames: usize,
) -> Result<FacetValue, String> {
    assert!(block_frames > 0, "block_frames must be positive");
    analyzer.begin(props);
    for block in signal
        .samples
        .chunks(block_frames * usize::from(signal.channels))
    {
        analyzer.process(block);
    }
    analyzer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators_produce_the_requested_shape() {
        assert_eq!(sine(440.0, 0.5, 48_000, 2, 100).samples.len(), 200);
        assert_eq!(silence(48_000, 1, 7).samples, vec![0.0; 7]);
        let imp = impulse(3, 8_000, 2, 5);
        assert_eq!(imp.samples, [0., 0., 0., 0., 0., 0., 1., 1., 0., 0.]);
        assert_eq!(imp.frames(), 5);
    }

    #[test]
    fn sine_peaks_at_its_amplitude() {
        let s = sine(100.0, 0.5, 8_000, 1, 8_000);
        let max = s.samples.iter().copied().fold(f32::MIN, f32::max);
        assert!((max - 0.5).abs() < 1e-3, "max {max}");
    }

    #[test]
    fn noise_is_deterministic_bounded_and_seed_dependent() {
        let a = noise(1, 0.5, 44_100, 2, 1000);
        assert_eq!(a, noise(1, 0.5, 44_100, 2, 1000));
        assert_ne!(a, noise(2, 0.5, 44_100, 2, 1000));
        assert!(a.samples.iter().all(|s| (-0.5..0.5).contains(s)));
        assert_ne!(a.samples[0], a.samples[1], "channels differ");
    }

    #[test]
    fn to_mono_averages_channels() {
        let s = Signal {
            samples: vec![1.0, 0.0, 0.5, 0.5],
            sample_rate: 1,
            channels: 2,
        };
        assert_eq!(s.to_mono().samples, [0.5, 0.5]);
    }

    struct Recorder {
        blocks: Vec<usize>,
        frames_hint: Option<u64>,
    }

    impl Analyzer for Recorder {
        fn kind(&self) -> crate::FacetKind {
            crate::FacetKind::Properties
        }
        fn version(&self) -> u32 {
            1
        }
        fn input(&self) -> crate::AudioSpec {
            crate::AudioSpec::NATIVE
        }
        fn begin(&mut self, props: &AudioProps) {
            self.frames_hint = props.frames;
        }
        fn process(&mut self, block: &[f32]) {
            self.blocks.push(block.len());
        }
        fn finish(&mut self) -> Result<FacetValue, String> {
            Err("recorder".into())
        }
    }

    #[test]
    fn drive_feeds_whole_frame_blocks_after_begin() {
        let signal = silence(8_000, 2, 10);
        let mut rec = Recorder {
            blocks: vec![],
            frames_hint: None,
        };
        let result = drive(&mut rec, &signal.props(), &signal, 4);
        assert_eq!(result, Err("recorder".into()), "finish result is returned");
        assert_eq!(rec.blocks, [8, 8, 4], "4-frame stereo blocks, short tail");
        assert_eq!(rec.frames_hint, Some(10));
    }
}
