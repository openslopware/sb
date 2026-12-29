//! File-persistence adapters (crate `sb-stores`, formerly `sb-shelves`): `ShelfStore` (JSON
//! shelves), `SettingsStore` (TOML config) and `StateStore` (TOML app state); the state file is
//! quarantined like the shelves file.
//!
//! A missing file loads as empty shelves, default settings or missing state slices. Saves are
//! atomic and create missing parent directories.
//!
//! A shelves or state file that fails to parse is renamed to `<file>.corrupt-<unix-ts>` and
//! reported as [`StoreError::Corrupt`]; the next load then starts empty. The settings file is
//! the user's config file: an invalid one is left in place ([`StoreError::Invalid`]), and a save
//! rewrites only the settings keys, keeping every other table, key, comment and the ordering.
//!
//! The state store (ADR-0035) owns the save policy centrally: a background thread writes dirty
//! slices once the state has been quiet for the flush interval, `flush` writes immediately and
//! surfaces remembered write errors, and dropping the store flushes and joins the thread.

mod file;

use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, WaitTimeoutResult};
use std::thread;
use std::time::Duration;

use directories::ProjectDirs;
use sb_core::{Settings, SettingsStore, ShelfSet, ShelfStore, StateKey, StateStore, StoreError};
use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, Value};

fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("", "", "samplebrowser")
}

/// Shelves as `ShelfSet`'s versioned JSON form.
#[derive(Clone, Debug)]
pub struct JsonShelfStore {
    path: PathBuf,
}

impl JsonShelfStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `$XDG_DATA_HOME/samplebrowser/shelves.json`, or `None` when no home directory is known.
    pub fn default_path() -> Option<PathBuf> {
        project_dirs().map(|d| d.data_dir().join("shelves.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ShelfStore for JsonShelfStore {
    fn load(&self) -> Result<ShelfSet, StoreError> {
        file::load_or_quarantine(&self.path, |bytes| {
            serde_json::from_slice(bytes).map_err(|e| e.to_string())
        })
    }

    fn save(&self, shelves: &ShelfSet) -> Result<(), StoreError> {
        let mut json = serde_json::to_vec_pretty(shelves).map_err(io::Error::other)?;
        json.push(b'\n');
        file::save(&self.path, &json)
    }
}

/// Settings as top-level keys of the TOML config file. Unknown keys and tables are ignored on load
/// and preserved on save; missing keys take their defaults.
#[derive(Clone, Debug)]
pub struct TomlSettingsStore {
    path: PathBuf,
}

impl TomlSettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `$XDG_CONFIG_HOME/samplebrowser/config.toml`, or `None` when no home directory is known.
    pub fn default_path() -> Option<PathBuf> {
        project_dirs().map(|d| d.config_dir().join("config.toml"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl TomlSettingsStore {
    fn invalid(&self, reason: String) -> StoreError {
        StoreError::Invalid {
            path: self.path.clone(),
            reason,
        }
    }
}

impl SettingsStore for TomlSettingsStore {
    fn load(&self) -> Result<Settings, StoreError> {
        let Some(bytes) = file::read(&self.path)? else {
            return Ok(Settings::default());
        };
        let text = utf8(&bytes).map_err(|r| self.invalid(r))?;
        toml::from_str(text).map_err(|e| self.invalid(located(text, e.span(), e.message())))
    }

    /// Fails with [`StoreError::Invalid`], writing nothing, if the file on disk no longer parses.
    fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        let mut doc = self.document()?;
        let fresh = settings_document(settings)?;
        merge(doc.as_table_mut(), &fresh, &owned_keys()?);
        file::save(&self.path, doc.to_string().as_bytes())
    }
}

impl TomlSettingsStore {
    fn document(&self) -> Result<DocumentMut, StoreError> {
        match file::read(&self.path)? {
            None => Ok(DocumentMut::new()),
            Some(bytes) => {
                let text = utf8(&bytes).map_err(|r| self.invalid(r))?;
                text.parse::<DocumentMut>()
                    .map_err(|e| self.invalid(located(text, e.span(), e.message())))
            }
        }
    }

    /// Writes `value` as the table `name`, with the same in-place merge as `save`: other tables,
    /// keys and comments survive, and keys `value` does not write are removed from that table.
    /// Fails with [`StoreError::Invalid`], writing nothing, if the file does not parse or `name`
    /// is not a table.
    pub fn save_table(&self, name: &str, value: &impl Serialize) -> Result<(), StoreError> {
        let mut doc = self.document()?;
        let text = toml::to_string(value).map_err(io::Error::other)?;
        let fresh: DocumentMut = text.parse().map_err(io::Error::other)?;
        let root = doc.as_table_mut();
        if !root.contains_key(name) {
            root.insert(name, Item::Table(Table::new()));
        }
        let Some(table) = root.get_mut(name).and_then(Item::as_table_mut) else {
            return Err(self.invalid(format!("{name} is not a table")));
        };
        let owned: Vec<String> = table.iter().map(|(key, _)| key.to_owned()).collect();
        merge(table, &fresh, &owned);
        file::save(&self.path, doc.to_string().as_bytes())
    }
}

/// App-owned state as `[[roots]]` entries (most recent first) and the top-level `[shelves]`,
/// `[views]`, `[layout]` and `[waveform]` tables. Each save marks a slice dirty; a background thread writes
/// the file once the state has been quiet for the flush interval, and `flush` writes immediately.
/// Every write re-reads the file and replaces only the items the dirty slices own, so unknown
/// tables and comments survive every flush.
pub struct TomlStateStore {
    path: PathBuf,
    shared: Arc<Shared>,
    thread: Option<thread::JoinHandle<()>>,
}

struct Shared {
    /// Guards the dirty map and every file access, including flushes and quarantines.
    state: Mutex<State>,
    condvar: Condvar,
    flush_interval: Duration,
}

#[derive(Default)]
struct State {
    /// Slices waiting for the next write, in save order; a re-saved key moves to the end, so
    /// the most recently saved root lands at the front of `[[roots]]`.
    dirty: Vec<(StateKey, toml::Value)>,
    /// The last background write error, surfaced by the next `flush`.
    remembered_error: Option<StoreError>,
    shutdown: bool,
}

/// Sessions kept for the most recently saved roots.
const MAX_ROOTS: usize = 50;

impl TomlStateStore {
    /// The default flush interval (ADR-0035): the state must be quiet this long before the
    /// background thread writes.
    pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_flush_interval(path, Self::DEFAULT_FLUSH_INTERVAL)
    }

    /// `flush_interval` is injectable for tests.
    pub fn with_flush_interval(path: impl Into<PathBuf>, flush_interval: Duration) -> Self {
        let path = path.into();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            condvar: Condvar::new(),
            flush_interval,
        });
        let thread = spawn_flush_thread(path.clone(), Arc::clone(&shared));
        Self {
            path,
            shared,
            thread: Some(thread),
        }
    }

    /// `$XDG_STATE_HOME/samplebrowser/state.toml` on Linux, the data directory elsewhere, or
    /// `None` when no home directory is known.
    pub fn default_path() -> Option<PathBuf> {
        project_dirs().map(|d| {
            d.state_dir()
                .unwrap_or_else(|| d.data_dir())
                .join("state.toml")
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Quarantines a file `parse` rejects; a missing file parses as `T::default()`.
    fn parse<T: Default>(
        &self,
        parse: impl FnOnce(&str) -> Result<T, String>,
    ) -> Result<T, StoreError> {
        file::load_or_quarantine(&self.path, |bytes| parse(utf8(bytes)?))
    }
}

impl StateStore for TomlStateStore {
    /// Reads the file; a slice saved but not yet written is not visible until its write lands.
    fn load_value(&self, key: &StateKey) -> Result<Option<toml::Value>, StoreError> {
        let _guard = lock(&self.shared.state);
        let parsed = self.parse(parse_state)?;
        match key {
            StateKey::RootSession(root) => {
                let path = toml::Value::try_from(root).map_err(io::Error::other)?;
                Ok(parsed
                    .roots
                    .iter()
                    .find(|entry| entry.get("path") == Some(&path))
                    .map(|entry| {
                        let mut table = entry
                            .as_table()
                            .expect("parse_state checks every entry")
                            .clone();
                        table.remove("path");
                        toml::Value::Table(table)
                    }))
            }
            StateKey::Shelves => Ok(parsed.shelves),
            StateKey::Views => Ok(parsed.views),
            StateKey::Layout => Ok(parsed.layout),
            StateKey::Waveform => Ok(parsed.waveform),
        }
    }

    /// Marks the slice dirty; the background thread writes it after the flush interval.
    fn save_value(&self, key: &StateKey, value: &toml::Value) -> Result<(), StoreError> {
        let mut state = lock(&self.shared.state);
        state.dirty.retain(|(k, _)| k != key);
        state.dirty.push((key.clone(), value.clone()));
        self.shared.condvar.notify_one();
        Ok(())
    }

    /// Writes every pending slice now and returns any write error remembered since the last
    /// flush.
    fn flush(&self) -> Result<(), StoreError> {
        let mut state = lock(&self.shared.state);
        let written = write_pending(&self.path, &mut state);
        let remembered = state.remembered_error.take();
        match written {
            Err(e) => Err(e),
            Ok(()) => remembered.map_or(Ok(()), Err),
        }
    }
}

impl Drop for TomlStateStore {
    fn drop(&mut self) {
        // Flush pending slices, then stop the background thread and join it.
        if let Err(e) = self.flush() {
            log::warn!("final state flush of {} failed: {e}", self.path.display());
        }
        {
            let mut state = lock(&self.shared.state);
            state.shutdown = true;
            self.shared.condvar.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The debounced writer: waits for dirty slices, then writes once the state has been quiet
/// for the flush interval; every save notifies the condvar and restarts the quiet window.
/// Write errors are logged and remembered for `flush`; a failed write stays dirty and is
/// retried after the next interval.
fn spawn_flush_thread(path: PathBuf, shared: Arc<Shared>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut state = lock(&shared.state);
        loop {
            if state.shutdown {
                return;
            }
            if state.dirty.is_empty() {
                state = wait(&shared.condvar, state);
                continue;
            }
            let (guard, timeout) = wait_timeout(&shared.condvar, state, shared.flush_interval);
            state = guard;
            if state.shutdown {
                return;
            }
            if !timeout.timed_out() {
                // A save woke the thread: restart the quiet window.
                continue;
            }
            if let Err(e) = write_pending(&path, &mut state) {
                log::warn!("state write to {} failed: {e}", path.display());
                state.remembered_error = Some(e);
            }
        }
    })
}

/// Writes every dirty slice in one read-modify-write of the file. On success the dirty map
/// is cleared; on failure it stays intact so a later flush retries. The caller holds the lock.
fn write_pending(path: &Path, state: &mut State) -> Result<(), StoreError> {
    if state.dirty.is_empty() {
        return Ok(());
    }
    write_dirty(path, &state.dirty)?;
    state.dirty.clear();
    Ok(())
}

/// Applies the dirty slices to the file, replacing only the items they own: the `[[roots]]`
/// array for `RootSession` keys (replace the same path, most recent first, capped at
/// `MAX_ROOTS`) and the top-level `[shelves]`, `[views]`, `[layout]` and `[waveform]` tables
/// for `Shelves`, `Views`, `Layout` and `Waveform`. Everything else — unknown tables,
/// comments — survives.
fn write_dirty(path: &Path, dirty: &[(StateKey, toml::Value)]) -> Result<(), StoreError> {
    let (doc, mut roots) = file::load_or_quarantine(path, |bytes| {
        let text = utf8(bytes)?;
        Ok((parse_document(text)?, parse_state(text)?.roots))
    })?;
    let mut fresh: BTreeMap<&str, toml::Value> = BTreeMap::new();
    let mut roots_dirty = false;
    for (key, value) in dirty {
        match key {
            StateKey::RootSession(root) => {
                roots_dirty = true;
                let path_value = toml::Value::try_from(root).map_err(io::Error::other)?;
                roots.retain(|entry| entry.get("path") != Some(&path_value));
                let toml::Value::Table(table) = value else {
                    return Err(StoreError::Io(io::Error::other(
                        "a RootSession slice is not a table",
                    )));
                };
                let mut entry = table.clone();
                entry.insert("path".to_owned(), path_value);
                roots.insert(0, toml::Value::Table(entry));
            }
            StateKey::Shelves => {
                fresh.insert("shelves", value.clone());
            }
            StateKey::Views => {
                fresh.insert("views", value.clone());
            }
            StateKey::Layout => {
                fresh.insert("layout", value.clone());
            }
            StateKey::Waveform => {
                fresh.insert("waveform", value.clone());
            }
        }
    }
    if roots_dirty {
        roots.truncate(MAX_ROOTS);
        fresh.insert("roots", toml::Value::Array(roots));
    }
    write_fresh(path, doc, &fresh)
}

/// The state file's owned items: the `[[roots]]` entries as opaque tables (most recent
/// first) and the top-level `[shelves]`, `[views]`, `[layout]` and `[waveform]` tables.
/// Everything else is left to the document merge.
#[derive(Default)]
struct ParsedState {
    roots: Vec<toml::Value>,
    shelves: Option<toml::Value>,
    views: Option<toml::Value>,
    layout: Option<toml::Value>,
    waveform: Option<toml::Value>,
}

/// Parses the state file's owned items. A `roots` key that is not an array of tables with
/// string `path` keys, or a `shelves`, `views`, `layout` or `waveform` key that is not a
/// table, is corrupt.
fn parse_state(text: &str) -> Result<ParsedState, String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| de_error(text, &e))?;
    let Some(table) = value.as_table() else {
        return Err("the state file is not a table".to_owned());
    };
    let roots = match table.get("roots") {
        None => Vec::new(),
        Some(toml::Value::Array(entries)) => entries
            .iter()
            .map(|entry| match entry.as_table().and_then(|t| t.get("path")) {
                Some(toml::Value::String(_)) => Ok(entry.clone()),
                _ => Err("a [[roots]] entry needs a string `path`".to_owned()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("`roots` is not an array of tables".to_owned()),
    };
    Ok(ParsedState {
        roots,
        shelves: owned_table(table, "shelves")?,
        views: owned_table(table, "views")?,
        layout: owned_table(table, "layout")?,
        waveform: owned_table(table, "waveform")?,
    })
}

/// The top-level table `name` as an opaque value, or `None` when missing. A key of any other
/// shape is corrupt.
fn owned_table(
    table: &toml::map::Map<String, toml::Value>,
    name: &str,
) -> Result<Option<toml::Value>, String> {
    match table.get(name) {
        None => Ok(None),
        Some(value @ toml::Value::Table(_)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("`{name}` is not a table")),
    }
}

/// Writes `doc` with each top-level item of `fresh` replacing the item of the same name.
fn write_fresh(
    path: &Path,
    mut doc: DocumentMut,
    fresh: &impl Serialize,
) -> Result<(), StoreError> {
    let text = toml::to_string(fresh).map_err(io::Error::other)?;
    let fresh: DocumentMut = text.parse().map_err(io::Error::other)?;
    for (key, item) in fresh.iter() {
        doc.insert(key, item.clone());
    }
    file::save(path, doc.to_string().as_bytes())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar
        .wait(guard)
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn wait_timeout<'a, T>(
    condvar: &Condvar,
    guard: MutexGuard<'a, T>,
    interval: Duration,
) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
    condvar
        .wait_timeout(guard, interval)
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn parse_document(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|e| located(text, e.span(), e.message()))
}

fn de_error(text: &str, e: &toml::de::Error) -> String {
    located(text, e.span(), e.message())
}

fn utf8(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))
}

/// One line for the status bar; toml's own `Display` spans several lines with a source excerpt.
fn located(text: &str, span: Option<Range<usize>>, message: &str) -> String {
    let message = message.trim();
    let Some(span) = span else {
        return message.to_owned();
    };
    let before = &text[..span.start.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!("line {line}, column {column}: {message}")
}

/// Writes the values of `fresh` into `root` and removes each `owned` key `fresh` lacks. A key whose
/// value is unchanged keeps its formatting; a changed one keeps its surrounding comments.
fn merge(root: &mut Table, fresh: &DocumentMut, owned: &[String]) {
    for key in owned {
        if !fresh.contains_key(key) {
            root.remove(key);
        }
    }
    for (key, item) in fresh.iter() {
        let Some(value) = item.as_value() else {
            continue;
        };
        match root.get_mut(key).and_then(Item::as_value_mut) {
            Some(old) if undecorated(old) == undecorated(value) => {}
            Some(old) => {
                let decor = old.decor().clone();
                *old = value.clone();
                *old.decor_mut() = decor;
            }
            None => {
                root.insert(key, Item::Value(value.clone()));
            }
        }
    }
}

fn settings_document(settings: &Settings) -> Result<DocumentMut, StoreError> {
    let text = toml::to_string(settings).map_err(io::Error::other)?;
    Ok(text.parse().map_err(io::Error::other)?)
}

/// Every key `Settings` writes, including the optional ones its serde form omits while unset, so
/// an option cleared in memory is removed from the file instead of reloading its old value.
fn owned_keys() -> Result<Vec<String>, StoreError> {
    let all_set = Settings {
        export_root: Some(PathBuf::from("/")),
        last_root: Some(PathBuf::from("/")),
        ..Settings::default()
    };
    Ok(settings_document(&all_set)?
        .iter()
        .map(|(key, _)| key.to_owned())
        .collect())
}

fn undecorated(value: &Value) -> String {
    let mut value = value.clone();
    value.decor_mut().clear();
    value.to_string()
}
