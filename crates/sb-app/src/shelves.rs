//! The shelves pane rows, the picker, and export naming.

use std::collections::HashSet;
use std::path::Path;

use sb_core::{PickerItem, ShelfCursor, ShelfItem, ShelfName, ShelfSet, ShelvesSession};

/// Identity of a shelves-pane row. The view's `ShelfRow::Member` carries no path, so the app keeps
/// this mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShelfRowId {
    Shelf(ShelfName),
    Member(ShelfName, ShelfItem),
}

impl ShelfRowId {
    pub(crate) fn shelf(&self) -> &ShelfName {
        match self {
            ShelfRowId::Shelf(name) | ShelfRowId::Member(name, _) => name,
        }
    }
}

pub(crate) struct ShelfPane {
    expanded: HashSet<ShelfName>,
    /// The cursor row's stable identity, resolved against the derived rows on every use.
    cursor: Option<ShelfRowId>,
}

impl ShelfPane {
    /// Expands the saved shelves that still exist and puts the cursor on the saved row: the
    /// member, else its shelf, else the first row.
    pub(crate) fn restore(set: &ShelfSet, session: &ShelvesSession) -> Self {
        let mut pane = Self {
            expanded: session
                .expanded
                .iter()
                .filter(|name| set.get(name).is_some())
                .cloned()
                .collect(),
            cursor: None,
        };
        let rows = pane.rows(set);
        let on_member = |row: &ShelfRowId| match (row, &session.cursor) {
            (ShelfRowId::Member(shelf, item), Some(ShelfCursor::Member(name, path))) => {
                shelf == name && item.path == *path
            }
            _ => false,
        };
        let on_shelf = |row: &ShelfRowId| match (row, &session.cursor) {
            (
                ShelfRowId::Shelf(shelf),
                Some(ShelfCursor::Shelf(name) | ShelfCursor::Member(name, _)),
            ) => shelf == name,
            _ => false,
        };
        pane.cursor = rows
            .iter()
            .find(|row| on_member(row))
            .or_else(|| rows.iter().find(|row| on_shelf(row)))
            .or_else(|| rows.first())
            .cloned();
        pane
    }

    /// The expanded shelves in display order and the cursor row.
    pub(crate) fn session(&self, set: &ShelfSet) -> ShelvesSession {
        ShelvesSession {
            expanded: set
                .shelves()
                .iter()
                .map(|shelf| shelf.name())
                .filter(|name| self.expanded.contains(*name))
                .cloned()
                .collect(),
            cursor: self.selected(set).map(|row| match row {
                ShelfRowId::Shelf(name) => ShelfCursor::Shelf(name),
                ShelfRowId::Member(name, item) => ShelfCursor::Member(name, item.path),
            }),
        }
    }

    /// Shelves in display order, each followed by its members when expanded.
    pub(crate) fn rows(&self, set: &ShelfSet) -> Vec<ShelfRowId> {
        let mut rows = Vec::new();
        for shelf in set.shelves() {
            rows.push(ShelfRowId::Shelf(shelf.name().clone()));
            if self.expanded.contains(shelf.name()) {
                rows.extend(
                    shelf
                        .items()
                        .iter()
                        .map(|item| ShelfRowId::Member(shelf.name().clone(), item.clone())),
                );
            }
        }
        rows
    }

    pub(crate) fn is_expanded(&self, name: &ShelfName) -> bool {
        self.expanded.contains(name)
    }

    /// The cursor's index in the derived rows, when its identity still resolves.
    pub(crate) fn cursor(&self, set: &ShelfSet) -> Option<usize> {
        let rows = self.rows(set);
        self.cursor
            .as_ref()
            .and_then(|cursor| rows.iter().position(|row| row == cursor))
    }

    /// The cursor row, when its identity still resolves against the derived rows.
    pub(crate) fn selected(&self, set: &ShelfSet) -> Option<ShelfRowId> {
        let rows = self.rows(set);
        self.cursor
            .as_ref()
            .and_then(|cursor| rows.iter().find(|row| *row == cursor).cloned())
    }

    /// Clamps `index`; returns whether the cursor moved.
    pub(crate) fn set_cursor(&mut self, set: &ShelfSet, index: usize) -> bool {
        let rows = self.rows(set);
        let Some(last) = rows.len().checked_sub(1) else {
            return false;
        };
        let target = rows[index.min(last)].clone();
        let moved = self.cursor.as_ref() != Some(&target);
        self.cursor = Some(target);
        moved
    }

    /// Expands a collapsed shelf, collapses an expanded one; the cursor stays on the shelf row.
    pub(crate) fn toggle(&mut self, set: &ShelfSet, name: &ShelfName) {
        if !self.expanded.remove(name) {
            self.expanded.insert(name.clone());
        }
        self.focus_shelf(set, name);
    }

    pub(crate) fn collapse(&mut self, set: &ShelfSet, name: &ShelfName) {
        self.expanded.remove(name);
        self.focus_shelf(set, name);
    }

    fn focus_shelf(&mut self, set: &ShelfSet, name: &ShelfName) {
        let target = ShelfRowId::Shelf(name.clone());
        if self.rows(set).contains(&target) {
            self.cursor = Some(target);
        }
    }

    /// After `set` changed: back onto the row `before` if it still exists. A vanished member
    /// falls back to its shelf row and a vanished shelf to the first row, mirroring how the
    /// tree puts a vanished cursor on its nearest visible ancestor.
    pub(crate) fn retarget(&mut self, set: &ShelfSet, before: Option<ShelfRowId>) {
        self.expanded.retain(|name| set.get(name).is_some());
        let rows = self.rows(set);
        let target = before.or_else(|| self.cursor.clone());
        self.cursor = target
            .and_then(|target| resolve_row(&target, &rows))
            .or_else(|| rows.first().cloned());
    }
}

/// The row `id` resolves to in `rows`: itself when still present, else its shelf row.
fn resolve_row(id: &ShelfRowId, rows: &[ShelfRowId]) -> Option<ShelfRowId> {
    if rows.contains(id) {
        return Some(id.clone());
    }
    match id {
        ShelfRowId::Member(shelf, _) => rows
            .iter()
            .find(|row| matches!(row, ShelfRowId::Shelf(name) if name == shelf))
            .cloned(),
        ShelfRowId::Shelf(_) => None,
    }
}

/// The member after the first occurrence of `file` in shelf `name`; `None` when `file` is not on
/// the shelf or is its last member.
pub(crate) fn next_member_after(
    set: &ShelfSet,
    name: &ShelfName,
    file: &Path,
) -> Option<ShelfItem> {
    set.get(name)?
        .items()
        .iter()
        .skip_while(|item| item.path != file)
        .nth(1)
        .cloned()
}

/// Picker entries for `filter`: shelves whose name contains it (case-insensitive), then a new
/// shelf entry unless the trimmed filter is empty or names an existing shelf exactly.
pub(crate) fn picker_items(set: &ShelfSet, filter: &str) -> Vec<PickerItem> {
    let needle = filter.trim().to_lowercase();
    let mut items: Vec<PickerItem> = set
        .shelves()
        .iter()
        .filter(|s| s.name().as_str().to_lowercase().contains(&needle))
        .map(|s| PickerItem::Shelf {
            name: s.name().to_string(),
            count: s.items().len(),
        })
        .collect();
    if let Ok(name) = ShelfName::new(filter)
        && set.get(&name).is_none()
    {
        items.push(PickerItem::NewShelf {
            name: name.to_string(),
        });
    }
    items
}

/// The shelf picker's state; its items are derived from the shelf set and `filter`.
pub(crate) struct Picker {
    /// The file to add.
    pub(crate) file: std::path::PathBuf,
    pub(crate) filter: String,
    pub(crate) selected: usize,
}

impl Picker {
    /// Starts on the last-used shelf, else the first.
    pub(crate) fn new(
        file: std::path::PathBuf,
        set: &ShelfSet,
        last_used: Option<&ShelfName>,
    ) -> Self {
        let selected = last_used
            .and_then(|last| set.shelves().iter().position(|s| s.name() == last))
            .unwrap_or(0);
        Self {
            file,
            filter: String::new(),
            selected,
        }
    }

    /// After the filter changed: an exact match if listed, else the first item.
    pub(crate) fn reselect(&mut self, set: &ShelfSet) {
        let exact = set.find_case_insensitive(&self.filter).map(|s| s.name());
        self.selected = picker_items(set, &self.filter)
            .iter()
            .position(|item| {
                matches!(item, PickerItem::Shelf { name, .. }
                    if exact.is_some_and(|e| e.as_str() == name))
            })
            .unwrap_or(0);
    }

    pub(crate) fn step(&mut self, set: &ShelfSet, delta: isize) {
        let last = picker_items(set, &self.filter).len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }
}
