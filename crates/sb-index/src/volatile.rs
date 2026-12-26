//! In-memory [`IndexSnapshotStore`] (ADR-0028/0031): the explicit volatile last resort.
//!
//! The store keeps the published snapshot and the resumable checkpoint in memory only. It is
//! selected when no persistent store can be opened, used directly when memory is the explicit
//! choice, and serves as the fallback target when a persistent primary fails at runtime.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use sb_core::{
    Facet, FacetFile, FacetKey, FacetStore, IndexPersistence, IndexSnapshotStore, IndexStoreError,
    LibrarySnapshot, ScanCheckpoint, ScanCoverage, StoredIndex,
};

/// A production in-memory index store. All operations are validated like the persistent stores
/// and never fail on I/O, so a fallback wrapper can always continue here.
#[derive(Default)]
pub struct VolatileIndexStore {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: Option<LibrarySnapshot>,
    checkpoint: Option<ScanCheckpoint>,
    generation: u64,
    facets: HashMap<FacetFile, HashMap<FacetKey, Facet>>,
}

fn active_generation(state: &State) -> u64 {
    state.active.as_ref().map_or(0, |active| active.generation)
}

fn checkpoint_generation(state: &State) -> u64 {
    state
        .checkpoint
        .as_ref()
        .map_or(0, |checkpoint| checkpoint.generation)
}

fn replacement_is_stale(state: &State, generation: u64) -> bool {
    let active = active_generation(state);
    let checkpoint = checkpoint_generation(state);
    let floor = state.generation.max(active).max(checkpoint);
    let matching_building = state.checkpoint.as_ref().is_some_and(|checkpoint| {
        checkpoint.generation == generation && checkpoint.coverage == ScanCoverage::Building
    });
    let matching_terminal = state
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.generation == generation)
        && !matching_building;
    generation < floor
        || generation <= active
        || matching_terminal
        || (generation == state.generation && !matching_building)
}

impl VolatileIndexStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl FacetStore for VolatileIndexStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        let state = self.lock();
        Ok(state
            .facets
            .get(file)
            .and_then(|facets| facets.get(key))
            .cloned())
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        self.lock()
            .facets
            .entry(file.clone())
            .or_default()
            .insert(key, facet);
        Ok(())
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.lock().facets.clear();
        Ok(())
    }

    fn retain(&self, present: &std::collections::HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        self.lock()
            .facets
            .retain(|file, _| present.contains(&file.path));
        Ok(())
    }
}

impl IndexSnapshotStore for VolatileIndexStore {
    fn generation(&self) -> u64 {
        self.lock().generation
    }

    fn resume_generation(&self) -> Option<u64> {
        let state = self.lock();
        state.checkpoint.as_ref().and_then(|checkpoint| {
            (checkpoint.coverage == ScanCoverage::Building
                && checkpoint.generation == state.generation
                && checkpoint.generation > active_generation(&state))
            .then_some(checkpoint.generation)
        })
    }

    fn persistence(&self) -> IndexPersistence {
        IndexPersistence::Volatile
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        let state = self.lock();
        Ok(StoredIndex {
            active: state.active.clone(),
            checkpoint: state.checkpoint.clone(),
        })
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        value.validate()?;
        let mut state = self.lock();
        if replacement_is_stale(&state, value.generation) {
            return Ok(());
        }
        state.generation = state.generation.max(value.generation);
        state.checkpoint = Some(value.clone());
        Ok(())
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        value.validate()?;
        let mut state = self.lock();
        if replacement_is_stale(&state, value.generation) {
            return Ok(());
        }
        state.generation = state.generation.max(value.generation);
        state.active = Some(value.clone());
        state.checkpoint = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use sb_core::{EntryKind, FileStamp, IndexNode};

    use super::*;

    fn node(path: &str, kind: EntryKind) -> IndexNode {
        IndexNode {
            path: PathBuf::from(path),
            kind,
            stamp: FileStamp {
                size: 42,
                modified: Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
            },
        }
    }

    fn snapshot(generation: u64) -> LibrarySnapshot {
        LibrarySnapshot {
            generation,
            nodes: vec![
                node("dir", EntryKind::Dir),
                node("dir/song.mp3", EntryKind::File),
            ],
        }
    }

    fn checkpoint(generation: u64, coverage: ScanCoverage) -> ScanCheckpoint {
        ScanCheckpoint {
            generation,
            coverage,
            working: vec![node("dir", EntryKind::Dir)],
            retained: vec![node("old/song.mp3", EntryKind::File)],
            remaining: vec![PathBuf::from(""), PathBuf::from("dir")],
            visited: vec![PathBuf::from("dir")],
            authoritative: vec![PathBuf::from("")],
            directories: 3,
            files: 2,
            errors: 1,
            skipped: 0,
        }
    }

    #[test]
    fn round_trip_and_metadata() {
        let store = VolatileIndexStore::new();
        assert_eq!(store.persistence(), IndexPersistence::Volatile);
        assert_eq!(store.generation(), 0);
        assert_eq!(store.resume_generation(), None);
        assert_eq!(store.load().unwrap(), StoredIndex::default());

        store.publish(&snapshot(5)).unwrap();
        store
            .save_checkpoint(&checkpoint(6, ScanCoverage::Building))
            .unwrap();

        assert_eq!(store.generation(), 6);
        assert_eq!(store.resume_generation(), Some(6));
        let loaded = store.load().unwrap();
        assert_eq!(loaded.active, Some(snapshot(5)));
        assert_eq!(
            loaded.checkpoint,
            Some(checkpoint(6, ScanCoverage::Building))
        );
    }

    #[test]
    fn degraded_checkpoint_has_no_resume_generation() {
        let store = VolatileIndexStore::new();
        store
            .save_checkpoint(&checkpoint(7, ScanCoverage::Degraded))
            .unwrap();
        assert_eq!(store.generation(), 7);
        assert_eq!(store.resume_generation(), None);
        assert_eq!(
            store.load().unwrap().checkpoint,
            Some(checkpoint(7, ScanCoverage::Degraded))
        );
    }

    #[test]
    fn publish_clears_checkpoint_and_preserves_active_on_checkpoint_save() {
        let store = VolatileIndexStore::new();
        store.publish(&snapshot(5)).unwrap();
        store
            .save_checkpoint(&checkpoint(6, ScanCoverage::Building))
            .unwrap();
        // Saving a checkpoint never touches the published snapshot.
        assert_eq!(store.load().unwrap().active, Some(snapshot(5)));

        store.publish(&snapshot(9)).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.active, Some(snapshot(9)));
        assert_eq!(loaded.checkpoint, None);
        assert_eq!(store.resume_generation(), None);
        assert_eq!(store.generation(), 9);
    }

    #[test]
    fn generations_stay_monotonic() {
        let store = VolatileIndexStore::new();
        store.publish(&snapshot(5)).unwrap();
        store
            .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
            .unwrap();
        assert_eq!(store.generation(), 5);
        assert!(store.load().unwrap().checkpoint.is_none());
        store.publish(&snapshot(4)).unwrap();
        assert_eq!(store.generation(), 5);
        assert_eq!(store.load().unwrap().active.unwrap().generation, 5);
    }

    #[test]
    fn equal_generation_resume_is_allowed_but_late_replacement_is_not() {
        let store = VolatileIndexStore::new();
        store.publish(&snapshot(1)).unwrap();
        store
            .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
            .unwrap();
        store
            .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
            .unwrap();
        assert_eq!(store.resume_generation(), Some(2));
        store.publish(&snapshot(2)).unwrap();
        let published = store.load().unwrap().active.unwrap();

        store
            .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
            .unwrap();
        assert_eq!(store.resume_generation(), None);
        store
            .publish(&LibrarySnapshot {
                generation: 2,
                nodes: Vec::new(),
            })
            .unwrap();
        assert_eq!(store.load().unwrap().active, Some(published));
        assert!(store.load().unwrap().checkpoint.is_none());
    }

    #[test]
    fn degraded_checkpoint_rejects_late_equal_generation_writes() {
        let store = VolatileIndexStore::new();
        store.publish(&snapshot(1)).unwrap();
        store
            .save_checkpoint(&checkpoint(2, ScanCoverage::Degraded))
            .unwrap();
        store
            .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
            .unwrap();
        assert_eq!(
            store.load().unwrap().checkpoint.unwrap().coverage,
            ScanCoverage::Degraded
        );
        store.publish(&snapshot(2)).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.active.unwrap().generation, 1);
        assert_eq!(loaded.checkpoint.unwrap().coverage, ScanCoverage::Degraded);
        assert_eq!(store.resume_generation(), None);

        store
            .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
            .unwrap();
        assert_eq!(store.resume_generation(), Some(3));
    }

    #[test]
    fn invalid_dtos_are_rejected() {
        let store = VolatileIndexStore::new();
        let mut complete = checkpoint(1, ScanCoverage::Complete);
        complete.coverage = ScanCoverage::Complete;
        assert!(matches!(
            store.save_checkpoint(&complete),
            Err(IndexStoreError::Corrupt(_))
        ));

        let mut bad_snapshot = snapshot(1);
        bad_snapshot.nodes[0].path = PathBuf::from("/absolute");
        assert!(matches!(
            store.publish(&bad_snapshot),
            Err(IndexStoreError::Corrupt(_))
        ));
        // Failed writes change nothing.
        assert_eq!(store.load().unwrap(), StoredIndex::default());
        assert_eq!(store.generation(), 0);
    }
}
