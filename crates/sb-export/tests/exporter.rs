use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sb_core::{
    AdapterEvent, EventQueue, ExportJob, ExportReport, Exporter, Region, ShelfItem, ShelfName,
    event_channel,
};
use sb_export::FsExporter;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    exporter: FsExporter,
    queue: EventQueue,
}

impl Fixture {
    fn new() -> Self {
        let (sink, queue, _wake) = event_channel();
        Self {
            dir: tempfile::tempdir().unwrap(),
            exporter: FsExporter::new(sink),
            queue,
        }
    }

    fn source(&self, rel: &str, contents: &[u8]) -> PathBuf {
        let path = self.dir.path().join("src").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn target(&self) -> PathBuf {
        self.dir.path().join("export").join("Kicks")
    }

    fn job(&self, items: Vec<ShelfItem>) -> ExportJob {
        ExportJob {
            shelf: ShelfName::new("Kicks").unwrap(),
            items,
            target_dir: self.target(),
        }
    }

    /// Runs `job` and returns the progress `(done, total)` pairs and the final report.
    fn export(&self, job: ExportJob) -> (Vec<(usize, usize)>, ExportReport) {
        let shelf = job.shelf.clone();
        self.exporter.export(job);
        let mut progress = Vec::new();
        loop {
            let event = self
                .queue
                .recv_timeout(Duration::from_secs(10))
                .expect("ExportDone within 10 s");
            match event {
                AdapterEvent::ExportProgress {
                    shelf: s,
                    done,
                    total,
                } if s == shelf => progress.push((done, total)),
                AdapterEvent::ExportDone { shelf: s, report } if s == shelf => {
                    return (progress, report);
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
    }
}

fn whole(paths: &[&PathBuf]) -> Vec<ShelfItem> {
    paths.iter().map(|p| ShelfItem::whole_file(*p)).collect()
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

#[test]
fn copies_members_flat_with_clash_names_into_a_created_dir() {
    let f = Fixture::new();
    let a = f.source("a/x.wav", b"first");
    let b = f.source("b/x.wav", b"second");
    let c = f.source("c/kick", b"noext");
    assert!(!f.target().exists());

    let (_, report) = f.export(f.job(whole(&[&a, &b, &c])));

    assert_eq!(
        report,
        ExportReport {
            copied: 3,
            ..ExportReport::default()
        }
    );
    assert_eq!(read(&f.target().join("x.wav")), b"first");
    assert_eq!(read(&f.target().join("x-2.wav")), b"second");
    assert_eq!(read(&f.target().join("kick")), b"noext");
    assert_eq!(
        fs::read_dir(f.target()).unwrap().count(),
        3,
        "nothing else written"
    );
}

#[test]
fn re_export_skips_every_file() {
    let f = Fixture::new();
    let a = f.source("a/x.wav", b"first");
    let b = f.source("b/x.wav", b"second");
    let job = f.job(whole(&[&a, &b]));

    assert_eq!(f.export(job.clone()).1.copied, 2);
    let (_, report) = f.export(job);

    assert_eq!(
        report,
        ExportReport {
            skipped: 2,
            ..ExportReport::default()
        }
    );
}

#[test]
fn target_of_a_different_size_is_overwritten_same_size_is_kept() {
    let f = Fixture::new();
    let a = f.source("a/a.wav", b"new contents");
    let b = f.source("b/b.wav", b"1234");
    fs::create_dir_all(f.target()).unwrap();
    fs::write(f.target().join("a.wav"), b"old").unwrap();
    fs::write(f.target().join("b.wav"), b"abcd").unwrap();

    let (_, report) = f.export(f.job(whole(&[&a, &b])));

    assert_eq!((report.copied, report.skipped), (1, 1));
    assert_eq!(read(&f.target().join("a.wav")), b"new contents");
    assert_eq!(
        read(&f.target().join("b.wav")),
        b"abcd",
        "same size is skipped"
    );
}

#[test]
fn missing_source_fails_and_the_export_continues() {
    let f = Fixture::new();
    let missing = f.dir.path().join("src/gone.wav");
    let present = f.source("here.wav", b"ok");

    let (_, report) = f.export(f.job(whole(&[&missing, &present])));

    assert_eq!(report.copied, 1);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].source, missing);
    assert!(!report.failed[0].reason.is_empty());
    assert_eq!(read(&f.target().join("here.wav")), b"ok");
}

#[test]
fn region_items_fail_as_unsupported_without_writing() {
    let f = Fixture::new();
    let a = f.source("a.wav", b"data");
    let item = ShelfItem {
        path: a.clone(),
        region: Region::whole(10),
    };

    let (_, report) = f.export(f.job(vec![item]));

    assert_eq!(report.copied, 0);
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].reason.contains("region"));
    assert!(!f.target().join("a.wav").exists());
}

#[test]
fn uncreatable_target_dir_fails_every_member_and_still_reports() {
    let f = Fixture::new();
    let a = f.source("a.wav", b"data");
    let b = f.source("b.wav", b"data");
    fs::create_dir_all(f.target().parent().unwrap()).unwrap();
    fs::write(f.target(), b"a file where the dir should go").unwrap();

    let (_, report) = f.export(f.job(whole(&[&a, &b])));

    let failed: Vec<_> = report.failed.iter().map(|x| x.source.clone()).collect();
    assert_eq!(failed, [a, b]);
    assert_eq!((report.copied, report.skipped), (0, 0));
}

#[test]
fn progress_counts_up_at_most_20_per_second() {
    let f = Fixture::new();
    let sources: Vec<PathBuf> = (0..400)
        .map(|n| f.source(&format!("{n}/x.wav"), &[0u8; 4096]))
        .collect();
    let items = sources.iter().map(ShelfItem::whole_file).collect();

    let started = Instant::now();
    let (progress, report) = f.export(f.job(items));
    let elapsed = started.elapsed();

    assert_eq!(report.copied, 400);
    assert!(!progress.is_empty(), "at least one progress event");
    assert!(progress.iter().all(|&(_, total)| total == 400));
    let dones: Vec<usize> = progress.iter().map(|&(done, _)| done).collect();
    assert!(
        dones.windows(2).all(|w| w[0] < w[1]),
        "done increases: {dones:?}"
    );
    assert!(dones.iter().all(|&d| (1..=400).contains(&d)));
    let allowed = elapsed.as_millis() as usize / 50 + 1;
    assert!(
        progress.len() <= allowed,
        "{} progress events in {elapsed:?}, at most {allowed} allowed",
        progress.len()
    );
}

#[test]
fn jobs_run_in_submission_order() {
    let f = Fixture::new();
    let a = f.source("a.wav", b"data");
    let first = f.job(whole(&[&a]));
    let second = ExportJob {
        shelf: ShelfName::new("Snares").unwrap(),
        items: whole(&[&a]),
        target_dir: f.dir.path().join("export/Snares"),
    };

    f.exporter.export(first);
    f.exporter.export(second);
    let done: Vec<String> = std::iter::from_fn(|| f.queue.recv_timeout(Duration::from_secs(10)))
        .filter_map(|e| match e {
            AdapterEvent::ExportDone { shelf, .. } => Some(shelf.to_string()),
            _ => None,
        })
        .take(2)
        .collect();

    assert_eq!(done, ["Kicks", "Snares"]);
}
