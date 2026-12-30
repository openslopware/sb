//! SQLite-backed [`IndexSnapshotStore`] (ADR-0028/0031): the root-local primary database and
//! the XDG fallback database.
//!
//! * Root-local: `<root>/.samplebrowser/index.sqlite`, guarded by the app-owned
//!   `<root>/.samplebrowser/marker`. The root itself is never persisted in root-local meta, so
//!   moving the whole directory relocates the index with it.
//! * XDG: `<xdg_dir>/samplebrowser-index/<sha256-of-raw-root>.sqlite`, with the raw root bytes
//!   in meta to detect key collisions.
//!
//! Paths are lossless, versioned same-OS BLOBs validated with [`validate_relative`]: raw Unix bytes
//! or checked UTF-16LE on Windows. [`FileStamp`] keeps its exact size and `SystemTime`
//! seconds/nanoseconds. Schema v4 adds tempo facets with reindex generations and migrates
//! transactionally from v1/v2/v3 after a `VACUUM INTO` backup (v1 may also lack the scan `errors`
//! column). Unknown or
//! user-created paths and newer schema/filter/encoding versions are left untouched and bypassed;
//! app-owned corrupt or invalidated databases are quarantined and rebuilt.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::ffi::ErrorCode;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sb_core::{
    Basis, BeatPhase, EntryKind, Facet, FacetFile, FacetKey, FacetStore, FacetValue, FileStamp,
    IndexNode, IndexPersistence, IndexSnapshotStore, IndexStoreError, LibrarySnapshot,
    ScanCheckpoint, ScanCoverage, StoredIndex, Tempo, TempoMap, TempoSpan, validate_relative,
};
use sha2::{Digest, Sha256};

pub(crate) const SCHEMA_VERSION: u64 = 5;
const SCHEMA_VERSION_V1: u64 = 1;
const SCHEMA_VERSION_V2: u64 = 2;
const SCHEMA_VERSION_V3: u64 = 3;
const SCHEMA_VERSION_V4: u64 = 4;
pub(crate) const FILTER_VERSION: u64 = 1;
#[cfg(unix)]
pub(crate) const ENCODING_VERSION: u64 = 1;
#[cfg(windows)]
pub(crate) const ENCODING_VERSION: u64 = 2;

const ROOT_LOCAL_DIR: &str = ".samplebrowser";
const ROOT_LOCAL_DB: &str = "index.sqlite";
const XDG_STORE_DIR: &str = "samplebrowser-index";
const MARKER_FILE: &str = "marker";
const MARKER_CONTENT: &[u8] = b"samplebrowser index store\n";

const META_SCHEMA_VERSION: &str = "schema_version";
const META_FILTER_VERSION: &str = "filter_version";
const META_ENCODING_VERSION: &str = "encoding_version";
const META_GENERATION: &str = "generation";
const META_ACTIVE_GENERATION: &str = "active_generation";
const META_FACET_GENERATION: &str = "facet_generation";
const META_ROOT: &str = "root";

const COVERAGE_BUILDING: i64 = 0;
const COVERAGE_COMPLETE: i64 = 1;
const COVERAGE_DEGRADED: i64 = 2;
const KIND_DIR: i64 = 0;
const KIND_FILE: i64 = 1;
const SCOPE_WORKING: i64 = 0;
const SCOPE_RETAINED: i64 = 1;
const SCOPE_REMAINING: i64 = 0;
const SCOPE_VISITED: i64 = 1;
const SCOPE_AUTHORITATIVE: i64 = 2;

/// How long a connection waits for SQLite file locks before failing with "database is
/// locked". Rollback-journal mode (network mounts, ADR-0050) makes readers and writers
/// exclude each other, and a publish or a full-tree load on a network mount takes seconds,
/// so the wait must cover those; the interprocess flock still bounds whole operations.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// Schema v5. `meta` values are BLOBs: versions and generations are 8-byte big-endian, the XDG
/// root is the raw OsStr bytes. Tempo facets share the root-relative path encoding. v5 adds the
/// checkpoint `skipped` column for soft-fail (unreadable entry) counts.
const SCHEMA_V5_DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS active_nodes (
    path BLOB PRIMARY KEY,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER
);
CREATE TABLE IF NOT EXISTS checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    coverage INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    files INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    skipped INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS checkpoint_nodes (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS checkpoint_paths (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS facets (
    path BLOB NOT NULL,
    provider TEXT NOT NULL,
    version TEXT NOT NULL,
    kind INTEGER NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL,
    mtime_secs INTEGER NOT NULL,
    mtime_nanos INTEGER NOT NULL,
    bpm REAL NOT NULL,
    basis INTEGER NOT NULL,
    confidence REAL,
    tempo_map BLOB,
    PRIMARY KEY (path, provider, version, kind, generation)
);
";

/// Schema v4, kept for migration fixtures: like v5 but the checkpoint table lacks the
/// soft-fail `skipped` column.
#[cfg(test)]
const SCHEMA_V4_DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS active_nodes (
    path BLOB PRIMARY KEY,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER
);
CREATE TABLE IF NOT EXISTS checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    coverage INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    files INTEGER NOT NULL,
    errors INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS checkpoint_nodes (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS checkpoint_paths (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS facets (
    path BLOB NOT NULL,
    provider TEXT NOT NULL,
    version TEXT NOT NULL,
    kind INTEGER NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL,
    mtime_secs INTEGER NOT NULL,
    mtime_nanos INTEGER NOT NULL,
    bpm REAL NOT NULL,
    basis INTEGER NOT NULL,
    confidence REAL,
    tempo_map BLOB,
    PRIMARY KEY (path, provider, version, kind, generation)
);
";

/// Schema v2, kept for migration fixtures: the snapshot tables before tempo facets.
#[cfg(test)]
const SCHEMA_V2_DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS active_nodes (
    path BLOB PRIMARY KEY,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER
);
CREATE TABLE IF NOT EXISTS checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    coverage INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    files INTEGER NOT NULL,
    errors INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS checkpoint_nodes (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS checkpoint_paths (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    PRIMARY KEY (scope, path)
);
";

/// Intermediate v3 facets, before the reindex generation column was added.
#[cfg(test)]
const SCHEMA_V3_FACETS_DDL: &str = "
CREATE TABLE facets (
    path BLOB NOT NULL,
    provider TEXT NOT NULL,
    version TEXT NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER NOT NULL,
    mtime_nanos INTEGER NOT NULL,
    bpm REAL NOT NULL,
    basis INTEGER NOT NULL,
    confidence REAL,
    tempo_map BLOB,
    PRIMARY KEY (path, provider, version, kind)
);
";

/// Schema v1, kept for the migration and its tests: like v2 but the checkpoint table may lack
/// the scan `errors` column, and the filter/encoding meta keys do not exist yet.
#[cfg(test)]
const SCHEMA_V1_DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS active_nodes (
    path BLOB PRIMARY KEY,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER
);
CREATE TABLE IF NOT EXISTS checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL,
    coverage INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    files INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS checkpoint_nodes (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    kind INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_secs INTEGER,
    mtime_nanos INTEGER,
    PRIMARY KEY (scope, path)
);
CREATE TABLE IF NOT EXISTS checkpoint_paths (
    scope INTEGER NOT NULL,
    path BLOB NOT NULL,
    PRIMARY KEY (scope, path)
);
";

/// Defined same-OS bytes of an [`OsStr`], used for path BLOBs and the XDG root key. Unix uses
/// raw OS bytes; Windows uses little-endian UTF-16 so decoding never requires unchecked WTF-8.
#[cfg(unix)]
pub(crate) fn os_str_bytes(value: &OsStr) -> Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(value.as_bytes())
}

/// Defined same-OS bytes of an [`OsStr`], used for path BLOBs and the XDG root key.
#[cfg(windows)]
pub(crate) fn os_str_bytes(value: &OsStr) -> Cow<'_, [u8]> {
    use std::os::windows::ffi::OsStrExt;
    Cow::Owned(
        value
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>(),
    )
}

#[cfg(not(any(unix, windows)))]
compile_error!("sb-index path encoding is defined only for Unix and Windows targets");

/// Rebuilds an [`OsString`] from bytes produced by [`os_str_bytes`] on the same target. External
/// and corrupt BLOBs are data, so every platform uses a checked conversion.
#[cfg(unix)]
pub(crate) fn bytes_to_os_string(value: &[u8]) -> Result<OsString, IndexStoreError> {
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(value.to_vec()))
}

/// Rebuilds an [`OsString`] from defined UTF-16LE bytes on Windows.
#[cfg(windows)]
pub(crate) fn bytes_to_os_string(value: &[u8]) -> Result<OsString, IndexStoreError> {
    use std::os::windows::ffi::OsStringExt;
    if value.len() % 2 != 0 {
        return Err(IndexStoreError::Corrupt(
            "odd-length UTF-16LE path BLOB".into(),
        ));
    }
    let wide: Vec<u16> = value
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Ok(OsString::from_wide(&wide))
}

/// The XDG database key: SHA-256 of the raw canonical-root OsStr bytes, hex encoded.
pub(crate) fn root_key(root: &Path) -> String {
    let digest = Sha256::digest(os_str_bytes(root.as_os_str()).as_ref());
    let mut key = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        write!(key, "{byte:02x}").expect("writing to a String cannot fail");
    }
    key
}

fn sqlite_err(error: rusqlite::Error) -> IndexStoreError {
    match error.sqlite_error_code() {
        // Keep the code name in the message so callers can recognise busy/locked contention.
        Some(code) => IndexStoreError::Sqlite(format!("{code:?}: {error}")),
        None => IndexStoreError::Sqlite(error.to_string()),
    }
}

fn decode_u64_bytes(bytes: &[u8]) -> Result<u64, IndexStoreError> {
    let array: [u8; 8] = bytes.try_into().map_err(|_| {
        IndexStoreError::Corrupt(format!("meta value has {} bytes, expected 8", bytes.len()))
    })?;
    Ok(u64::from_be_bytes(array))
}

fn meta_get(conn: &Connection, key: &str) -> Result<Option<Vec<u8>>, IndexStoreError> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get::<_, Vec<u8>>(0)
    })
    .optional()
    .map_err(sqlite_err)
}

fn meta_get_u64(conn: &Connection, key: &str) -> Result<Option<u64>, IndexStoreError> {
    meta_get(conn, key)?
        .map(|bytes| decode_u64_bytes(&bytes))
        .transpose()
}

fn meta_put_u64(conn: &Connection, key: &str, value: u64) -> Result<(), IndexStoreError> {
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, value.to_be_bytes().as_slice()],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

fn as_i64(value: u64, what: &str) -> Result<i64, IndexStoreError> {
    i64::try_from(value)
        .map_err(|_| IndexStoreError::Corrupt(format!("{what} {value} does not fit the store")))
}

/// Splits a `SystemTime` into signed seconds and nanoseconds since the epoch; pre-epoch times
/// are stored as negative seconds with positive nanoseconds.
fn system_time_parts(time: SystemTime) -> Result<(i64, u32), IndexStoreError> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => Ok((
            i64::try_from(duration.as_secs()).map_err(|_| {
                IndexStoreError::Corrupt("modification time is too far in the future".into())
            })?,
            duration.subsec_nanos(),
        )),
        Err(error) => {
            let duration = error.duration();
            let secs = i64::try_from(duration.as_secs()).map_err(|_| {
                IndexStoreError::Corrupt("modification time is too far in the past".into())
            })?;
            let nanos = duration.subsec_nanos();
            if nanos == 0 {
                Ok((-secs, 0))
            } else {
                Ok((-secs - 1, 1_000_000_000 - nanos))
            }
        }
    }
}

fn system_time_from_parts(secs: i64, nanos: u32) -> Option<SystemTime> {
    let magnitude = Duration::new(secs.unsigned_abs(), 0);
    let time = if secs >= 0 {
        UNIX_EPOCH.checked_add(magnitude)?
    } else {
        UNIX_EPOCH.checked_sub(magnitude)?
    };
    time.checked_add(Duration::new(0, nanos))
}

fn stamp_parts(stamp: &FileStamp) -> Result<(Option<i64>, Option<i64>), IndexStoreError> {
    match stamp.modified {
        None => Ok((None, None)),
        Some(modified) => {
            let (secs, nanos) = system_time_parts(modified)?;
            Ok((Some(secs), Some(i64::from(nanos))))
        }
    }
}

#[derive(Copy, Clone)]
enum NodeSink {
    Active,
    Checkpoint(i64),
}

fn insert_node(conn: &Connection, sink: NodeSink, node: &IndexNode) -> Result<(), IndexStoreError> {
    let (mtime_secs, mtime_nanos) = stamp_parts(&node.stamp)?;
    let size = as_i64(node.stamp.size, "node size")?;
    let kind = match node.kind {
        EntryKind::Dir => KIND_DIR,
        EntryKind::File => KIND_FILE,
    };
    let path = os_str_bytes(node.path.as_os_str());
    let path = path.as_ref();
    match sink {
        NodeSink::Active => conn.execute(
            "INSERT INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path, kind, size, mtime_secs, mtime_nanos],
        ),
        NodeSink::Checkpoint(scope) => conn.execute(
            "INSERT INTO checkpoint_nodes (scope, path, kind, size, mtime_secs, mtime_nanos)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![scope, path, kind, size, mtime_secs, mtime_nanos],
        ),
    }
    .map_err(sqlite_err)?;
    Ok(())
}

fn decode_node(
    path: Vec<u8>,
    kind: i64,
    size: i64,
    mtime_secs: Option<i64>,
    mtime_nanos: Option<i64>,
) -> Result<IndexNode, IndexStoreError> {
    let path = PathBuf::from(bytes_to_os_string(&path)?);
    validate_relative(&path, false)?;
    let kind = match kind {
        KIND_DIR => EntryKind::Dir,
        KIND_FILE => EntryKind::File,
        other => {
            return Err(IndexStoreError::Corrupt(format!(
                "unknown node kind {other}"
            )));
        }
    };
    let size = u64::try_from(size)
        .map_err(|_| IndexStoreError::Corrupt(format!("negative node size {size}")))?;
    let modified = match (mtime_secs, mtime_nanos) {
        (None, None) => None,
        (Some(secs), Some(nanos)) => {
            let nanos = u32::try_from(nanos)
                .ok()
                .filter(|nanos| *nanos < 1_000_000_000)
                .ok_or_else(|| {
                    IndexStoreError::Corrupt(format!("invalid mtime nanoseconds {nanos}"))
                })?;
            Some(system_time_from_parts(secs, nanos).ok_or_else(|| {
                IndexStoreError::Corrupt("modification time is out of range".into())
            })?)
        }
        _ => {
            return Err(IndexStoreError::Corrupt(
                "mtime seconds and nanoseconds must both be set or both be NULL".into(),
            ));
        }
    };
    Ok(IndexNode {
        path,
        kind,
        stamp: FileStamp { size, modified },
    })
}

fn read_nodes(conn: &Connection, sql: &str) -> Result<Vec<IndexNode>, IndexStoreError> {
    let mut statement = conn.prepare(sql).map_err(sqlite_err)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })
        .map_err(sqlite_err)?;
    let mut nodes = Vec::new();
    for row in rows {
        let (path, kind, size, mtime_secs, mtime_nanos) = row.map_err(sqlite_err)?;
        nodes.push(decode_node(path, kind, size, mtime_secs, mtime_nanos)?);
    }
    Ok(nodes)
}

fn read_paths(conn: &Connection, sql: &str) -> Result<Vec<PathBuf>, IndexStoreError> {
    let mut statement = conn.prepare(sql).map_err(sqlite_err)?;
    let rows = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .map_err(sqlite_err)?;
    let mut paths = Vec::new();
    for row in rows {
        let bytes = row.map_err(sqlite_err)?;
        let path = PathBuf::from(bytes_to_os_string(&bytes)?);
        validate_relative(&path, true)?;
        paths.push(path);
    }
    Ok(paths)
}

type CheckpointRow = (u64, ScanCoverage, u64, u64, u64, u64);

fn read_checkpoint_row(conn: &Connection) -> Result<Option<CheckpointRow>, IndexStoreError> {
    let row = conn
        .query_row(
            "SELECT generation, coverage, directories, files, errors, skipped FROM checkpoint WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sqlite_err)?;
    row.map(
        |(generation, coverage, directories, files, errors, skipped)| {
            let coverage = match coverage {
                COVERAGE_BUILDING => ScanCoverage::Building,
                COVERAGE_DEGRADED => ScanCoverage::Degraded,
                COVERAGE_COMPLETE => {
                    return Err(IndexStoreError::Corrupt(
                        "a stored checkpoint cannot have Complete coverage".into(),
                    ));
                }
                other => {
                    return Err(IndexStoreError::Corrupt(format!(
                        "unknown checkpoint coverage {other}"
                    )));
                }
            };
            Ok((
                u64::try_from(generation)
                    .map_err(|_| IndexStoreError::Corrupt("negative generation".into()))?,
                coverage,
                u64::try_from(directories)
                    .map_err(|_| IndexStoreError::Corrupt("negative directory count".into()))?,
                u64::try_from(files)
                    .map_err(|_| IndexStoreError::Corrupt("negative file count".into()))?,
                u64::try_from(errors)
                    .map_err(|_| IndexStoreError::Corrupt("negative error count".into()))?,
                u64::try_from(skipped)
                    .map_err(|_| IndexStoreError::Corrupt("negative skip count".into()))?,
            ))
        },
    )
    .transpose()
}

fn load_locked(conn: &Connection) -> Result<StoredIndex, IndexStoreError> {
    let active = match meta_get_u64(conn, META_ACTIVE_GENERATION)? {
        Some(generation) => {
            let nodes = read_nodes(
                conn,
                "SELECT path, kind, size, mtime_secs, mtime_nanos FROM active_nodes",
            )?;
            let snapshot = LibrarySnapshot { generation, nodes };
            snapshot.validate()?;
            Some(snapshot)
        }
        None => {
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM active_nodes", [], |row| row.get(0))
                .map_err(sqlite_err)?;
            if count != 0 {
                return Err(IndexStoreError::Corrupt(
                    "active nodes without an active generation".into(),
                ));
            }
            None
        }
    };
    let checkpoint = match read_checkpoint_row(conn)? {
        Some((generation, coverage, directories, files, errors, skipped)) => {
            let checkpoint = ScanCheckpoint {
                generation,
                coverage,
                working: read_nodes(
                    conn,
                    &format!(
                        "SELECT path, kind, size, mtime_secs, mtime_nanos FROM checkpoint_nodes WHERE scope = {SCOPE_WORKING}"
                    ),
                )?,
                retained: read_nodes(
                    conn,
                    &format!(
                        "SELECT path, kind, size, mtime_secs, mtime_nanos FROM checkpoint_nodes WHERE scope = {SCOPE_RETAINED}"
                    ),
                )?,
                remaining: read_paths(
                    conn,
                    &format!("SELECT path FROM checkpoint_paths WHERE scope = {SCOPE_REMAINING}"),
                )?,
                visited: read_paths(
                    conn,
                    &format!("SELECT path FROM checkpoint_paths WHERE scope = {SCOPE_VISITED}"),
                )?,
                authoritative: read_paths(
                    conn,
                    &format!(
                        "SELECT path FROM checkpoint_paths WHERE scope = {SCOPE_AUTHORITATIVE}"
                    ),
                )?,
                directories,
                files,
                errors,
                skipped,
            };
            checkpoint.validate()?;
            Some(checkpoint)
        }
        None => None,
    };
    Ok(StoredIndex { active, checkpoint })
}

fn clear_checkpoint(conn: &Connection) -> Result<(), IndexStoreError> {
    conn.execute("DELETE FROM checkpoint_paths", [])
        .map_err(sqlite_err)?;
    conn.execute("DELETE FROM checkpoint_nodes", [])
        .map_err(sqlite_err)?;
    conn.execute("DELETE FROM checkpoint", [])
        .map_err(sqlite_err)?;
    Ok(())
}

fn coverage_code(coverage: ScanCoverage) -> i64 {
    match coverage {
        ScanCoverage::Building => COVERAGE_BUILDING,
        ScanCoverage::Complete => COVERAGE_COMPLETE,
        ScanCoverage::Degraded => COVERAGE_DEGRADED,
    }
}

fn write_checkpoint(conn: &Connection, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
    // A late worker may finish after a newer allocation or after this generation published.
    // Accept the call but never replace newer recovery state or resurrect a Complete generation.
    if replacement_is_stale(conn, value.generation)? {
        return Ok(());
    }
    clear_checkpoint(conn)?;
    conn.execute(
        "INSERT INTO checkpoint (id, generation, coverage, directories, files, errors, skipped)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            as_i64(value.generation, "generation")?,
            coverage_code(value.coverage),
            as_i64(value.directories, "directory count")?,
            as_i64(value.files, "file count")?,
            as_i64(value.errors, "error count")?,
            as_i64(value.skipped, "skip count")?,
        ],
    )
    .map_err(sqlite_err)?;
    let mut seen_nodes: HashSet<(i64, &OsStr)> = HashSet::new();
    for (scope, nodes) in [
        (SCOPE_WORKING, &value.working),
        (SCOPE_RETAINED, &value.retained),
    ] {
        for node in nodes {
            if !seen_nodes.insert((scope, node.path.as_os_str())) {
                return Err(IndexStoreError::Corrupt(format!(
                    "duplicate checkpoint node path: {}",
                    node.path.display()
                )));
            }
            insert_node(conn, NodeSink::Checkpoint(scope), node)?;
        }
    }
    let mut seen_paths: HashSet<(i64, &OsStr)> = HashSet::new();
    for (scope, paths) in [
        (SCOPE_REMAINING, &value.remaining),
        (SCOPE_VISITED, &value.visited),
        (SCOPE_AUTHORITATIVE, &value.authoritative),
    ] {
        for path in paths {
            if !seen_paths.insert((scope, path.as_os_str())) {
                return Err(IndexStoreError::Corrupt(format!(
                    "duplicate checkpoint queue path: {}",
                    path.display()
                )));
            }
            let path_bytes = os_str_bytes(path.as_os_str());
            conn.execute(
                "INSERT INTO checkpoint_paths (scope, path) VALUES (?1, ?2)",
                params![scope, path_bytes.as_ref()],
            )
            .map_err(sqlite_err)?;
        }
    }
    Ok(())
}

fn write_active(conn: &Connection, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
    conn.execute("DELETE FROM active_nodes", [])
        .map_err(sqlite_err)?;
    let mut seen: HashSet<&OsStr> = HashSet::new();
    for node in &value.nodes {
        if !seen.insert(node.path.as_os_str()) {
            return Err(IndexStoreError::Corrupt(format!(
                "duplicate active node path: {}",
                node.path.display()
            )));
        }
        insert_node(conn, NodeSink::Active, node)?;
    }
    meta_put_u64(conn, META_ACTIVE_GENERATION, value.generation)
}

/// Keeps the reported generation monotonic: it only ever grows, including when older metadata is
/// missing or lags behind the active/checkpoint state.
fn bump_generation(conn: &Connection, generation: u64) -> Result<(), IndexStoreError> {
    let recorded = meta_get_u64(conn, META_GENERATION)?.unwrap_or(0);
    let next = recorded.max(generation_floor(conn)?).max(generation);
    if next != recorded {
        meta_put_u64(conn, META_GENERATION, next)?;
    }
    Ok(())
}

/// A SQLite-backed store. Cheap metadata queries read single rows; `load` reads all nodes
/// inside one read transaction on the calling (worker) thread.
pub(crate) struct SqliteIndexStore {
    conn: Mutex<Connection>,
    health: Mutex<IndexPersistence>,
    generation: AtomicU64,
    /// Reindex-only facet namespace. Normal scans never advance it, so restart hits remain valid.
    facet_generation: AtomicU64,
}

impl std::fmt::Debug for SqliteIndexStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SqliteIndexStore")
            .field("health", &self.persistence())
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .field(
                "facet_generation",
                &self.facet_generation.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl SqliteIndexStore {
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn mark_unavailable(&self) {
        *self
            .health
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = IndexPersistence::Unavailable;
    }

    fn remember_generation(&self, generation: u64) -> u64 {
        self.generation.fetch_max(generation, Ordering::SeqCst);
        self.generation.load(Ordering::SeqCst)
    }

    /// The facet generation loaded at open, for the session layer's cross-session floor.
    pub(crate) fn facet_generation(&self) -> u64 {
        self.facet_generation.load(Ordering::SeqCst)
    }

    /// Consistent live backup of the whole database via `VACUUM INTO`. Safe while the source
    /// runs in WAL mode; the destination must not exist yet.
    pub(crate) fn backup_to(&self, destination: &Path) -> Result<(), IndexStoreError> {
        let destination_str = destination.to_str().ok_or_else(|| {
            IndexStoreError::Unavailable(format!(
                "backup destination {} is not valid UTF-8",
                destination.display()
            ))
        })?;
        self.lock()
            .execute("VACUUM INTO ?1", [destination_str])
            .map_err(sqlite_err)?;
        Ok(())
    }
}

impl IndexSnapshotStore for SqliteIndexStore {
    fn generation(&self) -> u64 {
        let conn = self.lock();
        match generation_floor(&conn) {
            Ok(generation) => self.remember_generation(generation),
            Err(_) => {
                // Preserve the allocation floor even if the recorded meta value is damaged.
                let active = meta_get_u64(&conn, META_ACTIVE_GENERATION)
                    .ok()
                    .flatten()
                    .unwrap_or(0);
                let checkpoint = checkpoint_generation(&conn).ok().flatten().unwrap_or(0);
                self.remember_generation(active.max(checkpoint));
                self.mark_unavailable();
                self.generation.load(Ordering::SeqCst)
            }
        }
    }

    fn resume_generation(&self) -> Option<u64> {
        let conn = self.lock();
        match resume_generation_locked(&conn) {
            Ok(generation) => {
                if let Some(generation) = generation {
                    self.remember_generation(generation);
                }
                generation
            }
            Err(_) => {
                self.mark_unavailable();
                None
            }
        }
    }

    fn persistence(&self) -> IndexPersistence {
        *self
            .health
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        let result = (|| {
            let conn = self.lock();
            let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
            let stored = load_locked(&tx)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(stored)
        })();
        if result.is_err() {
            self.mark_unavailable();
        }
        result
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        value.validate()?;
        let result = (|| {
            let conn = self.lock();
            let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
            write_checkpoint(&tx, value)?;
            bump_generation(&tx, value.generation)?;
            tx.commit().map_err(sqlite_err)
        })();
        if result.is_err() {
            self.mark_unavailable();
        } else {
            self.remember_generation(value.generation);
        }
        result
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        value.validate()?;
        let result = (|| {
            let conn = self.lock();
            let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
            // Publishing replaces both active nodes and recovery state. Ignore a stale generation
            // as one transaction so it cannot clear a newer checkpoint either.
            if replacement_is_stale(&tx, value.generation)? {
                return Ok(());
            }
            write_active(&tx, value)?;
            clear_checkpoint(&tx)?;
            bump_generation(&tx, value.generation)?;
            tx.commit().map_err(sqlite_err)
        })();
        if result.is_err() {
            self.mark_unavailable();
        } else {
            self.remember_generation(value.generation);
        }
        result
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum StoreKind {
    RootLocal,
    Xdg,
}

impl StoreKind {
    fn health(self) -> IndexPersistence {
        match self {
            StoreKind::RootLocal => IndexPersistence::RootLocal,
            StoreKind::Xdg => IndexPersistence::XdgFallback,
        }
    }
}

/// Why a store could not be opened. All variants leave existing files untouched and make the
/// selection fall back with a warning.
#[derive(Debug)]
pub(crate) enum OpenError {
    /// Unknown or user-created paths: never overwritten.
    Unknown(String),
    /// Newer schema/filter/encoding versions: bypassed, untouched.
    Unsupported(String),
    /// An XDG database keyed to a different root: bypassed, untouched.
    Collision(String),
    /// Creation or I/O failure.
    Failed(String),
}

impl OpenError {
    pub(crate) fn warning(&self) -> String {
        match self {
            Self::Unknown(reason) => format!("ignoring unknown index store path: {reason}"),
            Self::Unsupported(reason) => format!("bypassing newer index store: {reason}"),
            Self::Collision(reason) => format!("bypassing index store of another root: {reason}"),
            Self::Failed(reason) => format!("index store unavailable: {reason}"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct OpenedStore {
    pub(crate) store: SqliteIndexStore,
    /// Informational notice, e.g. a quarantine or migration that happened during open.
    pub(crate) notice: Option<String>,
}

enum Existing {
    Open(SqliteIndexStore, Option<String>),
    /// App-owned but unusable content: quarantine and rebuild.
    Rebuild {
        tag: &'static str,
        reason: String,
    },
    /// Leave untouched and bypass.
    Bypass(OpenError),
}

/// Opens the root-local store at `<root>/.samplebrowser/index.sqlite`.
pub(crate) fn open_root_local(root: &Path) -> Result<OpenedStore, OpenError> {
    if !root.is_dir() {
        return Err(OpenError::Failed(format!(
            "root {} is not a directory",
            root.display()
        )));
    }
    let dir = root.join(ROOT_LOCAL_DIR);
    ensure_owned_dir(&dir)?;
    open_database(&dir.join(ROOT_LOCAL_DB), StoreKind::RootLocal, root)
}

/// Opens the XDG store for `root` below `xdg_dir`, keyed by the raw-root SHA-256 `key`.
pub(crate) fn open_xdg(xdg_dir: &Path, root: &Path, key: &str) -> Result<OpenedStore, OpenError> {
    let dir = xdg_dir.join(XDG_STORE_DIR);
    ensure_owned_dir(&dir)?;
    open_database(&dir.join(format!("{key}.sqlite")), StoreKind::Xdg, root)
}

/// The root-local database path, for recovery-state classification outside the open path.
pub(crate) fn root_local_db_path(root: &Path) -> PathBuf {
    root.join(ROOT_LOCAL_DIR).join(ROOT_LOCAL_DB)
}

/// The XDG database path for `key`, for recovery-state classification outside the open path.
pub(crate) fn xdg_db_path(xdg_dir: &Path, key: &str) -> PathBuf {
    xdg_dir.join(XDG_STORE_DIR).join(format!("{key}.sqlite"))
}

/// Which recovery sidecar (`-wal`/`-shm`/`-journal`) exists next to `path`, if any.
///
/// Used to route the open flow (ADR-0050): with recovery state present the read-only probe
/// is skipped and the store is opened read-write so SQLite recovers natively; without it the
/// read-only probe guards newer/foreign stores before any write. A symlinked sidecar counts
/// as present; the open paths reject symlinked sidecars separately.
pub(crate) fn recovery_sidecar_present(path: &Path) -> Result<Option<&'static str>, OpenError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        match fs::symlink_metadata(Path::new(&sidecar)) {
            Ok(_) => return Ok(Some(suffix)),
            // NotFound: no sidecar. NotADirectory: a path component is a plain file, so no
            // sidecar can exist either; the open path reports the real problem.
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => {
                return Err(OpenError::Failed(format!(
                    "cannot stat {}: {error}",
                    PathBuf::from(sidecar).display()
                )));
            }
        }
    }
    Ok(None)
}

/// Rejects a symbolic link at an app-owned path before any follow-up metadata or I/O operation.
/// Missing paths are fine; the caller's normal creation/existence handling decides what to do.
fn ensure_not_symlink(path: &Path) -> Result<(), OpenError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(OpenError::Unknown(format!(
            "{} is a symbolic link; leaving it untouched",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(OpenError::Failed(format!(
            "cannot stat {}: {error}",
            path.display()
        ))),
    }
}

fn ensure_no_symlink_sidecars(path: &Path) -> Result<(), OpenError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        ensure_not_symlink(Path::new(&sidecar))?;
    }
    Ok(())
}

fn ensure_no_recovery_sidecars(path: &Path, suffixes: &[&str]) -> Result<(), OpenError> {
    for suffix in suffixes {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        match fs::symlink_metadata(&sidecar) {
            Ok(_) => {
                return Err(OpenError::Failed(format!(
                    "cannot safely use {} while {} exists; leaving recovery state untouched",
                    path.display(),
                    sidecar.display()
                )));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(OpenError::Failed(format!(
                    "cannot stat {}: {error}",
                    sidecar.display()
                )));
            }
        }
    }
    Ok(())
}

/// Ensures `dir` is owned by the app: created with our marker when missing, validated when
/// present. Unknown or user-created paths are never overwritten.
fn ensure_owned_dir(dir: &Path) -> Result<(), OpenError> {
    ensure_not_symlink(dir)?;
    let marker = dir.join(MARKER_FILE);
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {
            ensure_not_symlink(&marker)?;
            match fs::read(&marker) {
                Ok(content) if content == MARKER_CONTENT => Ok(()),
                Ok(_) => Err(OpenError::Unknown(format!(
                    "{} holds a foreign marker; leaving it untouched",
                    marker.display()
                ))),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    Err(OpenError::Unknown(format!(
                        "{} exists without the app marker; leaving it untouched",
                        dir.display()
                    )))
                }
                Err(error) => Err(OpenError::Failed(format!(
                    "cannot read {}: {error}",
                    marker.display()
                ))),
            }
        }
        Ok(_) => Err(OpenError::Unknown(format!(
            "{} exists and is not a directory; leaving it untouched",
            dir.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|error| {
                OpenError::Failed(format!("cannot create {}: {error}", dir.display()))
            })?;
            write_marker(&marker)
        }
        Err(error) => Err(OpenError::Failed(format!(
            "cannot stat {}: {error}",
            dir.display()
        ))),
    }
}

fn write_marker(marker: &Path) -> Result<(), OpenError> {
    // create_new never overwrites an existing, possibly user-created marker.
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            ensure_not_symlink(marker)?;
            return match fs::read(marker) {
                Ok(content) if content == MARKER_CONTENT => Ok(()),
                _ => Err(OpenError::Unknown(format!(
                    "{} appeared during creation and is not ours; leaving it untouched",
                    marker.display()
                ))),
            };
        }
        Err(error) => {
            return Err(OpenError::Failed(format!(
                "cannot create {}: {error}",
                marker.display()
            )));
        }
    };
    file.write_all(MARKER_CONTENT)
        .map_err(|error| OpenError::Failed(format!("cannot write {}: {error}", marker.display())))
}

fn open_database(path: &Path, kind: StoreKind, root: &Path) -> Result<OpenedStore, OpenError> {
    ensure_not_symlink(path)?;
    ensure_no_symlink_sidecars(path)?;
    match fs::symlink_metadata(path) {
        Ok(_) => match open_existing(path, kind, root)? {
            Existing::Open(store, notice) => Ok(OpenedStore { store, notice }),
            Existing::Bypass(error) => Err(error),
            Existing::Rebuild { tag, reason } => {
                let quarantined = quarantine(path, tag)?;
                let OpenedStore { store, .. } = create_fresh(path, kind, root)?;
                Ok(OpenedStore {
                    store,
                    notice: Some(format!(
                        "{reason}; quarantined the old file at {} and rebuilt an empty index",
                        quarantined.display()
                    )),
                })
            }
        },
        Err(error) if error.kind() == ErrorKind::NotFound => create_fresh(path, kind, root),
        Err(error) => Err(OpenError::Failed(format!(
            "cannot stat {}: {error}",
            path.display()
        ))),
    }
}

fn open_read_only(path: &Path) -> Result<Connection, rusqlite::Error> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

fn open_read_write(path: &Path, create: bool) -> Result<Connection, rusqlite::Error> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    Connection::open_with_flags(path, flags)
}

/// The read-only probe's verdict on an existing database, before any read-write open.
enum Probe {
    /// An accepted schema version with matching filter/encoding and no root collision.
    Open(u64),
    /// App-owned but unusable content: a write session quarantines and rebuilds.
    Rebuild { tag: &'static str, reason: String },
    /// Leave untouched and bypass.
    Bypass(OpenError),
}

/// Probes an existing database read-only: schema version, XDG root collision, and
/// filter/encoding versions. Nothing here may write; a newer or foreign database must not
/// gain sidecars or recover a hot journal merely because a client inspected it.
fn probe_existing(
    conn: &Connection,
    path: &Path,
    kind: StoreKind,
    root: &Path,
) -> Result<Probe, OpenError> {
    // Probe the schema version. The error decides between "app-owned but corrupt" (rebuild),
    // "not our database" (bypass untouched) and real I/O failures.
    let schema_version = {
        let probe = conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [META_SCHEMA_VERSION],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional();
        match probe {
            Ok(Some(bytes)) => match decode_u64_bytes(&bytes) {
                Ok(version) => version,
                Err(_) => {
                    return Ok(Probe::Rebuild {
                        tag: "corrupt",
                        reason: format!("{} has a malformed schema version", path.display()),
                    });
                }
            },
            Ok(None) => {
                return Ok(Probe::Bypass(OpenError::Unknown(format!(
                    "{} is not an app index database; leaving it untouched",
                    path.display()
                ))));
            }
            Err(rusqlite::Error::SqliteFailure(ref code, _))
                if matches!(
                    code.code,
                    ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt
                ) =>
            {
                return Ok(Probe::Rebuild {
                    tag: "corrupt",
                    reason: format!("{} is not a readable SQLite database", path.display()),
                });
            }
            Err(rusqlite::Error::SqliteFailure(_, Some(ref message)))
                if message.contains("no such table") =>
            {
                return Ok(Probe::Bypass(OpenError::Unknown(format!(
                    "{} has no index meta table; leaving it untouched",
                    path.display()
                ))));
            }
            Err(error) => {
                return Err(OpenError::Failed(format!(
                    "cannot read {}: {error}",
                    path.display()
                )));
            }
        }
    };

    match schema_version {
        version if version > SCHEMA_VERSION => {
            return Ok(Probe::Bypass(OpenError::Unsupported(format!(
                "schema {version} in {} is newer than the supported {SCHEMA_VERSION}; leaving it untouched",
                path.display()
            ))));
        }
        SCHEMA_VERSION_V1 | SCHEMA_VERSION_V2 | SCHEMA_VERSION_V3 | SCHEMA_VERSION_V4
        | SCHEMA_VERSION => {}
        version => {
            return Ok(Probe::Bypass(OpenError::Unknown(format!(
                "unrecognized schema {version} in {}; leaving it untouched",
                path.display()
            ))));
        }
    }

    if kind == StoreKind::Xdg {
        // The raw root in meta detects SHA-256 key collisions; a mismatch is never overwritten.
        match meta_get(conn, META_ROOT) {
            Ok(Some(stored)) if stored.as_slice() == os_str_bytes(root.as_os_str()).as_ref() => {}
            Ok(Some(_)) => {
                return Ok(Probe::Bypass(OpenError::Collision(format!(
                    "{} belongs to a different root; leaving it untouched",
                    path.display()
                ))));
            }
            Ok(None) => {
                return Ok(Probe::Bypass(OpenError::Collision(format!(
                    "{} records no root; leaving it untouched",
                    path.display()
                ))));
            }
            Err(error) => {
                return Err(OpenError::Failed(format!(
                    "cannot read the root recorded in {}: {error}",
                    path.display()
                )));
            }
        }
    }

    // v1 predates these keys and receives them during migration. For v2+, reject newer or
    // invalidated stores before the read-write connection is opened.
    if schema_version >= SCHEMA_VERSION_V2 {
        match check_filter_encoding(conn, path) {
            Ok(()) => {}
            Err(Existing::Bypass(error)) => return Ok(Probe::Bypass(error)),
            Err(Existing::Rebuild { tag, reason }) => {
                return Ok(Probe::Rebuild { tag, reason });
            }
            Err(Existing::Open(..)) => unreachable!("a filter/encoding check never opens"),
        }
    }
    if schema_version == SCHEMA_VERSION_V1 {
        match check_v1_filter_encoding(conn, path) {
            Ok(()) => {}
            Err(Existing::Bypass(error)) => return Ok(Probe::Bypass(error)),
            Err(Existing::Rebuild { tag, reason }) => {
                return Ok(Probe::Rebuild { tag, reason });
            }
            Err(Existing::Open(..)) => unreachable!("a filter/encoding check never opens"),
        }
    }
    Ok(Probe::Open(schema_version))
}

fn open_existing(path: &Path, kind: StoreKind, root: &Path) -> Result<Existing, OpenError> {
    // Crash-left recovery state (WAL sidecars or a hot rollback journal) is recovered
    // natively by SQLite on a read-write open (ADR-0050); the application no longer bypasses
    // it, which removes the permanent-fallback failure mode. The read-only probe guards the
    // clean case: a newer or foreign database is bypassed before any read-write open touches
    // it. When recovery state is present, or the probe cannot read (a hot journal needs write
    // access to recover), the store is opened read-write directly — but only over a valid
    // SQLite header, so corrupt files and their recovery state stay untouched — and the
    // version is validated on that connection before any application-level write.
    let recovering = recovery_sidecar_present(path)?.is_some();
    if !recovering && let Ok(conn) = open_read_only(path) {
        let probed = probe_existing(&conn, path, kind, root);
        drop(conn);
        match probed {
            Ok(Probe::Open(version)) => {
                return open_read_write_validated(path, kind, root, Some(version), false);
            }
            Ok(Probe::Rebuild { tag, reason }) => {
                return Ok(Existing::Rebuild { tag, reason });
            }
            Ok(Probe::Bypass(error)) => return Ok(Existing::Bypass(error)),
            // Probe I/O error: the read-write open below re-validates authoritatively.
            Err(_) => {}
        }
    }
    // No usable read-only probe (recovery state present, or the probe failed): the
    // read-write open below re-validates authoritatively.
    if !has_sqlite_header(path) {
        return Err(OpenError::Failed(format!(
            "{} is not a readable SQLite database; leaving it and its recovery state untouched",
            path.display()
        )));
    }
    open_read_write_validated(path, kind, root, None, recovering)
}

/// Opens read-write, letting SQLite recover any crash-left state natively, then validates
/// the schema/filter/encoding versions on that connection before any application-level
/// write (migration, generation reconcile, journal-mode configure). `probed_version` is the
/// version an earlier read-only probe already validated in the clean case.
fn open_read_write_validated(
    path: &Path,
    kind: StoreKind,
    root: &Path,
    probed_version: Option<u64>,
    recovering: bool,
) -> Result<Existing, OpenError> {
    let conn = open_read_write(path, false)
        .map_err(|error| OpenError::Failed(format!("cannot open {}: {error}", path.display())))?;
    let schema_version = match probed_version {
        Some(version) => version,
        None => match probe_existing(&conn, path, kind, root) {
            Ok(Probe::Open(version)) => version,
            Ok(Probe::Rebuild { tag, reason }) => {
                drop(conn);
                return Ok(Existing::Rebuild { tag, reason });
            }
            Ok(Probe::Bypass(error)) => {
                drop(conn);
                return Ok(Existing::Bypass(error));
            }
            Err(error) => {
                drop(conn);
                return Err(error);
            }
        },
    };
    let store = SqliteIndexStore {
        conn: Mutex::new(conn),
        health: Mutex::new(kind.health()),
        generation: AtomicU64::new(0),
        facet_generation: AtomicU64::new(0),
    };
    let mut notice = recovering.then(|| {
        format!(
            "recovered crash-left state in {} natively (ADR-0050)",
            path.display()
        )
    });
    if schema_version != SCHEMA_VERSION {
        let migration = migrate_to_current(&store, path, schema_version)?;
        notice = Some(match notice {
            Some(existing) => format!("{existing}; {migration}"),
            None => migration,
        });
    }

    let conn = store.lock();
    if schema_version == SCHEMA_VERSION_V1
        && let Err(existing) = check_filter_encoding(&conn, path)
    {
        return Ok(existing);
    }
    if let Err(existing) = reconcile_generation(&conn, path) {
        return Ok(existing);
    }
    match meta_get_u64(&conn, META_FACET_GENERATION) {
        Ok(generation) => {
            store
                .facet_generation
                .store(generation.unwrap_or(0), Ordering::Relaxed);
        }
        Err(error) => {
            return Ok(Existing::Rebuild {
                tag: "corrupt",
                reason: format!(
                    "{} has invalid facet generation metadata: {error}",
                    path.display()
                ),
            });
        }
    }
    configure(&conn, path)?;
    drop(conn);
    Ok(Existing::Open(store, notice))
}

fn check_filter_encoding(conn: &Connection, path: &Path) -> Result<(), Existing> {
    let filter = probe_version(conn, META_FILTER_VERSION, path)?;
    let encoding = probe_version(conn, META_ENCODING_VERSION, path)?;
    check_filter_encoding_values(filter, encoding, path)
}

fn check_v1_filter_encoding(conn: &Connection, path: &Path) -> Result<(), Existing> {
    // Missing keys are normal for v1 and are filled by migration. Present newer/invalid values
    // are decided before the migration backup or schema write, just like v2.
    let filter = probe_v1_version(conn, META_FILTER_VERSION, FILTER_VERSION, path)?;
    let encoding = probe_v1_version(conn, META_ENCODING_VERSION, ENCODING_VERSION, path)?;
    check_filter_encoding_values(filter, encoding, path)
}

fn probe_v1_version(
    conn: &Connection,
    key: &str,
    default: u64,
    path: &Path,
) -> Result<u64, Existing> {
    match meta_get_u64(conn, key) {
        Ok(version) => Ok(version.unwrap_or(default)),
        Err(_) => Err(Existing::Rebuild {
            tag: "corrupt",
            reason: format!("{} has a malformed {key}", path.display()),
        }),
    }
}

fn check_filter_encoding_values(filter: u64, encoding: u64, path: &Path) -> Result<(), Existing> {
    if filter > FILTER_VERSION || encoding > ENCODING_VERSION {
        return Err(Existing::Bypass(OpenError::Unsupported(format!(
            "filter {filter}/encoding {encoding} in {} are newer than the supported {FILTER_VERSION}/{ENCODING_VERSION}; leaving it untouched",
            path.display()
        ))));
    }
    if filter != FILTER_VERSION || encoding != ENCODING_VERSION {
        return Err(Existing::Rebuild {
            tag: "invalid",
            reason: format!(
                "filter {filter}/encoding {encoding} in {} do not match the supported {FILTER_VERSION}/{ENCODING_VERSION}",
                path.display()
            ),
        });
    }
    Ok(())
}

fn probe_version(conn: &Connection, key: &str, path: &Path) -> Result<u64, Existing> {
    match meta_get_u64(conn, key) {
        Ok(version) => Ok(version.unwrap_or(0)),
        Err(_) => Err(Existing::Rebuild {
            tag: "corrupt",
            reason: format!("{} has a malformed {key}", path.display()),
        }),
    }
}

fn checkpoint_generation(conn: &Connection) -> Result<Option<u64>, IndexStoreError> {
    conn.query_row(
        "SELECT generation FROM checkpoint WHERE id = 1",
        [],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map_err(sqlite_err)?
    .map(|generation| {
        u64::try_from(generation)
            .map_err(|_| IndexStoreError::Corrupt("negative checkpoint generation".into()))
    })
    .transpose()
}

/// The greatest generation represented by metadata or a stored traversal. This is the allocation
/// floor; a missing/older meta value must never make the adapter reuse an older generation.
fn generation_floor(conn: &Connection) -> Result<u64, IndexStoreError> {
    let recorded = meta_get_u64(conn, META_GENERATION)?.unwrap_or(0);
    let active = meta_get_u64(conn, META_ACTIVE_GENERATION)?.unwrap_or(0);
    let checkpoint = checkpoint_generation(conn)?.unwrap_or(0);
    Ok(recorded.max(active).max(checkpoint))
}

/// A replacement is current only while it advances the floor or replaces the same unpublished
/// Building checkpoint during resume. Equality with an active Complete generation, a terminal
/// Degraded checkpoint, or a recorded allocation without a matching Building checkpoint is late
/// and must not replace state or make that generation resumable.
fn replacement_is_stale(conn: &Connection, generation: u64) -> Result<bool, IndexStoreError> {
    let recorded = meta_get_u64(conn, META_GENERATION)?.unwrap_or(0);
    let active = meta_get_u64(conn, META_ACTIVE_GENERATION)?.unwrap_or(0);
    let checkpoint = conn
        .query_row(
            "SELECT generation, coverage FROM checkpoint WHERE id = 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(sqlite_err)?
        .map(|(generation, coverage)| {
            u64::try_from(generation)
                .map(|generation| (generation, coverage))
                .map_err(|_| IndexStoreError::Corrupt("negative checkpoint generation".into()))
        })
        .transpose()?;
    let checkpoint_generation = checkpoint.as_ref().map_or(0, |(generation, _)| *generation);
    let floor = recorded.max(active).max(checkpoint_generation);
    let matching_building = checkpoint.as_ref().is_some_and(|(checkpoint, coverage)| {
        *checkpoint == generation && *coverage == COVERAGE_BUILDING
    });
    let matching_terminal = checkpoint
        .as_ref()
        .is_some_and(|(checkpoint, _)| *checkpoint == generation)
        && !matching_building;
    Ok(generation < floor
        || generation <= active
        || matching_terminal
        || (generation == recorded && !matching_building))
}

fn resume_generation_locked(conn: &Connection) -> Result<Option<u64>, IndexStoreError> {
    let recorded = meta_get_u64(conn, META_GENERATION)?.unwrap_or(0);
    let active = meta_get_u64(conn, META_ACTIVE_GENERATION)?.unwrap_or(0);
    let checkpoint = checkpoint_generation(conn)?.unwrap_or(0);
    let building = conn
        .query_row(
            "SELECT generation FROM checkpoint WHERE id = 1 AND coverage = ?1",
            [COVERAGE_BUILDING],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(sqlite_err)?
        .map(|generation| {
            u64::try_from(generation)
                .map_err(|_| IndexStoreError::Corrupt("negative checkpoint generation".into()))
        })
        .transpose()?;
    let floor = recorded.max(active).max(checkpoint);
    Ok(building.filter(|generation| *generation == floor && *generation > active))
}

fn reconcile_generation(conn: &Connection, path: &Path) -> Result<(), Existing> {
    let corrupt = |reason: String| Existing::Rebuild {
        tag: "corrupt",
        reason: format!(
            "{} has invalid generation metadata: {reason}",
            path.display()
        ),
    };
    let floor = generation_floor(conn).map_err(|error| corrupt(error.to_string()))?;
    let recorded =
        meta_get_u64(conn, META_GENERATION).map_err(|error| corrupt(error.to_string()))?;
    if recorded.is_none_or(|generation| generation < floor) {
        meta_put_u64(conn, META_GENERATION, floor).map_err(|error| corrupt(error.to_string()))?;
    }
    Ok(())
}

fn create_fresh(path: &Path, kind: StoreKind, root: &Path) -> Result<OpenedStore, OpenError> {
    ensure_not_symlink(path)?;
    ensure_no_symlink_sidecars(path)?;
    ensure_no_recovery_sidecars(path, &["-wal", "-shm", "-journal"])?;
    let conn = open_read_write(path, true)
        .map_err(|error| OpenError::Failed(format!("cannot create {}: {error}", path.display())))?;
    let store = SqliteIndexStore {
        conn: Mutex::new(conn),
        health: Mutex::new(kind.health()),
        generation: AtomicU64::new(0),
        facet_generation: AtomicU64::new(0),
    };
    let result = (|| -> Result<(), IndexStoreError> {
        let conn = store.lock();
        let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
        tx.execute_batch(SCHEMA_V5_DDL).map_err(sqlite_err)?;
        meta_put_u64(&tx, META_SCHEMA_VERSION, SCHEMA_VERSION)?;
        meta_put_u64(&tx, META_FILTER_VERSION, FILTER_VERSION)?;
        meta_put_u64(&tx, META_ENCODING_VERSION, ENCODING_VERSION)?;
        meta_put_u64(&tx, META_GENERATION, 0)?;
        meta_put_u64(&tx, META_FACET_GENERATION, 0)?;
        if kind == StoreKind::Xdg {
            // The raw root detects key collisions; root-local meta never persists the root.
            let root_bytes = os_str_bytes(root.as_os_str());
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![META_ROOT, root_bytes.as_ref()],
            )
            .map_err(sqlite_err)?;
        }
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    })();
    if let Err(error) = result {
        // Leave no half-initialized database behind; the caller verified the path did not exist.
        drop(store);
        remove_with_sidecars(path);
        return Err(OpenError::Failed(format!(
            "cannot initialize {}: {error}",
            path.display()
        )));
    }
    configure(&store.lock(), path)?;
    Ok(OpenedStore {
        store,
        notice: None,
    })
}

/// The first 16 bytes of every SQLite database file.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// The journal mode a database on this filesystem should use (ADR-0050). WAL needs a
/// shared-memory wal-index whose coherence network filesystems do not provide; the rollback
/// journal coordinates through file locks alone, which NFS/CIFS honor. Measured on an NFSv4
/// mount: session opens cost 0.8 ms in delete mode vs 7.9 ms in WAL, and crash recovery is
/// automatic in both, but only delete mode recovers without leaving permanent sidecars.
#[cfg(unix)]
fn desired_journal_mode(db_path: &Path) -> &'static str {
    match filesystem_magic(db_path) {
        Some(magic) if is_network_filesystem(magic) => "delete",
        _ => "wal",
    }
}

#[cfg(not(unix))]
fn desired_journal_mode(_db_path: &Path) -> &'static str {
    // No statfs on Windows; network drives keep WAL (same limitation as before ADR-0050).
    "wal"
}

#[cfg(unix)]
fn filesystem_magic(path: &Path) -> Option<i64> {
    use std::os::unix::ffi::OsStrExt;
    // statfs needs an existing path; the database's parent directory always exists here.
    let dir = path.parent()?;
    let c_path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c_path is a valid NUL-terminated string and stat points to writable memory.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    (rc == 0).then_some(stat.f_type as i64)
}

#[cfg(unix)]
fn is_network_filesystem(magic: i64) -> bool {
    matches!(
        magic,
        0x6969     // NFS
        | 0xFF534D42 // CIFS
        | 0xFE534D42 // SMB2
        | 0x01021997 // 9P
        | 0x00C36400 // Ceph
        | 0x5346414F // AFS
        | 0x73757245 // CODA
        | 0x564C // NCP
    )
}

/// True when the file starts with the SQLite header. Reads plain bytes, so it never
/// triggers SQLite recovery or creates sidecars; used to keep corrupt files untouched
/// when recovery state is present.
fn has_sqlite_header(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    file.read_exact(&mut header).is_ok() && &header == SQLITE_HEADER
}

/// WAL gives consistent live backups (`VACUUM INTO`) and readers that never block the writer.
/// On media that cannot create the -wal file SQLite silently stays in delete mode. The mode
/// is chosen per filesystem (ADR-0050) and converted if the file last saw a different one;
/// the conversion runs under the caller's interprocess lock.
fn configure(conn: &Connection, db_path: &Path) -> Result<(), OpenError> {
    let desired = desired_journal_mode(db_path);
    let actual: String = conn
        .query_row(&format!("PRAGMA journal_mode = {desired}"), [], |row| {
            row.get(0)
        })
        .map_err(|error| {
            OpenError::Failed(format!("cannot set journal mode {desired}: {error}"))
        })?;
    if actual != desired {
        return Err(OpenError::Failed(format!(
            "cannot set journal mode {desired} on {}: SQLite reports {actual}",
            db_path.display()
        )));
    }
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| OpenError::Failed(format!("cannot set the busy timeout: {error}")))?;
    Ok(())
}

/// Transactional migration to the current schema, preceded by a consistent `VACUUM INTO` backup.
fn migrate_to_current(
    store: &SqliteIndexStore,
    path: &Path,
    from_version: u64,
) -> Result<String, OpenError> {
    let backup = unique_sidecar(path, &format!("pre-v{from_version}"));
    store.backup_to(&backup).map_err(|error| {
        OpenError::Failed(format!(
            "cannot back up {} before migration: {error}",
            path.display()
        ))
    })?;
    let result = (|| -> Result<(), IndexStoreError> {
        let conn = store.lock();
        let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
        // Intermediate v3 DBs may predate the facet generation column. Rebuild just that table
        // and preserve its rows at generation 0, behind the new floor, instead of letting every
        // later prepare fail with `no such column: generation`.
        if from_version == SCHEMA_VERSION_V3
            && !column_exists(&tx, "facets", "generation").map_err(sqlite_err)?
        {
            tx.execute("ALTER TABLE facets RENAME TO facets_v3", [])
                .map_err(sqlite_err)?;
            tx.execute_batch(SCHEMA_V5_DDL).map_err(sqlite_err)?;
            tx.execute(
                "INSERT INTO facets
                 (path, provider, version, kind, generation, size, mtime_secs, mtime_nanos,
                  bpm, basis, confidence, tempo_map)
                 SELECT path, provider, version, kind, 0, size, mtime_secs, mtime_nanos,
                        bpm, basis, confidence, tempo_map
                 FROM facets_v3",
                [],
            )
            .map_err(sqlite_err)?;
            tx.execute("DROP TABLE facets_v3", []).map_err(sqlite_err)?;
        } else {
            // CREATE TABLE IF NOT EXISTS adds any table v1/v2 lacked; compatible tables are kept.
            tx.execute_batch(SCHEMA_V5_DDL).map_err(sqlite_err)?;
        }
        if !column_exists(&tx, "checkpoint", "errors").map_err(sqlite_err)? {
            tx.execute(
                "ALTER TABLE checkpoint ADD COLUMN errors INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(sqlite_err)?;
        }
        if !column_exists(&tx, "checkpoint", "skipped").map_err(sqlite_err)? {
            tx.execute(
                "ALTER TABLE checkpoint ADD COLUMN skipped INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(sqlite_err)?;
        }
        meta_put_u64(&tx, META_SCHEMA_VERSION, SCHEMA_VERSION)?;
        // v1 predates the filter/encoding keys. Filter semantics are unchanged; encoding is
        // handled explicitly below so a newer target decoder never interprets legacy bytes.
        if meta_get_u64(&tx, META_FILTER_VERSION)?.is_none() {
            meta_put_u64(&tx, META_FILTER_VERSION, FILTER_VERSION)?;
        }
        if meta_get_u64(&tx, META_ENCODING_VERSION)?.is_none() {
            // Every legacy v1 writer used encoding v1. Windows v2 is UTF-16LE, so retaining v1
            // makes the post-migration check quarantine old bytes instead of misdecoding them.
            meta_put_u64(&tx, META_ENCODING_VERSION, 1)?;
        }
        // v1 did not require the allocation floor. Derive it from the newest preserved state
        // rather than resetting a database with active/checkpoint generations to zero.
        let recorded = meta_get_u64(&tx, META_GENERATION)?.unwrap_or(0);
        let active = meta_get_u64(&tx, META_ACTIVE_GENERATION)?.unwrap_or(0);
        let checkpoint = checkpoint_generation(&tx)?.unwrap_or(0);
        meta_put_u64(&tx, META_GENERATION, recorded.max(active).max(checkpoint))?;
        let facet_generation = meta_get_u64(&tx, META_FACET_GENERATION)?.unwrap_or(0);
        let minimum_facet_generation = if from_version == SCHEMA_VERSION_V3 {
            1
        } else {
            0
        };
        meta_put_u64(
            &tx,
            META_FACET_GENERATION,
            facet_generation.max(minimum_facet_generation),
        )?;
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    })();
    result.map_err(|error| {
        OpenError::Failed(format!(
            "cannot migrate {} from schema v{from_version}: {error}",
            path.display()
        ))
    })?;
    Ok(format!(
        "migrated {} from schema v{from_version} to v{SCHEMA_VERSION}; backup at {}",
        path.display(),
        backup.display()
    ))
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, rusqlite::Error> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in columns {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A sidecar path next to `path` that does not exist yet, e.g. `index.sqlite.corrupt-<ts>`.
fn unique_sidecar(path: &Path, tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut last = PathBuf::new();
    for attempt in 0..1000u32 {
        let mut name: OsString = path.as_os_str().to_os_string();
        name.push(format!(".{tag}-{stamp}"));
        if attempt > 0 {
            name.push(format!("-{attempt}"));
        }
        let candidate = PathBuf::from(name);
        if !candidate.exists() {
            return candidate;
        }
        last = candidate;
    }
    last
}

/// Renames an app-owned database aside, moving its WAL/SHM/rollback-journal sidecars too so a
/// rebuilt database never recovers a stale log.
fn quarantine(path: &Path, tag: &str) -> Result<PathBuf, OpenError> {
    let destination = unique_sidecar(path, tag);
    fs::rename(path, &destination).map_err(|error| {
        OpenError::Failed(format!(
            "cannot quarantine {} to {}: {error}",
            path.display(),
            destination.display()
        ))
    })?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar: OsString = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.exists() {
            let mut target: OsString = destination.as_os_str().to_os_string();
            target.push(suffix);
            let _ = fs::rename(&sidecar, PathBuf::from(target));
        }
    }
    Ok(destination)
}

fn remove_with_sidecars(path: &Path) {
    let _ = fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar: OsString = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
}

mod facets;

#[cfg(test)]
mod tests;
