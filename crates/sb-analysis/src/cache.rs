use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lru::LruCache;
use sb_core::{Facet, FacetFile, FacetKey, FacetKind, FacetStore, IndexStoreError};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Least-recently-used over files; every facet of an evicted file goes with it.
pub(crate) struct LruFacetStore {
    files: Mutex<LruCache<FacetFile, HashMap<FacetKey, Facet>>>,
}

impl LruFacetStore {
    pub fn new(files: NonZeroUsize) -> Self {
        Self {
            files: Mutex::new(LruCache::new(files)),
        }
    }
}

impl FacetStore for LruFacetStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        Ok(lock(&self.files)
            .get(file)
            .and_then(|facets| facets.get(key))
            .cloned())
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        lock(&self.files)
            .get_or_insert_mut(file.clone(), HashMap::new)
            .insert(key, facet);
        Ok(())
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        lock(&self.files).clear();
        Ok(())
    }

    fn retain(&self, present: &std::collections::HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        lock(&self.files).retain(|file, _| present.contains(&file.path));
        Ok(())
    }
}

/// Persistent tempo with the original in-memory cache for every other facet kind.
pub(crate) struct TieredFacetStore {
    tempo: Arc<dyn FacetStore>,
    other: LruFacetStore,
}

impl TieredFacetStore {
    pub fn new(tempo: Arc<dyn FacetStore>, files: NonZeroUsize) -> Self {
        Self {
            tempo,
            other: LruFacetStore::new(files),
        }
    }
}

impl FacetStore for TieredFacetStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        if key.kind == FacetKind::Tempo {
            self.tempo.get(file, key)
        } else {
            self.other.get(file, key)
        }
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        if key.kind == FacetKind::Tempo {
            self.tempo.put(file, key, facet)
        } else {
            self.other.put(file, key, facet)
        }
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.tempo.clear()?;
        self.other.clear()
    }

    fn retain(&self, present: &std::collections::HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        self.tempo.retain(present)?;
        self.other.retain(present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::{Codec, Cost, FacetValue, FileStamp, ProviderInfo};
    use std::time::SystemTime;

    fn stamp(name: &str) -> FacetFile {
        FacetFile {
            path: PathBuf::from(name),
            stamp: FileStamp {
                size: 1,
                modified: Some(SystemTime::UNIX_EPOCH),
            },
        }
    }

    fn key() -> FacetKey {
        FacetKey::new(
            &ProviderInfo {
                id: "probe".into(),
                version: "1".into(),
                produces: vec![FacetKind::Properties],
                cost: Cost::Cheap,
            },
            FacetKind::Properties,
        )
    }

    fn value() -> Facet {
        Facet::from(FacetValue::Properties(sb_core::AudioProps {
            sample_rate: 48_000,
            channels: 2,
            bit_depth: Some(16),
            frames: Some(10),
            codec: Codec::Wav,
        }))
    }

    #[test]
    fn evicts_the_least_recently_used_file() {
        let store = LruFacetStore::new(NonZeroUsize::new(2).unwrap());
        store.put(&stamp("/a"), key(), value()).unwrap();
        store.put(&stamp("/b"), key(), value()).unwrap();
        assert!(store.get(&stamp("/a"), &key()).unwrap().is_some());
        store.put(&stamp("/c"), key(), value()).unwrap();
        assert!(store.get(&stamp("/b"), &key()).unwrap().is_none());
        assert!(store.get(&stamp("/a"), &key()).unwrap().is_some());
        assert!(store.get(&stamp("/c"), &key()).unwrap().is_some());
    }
}
