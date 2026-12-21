//! Waveform peaks [`Analyzer`]: streams mono PCM into buckets of min/max and the RMS of three
//! frequency bands (ADR-0020).
//!
//! Frame `k` of a `frames`-long file belongs to bucket `floor(k * len / frames)`, where
//! `len = min(buckets, frames)`; files shorter than `buckets` get one bucket per frame, so no
//! bucket is ever empty.

mod bands;

use bands::Bands;
use std::num::NonZeroUsize;
use std::sync::Arc;

use sb_core::{
    Analyzer, AnalyzerFactory, AudioProps, AudioSpec, Cost, Facet, FacetKind, FacetValue,
    PeakBucket, Peaks, ProviderInfo,
};

const VERSION: &str = "3";

/// Without a correct frame-count hint the pyramid keeps up to `CELLS_PER_BUCKET * buckets` cells,
/// which bounds the bucket-boundary error to under `2 / CELLS_PER_BUCKET` of a bucket width.
const CELLS_PER_BUCKET: usize = 32;

/// Creates [`PeaksAnalyzer`]s that produce `buckets` columns (fewer for shorter files).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PeaksAnalyzerFactory {
    pub buckets: NonZeroUsize,
}

impl AnalyzerFactory for PeaksAnalyzerFactory {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "peaks".into(),
            version: VERSION.into(),
            produces: vec![FacetKind::Peaks],
            cost: Cost::Cheap,
        }
    }

    fn create(&self) -> Box<dyn Analyzer> {
        Box::new(PeaksAnalyzer::new(self.buckets))
    }
}

/// Exact when `AudioProps::frames` matches the delivered frames, or when the file has at most
/// `CELLS_PER_BUCKET * buckets` frames; otherwise each bucket boundary may shift by less than
/// `2 / CELLS_PER_BUCKET` of a bucket.
pub struct PeaksAnalyzer {
    buckets: usize,
    frames: u64,
    hinted: Option<Hinted>,
    cells: Cells,
    bands: Bands,
}

impl PeaksAnalyzer {
    pub fn new(buckets: NonZeroUsize) -> Self {
        Self {
            buckets: buckets.get(),
            frames: 0,
            hinted: None,
            cells: Cells::new(buckets.get()),
            bands: Bands::new(44_100),
        }
    }
}

impl Analyzer for PeaksAnalyzer {
    fn kind(&self) -> FacetKind {
        FacetKind::Peaks
    }

    fn input(&self) -> AudioSpec {
        AudioSpec::MONO
    }

    fn begin(&mut self, props: &AudioProps) {
        self.frames = 0;
        self.hinted = props
            .frames
            .filter(|&hint| hint > 0)
            .map(|hint| Hinted::new(self.buckets, hint));
        self.cells = Cells::new(self.buckets);
        self.bands = Bands::new(props.sample_rate);
    }

    fn process(&mut self, block: &[f32]) {
        for &sample in block {
            let bands = self.bands.split(sample);
            if let Some(hinted) = &mut self.hinted {
                hinted.push(self.frames, sample, bands);
            }
            self.cells.push(self.frames, sample, bands);
            self.frames += 1;
        }
    }

    fn finish(&mut self) -> Result<Facet, String> {
        let frames = self.frames;
        let buckets = match self.hinted.take() {
            Some(hinted) if hinted.total == frames => hinted.buckets,
            _ => std::mem::replace(&mut self.cells, Cells::new(self.buckets))
                .into_buckets(self.buckets, frames),
        };
        Ok(FacetValue::Peaks(Arc::new(Peaks {
            buckets: buckets.into_iter().map(Extremes::into_bucket).collect(),
            frames,
        }))
        .into())
    }
}

#[derive(Copy, Clone, Debug)]
struct Extremes {
    min: f32,
    max: f32,
    /// Sums of squares of the `[low, mid, high]` band signals.
    squares: [f64; 3],
    count: u64,
}

impl Extremes {
    const EMPTY: Extremes = Extremes {
        min: f32::INFINITY,
        max: f32::NEG_INFINITY,
        squares: [0.0; 3],
        count: 0,
    };

    fn include(&mut self, sample: f32, bands: [f64; 3]) {
        self.min = self.min.min(sample);
        self.max = self.max.max(sample);
        for (sum, band) in self.squares.iter_mut().zip(bands) {
            *sum += band * band;
        }
        self.count += 1;
    }

    fn merge(&mut self, other: Extremes) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        for (sum, other) in self.squares.iter_mut().zip(other.squares) {
            *sum += other;
        }
        self.count += other.count;
    }

    fn into_bucket(self) -> PeakBucket {
        PeakBucket {
            min: self.min,
            max: self.max,
            low: self.rms(0),
            mid: self.rms(1),
            high: self.rms(2),
        }
    }

    fn rms(&self, band: usize) -> f32 {
        (self.squares[band] / self.count.max(1) as f64).sqrt() as f32
    }
}

fn bucket_count(buckets: usize, frames: u64) -> usize {
    buckets.min(usize::try_from(frames).unwrap_or(usize::MAX))
}

fn bucket_of(frame: u64, len: usize, frames: u64) -> usize {
    (u128::from(frame) * len as u128 / u128::from(frames)) as usize
}

/// First frame of bucket `i`: the smallest `k` with `floor(k * len / frames) >= i`.
fn bucket_start(i: usize, len: usize, frames: u64) -> u64 {
    (i as u128 * u128::from(frames)).div_ceil(len as u128) as u64
}

/// Final buckets laid out for a `total`-frame file, valid only if exactly `total` frames arrive.
struct Hinted {
    total: u64,
    buckets: Vec<Extremes>,
    index: usize,
    next_start: u64,
}

impl Hinted {
    fn new(buckets: usize, total: u64) -> Self {
        let len = bucket_count(buckets, total);
        Self {
            total,
            buckets: vec![Extremes::EMPTY; len],
            index: 0,
            next_start: bucket_start(1, len, total),
        }
    }

    fn push(&mut self, frame: u64, sample: f32, bands: [f64; 3]) {
        if frame >= self.total {
            return;
        }
        while frame >= self.next_start {
            self.index += 1;
            self.next_start = bucket_start(self.index + 1, self.buckets.len(), self.total);
        }
        self.buckets[self.index].include(sample, bands);
    }
}

/// Cell `j` covers frames `[j << shift, (j + 1) << shift)`; when full, adjacent pairs merge.
struct Cells {
    capacity: usize,
    shift: u32,
    cells: Vec<Extremes>,
}

impl Cells {
    fn new(buckets: usize) -> Self {
        Self {
            capacity: buckets.saturating_mul(CELLS_PER_BUCKET),
            shift: 0,
            cells: Vec::new(),
        }
    }

    fn push(&mut self, frame: u64, sample: f32, bands: [f64; 3]) {
        let mut j = (frame >> self.shift) as usize;
        if j == self.cells.len() {
            if j == self.capacity {
                self.halve();
                j /= 2;
            }
            self.cells.push(Extremes::EMPTY);
        }
        self.cells[j].include(sample, bands);
    }

    fn halve(&mut self) {
        self.cells = self
            .cells
            .chunks(2)
            .map(|pair| {
                let mut merged = pair[0];
                if let Some(&second) = pair.get(1) {
                    merged.merge(second);
                }
                merged
            })
            .collect();
        self.shift += 1;
    }

    /// Each cell goes to the bucket holding its first frame. Every bucket receives a cell: once
    /// cells are wider than one frame, buckets span more than `CELLS_PER_BUCKET / 2` cells.
    fn into_buckets(self, buckets: usize, frames: u64) -> Vec<Extremes> {
        let len = bucket_count(buckets, frames);
        let mut out = vec![Extremes::EMPTY; len];
        for (j, cell) in self.cells.into_iter().enumerate() {
            out[bucket_of((j as u64) << self.shift, len, frames)].merge(cell);
        }
        out
    }
}
