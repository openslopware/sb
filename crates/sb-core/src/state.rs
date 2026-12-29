//! App-owned state behind one consolidated store (ADR-0035).
//!
//! Components own typed slices (`Serialize` + `DeserializeOwned` + `Default`) and hand them to
//! the store on change; the port persists payloads it does not understand, keyed by a typed
//! [`StateKey`]. The adapter owns the save policy: it debounces the disk writes and flushes on
//! demand.

use std::io;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ports::StoreError;
use crate::shelf::ShelfName;

/// Typed keys for app-owned state slices. Domain vocabulary only.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StateKey {
    /// The per-root session, stored as the root's `[[roots]]` entry.
    RootSession(PathBuf),
    /// Global shelves-pane state, stored as the top-level `[shelves]` table.
    Shelves,
    /// App-owned view visibility (ADR-0047), stored as the top-level `[views]` table in
    /// state.toml.
    Views,
    /// The frontend's pane sizes, stored as the top-level [layout] table.
    Layout,
    /// The frontend's zoom and mode, stored as the top-level [waveform] table.
    Waveform,
}

/// Object-safe core of the port: values cross the boundary as `toml::Value`, so
/// adapters persist payloads they do not understand.
pub trait StateStore {
    /// `Ok(None)` when the file or the slice is missing.
    fn load_value(&self, key: &StateKey) -> Result<Option<toml::Value>, StoreError>;
    /// Marks the slice dirty; the adapter debounces the disk write.
    fn save_value(&self, key: &StateKey, value: &toml::Value) -> Result<(), StoreError>;
    /// Forces an immediate write of all pending slices; returns any remembered write error.
    fn flush(&self) -> Result<(), StoreError>;
}

/// Typed, payload-opaque access at call sites.
pub trait StateStoreExt: StateStore {
    /// The slice, or `T::default()` when the file or the slice is missing. A payload that
    /// fails to deserialize is an I/O-class error: the adapter never understands payloads, so
    /// it cannot quarantine the file for the caller.
    fn load_slice<T: DeserializeOwned + Default>(&self, key: &StateKey) -> Result<T, StoreError> {
        match self.load_value(key)? {
            Some(value) => value
                .try_into()
                .map_err(|e| StoreError::Io(io::Error::other(e))),
            None => Ok(T::default()),
        }
    }

    /// Serializes the slice and hands the value to the store.
    fn save_slice<T: Serialize>(&self, key: &StateKey, slice: &T) -> Result<(), StoreError> {
        let value =
            toml::Value::try_from(slice).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        self.save_value(key, &value)
    }
}

impl<S: StateStore + ?Sized> StateStoreExt for S {}

/// Payload of the global `[shelves]` table. Serde default on every field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelvesState {
    pub last_used: Option<ShelfName>,
}

/// Payload of the global `[views]` table (ADR-0047): which toggleable views are visible.
/// Field names match `Pane`'s serde names. A missing or old table means all views visible,
/// so the default is all-true rather than derived.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewsState {
    pub tree: bool,
    pub shelves: bool,
    pub tempo: bool,
}

impl Default for ViewsState {
    fn default() -> Self {
        Self {
            tree: true,
            shelves: true,
            tempo: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// A minimal raw store, to exercise the `StateStoreExt` default methods.
    #[derive(Default)]
    struct StubStore {
        values: Mutex<HashMap<StateKey, toml::Value>>,
    }

    impl StateStore for StubStore {
        fn load_value(&self, key: &StateKey) -> Result<Option<toml::Value>, StoreError> {
            Ok(self
                .values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(key)
                .cloned())
        }

        fn save_value(&self, key: &StateKey, value: &toml::Value) -> Result<(), StoreError> {
            self.values
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key.clone(), value.clone());
            Ok(())
        }

        fn flush(&self) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[test]
    fn a_missing_slice_loads_the_default() {
        let store = StubStore::default();
        assert_eq!(
            store
                .load_slice::<ShelvesState>(&StateKey::Shelves)
                .unwrap(),
            ShelvesState::default()
        );
        assert_eq!(
            store
                .load_value(&StateKey::RootSession("/a".into()))
                .unwrap(),
            None
        );
    }

    #[test]
    fn slices_cross_the_boundary_as_opaque_values() {
        let store = StubStore::default();
        let state = ShelvesState {
            last_used: Some(ShelfName::new("Kicks").unwrap()),
        };
        store.save_slice(&StateKey::Shelves, &state).unwrap();
        assert_eq!(
            store.load_value(&StateKey::Shelves).unwrap(),
            Some(toml::Value::try_from(&state).unwrap()),
            "the raw value is what the adapter persists"
        );
        assert_eq!(
            store
                .load_slice::<ShelvesState>(&StateKey::Shelves)
                .unwrap(),
            state
        );
        assert_eq!(
            store
                .load_slice::<ShelvesState>(&StateKey::RootSession("/a".into()))
                .unwrap(),
            ShelvesState::default(),
            "other keys are untouched"
        );
    }

    #[test]
    fn shelves_state_defaults_every_field() {
        let state: ShelvesState = toml::from_str("").unwrap();
        assert_eq!(state, ShelvesState::default());
        let state: ShelvesState = toml::from_str("last_used = \"Kicks\"\n").unwrap();
        assert_eq!(state.last_used.unwrap().as_str(), "Kicks");
        let unset: ShelvesState = toml::from_str("future_key = 1\n").unwrap();
        assert_eq!(unset, ShelvesState::default(), "unknown keys are ignored");
    }

    #[test]
    fn views_state_loads_all_visible_when_the_table_is_missing() {
        let store = StubStore::default();
        assert_eq!(
            store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
            ViewsState::default(),
            "a missing [views] table means all views visible"
        );

        let hidden = ViewsState {
            tree: true,
            shelves: true,
            tempo: false,
        };
        store.save_slice(&StateKey::Views, &hidden).unwrap();
        assert_eq!(
            store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
            hidden
        );
        assert_eq!(
            store.load_slice::<ViewsState>(&StateKey::Shelves).unwrap(),
            ViewsState::default(),
            "other keys are untouched"
        );
    }

    #[test]
    fn views_state_defaults_to_all_views_visible() {
        assert_eq!(
            ViewsState::default(),
            ViewsState {
                tree: true,
                shelves: true,
                tempo: true,
            }
        );
        let state: ViewsState = toml::from_str("").unwrap();
        assert_eq!(
            state,
            ViewsState::default(),
            "a missing [views] table means all views visible"
        );
    }

    #[test]
    fn views_state_round_trips_and_partial_tables_default_to_visible() {
        let state = ViewsState {
            tree: false,
            shelves: true,
            tempo: false,
        };
        let text = toml::to_string(&state).unwrap();
        assert_eq!(toml::from_str::<ViewsState>(&text).unwrap(), state);

        let partial: ViewsState = toml::from_str("tempo = false\n").unwrap();
        assert_eq!(
            partial,
            ViewsState {
                tree: true,
                shelves: true,
                tempo: false,
            },
            "views missing from the table default to visible"
        );
    }
}
