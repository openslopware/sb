//! T4: `ShelfStore` (JSON) and `SettingsStore` (TOML) adapters.
//!
//! Both stores read and write one whole file. A missing file loads as empty shelves or default
//! settings. A file that fails to parse is renamed to `<file>.corrupt-<unix-ts>` and reported as
//! [`StoreError::Corrupt`]; the next load then starts empty. Saves are atomic and create missing
//! parent directories.

mod file;

use std::io;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use sb_core::{Settings, SettingsStore, ShelfSet, ShelfStore, StoreError};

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
        file::load(&self.path, |bytes| {
            serde_json::from_slice(bytes).map_err(|e| e.to_string())
        })
    }

    fn save(&self, shelves: &ShelfSet) -> Result<(), StoreError> {
        let mut json = serde_json::to_vec_pretty(shelves).map_err(io::Error::other)?;
        json.push(b'\n');
        file::save(&self.path, &json)
    }
}

/// Settings as TOML. Unknown keys are ignored and missing keys take their defaults.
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

impl SettingsStore for TomlSettingsStore {
    fn load(&self) -> Result<Settings, StoreError> {
        file::load(&self.path, |bytes| {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            toml::from_str(text).map_err(|e| e.to_string())
        })
    }

    fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        let text = toml::to_string(settings).map_err(io::Error::other)?;
        file::save(&self.path, text.as_bytes())
    }
}
