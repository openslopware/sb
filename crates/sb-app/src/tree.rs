//! The browse tree: per-directory listing state plus the flattened visible rows derived from it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use sb_core::{DirEntry, EntryKind, FolderSort, TreeSession, find_match as find};

pub(crate) struct Tree {
    root: PathBuf,
    dirs: HashMap<PathBuf, Dir>,
    /// Derived from `dirs` by `rebuild`; never edited directly.
    rows: Vec<Row>,
    /// The directory order (ADR-0048); files keep the adapter's natural order in every mode.
    sort: FolderSort,
    /// Index into `rows`; meaningless while `rows` is empty.
    cursor: usize,
    /// A restored cursor path that has no visible row yet. Cleared by any cursor move, expand
    /// or collapse.
    pending_cursor: Option<PathBuf>,
    /// The cursor's path while the search filter hides its row (ADR-0046). The cursor follows
    /// a path, not an index: `restore_parked` returns it here on term changes, so clearing the
    /// term comes back to the previously selected row instead of an arbitrary index. Cleared by
    /// explicit cursor moves in `set_cursor`.
    parked: Option<PathBuf>,
    /// A library-search hit waiting for its ancestors. Distinct from restore: a vanished hit never
    /// falls back to an ancestor cursor.
    reveal: Option<Reveal>,
    /// The active search filter (ADR-0046). `None` while no term is active.
    filter: Option<Filter>,
}

/// The active search filter (ADR-0046): rows are limited to name matches for `term`, the `keep`
/// paths (index hits), and the ancestors of both. The visible set is re-derived from the current
/// listings on every rebuild, so a listing that arrives while the filter is active takes effect.
struct Filter {
    term: String,
    keep: HashSet<PathBuf>,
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
            sort: FolderSort::default(),
            cursor: 0,
            pending_cursor: None,
            parked: None,
            reveal: None,
            filter: None,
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
            .or_else(|| self.parked.clone())
            .or_else(|| self.selected().map(|r| r.entry.path.clone()));
        TreeSession {
            expanded,
            cursor,
            sort: self.sort,
        }
    }

    /// Switches the directory order (ADR-0048) and re-derives the rows. Stored listings keep
    /// the adapter's display order, so switching back to `Iname` restores it exactly; files
    /// keep their natural order in every mode.
    pub(crate) fn set_sort(&mut self, sort: FolderSort) {
        if sort == self.sort {
            return;
        }
        self.sort = sort;
        self.rebuild();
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
        self.parked = None;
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

    /// Limits the visible rows to name matches for `term`, the `keep` paths (index hits) and
    /// the ancestors of both (ADR-0046). `None` or an empty term clears the filter. Matching
    /// walks every listed subtree, whether expanded or not, so a collapsed directory with
    /// matches within stays visible; paths outside the root are ignored.
    pub(crate) fn set_filter(&mut self, term: Option<&str>, keep: HashSet<PathBuf>) {
        self.filter = term.filter(|term| !term.is_empty()).map(|term| Filter {
            term: term.to_owned(),
            keep,
        });
        self.rebuild();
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
    /// Re-derives the visible rows, keeping the cursor on the same entry when it is still
    /// visible. When the filter hides the cursor's row, its path is parked so a later term
    /// change can restore it — clearing the term then returns to the previously selected row
    /// instead of stranding the cursor on whatever row slid into its old index (ADR-0046).
    /// Rebuilds never move the cursor to the parked path themselves: results and listings must
    /// not move the cursor, so restoration happens only in `restore_parked` on term changes.
    fn rebuild(&mut self) {
        let selected = self.selected().map(|r| r.entry.path.clone());
        let visible = self.filter.as_ref().map(|filter| {
            let mut visible = HashSet::new();
            for path in &filter.keep {
                mark_with_ancestors(path, &self.root, &mut visible);
            }
            mark_listed_matches(
                &self.dirs,
                &self.root,
                &self.root,
                &filter.term,
                &mut visible,
            );
            visible
        });
        let mut rows = Vec::new();
        self.push_children(&self.root, 0, visible.as_ref(), &mut rows);
        self.rows = rows;
        let index = selected
            .as_deref()
            .and_then(|path| {
                self.rows
                    .iter()
                    .position(|r| r.entry.path.as_path() == path)
            })
            .unwrap_or(self.cursor);
        self.cursor = index.min(self.rows.len().saturating_sub(1));
        if self.parked.is_none()
            && let Some(path) = selected
            && !self.rows.iter().any(|r| r.entry.path.as_path() == path)
        {
            self.parked = Some(path);
        }
    }

    /// Returns the cursor to its parked path when that row is visible again. Called on term
    /// changes only: results and listings never move the cursor (ADR-0046).
    pub(crate) fn restore_parked(&mut self) {
        let Some(path) = self.parked.clone() else {
            return;
        };
        if let Some(index) = self.row_of(&path) {
            self.cursor = index;
            self.parked = None;
        }
    }

    fn push_children(
        &self,
        dir: &Path,
        depth: u16,
        visible: Option<&HashSet<PathBuf>>,
        rows: &mut Vec<Row>,
    ) {
        let Some(Dir {
            expanded: true,
            listing: Listing::Listed(entries),
        }) = self.dirs.get(dir)
        else {
            return;
        };
        for entry in sorted_entries(entries, self.sort) {
            if let Some(visible) = visible
                && !visible.contains(&entry.path)
            {
                // The visible set is ancestor-closed, so no visible row hides below this one.
                continue;
            }
            rows.push(Row {
                entry: entry.clone(),
                depth,
            });
            if entry.kind == EntryKind::Dir {
                self.push_children(&entry.path, depth + 1, visible, rows);
            }
        }
    }
}

/// The entries of one listing in the tree's folder-sort order (ADR-0048). `Iname` keeps the
/// adapter's display order untouched. The time modes re-order only the directories, newest
/// first, with the adapter's order breaking ties and entries missing the asked time sorting
/// last; files keep their natural order behind the directories, so play next still follows
/// the tracks' order.
fn sorted_entries(entries: &[DirEntry], sort: FolderSort) -> Vec<&DirEntry> {
    if sort == FolderSort::Iname {
        return entries.iter().collect();
    }
    let time = |entry: &DirEntry| match sort {
        FolderSort::Iname => None,
        FolderSort::Mtime => entry.times.modified,
        FolderSort::Btime => entry.times.created,
        FolderSort::Ctime => entry.times.changed,
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries {
        if entry.kind == EntryKind::Dir {
            dirs.push(entry);
        } else {
            files.push(entry);
        }
    }
    dirs.sort_by(|a, b| match (time(a), time(b)) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    dirs.extend(files);
    dirs
}

/// Adds `path` and its ancestors up to `root` to `visible`; paths outside the root are ignored.
fn mark_with_ancestors(path: &Path, root: &Path, visible: &mut HashSet<PathBuf>) {
    for ancestor in path.ancestors() {
        if !ancestor.starts_with(root) {
            break;
        }
        visible.insert(ancestor.to_path_buf());
    }
}

/// Marks every listed entry whose name matches `term`, walking listed subtrees whether expanded
/// or not, plus the ancestors that keep those matches reachable. A directory whose own name
/// matches shows its whole listed subtree unfiltered (ADR-0046): its children are the context
/// of the match, not candidates to filter — even when no filename within matches.
fn mark_listed_matches(
    dirs: &HashMap<PathBuf, Dir>,
    root: &Path,
    dir: &Path,
    term: &str,
    visible: &mut HashSet<PathBuf>,
) {
    let Some(Dir {
        listing: Listing::Listed(entries),
        ..
    }) = dirs.get(dir)
    else {
        return;
    };
    for entry in entries {
        if find(&entry.name, term).is_some() {
            mark_with_ancestors(&entry.path, root, visible);
            if entry.kind == EntryKind::Dir {
                mark_subtree(dirs, &entry.path, visible);
            }
        }
        if entry.kind == EntryKind::Dir {
            mark_listed_matches(dirs, root, &entry.path, term, visible);
        }
    }
}

/// Marks a directory's whole listed subtree visible. Unlisted directories mark themselves only;
/// a later listing re-derives the visible set and marks their children then.
fn mark_subtree(dirs: &HashMap<PathBuf, Dir>, dir: &Path, visible: &mut HashSet<PathBuf>) {
    visible.insert(dir.to_path_buf());
    let Some(Dir {
        listing: Listing::Listed(entries),
        ..
    }) = dirs.get(dir)
    else {
        return;
    };
    for entry in entries {
        visible.insert(entry.path.clone());
        if entry.kind == EntryKind::Dir {
            mark_subtree(dirs, &entry.path, visible);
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
            times: sb_core::EntryTimes::default(),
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

    fn expand(tree: &mut Tree, dir: &Path) {
        let index = tree.row_of(dir).expect("the directory has a row");
        tree.set_cursor(index);
        tree.toggle();
    }

    fn names(tree: &Tree) -> Vec<&str> {
        tree.rows().iter().map(|r| r.entry.name.as_str()).collect()
    }

    /// Root lists `a/` and `other.wav`; `a/` lists `kick.wav` and `snare.wav`, expanded.
    fn listed_tree() -> (Tree, PathBuf, PathBuf, PathBuf) {
        let root = PathBuf::from("/lib");
        let dir = root.join("a");
        let file = dir.join("kick.wav");
        let other = root.join("other.wav");
        let snare = dir.join("snare.wav");
        let mut tree = Tree::new(root.clone());
        tree.listed(
            &root,
            Ok(vec![
                entry(&dir, EntryKind::Dir),
                entry(&other, EntryKind::File),
            ]),
        )
        .unwrap();
        expand(&mut tree, &dir);
        tree.listed(
            &dir,
            Ok(vec![
                entry(&file, EntryKind::File),
                entry(&snare, EntryKind::File),
            ]),
        )
        .unwrap();
        (tree, root, dir, file)
    }

    #[test]
    fn filter_keeps_name_matches_and_their_ancestors() {
        let (mut tree, _root, _dir, _file) = listed_tree();
        tree.set_filter(Some("kick"), HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav"]);
        tree.set_filter(Some("KICK"), HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav"], "matching ignores case");
        tree.set_filter(Some("wav"), HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav", "snare.wav", "other.wav"]);
    }

    #[test]
    fn filter_matches_within_collapsed_listed_directories() {
        let (mut tree, _root, dir, _file) = listed_tree();
        expand(&mut tree, &dir);
        assert_eq!(names(&tree), ["a", "other.wav"], "collapsed again");
        tree.set_filter(Some("kick"), HashSet::new());
        assert_eq!(
            names(&tree),
            ["a"],
            "the collapsed directory stays visible for its listed match"
        );
        tree.set_filter(None, HashSet::new());
        assert_eq!(names(&tree), ["a", "other.wav"]);
    }

    #[test]
    fn filter_keep_paths_stay_visible_while_unlisted() {
        let (mut tree, _root, dir, _file) = tree();
        let sub = dir.join("b");
        let hit = sub.join("kick.wav");
        expand(&mut tree, &dir);
        tree.listed(&dir, Ok(vec![entry(&sub, EntryKind::Dir)]))
            .unwrap();
        let keep = HashSet::from([hit.clone()]);
        tree.set_filter(Some("zzz"), keep);
        assert_eq!(
            names(&tree),
            ["a", "b"],
            "the hit's unlisted ancestors stay visible although the term matches nothing loaded"
        );
        assert_eq!(tree.row_of(&hit), None, "the hit itself has no row yet");
    }

    #[test]
    fn a_listing_arriving_under_the_filter_takes_effect() {
        let (mut tree, _root, dir, file) = tree();
        expand(&mut tree, &dir);
        tree.set_filter(Some("kick"), HashSet::new());
        assert!(
            names(&tree).is_empty(),
            "a loading directory without known matches hides"
        );
        tree.listed(&dir, Ok(vec![entry(&file, EntryKind::File)]))
            .unwrap();
        assert_eq!(names(&tree), ["a", "kick.wav"]);
    }

    #[test]
    fn clearing_the_filter_restores_every_row() {
        let (mut tree, _root, _dir, _file) = listed_tree();
        tree.set_filter(Some("kick"), HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav"]);
        tree.set_filter(None, HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav", "snare.wav", "other.wav"]);
        tree.set_filter(Some(""), HashSet::new());
        assert_eq!(names(&tree), ["a", "kick.wav", "snare.wav", "other.wav"]);
    }

    #[test]
    fn a_name_matching_directory_shows_its_whole_subtree_unfiltered() {
        let root = PathBuf::from("/lib");
        let kicks = root.join("kicks");
        let other = root.join("other");
        let mut tree = Tree::new(root.clone());
        tree.listed(
            &root,
            Ok(vec![
                entry(&kicks, EntryKind::Dir),
                entry(&other, EntryKind::Dir),
            ]),
        )
        .unwrap();
        expand(&mut tree, &kicks);
        tree.listed(
            &kicks,
            Ok(vec![
                entry(&kicks.join("kick.wav"), EntryKind::File),
                entry(&kicks.join("snare.wav"), EntryKind::File),
            ]),
        )
        .unwrap();
        expand(&mut tree, &other);
        tree.listed(
            &other,
            Ok(vec![entry(&other.join("hat.wav"), EntryKind::File)]),
        )
        .unwrap();
        tree.set_filter(Some("kicks"), HashSet::new());
        assert_eq!(
            names(&tree),
            ["kicks", "kick.wav", "snare.wav"],
            "the name-matching directory shows all children even though no filename matches; other/ hides"
        );
        tree.set_filter(Some("hat"), HashSet::new());
        assert_eq!(
            names(&tree),
            ["other", "hat.wav"],
            "a filename match inside other/ keeps that directory visible"
        );
    }

    fn timed(path: &Path, kind: EntryKind, secs: Option<u64>) -> DirEntry {
        DirEntry {
            times: sb_core::EntryTimes {
                modified: secs.map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)),
                created: secs.map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)),
                changed: secs.map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)),
            },
            ..entry(path, kind)
        }
    }

    /// Root lists, in adapter order, the directories `a` (100s), `b` (300s), `c` (200s) and
    /// `undated` (no time), then the files `z.wav` and `y.wav`.
    fn sorted_tree() -> Tree {
        let root = PathBuf::from("/lib");
        let mut tree = Tree::new(root.clone());
        tree.listed(
            &root,
            Ok(vec![
                timed(&root.join("a"), EntryKind::Dir, Some(100)),
                timed(&root.join("b"), EntryKind::Dir, Some(300)),
                timed(&root.join("c"), EntryKind::Dir, Some(200)),
                timed(&root.join("undated"), EntryKind::Dir, None),
                timed(&root.join("z.wav"), EntryKind::File, Some(50)),
                timed(&root.join("y.wav"), EntryKind::File, Some(10)),
            ]),
        )
        .unwrap();
        tree
    }

    #[test]
    fn time_sorts_order_directories_newest_first_and_keep_the_files_natural_order() {
        let mut tree = sorted_tree();
        assert_eq!(
            names(&tree),
            ["a", "b", "c", "undated", "z.wav", "y.wav"],
            "Iname keeps the adapter's display order"
        );
        for sort in [FolderSort::Mtime, FolderSort::Btime, FolderSort::Ctime] {
            tree.set_sort(sort);
            assert_eq!(
                names(&tree),
                ["b", "c", "a", "undated", "z.wav", "y.wav"],
                "{sort:?}: newest first, missing times last, files untouched"
            );
        }
        tree.set_sort(FolderSort::Iname);
        assert_eq!(
            names(&tree),
            ["a", "b", "c", "undated", "z.wav", "y.wav"],
            "switching back restores the adapter's order exactly"
        );
    }

    #[test]
    fn equal_times_keep_the_adapter_order_and_the_cursor_follows_its_row() {
        let root = PathBuf::from("/lib");
        let mut tree = Tree::new(root.clone());
        tree.listed(
            &root,
            Ok(vec![
                timed(&root.join("a"), EntryKind::Dir, Some(100)),
                timed(&root.join("b"), EntryKind::Dir, Some(100)),
                timed(&root.join("c"), EntryKind::Dir, Some(100)),
            ]),
        )
        .unwrap();
        tree.set_cursor(2);
        let before = tree.selected().unwrap().entry.path.clone();
        tree.set_sort(FolderSort::Mtime);
        assert_eq!(names(&tree), ["a", "b", "c"], "ties keep the adapter order");
        assert_eq!(
            tree.selected().unwrap().entry.path,
            before,
            "the cursor follows its row across the re-sort"
        );
    }

    #[test]
    fn the_sort_applies_within_expanded_subdirectories_and_rides_the_session() {
        let root = PathBuf::from("/lib");
        let dir = root.join("a");
        let mut tree = Tree::new(root.clone());
        tree.listed(&root, Ok(vec![timed(&dir, EntryKind::Dir, Some(100))]))
            .unwrap();
        expand(&mut tree, &dir);
        tree.listed(
            &dir,
            Ok(vec![
                timed(&dir.join("x"), EntryKind::Dir, Some(1)),
                timed(&dir.join("y"), EntryKind::Dir, Some(2)),
                timed(&dir.join("kick.wav"), EntryKind::File, Some(3)),
            ]),
        )
        .unwrap();
        tree.set_sort(FolderSort::Ctime);
        assert_eq!(names(&tree), ["a", "y", "x", "kick.wav"]);
        assert_eq!(tree.session().sort, FolderSort::Ctime);
    }
}
