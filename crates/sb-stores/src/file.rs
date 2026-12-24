//! Whole-file persistence shared by all three stores: load-or-quarantine and atomic replace.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sb_core::StoreError;

/// The file's bytes, or `None` when it does not exist.
pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Reads `path` and parses it. A missing file yields `T::default()`. A file `parse` rejects is
/// renamed to `<path>.corrupt-<unix-ts>` and reported as [`StoreError::Corrupt`].
pub(crate) fn load_or_quarantine<T: Default>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<T, StoreError> {
    let Some(bytes) = read(path)? else {
        return Ok(T::default());
    };
    match parse(&bytes) {
        Ok(value) => Ok(value),
        Err(reason) => {
            let backup = quarantine(path)?;
            log::warn!(
                "{} is corrupt ({reason}); moved to {}",
                path.display(),
                backup.display()
            );
            Err(StoreError::Corrupt { backup, reason })
        }
    }
}

/// Never overwrites an earlier backup: a second corruption within the same second gets `-1`, `-2`.
fn quarantine(path: &Path) -> io::Result<PathBuf> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = sibling(path, &format!(".corrupt-{ts}"));
    let mut backup = base.clone();
    let mut n = 0;
    while backup.try_exists()? {
        n += 1;
        backup = sibling(&base, &format!("-{n}"));
    }
    fs::rename(path, &backup)?;
    Ok(backup)
}

/// Replaces `path` with `bytes` so that a crash or failure at any point leaves either the old or
/// the new content, never a partial file. Creates missing parent directories. A symlinked file
/// is replaced at its target, so the link (e.g. into a dotfiles repository) survives.
pub(crate) fn save(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let resolved = fs::canonicalize(path).ok();
    let path = resolved.as_deref().unwrap_or(path);
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let tmp = temp_path(path);
    let result = write_synced(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    sync_dir(dir)?;
    Ok(())
}

fn write_synced(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Unique per process and call, so concurrent saves never share a temp file.
fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    sibling(path, &format!(".tmp-{}-{n}", std::process::id()))
}

/// Makes the rename itself durable.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}
