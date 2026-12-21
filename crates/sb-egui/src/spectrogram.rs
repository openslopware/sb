//! The spectrogram mode of the zoomable waveform (ADR-0021): a whole-file transform of the
//! player's decoded audio, computed on a thread, and the texture drawn from it each frame.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions, pos2, vec2};
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use sb_core::{Frame, Pcm};

use crate::wave_view::Visible;

/// Transform length in frames.
const WINDOW: usize = 2048;
/// Frames between columns; column `c` is centred on frames `[c * HOP, (c + 1) * HOP)`.
pub(crate) const HOP: u64 = 512;
const BINS: usize = WINDOW / 2 + 1;
/// Frequency bands, spaced logarithmically from [`LOWEST_HZ`] to the file's Nyquist frequency.
pub(crate) const BANDS: usize = 256;
const LOWEST_HZ: f64 = 20.0;
/// The level range drawn: a full-scale sine reads 0 dB, this far below it reads as silence.
const RANGE_DB: f32 = 90.0;

/// Band levels of a whole file, one byte per band from silence (0) to full scale (255).
#[derive(Debug)]
pub(crate) struct Spectrogram {
    columns: usize,
    /// Column-major: column `c` holds bands `[c * BANDS, (c + 1) * BANDS)`, lowest first.
    levels: Vec<u8>,
}

impl Spectrogram {
    pub(crate) fn columns(&self) -> usize {
        self.columns
    }

    pub(crate) fn column(&self, c: usize) -> &[u8] {
        &self.levels[c * BANDS..(c + 1) * BANDS]
    }
}

/// The FFT bins `[from, to)` each band takes its loudest from. A band narrower than a bin takes
/// the bin nearest to it, so the lowest bands repeat bins rather than read as silence.
fn band_bins(rate: u32) -> Vec<(usize, usize)> {
    let bin_hz = f64::from(rate) / WINDOW as f64;
    let top = (f64::from(rate) / 2.0).max(2.0 * LOWEST_HZ);
    let edge = |i: usize| LOWEST_HZ * (top / LOWEST_HZ).powf(i as f64 / BANDS as f64);
    (0..BANDS)
        .map(|i| {
            let from = ((edge(i) / bin_hz).round() as usize).min(BINS - 1);
            let to = if i + 1 == BANDS {
                BINS
            } else {
                ((edge(i + 1) / bin_hz).round() as usize).clamp(from + 1, BINS)
            };
            (from, to)
        })
        .collect()
}

/// The spectrogram of `pcm`, mixed to mono; `None` once `cancel` is set.
pub(crate) fn compute(pcm: &Pcm, cancel: &AtomicBool) -> Option<Spectrogram> {
    let ch = usize::from(pcm.channels());
    let scale = 1.0 / ch as f32;
    let columns = pcm.frames().div_ceil(HOP) as usize;
    let bands = band_bins(pcm.rate());
    let fft = FftPlanner::new().plan_fft_forward(WINDOW);
    let window: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    // A Hann-windowed full-scale sine peaks at WINDOW / 4 in its bin.
    let full_scale = (WINDOW as f32 / 4.0).powi(2);
    let mut spectrum = vec![Complex::new(0.0, 0.0); WINDOW];
    let mut scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    let mut levels = Vec::with_capacity(columns * BANDS);
    let mut emit = |mono: &[f32], levels: &mut Vec<u8>| {
        for ((s, &m), &w) in spectrum.iter_mut().zip(mono).zip(&window) {
            *s = Complex::new(m * w, 0.0);
        }
        fft.process_with_scratch(&mut spectrum, &mut scratch);
        for &(from, to) in &bands {
            let power = spectrum[from..to]
                .iter()
                .map(Complex::norm_sqr)
                .fold(0.0, f32::max);
            let db = 10.0 * (power / full_scale).max(1e-12).log10();
            levels.push(((db + RANGE_DB) / RANGE_DB * 255.0).clamp(0.0, 255.0) as u8);
        }
    };
    // Leading silence centres column 0 on frames [0, HOP).
    let mut mono = vec![0.0; WINDOW / 2 - HOP as usize / 2];
    let mut emitted = 0;
    for slice in pcm.slices(Frame(0), Frame(pcm.frames())) {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        for frame in slice.chunks_exact(ch) {
            mono.push(frame.iter().sum::<f32>() * scale);
            if mono.len() == WINDOW {
                emit(&mono, &mut levels);
                emitted += 1;
                mono.drain(..HOP as usize);
            }
        }
    }
    while emitted < columns {
        mono.resize(WINDOW, 0.0);
        emit(&mono, &mut levels);
        emitted += 1;
        mono.drain(..HOP as usize);
    }
    Some(Spectrogram { columns, levels })
}

/// A transform running on its own thread.
struct Job {
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Spectrogram>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The spectrogram of the current file: started once its audio is complete, replaced when the
/// file changes.
#[derive(Default)]
pub(crate) struct SpectroCache {
    path: PathBuf,
    job: Option<Job>,
    ready: Option<Arc<Spectrogram>>,
}

impl SpectroCache {
    /// The spectrogram of `path`, or `None` while it is computed; `ctx` repaints when it is done.
    pub(crate) fn update(
        &mut self,
        path: &Path,
        pcm: Option<&Pcm>,
        ctx: &egui::Context,
    ) -> Option<Arc<Spectrogram>> {
        if self.path != path {
            self.path = path.to_owned();
            self.job = None;
            self.ready = None;
        }
        if self.ready.is_none() {
            if let Some(job) = &self.job {
                let done = job.result.lock().ok().and_then(|mut slot| slot.take());
                if let Some(done) = done {
                    self.ready = Some(Arc::new(done));
                    self.job = None;
                }
            } else if let Some(pcm) = pcm.filter(|p| p.is_complete()) {
                self.job = Some(spawn(pcm.clone(), ctx.clone()));
            }
        }
        self.ready.clone()
    }
}

fn spawn(pcm: Pcm, ctx: egui::Context) -> Job {
    let cancel = Arc::new(AtomicBool::new(false));
    let result = Arc::new(Mutex::new(None));
    let (c, r) = (cancel.clone(), result.clone());
    std::thread::spawn(move || {
        if let Some(done) = compute(&pcm, &c) {
            if let Ok(mut slot) = r.lock() {
                *slot = Some(done);
            }
            ctx.request_repaint();
        }
    });
    Job { cancel, result }
}

/// What a texture was built from: rebuilt only when one of these changes.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    spectro: usize,
    first: i64,
    per_column: f64,
    count: usize,
}

/// The texture of the visible range, one texel per pixel column and band. Columns are anchored
/// to the file like the waveform's (see `detail::Picture`), so scrolling shifts the texture
/// instead of re-binning it.
#[derive(Default)]
pub(crate) struct SpectroPicture {
    texture: Option<TextureHandle>,
    key: Option<Key>,
    shift: f32,
    count: usize,
}

impl SpectroPicture {
    pub(crate) fn draw(
        &mut self,
        ctx: &egui::Context,
        spectro: &Arc<Spectrogram>,
        visible: Visible,
        width: usize,
    ) {
        if width == 0 {
            self.count = 0;
            return;
        }
        let per_column = visible.frames / width as f64;
        let first = (visible.start / per_column).floor();
        self.shift = (first - visible.start / per_column) as f32;
        self.count = ((visible.end() / per_column).ceil() - first).max(1.0) as usize;
        let key = Key {
            spectro: Arc::as_ptr(spectro) as usize,
            first: first as i64,
            per_column,
            count: self.count,
        };
        if self.key.as_ref() == Some(&key) && self.texture.is_some() {
            return;
        }
        let image = image(spectro, first as i64, per_column, self.count);
        match &mut self.texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => {
                self.texture = Some(ctx.load_texture("spectrogram", image, TextureOptions::LINEAR));
            }
        }
        self.key = Some(key);
    }

    /// Paints the texture into `rect`; nothing before the first [`draw`](Self::draw).
    pub(crate) fn paint(&self, painter: &Painter, rect: Rect) {
        let Some(texture) = &self.texture else { return };
        if self.count == 0 {
            return;
        }
        let at = Rect::from_min_size(
            pos2(rect.left() + self.shift, rect.top()),
            vec2(self.count as f32, rect.height()),
        );
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter
            .with_clip_rect(rect.intersect(painter.clip_rect()))
            .image(texture.id(), at, uv, Color32::WHITE);
    }
}

/// `count` pixel columns from column `first` at `per_column` frames each, highest band on top.
/// A pixel column takes each band's loudest over the columns it covers; past the file it is
/// transparent.
fn image(spectro: &Spectrogram, first: i64, per_column: f64, count: usize) -> ColorImage {
    let ramp = ramp();
    let mut pixels = vec![Color32::TRANSPARENT; count * BANDS];
    let mut loudest = [0u8; BANDS];
    for x in 0..count {
        let from = (first + x as i64) as f64 * per_column;
        let Some((a, b)) = columns_under(from, from + per_column, spectro.columns()) else {
            continue;
        };
        loudest.fill(0);
        for c in a..b {
            for (l, &v) in loudest.iter_mut().zip(spectro.column(c)) {
                *l = (*l).max(v);
            }
        }
        for (band, &l) in loudest.iter().enumerate() {
            pixels[(BANDS - 1 - band) * count + x] = ramp[usize::from(l)];
        }
    }
    ColorImage::new([count, BANDS], pixels)
}

/// The spectrogram columns `[a, b)` frames `[from, to)` overlap; at least one, so a zoom finer
/// than [`HOP`] stretches a column. `None` outside the file.
fn columns_under(from: f64, to: f64, columns: usize) -> Option<(usize, usize)> {
    if to <= 0.0 {
        return None;
    }
    let a = (from.max(0.0) / HOP as f64).floor() as usize;
    if a >= columns {
        return None;
    }
    let b = ((to / HOP as f64).ceil() as usize).clamp(a + 1, columns);
    Some((a, b))
}

/// A magma-like ramp from black through purple and orange to pale yellow, the same on every
/// theme (ADR-0021).
fn ramp() -> [Color32; 256] {
    const STOPS: [[u8; 3]; 9] = [
        [0x00, 0x00, 0x04],
        [0x1c, 0x10, 0x44],
        [0x4f, 0x12, 0x7b],
        [0x81, 0x25, 0x81],
        [0xb5, 0x36, 0x7a],
        [0xe5, 0x50, 0x64],
        [0xfb, 0x87, 0x61],
        [0xfe, 0xc2, 0x87],
        [0xfc, 0xfd, 0xbf],
    ];
    std::array::from_fn(|i| {
        let t = i as f32 / 255.0 * (STOPS.len() - 1) as f32;
        let k = (t.floor() as usize).min(STOPS.len() - 2);
        let f = t - k as f32;
        let mix = |c: usize| {
            (f32::from(STOPS[k][c]) * (1.0 - f) + f32::from(STOPS[k + 1][c]) * f).round() as u8
        };
        Color32::from_rgb(mix(0), mix(1), mix(2))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::signals;
    use std::num::{NonZeroU16, NonZeroU32};

    fn pcm(signal: &signals::Signal) -> Pcm {
        Pcm::from_interleaved(
            NonZeroU32::new(signal.sample_rate).unwrap(),
            NonZeroU16::new(signal.channels).unwrap(),
            signal.samples.clone(),
            true,
        )
    }

    fn of(signal: &signals::Signal) -> Spectrogram {
        compute(&pcm(signal), &AtomicBool::new(false)).unwrap()
    }

    fn loudest_band(column: &[u8]) -> usize {
        (0..BANDS).max_by_key(|&b| column[b]).unwrap()
    }

    fn band_of(hz: f64, rate: u32) -> usize {
        let top = f64::from(rate) / 2.0;
        ((hz / LOWEST_HZ).ln() / (top / LOWEST_HZ).ln() * BANDS as f64) as usize
    }

    #[test]
    fn a_sine_is_loudest_in_its_band_near_full_scale() {
        let s = of(&signals::sine(1000.0, 1.0, 44_100, 2, 44_100));
        let middle = s.column(s.columns() / 2);
        let band = loudest_band(middle);
        assert!(band.abs_diff(band_of(1000.0, 44_100)) <= 1, "band {band}");
        assert!(middle[band] >= 250, "level {}", middle[band]);
    }

    #[test]
    fn there_is_one_column_per_hop_and_the_last_may_be_partial() {
        let frames = 10 * HOP + 1;
        let s = of(&signals::sine(440.0, 0.5, 44_100, 1, frames));
        assert_eq!(s.columns(), 11);
        assert_eq!(s.levels.len(), 11 * BANDS);
    }

    #[test]
    fn silence_reads_zero_everywhere() {
        let s = of(&signals::silence(48_000, 2, 20 * HOP));
        assert!(s.levels.iter().all(|&l| l == 0));
    }

    #[test]
    fn an_impulse_is_loudest_in_the_column_that_covers_it() {
        let at = 40 * HOP + HOP / 2;
        let s = of(&signals::impulse(at, 44_100, 1, 80 * HOP));
        let sum = |c: usize| s.column(c).iter().map(|&l| u32::from(l)).sum::<u32>();
        let peak = (0..s.columns()).max_by_key(|&c| sum(c)).unwrap();
        assert_eq!(peak, 40);
    }

    #[test]
    fn bands_rise_through_the_bins_and_reach_nyquist() {
        for rate in [22_050, 44_100, 96_000] {
            let bins = band_bins(rate);
            assert!(bins.windows(2).all(|w| w[0].0 <= w[1].0), "{rate}");
            assert!(bins.iter().all(|&(a, b)| a < b && b <= BINS), "{rate}");
            assert_eq!(bins.last().unwrap().1, BINS, "{rate}");
        }
    }

    #[test]
    fn a_cancelled_transform_returns_nothing() {
        let p = pcm(&signals::sine(440.0, 0.5, 44_100, 1, 100 * HOP));
        assert!(compute(&p, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn a_pixel_takes_the_loudest_column_it_covers_and_a_fine_zoom_stretches_one() {
        let mut levels = vec![0; 4 * BANDS];
        levels[2 * BANDS] = 200;
        let s = Spectrogram { columns: 4, levels };
        let ramp = ramp();
        let bottom = |img: &ColorImage, x: usize| img.pixels()[(BANDS - 1) * img.width() + x];
        // Two columns per pixel: pixel 1 covers columns 2 and 3.
        let wide = image(&s, 0, 2.0 * HOP as f64, 2);
        assert_eq!(bottom(&wide, 0), ramp[0]);
        assert_eq!(bottom(&wide, 1), ramp[200]);
        // A quarter column per pixel: pixels 8..12 all show column 2.
        let close = image(&s, 0, HOP as f64 / 4.0, 16);
        assert!((8..12).all(|x| bottom(&close, x) == ramp[200]));
        assert_eq!(bottom(&close, 12), ramp[0]);
    }

    #[test]
    fn pixels_outside_the_file_are_transparent() {
        let s = Spectrogram {
            columns: 2,
            levels: vec![255; 2 * BANDS],
        };
        let img = image(&s, -1, HOP as f64, 4);
        let row = &img.pixels()[..4];
        assert_eq!(row[0], Color32::TRANSPARENT);
        assert_ne!(row[1], Color32::TRANSPARENT);
        assert_eq!(row[3], Color32::TRANSPARENT);
    }

    #[test]
    fn the_ramp_runs_from_near_black_to_pale_yellow_getting_brighter() {
        let r = ramp();
        let luma = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
        assert!(luma(r[0]) < 10);
        assert!(luma(r[255]) > 650);
        assert!(luma(r[64]) < luma(r[128]) && luma(r[128]) < luma(r[192]));
    }
}
