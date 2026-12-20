use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use lru::LruCache;
use sb_core::{Facet, FacetKind, ProviderInfo};

/// A file's identity as the cache sees it: a rewrite changes size or mtime and misses.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileStamp {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

impl FileStamp {
    /// `None` when the file cannot be stat'ed; that request then bypasses the cache.
    pub fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

/// Which provider, at which version, produced a facet of `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FacetKey {
    provider: String,
    version: String,
    kind: FacetKind,
}

impl FacetKey {
    pub fn new(info: &ProviderInfo, kind: FacetKind) -> Self {
        Self {
            provider: info.id.clone(),
            version: info.version.clone(),
            kind,
        }
    }
}

/// Facet storage owned by the engine's worker. The seam where a persistent index (SQLite,
/// ADR-0006) replaces the in-memory LRU. Stores the confidence with the value, so a hit reports
/// what the provider reported.
pub(crate) trait FacetStore: Send {
    fn get(&mut self, file: &FileStamp, key: &FacetKey) -> Option<Facet>;
    fn put(&mut self, file: &FileStamp, key: FacetKey, facet: Facet);
}

/// Least-recently-used over files; every facet of an evicted file goes with it.
pub(crate) struct LruFacetStore {
    files: LruCache<FileStamp, HashMap<FacetKey, Facet>>,
}

impl LruFacetStore {
    pub fn new(files: NonZeroUsize) -> Self {
        Self {
            files: LruCache::new(files),
        }
    }
}

impl FacetStore for LruFacetStore {
    fn get(&mut self, file: &FileStamp, key: &FacetKey) -> Option<Facet> {
        self.files.get(file)?.get(key).cloned()
    }

    fn put(&mut self, file: &FileStamp, key: FacetKey, facet: Facet) {
        self.files
            .get_or_insert_mut(file.clone(), HashMap::new)
            .insert(key, facet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::{Codec, Cost, FacetValue};

    fn stamp(name: &str) -> FileStamp {
        FileStamp {
            path: PathBuf::from(name),
            size: 1,
            modified: SystemTime::UNIX_EPOCH,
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
        let mut store = LruFacetStore::new(NonZeroUsize::new(2).unwrap());
        store.put(&stamp("/a"), key(), value());
        store.put(&stamp("/b"), key(), value());
        assert!(store.get(&stamp("/a"), &key()).is_some(), "touches /a");
        store.put(&stamp("/c"), key(), value());
        assert!(
            store.get(&stamp("/b"), &key()).is_none(),
            "/b was least recent"
        );
        assert!(store.get(&stamp("/a"), &key()).is_some());
        assert!(store.get(&stamp("/c"), &key()).is_some());
    }
}
