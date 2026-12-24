//! The browse tree: per-directory listing state plus the flattened visible rows derived from it.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use sb_core::{DirEntry, EntryKind, TreeSession};

pub(crate) struct Tree {
    root: PathBuf,
    dirs: HashMap<PathBuf, Dir>,
    /// Derived from `dirs` by `rebuild`; never edited directly.
    rows: Vec<Row>,
    /// Index into `rows`; meaningless while `rows` is empty.
    cursor: usize,
    /// A restored cursor path that has no visible row yet. Cleared by any cursor move, expand
    /// or collapse.
    pending_cursor: Option<PathBuf>,
    /// A library-search hit waiting for its ancestors. Distinct from restore: a vanished hit never
    /// falls back to an ancestor cursor.
    reveal: Option<Reveal>,
}

struct Reveal {
    target: PathBuf,
    waiting: BTreeSet<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RevealStart {
    Landed(usize),
    Waiting(Vec<PathBuf>),
    Vanished(PathBuf),
    Rejected(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RevealSettle {
    Landed(usize),
    Vanished(PathBuf),
}

#[derive(Default)]
struct Dir {
    expanded: bool,
    listing: Listing,
}

#[derive(Default)]
enum Listing {
    #[default]
    Unlisted,
    Loading,
    Listed(Vec<DirEntry>),
}

pub(crate) struct Row {
    pub(crate) entry: DirEntry,
    pub(crate) depth: u16,
}

impl Tree {
    /// The root starts expanded and loading; the caller lists it.
    pub(crate) fn new(root: PathBuf) -> Self {
        let mut dirs = HashMap::new();
        dirs.insert(
            root.clone(),
            Dir {
                expanded: true,
                listing: Listing::Loading,
            },
        );
        Self {
            root,
            dirs,
            rows: Vec::new(),
            cursor: 0,
            pending_cursor: None,
            reveal: None,
        }
    }

    /// Marks the saved directories expanded and loading and aims the cursor at `cursor` until
    /// [`Tree::settle_restore`] resolves it. Directories outside the root are skipped. Returns
    /// the directories to list.
    pub(crate) fn restore(
        &mut self,
        expanded: impl IntoIterator<Item = PathBuf>,
        cursor: Option<PathBuf>,
    ) -> Vec<PathBuf> {
        self.pending_cursor = cursor;
        let mut to_list = Vec::new();
        for dir in expanded {
            if dir == self.root || !dir.starts_with(&self.root) || self.dirs.contains_key(&dir) {
                continue;
            }
            self.dirs.insert(
                dir.clone(),
                Dir {
                    expanded: true,
                    listing: Listing::Loading,
                },
            );
            to_list.push(dir);
        }
        to_list
    }

    /// Puts the cursor on the pending target once its row is visible, or, once nothing is
    /// loading, on its nearest visible ancestor. Returns whether the target resolved.
    pub(crate) fn settle_restore(&mut self) -> bool {
        let Some(target) = &self.pending_cursor else {
            return false;
        };
        let index = match self.row_of(target) {
            Some(index) => Some(index),
            None if self
                .dirs
                .values()
                .any(|d| matches!(d.listing, Listing::Loading)) =>
            {
                return false;
            }
            None => target.ancestors().skip(1).find_map(|dir| self.row_of(dir)),
        };
        if let Some(index) = index {
            self.cursor = index;
        }
        self.pending_cursor = None;
        true
    }

    /// The expanded directories (sorted, root excluded) and the cursor path, or the pending
    /// target while a restore is still settling.
    pub(crate) fn session(&self) -> TreeSession {
        let mut expanded: Vec<PathBuf> = self
            .dirs
            .iter()
            .filter(|(path, dir)| dir.expanded && **path != self.root)
            .map(|(path, _)| path.clone())
            .collect();
        expanded.sort();
        let cursor = self
            .pending_cursor
            .clone()
            .or_else(|| self.selected().map(|r| r.entry.path.clone()));
        TreeSession { expanded, cursor }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn cursor(&self) -> Option<usize> {
        (!self.rows.is_empty()).then_some(self.cursor)
    }

    pub(crate) fn selected(&self) -> Option<&Row> {
        self.rows.get(self.cursor)
    }

    /// Clamps `index` to the rows; returns whether the cursor moved.
    pub(crate) fn set_cursor(&mut self, index: usize) -> bool {
        self.pending_cursor = None;
        self.reveal = None;
        let Some(last) = self.rows.len().checked_sub(1) else {
            return false;
        };
        let before = self.cursor;
        self.cursor = index.min(last);
        self.cursor != before
    }

    /// The visible row showing `path`.
    pub(crate) fn row_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.entry.path == path)
    }

    /// Expands a hit's ancestors and returns the urgent listings needed to make its row visible.
    /// An explicit reveal supersedes restore and any older reveal. Root and outside paths are
    /// rejected; a target that never appears is reported as vanished, never as an ancestor cursor.
    pub(crate) fn reveal(&mut self, target: &Path) -> RevealStart {
        self.pending_cursor = None;
        self.reveal = None;
        if target == self.root || !target.starts_with(&self.root) {
            return RevealStart::Rejected(target.to_path_buf());
        }
        let mut waiting = BTreeSet::new();
        let ancestors: Vec<_> = target
            .ancestors()
            .skip(1)
            .filter(|dir| dir.starts_with(&self.root))
            .collect();
        for dir in ancestors.into_iter().rev() {
            let state = self.dirs.entry(dir.to_path_buf()).or_default();
            state.expanded = true;
            match state.listing {
                Listing::Unlisted => {
                    state.listing = Listing::Loading;
                    waiting.insert(dir.to_path_buf());
                }
                Listing::Loading => {
                    waiting.insert(dir.to_path_buf());
                }
                Listing::Listed(_) => {}
            }
        }
        self.rebuild();
        if let Some(index) = self.row_of(target) {
            return RevealStart::Landed(index);
        }
        if waiting.is_empty() {
            return RevealStart::Vanished(target.to_path_buf());
        }
        let dirs = waiting.iter().cloned().collect();
        self.reveal = Some(Reveal {
            target: target.to_path_buf(),
            waiting,
        });
        RevealStart::Waiting(dirs)
    }

    /// Applies one ancestor listing to the pending reveal. Lands as soon as the target row exists;
    /// once every waited directory has answered without producing it, reports the hit as vanished.
    pub(crate) fn settle_reveal(&mut self, dir: &Path) -> Option<RevealSettle> {
        let (target, drained) = {
            let reveal = self.reveal.as_mut()?;
            reveal.waiting.remove(dir);
            (reveal.target.clone(), reveal.waiting.is_empty())
        };
        if let Some(index) = self.row_of(&target) {
            self.reveal = None;
            return Some(RevealSettle::Landed(index));
        }
        if drained {
            self.reveal = None;
            return Some(RevealSettle::Vanished(target));
        }
        None
    }

    pub(crate) fn cancel_reveal(&mut self) {
        self.reveal = None;
    }

    /// The file after `file` in its directory's listing, skipping directories. Independent of what
    /// is expanded or visible; `None` when the directory is not listed or `file` is its last file.
    pub(crate) fn next_file_after(&self, file: &Path) -> Option<PathBuf> {
        let Some(Dir {
            listing: Listing::Listed(entries),
            ..
        }) = self.dirs.get(file.parent()?)
        else {
            return None;
        };
        entries
            .iter()
            .skip_while(|e| e.path != file)
            .skip(1)
            .find(|e| e.kind == EntryKind::File)
            .map(|e| e.path.clone())
    }

    pub(crate) fn is_expanded(&self, dir: &Path) -> bool {
        self.dirs.get(dir).is_some_and(|d| d.expanded)
    }

    pub(crate) fn is_loading(&self, dir: &Path) -> bool {
        self.dirs
            .get(dir)
            .is_some_and(|d| matches!(d.listing, Listing::Loading))
    }

    /// Whether this directory's filtered listing has arrived and contains no audio or subdirectories.
    pub(crate) fn is_known_empty(&self, dir: &Path) -> bool {
        self.dirs
            .get(dir)
            .is_some_and(|d| matches!(&d.listing, Listing::Listed(entries) if entries.is_empty()))
    }

    /// Expands or collapses the directory under the cursor. Returns the directory to list when it
    /// was expanded for the first time.
    pub(crate) fn toggle(&mut self) -> Option<PathBuf> {
        self.pending_cursor = None;
        self.reveal = None;
        let row = self.selected().filter(|r| r.entry.kind == EntryKind::Dir)?;
        let path = row.entry.path.clone();
        let dir = self.dirs.entry(path.clone()).or_default();
        dir.expanded = !dir.expanded;
        let list = dir.expanded && matches!(dir.listing, Listing::Unlisted);
        if list {
            dir.listing = Listing::Loading;
        }
        self.rebuild();
        list.then_some(path)
    }

    /// Collapses the expanded directory under the cursor, or moves the cursor to the parent row.
    pub(crate) fn collapse_or_parent(&mut self) -> bool {
        self.pending_cursor = None;
        self.reveal = None;
        let Some(row) = self.selected() else {
            return false;
        };
        if row.entry.kind == EntryKind::Dir && self.is_expanded(&row.entry.path) {
            let path = row.entry.path.clone();
            if let Some(dir) = self.dirs.get_mut(&path) {
                dir.expanded = false;
            }
            self.rebuild();
            return false;
        }
        let Some(parent_depth) = row.depth.checked_sub(1) else {
            return false;
        };
        let parent = self.rows[..self.cursor]
            .iter()
            .rposition(|r| r.depth == parent_depth);
        parent.is_some_and(|index| self.set_cursor(index))
    }

    /// Applies a listing. A listing nobody is waiting for is ignored. A failed listing collapses
    /// the directory so the next expand retries; the message is returned.
    pub(crate) fn listed(
        &mut self,
        dir: &Path,
        result: Result<Vec<DirEntry>, String>,
    ) -> Result<(), String> {
        let Some(state) = self
            .dirs
            .get_mut(dir)
            .filter(|d| matches!(d.listing, Listing::Loading))
        else {
            return Ok(());
        };
        let outcome = match result {
            Ok(entries) => {
                state.listing = Listing::Listed(entries);
                Ok(())
            }
            Err(message) => {
                *state = Dir::default();
                Err(message)
            }
        };
        self.rebuild();
        outcome
    }

    /// Re-derives the visible rows, keeping the cursor on the same entry when it is still visible.
    fn rebuild(&mut self) {
        let keep = self.selected().map(|r| r.entry.path.clone());
        let mut rows = Vec::new();
        self.push_children(&self.root, 0, &mut rows);
        self.rows = rows;
        let index = keep
            .and_then(|path| self.rows.iter().position(|r| r.entry.path == path))
            .unwrap_or(self.cursor);
        self.cursor = index.min(self.rows.len().saturating_sub(1));
    }

    fn push_children(&self, dir: &Path, depth: u16, rows: &mut Vec<Row>) {
        let Some(Dir {
            expanded: true,
            listing: Listing::Listed(entries),
        }) = self.dirs.get(dir)
        else {
            return;
        };
        for entry in entries {
            rows.push(Row {
                entry: entry.clone(),
                depth,
            });
            if entry.kind == EntryKind::Dir {
                self.push_children(&entry.path, depth + 1, rows);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &Path, kind: EntryKind) -> DirEntry {
        DirEntry {
            path: path.to_path_buf(),
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            kind,
        }
    }

    fn tree() -> (Tree, PathBuf, PathBuf, PathBuf) {
        let root = PathBuf::from("/lib");
        let dir = root.join("a");
        let file = dir.join("kick.wav");
        let mut tree = Tree::new(root.clone());
        tree.listed(&root, Ok(vec![entry(&dir, EntryKind::Dir)]))
            .unwrap();
        (tree, root, dir, file)
    }

    #[test]
    fn reveal_lists_ancestors_then_lands_only_when_the_hit_appears() {
        let (mut tree, _root, dir, file) = tree();
        assert_eq!(tree.reveal(&file), RevealStart::Waiting(vec![dir.clone()]));
        tree.listed(&dir, Ok(vec![entry(&file, EntryKind::File)]))
            .unwrap();
        let landed = tree.settle_reveal(&dir).unwrap();
        let RevealSettle::Landed(index) = landed else {
            panic!("expected the hit to land, got {landed:?}");
        };
        assert_eq!(tree.rows()[index].entry.path, file);
    }

    #[test]
    fn a_vanished_hit_never_falls_back_to_an_ancestor() {
        let (mut tree, _root, dir, file) = tree();
        let before = tree.selected().unwrap().entry.path.clone();
        assert_eq!(tree.reveal(&file), RevealStart::Waiting(vec![dir.clone()]));
        tree.listed(&dir, Ok(vec![])).unwrap();
        assert_eq!(tree.settle_reveal(&dir), Some(RevealSettle::Vanished(file)));
        assert_eq!(tree.selected().unwrap().entry.path, before);
    }

    #[test]
    fn user_cursor_movement_cancels_reveal() {
        let (mut tree, _root, dir, file) = tree();
        assert!(matches!(tree.reveal(&file), RevealStart::Waiting(_)));
        tree.set_cursor(0);
        tree.listed(&dir, Ok(vec![entry(&file, EntryKind::File)]))
            .unwrap();
        assert_eq!(tree.settle_reveal(&dir), None);
    }

    #[test]
    fn reveal_rejects_root_and_outside_paths() {
        let (mut tree, root, _dir, _file) = tree();
        assert_eq!(tree.reveal(&root), RevealStart::Rejected(root.clone()));
        let outside = PathBuf::from("/elsewhere/kick.wav");
        assert_eq!(tree.reveal(&outside), RevealStart::Rejected(outside));
    }
}
