//! The three-band split of ADR-0020: 4th-order Linkwitz-Riley crossovers at 150 Hz and 2 kHz.

use std::f64::consts::{FRAC_1_SQRT_2, TAU};

const LOW_MID: f64 = 150.0;
const MID_HIGH: f64 = 2_000.0;

/// A 2nd-order Butterworth section in transposed direct form II.
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn new(kind: Kind, cutoff: f64, rate: f64) -> Self {
        // Cutoffs at or past Nyquist would wrap; a rate that low has no band above them anyway.
        let w0 = TAU * cutoff.min(0.45 * rate) / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin * FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        let b = match kind {
            Kind::LowPass => [(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0],
            Kind::HighPass => [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
        };
        Self {
            b: b.map(|c| c / a0),
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    LowPass,
    HighPass,
}

/// Two cascaded Butterworth sections: a Linkwitz-Riley filter, -6 dB at the cutoff.
#[derive(Clone, Copy, Debug)]
struct LinkwitzRiley([Biquad; 2]);

impl LinkwitzRiley {
    fn new(kind: Kind, cutoff: f64, rate: f64) -> Self {
        let section = Biquad::new(kind, cutoff, rate);
        Self([section; 2])
    }

    fn step(&mut self, x: f64) -> f64 {
        let y = self.0[0].step(x);
        self.0[1].step(y)
    }
}

/// Splits a mono stream into `[low, mid, high]`, keeping filter state across calls.
#[derive(Clone, Debug)]
pub(crate) struct Bands {
    low: LinkwitzRiley,
    mid_high_pass: LinkwitzRiley,
    mid_low_pass: LinkwitzRiley,
    high: LinkwitzRiley,
}

impl Bands {
    pub(crate) fn new(rate: u32) -> Self {
        let rate = f64::from(rate.max(1));
        Self {
            low: LinkwitzRiley::new(Kind::LowPass, LOW_MID, rate),
            mid_high_pass: LinkwitzRiley::new(Kind::HighPass, LOW_MID, rate),
            mid_low_pass: LinkwitzRiley::new(Kind::LowPass, MID_HIGH, rate),
            high: LinkwitzRiley::new(Kind::HighPass, MID_HIGH, rate),
        }
    }

    pub(crate) fn split(&mut self, sample: f32) -> [f64; 3] {
        let x = f64::from(sample);
        let mid = self.mid_low_pass.step(self.mid_high_pass.step(x));
        [self.low.step(x), mid, self.high.step(x)]
    }
}
