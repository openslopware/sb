//! Tempo detection against a corpus whose files name their tempo.
//!
//! `cargo run --release -p sb-analyzer-tempo --example corpus -- target/tempo-corpus/truth.tsv`
//!
//! Each `truth.tsv` row is `id, named_bpm, source_duration_s, offset_s, source_path`; next to it,
//! `<id>.f32` holds raw little-endian `f32` mono PCM at 44.1 kHz. Loop snapping is on only for
//! whole files (offset 0), not for excerpts.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use sb_analyzer_tempo::TempoAnalyzerFactory;
use sb_core::{AnalyzerFactory, AudioProps, Codec, FacetValue};

const RATE: u32 = 44_100;
const BLOCK_FRAMES: usize = 4096;
const TOLERANCE: f64 = 0.02;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Match,
    Double,
    Half,
    ThreeHalves,
    TwoThirds,
    Other,
    Failed,
}

const CLASSES: [Class; 7] = [
    Class::Match,
    Class::Double,
    Class::Half,
    Class::ThreeHalves,
    Class::TwoThirds,
    Class::Other,
    Class::Failed,
];

/// Detected over named tempo for each octave-like class.
const RATIOS: [(Class, f64); 5] = [
    (Class::Match, 1.0),
    (Class::Double, 2.0),
    (Class::Half, 0.5),
    (Class::ThreeHalves, 1.5),
    (Class::TwoThirds, 2.0 / 3.0),
];

impl Class {
    fn of(named: f64, detected: f64) -> Class {
        RATIOS
            .iter()
            .find(|(_, ratio)| (detected / (named * ratio) - 1.0).abs() <= TOLERANCE)
            .map_or(Class::Other, |&(class, _)| class)
    }

    fn label(self) -> &'static str {
        match self {
            Class::Match => "match",
            Class::Double => "double",
            Class::Half => "half",
            Class::ThreeHalves => "3/2",
            Class::TwoThirds => "2/3",
            Class::Other => "other",
            Class::Failed => "failed",
        }
    }
}

struct Row {
    id: String,
    named: f64,
    offset: f64,
    directory: String,
}

fn parse(line: &str) -> Row {
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(fields.len(), 5, "malformed row: {line}");
    let directory = Path::new(fields[4])
        .parent()
        .and_then(Path::file_name)
        .map_or_else(String::new, |d| d.to_string_lossy().into_owned());
    Row {
        id: fields[0].to_owned(),
        named: fields[1].parse().expect("named_bpm"),
        offset: fields[3].parse().expect("offset_s"),
        directory,
    }
}

fn load(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (samples, _) = bytes.as_chunks::<4>();
    samples.iter().map(|&b| f32::from_le_bytes(b)).collect()
}

fn analyse(samples: &[f32], snap_loops: bool) -> (Result<(f64, f32), String>, Duration) {
    let props = AudioProps {
        sample_rate: RATE,
        channels: 1,
        bit_depth: Some(32),
        frames: Some(samples.len() as u64),
        codec: Codec::Wav,
    };
    let start = Instant::now();
    let mut analyzer = TempoAnalyzerFactory { snap_loops }.create();
    analyzer.begin(&props);
    for block in samples.chunks(BLOCK_FRAMES) {
        analyzer.process(block);
    }
    let result = analyzer.finish();
    let elapsed = start.elapsed();
    let reading = result.and_then(|facet| match facet.value {
        FacetValue::Tempo(tempo) => Ok((f64::from(tempo.bpm), facet.confidence.unwrap_or(-1.0))),
        other => Err(format!("not a tempo: {other:?}")),
    });
    (reading, elapsed)
}

#[derive(Default)]
struct Tally {
    counts: BTreeMap<Class, usize>,
}

impl Tally {
    fn add(&mut self, class: Class) {
        *self.counts.entry(class).or_default() += 1;
    }

    fn total(&self) -> usize {
        self.counts.values().sum()
    }

    fn summary(&self) -> String {
        let total = self.total();
        let matched = self.counts.get(&Class::Match).copied().unwrap_or(0);
        let parts: Vec<String> = CLASSES
            .iter()
            .filter_map(|c| self.counts.get(c).map(|n| format!("{} {n}", c.label())))
            .collect();
        format!(
            "{matched:>3}/{total:<3} match ({:>3.0} %)  {}",
            100.0 * matched as f64 / total.max(1) as f64,
            parts.join(", ")
        )
    }
}

fn main() {
    let truth = std::env::args().nth(1).expect("usage: corpus <truth.tsv>");
    let truth = Path::new(&truth);
    let dir = truth.parent().unwrap_or(Path::new("."));
    let text = std::fs::read_to_string(truth).expect("truth.tsv");

    let mut overall = Tally::default();
    let mut by_directory: BTreeMap<String, Tally> = BTreeMap::new();
    let mut busy = Duration::ZERO;
    let mut audio_seconds = 0.0;

    println!("id\tnamed\tdetected\tconf\tclass\tsnap\tdirectory\tdetail");
    for row in text.lines().filter(|l| !l.trim().is_empty()).map(parse) {
        let samples = load(&dir.join(format!("{}.f32", row.id)));
        let snap = row.offset == 0.0;
        let (reading, elapsed) = analyse(&samples, snap);
        busy += elapsed;
        audio_seconds += samples.len() as f64 / f64::from(RATE);
        let (class, detected, confidence, detail) = match reading {
            Ok((bpm, conf)) => (
                Class::of(row.named, bpm),
                format!("{bpm:.2}"),
                format!("{conf:.3}"),
                String::new(),
            ),
            Err(e) => (Class::Failed, "-".into(), "-".into(), e),
        };
        println!(
            "{}\t{}\t{detected}\t{confidence}\t{}\t{}\t{}\t{detail}",
            row.id,
            row.named,
            class.label(),
            if snap { "on" } else { "off" },
            row.directory,
        );
        overall.add(class);
        by_directory.entry(row.directory).or_default().add(class);
    }

    println!();
    println!("{:<34} {}", "all", overall.summary());
    for (directory, tally) in &by_directory {
        println!("{directory:<34} {}", tally.summary());
    }
    println!();
    println!(
        "analysis time: {:.1} ms per minute of audio ({:.1} s over {:.1} min)",
        busy.as_secs_f64() * 1e3 / (audio_seconds / 60.0),
        busy.as_secs_f64(),
        audio_seconds / 60.0
    );
}
