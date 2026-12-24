//! Shelves domain logic (spec §7, ADR-0004), shared by `sb-app` and the shelf store.
//!
//! The persisted JSON shape is defined here, by `ShelfSet`'s serde implementation, so every store
//! writes the same format:
//!
//! ```json
//! {"version":2,"shelves":[{"name":"Kicks","items":[{"path":"/s/k.wav","region":null}]}]}
//! ```
//!
//! Deserialising rejects an unknown `version`, duplicate shelf names (case-insensitive) and
//! duplicate items within a shelf. Version 1 files carry one extra key, `last_used`, which is
//! dropped on load (ADR-0035): the last-used shelf lives in the state store's `[shelves]` slice
//! now, not next to the shelf contents.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::timeline::Region;

/// A shelf name: trimmed, non-empty. Equality and hashing are case-insensitive; the original
/// spelling is kept for display.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ShelfName {
    display: String,
    key: String,
}

impl ShelfName {
    pub fn new(name: &str) -> Result<Self, ShelfError> {
        let display = name.trim();
        if display.is_empty() {
            return Err(ShelfError::EmptyName);
        }
        Ok(Self {
            display: display.to_owned(),
            key: display.to_lowercase(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.display
    }

    /// The shelf's export directory name (spec §7): each `/`, each `\0` and each leading `.`
    /// becomes `_`.
    pub fn dir_name(&self) -> String {
        let mut leading = true;
        self.display
            .chars()
            .map(|c| {
                leading &= c == '.';
                if leading || c == '/' || c == '\0' {
                    '_'
                } else {
                    c
                }
            })
            .collect()
    }
}

impl PartialEq for ShelfName {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for ShelfName {}

impl Hash for ShelfName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

impl fmt::Display for ShelfName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display)
    }
}

impl TryFrom<String> for ShelfName {
    type Error = ShelfError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        ShelfName::new(&value)
    }
}

impl From<ShelfName> for String {
    fn from(name: ShelfName) -> Self {
        name.display
    }
}

/// A shelf member. `path` is absolute; `region` is always `None` in the MVP.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShelfItem {
    pub path: PathBuf,
    pub region: Option<Region>,
}

impl ShelfItem {
    pub fn whole_file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            region: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    name: ShelfName,
    items: Vec<ShelfItem>,
}

impl Shelf {
    pub fn name(&self) -> &ShelfName {
        &self.name
    }

    /// In insertion order, without duplicates.
    pub fn items(&self) -> &[ShelfItem] {
        &self.items
    }

    pub fn contains_path(&self, path: &Path) -> bool {
        self.items.iter().any(|item| item.path == path)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// The item was already on the shelf; nothing changed.
    AlreadyPresent,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShelfError {
    #[error("shelf name must not be empty")]
    EmptyName,
    #[error("a shelf named \"{0}\" already exists")]
    Exists(ShelfName),
    #[error("no shelf named \"{0}\"")]
    NotFound(ShelfName),
    #[error("unsupported shelves format version {0}")]
    UnsupportedVersion(u32),
    #[error("shelf \"{shelf}\" lists {path} twice")]
    DuplicateItem { shelf: ShelfName, path: PathBuf },
}

/// All shelves in display (creation) order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ShelfSetRepr", into = "ShelfSetRepr")]
pub struct ShelfSet {
    shelves: Vec<Shelf>,
}

impl ShelfSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shelves(&self) -> &[Shelf] {
        &self.shelves
    }

    pub fn is_empty(&self) -> bool {
        self.shelves.is_empty()
    }

    pub fn get(&self, name: &ShelfName) -> Option<&Shelf> {
        self.shelves.iter().find(|s| &s.name == name)
    }

    /// Lookup by user-typed text: trimmed, case-insensitive, exact (not a substring match).
    pub fn find_case_insensitive(&self, text: &str) -> Option<&Shelf> {
        ShelfName::new(text).ok().and_then(|name| self.get(&name))
    }

    /// Appends an empty shelf at the end of the display order.
    pub fn create(&mut self, name: ShelfName) -> Result<&Shelf, ShelfError> {
        if self.get(&name).is_some() {
            return Err(ShelfError::Exists(name));
        }
        self.shelves.push(Shelf {
            name,
            items: Vec::new(),
        });
        Ok(self.shelves.last().expect("just pushed"))
    }

    pub fn delete(&mut self, name: &ShelfName) -> Result<Shelf, ShelfError> {
        let index = self.index_of(name)?;
        Ok(self.shelves.remove(index))
    }

    /// Appends `item` unless the shelf already holds the same `(path, region)`.
    pub fn add(&mut self, name: &ShelfName, item: ShelfItem) -> Result<AddOutcome, ShelfError> {
        let index = self.index_of(name)?;
        let shelf = &mut self.shelves[index];
        if shelf.items.contains(&item) {
            return Ok(AddOutcome::AlreadyPresent);
        }
        shelf.items.push(item);
        Ok(AddOutcome::Added)
    }

    /// Returns whether the item was on the shelf.
    pub fn remove(&mut self, name: &ShelfName, item: &ShelfItem) -> Result<bool, ShelfError> {
        let index = self.index_of(name)?;
        let items = &mut self.shelves[index].items;
        let before = items.len();
        items.retain(|i| i != item);
        Ok(items.len() != before)
    }

    /// Shelves holding `path` (with any region), in display order.
    pub fn shelves_of(&self, path: &Path) -> Vec<&ShelfName> {
        self.shelves
            .iter()
            .filter(|s| s.contains_path(path))
            .map(|s| &s.name)
            .collect()
    }

    fn index_of(&self, name: &ShelfName) -> Result<usize, ShelfError> {
        self.shelves
            .iter()
            .position(|s| &s.name == name)
            .ok_or_else(|| ShelfError::NotFound(name.clone()))
    }
}

const FORMAT_VERSION: u32 = 2;

/// The persisted shape. A version 1 file carries one extra key, `last_used`, which serde
/// ignores here, so a v1 file loads with it dropped (ADR-0035).
#[derive(Serialize, Deserialize)]
struct ShelfSetRepr {
    version: u32,
    shelves: Vec<Shelf>,
}

impl From<ShelfSet> for ShelfSetRepr {
    fn from(set: ShelfSet) -> Self {
        Self {
            version: FORMAT_VERSION,
            shelves: set.shelves,
        }
    }
}

impl TryFrom<ShelfSetRepr> for ShelfSet {
    type Error = ShelfError;

    fn try_from(repr: ShelfSetRepr) -> Result<Self, Self::Error> {
        if repr.version != FORMAT_VERSION && repr.version != 1 {
            return Err(ShelfError::UnsupportedVersion(repr.version));
        }
        let mut set = ShelfSet::new();
        for shelf in repr.shelves {
            set.create(shelf.name.clone())?;
            for item in shelf.items {
                if set.add(&shelf.name, item.clone())? == AddOutcome::AlreadyPresent {
                    return Err(ShelfError::DuplicateItem {
                        shelf: shelf.name,
                        path: item.path,
                    });
                }
            }
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::Frame;

    fn name(s: &str) -> ShelfName {
        ShelfName::new(s).expect("valid name")
    }

    #[test]
    fn names_are_trimmed_non_empty_and_compared_case_insensitively() {
        assert_eq!(ShelfName::new("   "), Err(ShelfError::EmptyName));
        let n = name("  Drum Loops ");
        assert_eq!(
            n.as_str(),
            "Drum Loops",
            "display keeps case, drops padding"
        );
        assert_eq!(n, name("drum loops"));
    }

    #[test]
    fn create_rejects_case_insensitive_duplicates_and_keeps_creation_order() {
        let mut set = ShelfSet::new();
        set.create(name("Kicks")).unwrap();
        set.create(name("Snares")).unwrap();
        assert_eq!(
            set.create(name("KICKS")),
            Err(ShelfError::Exists(name("kicks")))
        );
        let order: Vec<_> = set.shelves().iter().map(|s| s.name().as_str()).collect();
        assert_eq!(order, ["Kicks", "Snares"]);
    }

    #[test]
    fn find_is_exact_case_insensitive_and_trimmed() {
        let mut set = ShelfSet::new();
        set.create(name("One Shots")).unwrap();
        assert_eq!(
            set.find_case_insensitive(" one shots ")
                .map(|s| s.name().as_str()),
            Some("One Shots")
        );
        assert!(
            set.find_case_insensitive("one").is_none(),
            "no substring match"
        );
        assert!(set.find_case_insensitive("").is_none());
    }

    #[test]
    fn add_is_idempotent_per_path_and_region_and_keeps_insertion_order() {
        let mut set = ShelfSet::new();
        let kicks = name("Kicks");
        set.create(kicks.clone()).unwrap();
        let a = ShelfItem::whole_file("/s/a.wav");
        let b = ShelfItem::whole_file("/s/b.wav");
        let a_region = ShelfItem {
            path: "/s/a.wav".into(),
            region: Some(Region::new(Frame(0), Frame(10)).unwrap()),
        };
        assert_eq!(set.add(&kicks, b.clone()), Ok(AddOutcome::Added));
        assert_eq!(set.add(&kicks, a.clone()), Ok(AddOutcome::Added));
        assert_eq!(set.add(&kicks, a.clone()), Ok(AddOutcome::AlreadyPresent));
        assert_eq!(
            set.add(&kicks, a_region.clone()),
            Ok(AddOutcome::Added),
            "same path with a different region is a different item"
        );
        assert_eq!(set.get(&kicks).unwrap().items(), [b, a, a_region]);
    }

    #[test]
    fn add_to_missing_shelf_fails() {
        let mut set = ShelfSet::new();
        assert_eq!(
            set.add(&name("nope"), ShelfItem::whole_file("/a.wav")),
            Err(ShelfError::NotFound(name("nope")))
        );
    }

    #[test]
    fn delete_removes_the_shelf_and_reports_unknown_names() {
        let mut set = ShelfSet::new();
        let (a, b) = (name("A"), name("B"));
        set.create(a.clone()).unwrap();
        set.create(b.clone()).unwrap();
        set.add(&a, ShelfItem::whole_file("/x.wav")).unwrap();
        let removed = set.delete(&b).unwrap();
        assert_eq!(removed.name(), &b, "unrelated delete");
        assert_eq!(set.shelves().len(), 1);
        let removed = set.delete(&name("a")).unwrap();
        assert_eq!(removed.items().len(), 1);
        assert!(set.is_empty());
        assert_eq!(set.delete(&a), Err(ShelfError::NotFound(a)));
    }

    #[test]
    fn remove_reports_whether_the_item_was_present() {
        let mut set = ShelfSet::new();
        let a = name("A");
        set.create(a.clone()).unwrap();
        let x = ShelfItem::whole_file("/x.wav");
        set.add(&a, x.clone()).unwrap();
        assert_eq!(set.remove(&a, &x), Ok(true));
        assert_eq!(set.remove(&a, &x), Ok(false));
        assert!(set.get(&a).unwrap().items().is_empty());
    }

    #[test]
    fn shelves_of_lists_every_shelf_holding_the_path_in_display_order() {
        let mut set = ShelfSet::new();
        let (a, b, c) = (name("A"), name("B"), name("C"));
        for n in [&a, &b, &c] {
            set.create(n.clone()).unwrap();
        }
        set.add(&c, ShelfItem::whole_file("/x.wav")).unwrap();
        set.add(&a, ShelfItem::whole_file("/x.wav")).unwrap();
        set.add(&b, ShelfItem::whole_file("/y.wav")).unwrap();
        assert_eq!(set.shelves_of(Path::new("/x.wav")), [&a, &c]);
        assert!(set.shelves_of(Path::new("/nope.wav")).is_empty());
    }

    #[test]
    fn dir_name_replaces_slashes_nuls_and_leading_dots() {
        let cases = [
            ("Kicks", "Kicks"),
            ("Drum Loops", "Drum Loops"),
            ("a/b", "a_b"),
            ("a\0b", "a_b"),
            (".hidden", "_hidden"),
            ("..", "__"),
            ("...", "___"),
            ("..x", "__x"),
            ("..a.b", "__a.b"),
            ("../up", "___up"),
            ("x.y", "x.y"),
            ("x..", "x.."),
        ];
        for (input, expected) in cases {
            assert_eq!(name(input).dir_name(), expected, "{input:?}");
        }
    }

    #[test]
    fn json_roundtrip_uses_the_versioned_format() {
        let mut set = ShelfSet::new();
        let kicks = name("Kicks");
        set.create(kicks.clone()).unwrap();
        set.add(&kicks, ShelfItem::whole_file("/s/k.wav")).unwrap();
        let json = serde_json::to_string(&set).unwrap();
        assert_eq!(
            json,
            r#"{"version":2,"shelves":[{"name":"Kicks","items":[{"path":"/s/k.wav","region":null}]}]}"#
        );
        let back: ShelfSet = serde_json::from_str(&json).unwrap();
        assert_eq!(back, set);
    }

    #[test]
    fn json_version_1_loads_with_last_used_dropped() {
        // A v1 file keeps loading; its `last_used` key is dropped (ADR-0035), even when it
        // names no shelf, and the set re-saves as version 2 without the key.
        for last_used in [r#""Kicks""#, r#""ghost""#, "null"] {
            let json = format!(
                r#"{{"version":1,"shelves":[{{"name":"Kicks","items":[{{"path":"/s/k.wav","region":null}}]}}],"last_used":{last_used}}}"#
            );
            let set: ShelfSet = serde_json::from_str(&json).unwrap();
            let mut expected = ShelfSet::new();
            let kicks = name("Kicks");
            expected.create(kicks.clone()).unwrap();
            expected
                .add(&kicks, ShelfItem::whole_file("/s/k.wav"))
                .unwrap();
            assert_eq!(set, expected, "last_used = {last_used}");
            assert_eq!(
                serde_json::to_string(&set).unwrap(),
                r#"{"version":2,"shelves":[{"name":"Kicks","items":[{"path":"/s/k.wav","region":null}]}]}"#,
                "re-saved as version 2 without last_used"
            );
        }
    }

    #[test]
    fn json_with_invalid_content_is_rejected() {
        let cases = [
            (r#"{"version":3,"shelves":[]}"#, "version"),
            (
                r#"{"version":2,"shelves":[{"name":"a","items":[]},{"name":"A","items":[]}]}"#,
                "duplicate name",
            ),
            (
                r#"{"version":2,"shelves":[{"name":"a","items":[{"path":"/x","region":null},{"path":"/x","region":null}]}]}"#,
                "duplicate item",
            ),
            (
                r#"{"version":2,"shelves":[{"name":" ","items":[]}]}"#,
                "empty name",
            ),
        ];
        for (json, what) in cases {
            assert!(
                serde_json::from_str::<ShelfSet>(json).is_err(),
                "{what} must be rejected"
            );
        }
    }
}
