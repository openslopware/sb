//! Per-root session state restored on the next start in the same root (ADR-0016).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::input::Pane;
use crate::shelf::ShelfName;

/// Where the user left off in one root. Missing keys load as defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub focus: Pane,
    pub tree: TreeSession,
    pub shelves: ShelvesSession,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeSession {
    /// Absolute paths. The root is always expanded and never listed.
    pub expanded: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PathBuf>,
    /// The directory order of the tree (ADR-0048); missing loads as `Iname`.
    pub sort: FolderSort,
}

/// The order the tree lists a directory's subdirectories in (ADR-0048). Files always keep the
/// adapter's natural case-insensitive order; only the directories' order changes. The serde
/// names match the command names.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderSort {
    /// Directories first, in natural case-insensitive name order — the adapter's display order.
    #[default]
    Iname,
    /// Newest modification time first.
    Mtime,
    /// Newest creation (birth) time first; directories without one sort last.
    Btime,
    /// Newest metadata-change time (Unix ctime) first; directories without one sort last.
    Ctime,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelvesSession {
    pub expanded: Vec<ShelfName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<ShelfCursor>,
}

/// The shelves pane's cursor row. Serde form: `{ shelf = "x" }` or
/// `{ shelf = "x", member = "/p" }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ShelfCursorRepr", into = "ShelfCursorRepr")]
pub enum ShelfCursor {
    Shelf(ShelfName),
    Member(ShelfName, PathBuf),
}

#[derive(Serialize, Deserialize)]
struct ShelfCursorRepr {
    shelf: ShelfName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    member: Option<PathBuf>,
}

impl From<ShelfCursorRepr> for ShelfCursor {
    fn from(repr: ShelfCursorRepr) -> Self {
        match repr.member {
            Some(member) => Self::Member(repr.shelf, member),
            None => Self::Shelf(repr.shelf),
        }
    }
}

impl From<ShelfCursor> for ShelfCursorRepr {
    fn from(cursor: ShelfCursor) -> Self {
        match cursor {
            ShelfCursor::Shelf(shelf) => Self {
                shelf,
                member: None,
            },
            ShelfCursor::Member(shelf, member) => Self {
                shelf,
                member: Some(member),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> ShelfName {
        ShelfName::new(s).unwrap()
    }

    fn full() -> Session {
        Session {
            focus: Pane::Shelves,
            tree: TreeSession {
                expanded: vec!["/home/u/samples/drums".into()],
                cursor: Some("/home/u/samples/drums/kick.wav".into()),
                sort: FolderSort::Mtime,
            },
            shelves: ShelvesSession {
                expanded: vec![name("Keepers")],
                cursor: Some(ShelfCursor::Member(
                    name("Keepers"),
                    "/home/u/samples/drums/kick.wav".into(),
                )),
            },
        }
    }

    #[test]
    fn parses_the_state_file_shape() {
        let text = r#"
focus = "shelves"
[tree]
expanded = ["/home/u/samples/drums"]
cursor = "/home/u/samples/drums/kick.wav"
sort = "mtime"
[shelves]
expanded = ["Keepers"]
cursor = { shelf = "Keepers", member = "/home/u/samples/drums/kick.wav" }
"#;
        assert_eq!(toml::from_str::<Session>(text).unwrap(), full());
    }

    #[test]
    fn toml_roundtrip_preserves_every_field() {
        let text = toml::to_string(&full()).unwrap();
        assert!(text.contains("focus = \"shelves\""), "pane form:\n{text}");
        assert!(text.contains("sort = \"mtime\""), "sort form:\n{text}");
        assert_eq!(toml::from_str::<Session>(&text).unwrap(), full());

        let mut on_shelf = full();
        on_shelf.shelves.cursor = Some(ShelfCursor::Shelf(name("Keepers")));
        let text = toml::to_string(&on_shelf).unwrap();
        assert!(
            !text.contains("member"),
            "a shelf row has no member:\n{text}"
        );
        assert_eq!(toml::from_str::<Session>(&text).unwrap(), on_shelf);
    }

    #[test]
    fn a_shelf_cursor_without_member_is_the_shelf_row() {
        let s: Session = toml::from_str("[shelves]\ncursor = { shelf = \"Keepers\" }\n").unwrap();
        assert_eq!(s.shelves.cursor, Some(ShelfCursor::Shelf(name("Keepers"))));
    }

    #[test]
    fn missing_keys_load_as_defaults() {
        assert_eq!(toml::from_str::<Session>("").unwrap(), Session::default());
        let s: Session = toml::from_str("[tree]\ncursor = \"/a.wav\"\n").unwrap();
        assert_eq!(s.focus, Pane::Tree);
        assert_eq!(s.tree.expanded, Vec::<PathBuf>::new());
        assert_eq!(s.tree.cursor, Some("/a.wav".into()));
        assert_eq!(
            s.tree.sort,
            FolderSort::Iname,
            "a missing sort loads the default"
        );
    }
}
