use std::cmp::Ordering;
use std::fs;
use std::path::Path;

use sb_core::{DirEntry, EntryKind};

const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "opus", "m4a",
];

/// Reads `dir` and returns its visible entries in display order (spec §2).
///
/// `Err` only when the directory itself cannot be read; an entry that fails is skipped.
pub(crate) fn read_listing(dir: &Path) -> Result<Vec<DirEntry>, String> {
    let mut entries: Vec<DirEntry> = fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| match entry {
            Ok(entry) => visible_entry(&entry),
            Err(e) => {
                log::debug!("skipping unreadable entry in {}: {e}", dir.display());
                None
            }
        })
        .collect();
    entries.sort_by(display_order);
    Ok(entries)
}

fn visible_entry(entry: &fs::DirEntry) -> Option<DirEntry> {
    let name = entry.file_name().to_string_lossy().into_owned();
    if name.starts_with('.') {
        return None;
    }
    let path = entry.path();
    let kind = match classify(entry, &path) {
        Ok(kind) => kind?,
        Err(e) => {
            log::debug!("skipping {}: {e}", path.display());
            return None;
        }
    };
    if kind == EntryKind::File && !is_audio(&path) {
        return None;
    }
    Some(DirEntry { path, name, kind })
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

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|audio| ext.eq_ignore_ascii_case(audio))
        })
}

/// Directories first, then natural case-insensitive order; the exact name breaks ties so the
/// order is deterministic for names differing only in case.
fn display_order(a: &DirEntry, b: &DirEntry) -> Ordering {
    let dirs_first = |e: &DirEntry| e.kind != EntryKind::Dir;
    dirs_first(a)
        .cmp(&dirs_first(b))
        .then_with(|| natord::compare_ignore_case(&a.name, &b.name))
        .then_with(|| a.name.cmp(&b.name))
}
