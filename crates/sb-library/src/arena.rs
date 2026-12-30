use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use sb_core::{DirEntry, EntryKind, EntryTimes, IndexNode, IndexStoreError};

use crate::listing::{EntryMeta, Reading, display_order};

pub(crate) type NodeId = usize;

/// Raw relative path components are the identity of a node on the current OS.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RelPath(Box<[OsString]>);

impl RelPath {
    pub(crate) fn from_path(path: &Path) -> Self {
        Self(
            path.components()
                .map(|component| component.as_os_str().to_os_string())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        )
    }

    pub(crate) fn child(&self, name: &OsStr) -> Self {
        let mut components = self.0.to_vec();
        components.push(name.to_os_string());
        Self(components.into_boxed_slice())
    }

    fn parent(&self) -> Option<Self> {
        self.0
            .split_last()
            .map(|(_, parent)| Self(parent.to_vec().into_boxed_slice()))
    }

    pub(crate) fn as_path(&self) -> PathBuf {
        let mut path = PathBuf::new();
        for component in &self.0 {
            path.push(component);
        }
        path
    }

    fn file_name(&self) -> Option<&OsStr> {
        self.0.last().map(OsString::as_os_str)
    }
}

#[derive(Clone, Debug)]
struct Node {
    relative: RelPath,
    parent: Option<NodeId>,
    meta: EntryMeta,
    meta_revision: u64,
    children: Vec<NodeId>,
    alive: bool,
}

/// Stable-id working tree. Removed nodes remain as tombstones so live ids are never reused.
#[derive(Clone, Debug)]
pub(crate) struct Arena {
    nodes: Vec<Node>,
    by_path: HashMap<RelPath, NodeId>,
    revisions: HashMap<RelPath, u64>,
    #[cfg(test)]
    sort_calls: usize,
}

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

impl Arena {
    pub(crate) fn new() -> Self {
        let root = Node {
            relative: RelPath::default(),
            parent: None,
            meta: EntryMeta::new(OsString::new(), EntryKind::Dir),
            meta_revision: 0,
            children: Vec::new(),
            alive: true,
        };
        let mut by_path = HashMap::new();
        by_path.insert(RelPath::default(), 0);
        Self {
            nodes: vec![root],
            by_path,
            revisions: HashMap::new(),
            #[cfg(test)]
            sort_calls: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn sort_calls(&self) -> usize {
        self.sort_calls
    }

    #[cfg(test)]
    pub(crate) fn revision(&self, relative: &RelPath) -> Option<u64> {
        self.revisions.get(relative).copied()
    }

    #[cfg(test)]
    pub(crate) fn meta(&self, relative: &RelPath) -> Option<EntryMeta> {
        self.by_path
            .get(relative)
            .map(|&id| self.nodes[id].meta.clone())
    }

    pub(crate) fn live_len(&self) -> usize {
        self.nodes.iter().filter(|node| node.alive).count()
    }

    /// The number of node slots, including tombstones; chunked search iterates ids `0..node_count`.
    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The live node with this stable id, as its raw relative path and metadata. `None` for
    /// tombstones and for the root itself, which whole-library search excludes.
    pub(crate) fn live_node(&self, id: NodeId) -> Option<(&RelPath, &EntryMeta)> {
        let node = self.nodes.get(id)?;
        if !node.alive || node.parent.is_none() {
            return None;
        }
        Some((&node.relative, &node.meta))
    }

    pub(crate) fn relative_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| node.alive && node.meta.kind == EntryKind::File)
            .map(|node| node.relative.as_path())
            .collect();
        files.sort();
        files
    }

    /// Flat live nodes for persistence. Tombstones, stable ids, and logical revision clocks are
    /// process-local and deliberately excluded.
    pub(crate) fn to_nodes(&self) -> Vec<IndexNode> {
        let mut nodes: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| node.alive && node.parent.is_some())
            .map(|node| {
                IndexNode::new(
                    node.relative.as_path(),
                    node.meta.kind,
                    node.meta.stamp.clone(),
                )
            })
            .collect();
        nodes.sort_by(|a, b| a.path.cmp(&b.path));
        nodes
    }

    /// Rebuilds a fresh arena from validated relative nodes. Children are sorted by the same
    /// display order as live listings, so search results do not depend on storage order or old ids.
    pub(crate) fn from_nodes(nodes: &[IndexNode]) -> Result<Self, IndexStoreError> {
        let mut arena = Self::new();
        for node in nodes {
            node.validate()?;
            let relative = RelPath::from_path(&node.path);
            let raw_name = relative
                .file_name()
                .expect("a validated node has a final component")
                .to_os_string();
            let meta = EntryMeta::with_stamp(
                raw_name,
                node.kind,
                node.stamp.clone(),
                EntryTimes::default(),
            );
            arena.ensure_node(&relative, meta, true);
        }
        Ok(arena)
    }

    /// Applies one actual directory read. Older reads cannot replace newer directory contents.
    pub(crate) fn apply(
        &mut self,
        relative: &RelPath,
        revision: u64,
        result: &Result<Reading, String>,
    ) -> bool {
        if self
            .revisions
            .get(relative)
            .is_some_and(|previous| *previous > revision)
            || self.by_path.get(relative).is_some_and(|&id| {
                revision < self.nodes[id].meta_revision
                    && self.nodes[id].meta.kind != EntryKind::Dir
            })
        {
            return false;
        }
        self.revisions.insert(relative.clone(), revision);
        let reading = match result {
            Ok(reading) => reading,
            Err(_) => return true,
        };

        let dir = self.ensure_dir(relative);
        if revision >= self.nodes[dir].meta_revision {
            self.nodes[dir].meta.kind = EntryKind::Dir;
            self.nodes[dir].meta_revision = revision;
        }
        if self.nodes[dir].meta.kind != EntryKind::Dir {
            self.remove_children(dir);
            return false;
        }
        let old_children = self.nodes[dir].children.clone();
        let mut new_children = Vec::with_capacity(reading.entries.len());
        for entry in &reading.entries {
            let child_relative = relative.child(&entry.meta.raw_name);
            // The sorted reading replaces this directory's children below; sorting each
            // insertion into the growing parent would make a wide listing quadratic.
            let child = self.ensure_node(&child_relative, entry.meta.clone(), false);
            if revision >= self.nodes[child].meta_revision {
                if self.nodes[child].meta.kind == EntryKind::Dir
                    && entry.meta.kind != EntryKind::Dir
                {
                    self.remove_children(child);
                }
                self.nodes[child].meta = entry.meta.clone();
                self.nodes[child].meta_revision = revision;
            }
            self.nodes[child].parent = Some(dir);
            new_children.push(child);
        }
        let listed: HashSet<_> = new_children.iter().copied().collect();
        for child in old_children {
            if listed.contains(&child) {
                continue;
            }
            if reading.entry_skips > 0 {
                new_children.push(child);
            } else {
                self.remove_subtree(child);
            }
        }
        self.nodes[dir].children = new_children;
        if reading.entry_skips > 0 {
            self.sort_children(dir);
        }
        true
    }

    /// Restores retained subtrees only where the latest parent listing is not clean.
    pub(crate) fn merge_retained(&mut self, retained: &Arena, authoritative: &HashSet<RelPath>) {
        let mut pending = vec![(0, 0)];
        while let Some((retained_id, current_id)) = pending.pop() {
            let relative = retained.nodes[retained_id].relative.clone();
            if self.nodes[current_id].meta.kind != retained.nodes[retained_id].meta.kind {
                continue;
            }
            if authoritative.contains(&relative) {
                let children = self.nodes[current_id].children.clone();
                for current_child in children {
                    let child_relative = self.nodes[current_child].relative.clone();
                    let Some(&retained_child) = retained.by_path.get(&child_relative) else {
                        continue;
                    };
                    if self.nodes[current_child].meta.kind == EntryKind::Dir
                        && retained.nodes[retained_child].meta.kind == EntryKind::Dir
                    {
                        pending.push((retained_child, current_child));
                    }
                }
                continue;
            }

            let children = retained.nodes[retained_id].children.clone();
            for retained_child in children {
                if !retained.nodes[retained_child].alive {
                    continue;
                }
                let child_relative = retained.nodes[retained_child].relative.clone();
                let meta = retained.nodes[retained_child].meta.clone();
                let current_child = self.ensure_node(&child_relative, meta, true);
                pending.push((retained_child, current_child));
            }
        }
    }

    pub(crate) fn dir_entries(&self, root: &Path, relative: &RelPath) -> Option<Vec<DirEntry>> {
        let &dir = self.by_path.get(relative)?;
        if !self.nodes[dir].alive || self.nodes[dir].meta.kind != EntryKind::Dir {
            return None;
        }
        Some(
            self.nodes[dir]
                .children
                .iter()
                .map(|&id| {
                    let node = &self.nodes[id];
                    DirEntry {
                        path: root.join(node.relative.as_path()),
                        name: node.meta.display_name.clone(),
                        kind: node.meta.kind,
                        times: node.meta.times,
                    }
                })
                .collect(),
        )
    }

    fn ensure_dir(&mut self, relative: &RelPath) -> NodeId {
        let meta = EntryMeta::new(
            relative
                .file_name()
                .unwrap_or_else(|| OsStr::new(""))
                .to_os_string(),
            EntryKind::Dir,
        );
        self.ensure_node(relative, meta, true)
    }

    fn ensure_node(&mut self, relative: &RelPath, meta: EntryMeta, sort_parent: bool) -> NodeId {
        if let Some(&id) = self.by_path.get(relative) {
            return id;
        }
        let mut missing = Vec::new();
        let mut cursor = relative.clone();
        let mut cursor_meta = meta;
        let mut parent = loop {
            if let Some(&id) = self.by_path.get(&cursor) {
                break id;
            }
            let parent_relative = cursor
                .parent()
                .expect("only the root has no parent and it already exists");
            missing.push((cursor.clone(), cursor_meta));
            cursor = parent_relative;
            cursor_meta = EntryMeta::new(
                cursor
                    .file_name()
                    .unwrap_or_else(|| OsStr::new(""))
                    .to_os_string(),
                EntryKind::Dir,
            );
        };
        debug_assert!(sort_parent || missing.len() == 1);
        for (relative, meta) in missing.into_iter().rev() {
            let id = self.nodes.len();
            self.nodes.push(Node {
                relative: relative.clone(),
                parent: Some(parent),
                meta,
                meta_revision: 0,
                children: Vec::new(),
                alive: true,
            });
            self.by_path.insert(relative, id);
            self.nodes[parent].children.push(id);
            if sort_parent {
                self.sort_children(parent);
            }
            parent = id;
        }
        parent
    }

    fn sort_children(&mut self, parent: NodeId) {
        #[cfg(test)]
        {
            self.sort_calls += 1;
        }
        let mut children = std::mem::take(&mut self.nodes[parent].children);
        children.sort_by(|&a, &b| display_order(&self.nodes[a].meta, &self.nodes[b].meta));
        self.nodes[parent].children = children;
    }

    fn remove_children(&mut self, node: NodeId) {
        for child in std::mem::take(&mut self.nodes[node].children) {
            self.remove_subtree(child);
        }
    }

    fn remove_subtree(&mut self, node: NodeId) {
        let mut pending = vec![node];
        while let Some(node) = pending.pop() {
            if !self.nodes[node].alive {
                continue;
            }
            let parent = self.nodes[node].parent;
            pending.extend(std::mem::take(&mut self.nodes[node].children));
            self.nodes[node].alive = false;
            self.by_path.remove(&self.nodes[node].relative);
            if let Some(parent) = parent {
                self.nodes[parent].children.retain(|&child| child != node);
            }
        }
    }
}
