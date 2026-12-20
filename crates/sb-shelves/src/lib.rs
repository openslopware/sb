//! T4: `ShelfStore` (JSON) and `SettingsStore` (TOML) adapters.
//!
//! A missing file loads as empty shelves or default settings. Saves are atomic and create missing
//! parent directories.
//!
//! A shelves file that fails to parse is renamed to `<file>.corrupt-<unix-ts>` and reported as
//! [`StoreError::Corrupt`]; the next load then starts empty. The settings file is the user's
//! config file: an invalid one is left in place ([`StoreError::Invalid`]), and a save rewrites only
//! the settings keys, keeping every other table, key, comment and the ordering.

mod file;

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use sb_core::{Settings, SettingsStore, ShelfSet, ShelfStore, StoreError};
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
