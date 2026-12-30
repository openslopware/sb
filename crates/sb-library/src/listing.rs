use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sb_core::{DirEntry, EntryKind, EntryTimes, FileStamp};

pub(crate) const INDEX_DIRECTORY: &str = ".samplebrowser";

/// Names used for display and search are derived from, but never replace, the raw OS name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntryMeta {
    pub(crate) raw_name: OsString,
    pub(crate) display_name: String,
    pub(crate) search_name: String,
    pub(crate) kind: EntryKind,
    pub(crate) stamp: FileStamp,
    /// The entry's filesystem times, for the tree's folder sort modes (ADR-0048). Only live
    /// reads fill them; nodes restored from the index carry none.
    pub(crate) times: EntryTimes,
}

impl EntryMeta {
    pub(crate) fn new(raw_name: OsString, kind: EntryKind) -> Self {
        Self::with_stamp(raw_name, kind, FileStamp::default(), EntryTimes::default())
    }

    pub(crate) fn with_stamp(
        raw_name: OsString,
        kind: EntryKind,
        stamp: FileStamp,
        times: EntryTimes,
    ) -> Self {
        let display_name = raw_name.to_string_lossy().into_owned();
        let search_name = display_name.to_lowercase();
        Self {
            raw_name,
            display_name,
            search_name,
            kind,
            stamp,
            times,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VisibleEntry {
    pub(crate) path: PathBuf,
    pub(crate) meta: EntryMeta,
}

impl VisibleEntry {
    #[cfg(test)]
    pub(crate) fn new(path: PathBuf, kind: EntryKind) -> Self {
        let raw_name = path
            .file_name()
            .unwrap_or_else(|| path.as_os_str())
            .to_os_string();
        Self {
            path,
            meta: EntryMeta::new(raw_name, kind),
        }
    }

    pub(crate) fn dir_entry(&self) -> DirEntry {
        DirEntry {
            path: self.path.clone(),
            name: self.meta.display_name.clone(),
            kind: self.meta.kind,
            times: self.meta.times,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Reading {
    pub(crate) entries: Vec<VisibleEntry>,
    /// Entries that could not be read or classified (broken symlinks, vanished files, unreadable
    /// entries). Soft failures: counted as skips for the index status, never as scan errors.
    pub(crate) entry_skips: u64,
}

impl Reading {
    pub(crate) fn dir_entries(&self) -> Vec<DirEntry> {
        self.entries.iter().map(VisibleEntry::dir_entry).collect()
    }
}

/// Reads `dir` and returns its visible entries in display order.
///
/// `Err` only when the directory itself cannot be read. Entry failures are counted as skips for
/// the index and skipped in the interactive listing.
pub(crate) fn read_listing(dir: &Path) -> Result<Reading, String> {
    let mut reading = Reading::default();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        match entry {
            Ok(entry) => match visible_entry(&entry) {
                Ok(Some(entry)) => reading.entries.push(entry),
                Ok(None) => {}
                Err(e) => {
                    reading.entry_skips += 1;
                    log::debug!(
                        "skipping {} after an entry error: {e}",
                        entry.path().display()
                    );
                }
            },
            Err(e) => {
                reading.entry_skips += 1;
                log::debug!("skipping unreadable entry in {}: {e}", dir.display());
            }
        }
    }
    reading
        .entries
        .sort_by(|a, b| display_order(&a.meta, &b.meta));
    Ok(reading)
}

fn visible_entry(entry: &fs::DirEntry) -> std::io::Result<Option<VisibleEntry>> {
    let raw_name = entry.file_name();
    if raw_name.as_os_str() == OsStr::new(INDEX_DIRECTORY)
        || raw_name.as_encoded_bytes().starts_with(b".")
    {
        return Ok(None);
    }
    let path = entry.path();
    let kind = match classify(entry, &path)? {
        Some(kind) => kind,
        None => return Ok(None),
    };
    if kind == EntryKind::File && !is_audio(&path) {
        return Ok(None);
    }
    let (stamp, times) = read_stamp(&path)?;
    Ok(Some(VisibleEntry {
        path,
        meta: EntryMeta::with_stamp(raw_name, kind, stamp, times),
    }))
}

/// `Ok(None)` for entries that are never shown: symlinked directories and special files.
fn classify(entry: &fs::DirEntry, path: &Path) -> std::io::Result<Option<EntryKind>> {
    let file_type = entry.file_type()?;
    if file_type.is_dir() {
        return Ok(Some(EntryKind::Dir));
    }
    let file_type = if file_type.is_symlink() {
        fs::metadata(path)?.file_type()
    } else {
        file_type
    };
    Ok(file_type.is_file().then_some(EntryKind::File))
}

fn read_stamp(path: &Path) -> std::io::Result<(FileStamp, EntryTimes)> {
    let metadata = fs::metadata(path)?;
    let modified = metadata.modified().ok();
    let stamp = FileStamp {
        size: metadata.len(),
        modified,
    };
    let times = EntryTimes {
        modified,
        created: metadata.created().ok(),
        changed: changed_time(&metadata),
    };
    Ok((stamp, times))
}

/// The Unix ctime — metadata last changed, not creation — as a `SystemTime`. `None` off Unix
/// and when the raw value cannot represent one.
#[cfg(unix)]
fn changed_time(metadata: &fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let seconds = metadata.ctime();
    let nanos = metadata.ctime_nsec();
    (seconds >= 0 && (0..1_000_000_000).contains(&nanos))
        .then(|| UNIX_EPOCH + Duration::new(seconds as u64, nanos as u32))
}

#[cfg(not(unix))]
fn changed_time(_metadata: &fs::Metadata) -> Option<SystemTime> {
    None
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            sb_core::AUDIO_EXTENSIONS
                .iter()
                .any(|audio| ext.eq_ignore_ascii_case(audio))
        })
}

/// Directories first, then natural case-insensitive display order. Exact display and raw OS names
/// break ties before `DirEntry` construction, including when lossy Unicode names collide.
pub(crate) fn display_order(a: &EntryMeta, b: &EntryMeta) -> Ordering {
    let dirs_first = |e: &EntryMeta| e.kind != EntryKind::Dir;
    dirs_first(a)
        .cmp(&dirs_first(b))
        .then_with(|| natord::compare_ignore_case(&a.display_name, &b.display_name))
        .then_with(|| a.display_name.cmp(&b.display_name))
        .then_with(|| a.raw_name.cmp(&b.raw_name))
}
