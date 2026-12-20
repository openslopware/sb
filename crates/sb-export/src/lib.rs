//! T5: `Exporter` adapter: flat shelf export with clash-free names.

mod plan;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use sb_core::{AdapterEvent, EventSink, ExportFailure, ExportJob, ExportReport, Exporter};

pub use plan::{Planned, plan, sanitise_shelf_name};

/// Copies shelf members into `job.target_dir` on one worker thread, one job after another.
///
/// Per member: the target exists with the same size → skipped; otherwise it is copied,
/// overwriting a target of a different size. Failures (missing source, I/O error, region item)
/// are collected and never abort the job.
pub struct FsExporter {
    jobs: Sender<ExportJob>,
}

impl FsExporter {
    /// Spawns the worker. It exits once the exporter is dropped and queued jobs are done.
    pub fn new(sink: EventSink) -> Self {
        let (jobs, queue) = crossbeam_channel::unbounded::<ExportJob>();
        thread::Builder::new()
            .name("sb-export".into())
            .spawn(move || queue.iter().for_each(|job| run(&sink, job)))
            .expect("spawn the export worker");
        Self { jobs }
    }
}

impl Exporter for FsExporter {
    fn export(&self, job: ExportJob) {
        if self.jobs.send(job).is_err() {
            log::error!("export worker is gone; job dropped");
        }
    }
}

const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Lets an event through when at least [`PROGRESS_INTERVAL`] has passed since the last one.
#[derive(Default)]
struct Throttle {
    last: Option<Instant>,
}

impl Throttle {
    fn ready(&mut self, now: Instant) -> bool {
        let ready = self
            .last
            .is_none_or(|last| now.duration_since(last) >= PROGRESS_INTERVAL);
        if ready {
            self.last = Some(now);
        }
        ready
    }
}

fn run(sink: &EventSink, job: ExportJob) {
    let total = job.items.len();
    let mut report = ExportReport::default();
    let created = fs::create_dir_all(&job.target_dir)
        .map_err(|e| format!("cannot create {}: {e}", job.target_dir.display()));
    let mut throttle = Throttle::default();

    for (done, planned) in plan(&job.items).into_iter().enumerate() {
        let outcome = match (planned, &created) {
            (Planned::Reject(failure), _) => Err(failure),
            (Planned::Copy { source, .. }, Err(reason)) => Err(ExportFailure {
                source,
                reason: reason.clone(),
            }),
            (Planned::Copy { source, name }, Ok(())) => copy(&source, &job.target_dir.join(name))
                .map_err(|reason| ExportFailure { source, reason }),
        };
        match outcome {
            Ok(Copied::Yes) => report.copied += 1,
            Ok(Copied::SameSizeExists) => report.skipped += 1,
            Err(failure) => {
                log::warn!(
                    "export of {} failed: {}",
                    failure.source.display(),
                    failure.reason
                );
                report.failed.push(failure);
            }
        }
        if throttle.ready(Instant::now()) {
            sink.emit(AdapterEvent::ExportProgress {
                shelf: job.shelf.clone(),
                done: done + 1,
                total,
            });
        }
    }

    sink.emit(AdapterEvent::ExportDone {
        shelf: job.shelf,
        report,
    });
}

enum Copied {
    Yes,
    SameSizeExists,
}

fn copy(source: &Path, target: &Path) -> Result<Copied, String> {
    let source_meta = fs::metadata(source).map_err(|e| e.to_string())?;
    if !source_meta.is_file() {
        return Err("not a regular file".into());
    }
    if fs::metadata(target).is_ok_and(|t| t.is_file() && t.len() == source_meta.len()) {
        return Ok(Copied::SameSizeExists);
    }
    fs::copy(source, target)
        .map(|_| Copied::Yes)
        .map_err(|e| format!("copy to {} failed: {e}", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_spaces_events_by_the_interval() {
        let start = Instant::now();
        let mut throttle = Throttle::default();
        let at = |ms| start + Duration::from_millis(ms);
        let passed: Vec<u64> = (0..=200)
            .step_by(10)
            .filter(|&ms| throttle.ready(at(ms)))
            .collect();
        assert_eq!(passed, [0, 50, 100, 150, 200]);
    }
}
