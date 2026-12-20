use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sb_core::{ExportFailure, ShelfItem, ShelfName};

/// What the export does with one shelf member, in shelf order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Planned {
    /// Copy `source` to `<target_dir>/<name>`.
    Copy { source: PathBuf, name: String },
    /// Reported as failed without touching the filesystem.
    Reject(ExportFailure),
}

pub(crate) const REGION_UNSUPPORTED: &str = "region export is not supported yet";

/// The flat export plan for `items` (spec §7), a pure function of the shelf contents.
///
/// A member keeps its file name when no earlier member has the same name. A clashing member gets
/// the smallest `-k` (k ≥ 2) suffix before the extension whose result is neither taken nor the
/// natural name of any member, so `x.wav, x.wav, x-2.wav` plans `x.wav, x-3.wav, x-2.wav`.
/// Names clash case-insensitively, because the target may sit on a case-insensitive filesystem.
///
/// Items with a region and paths without a file name are rejected.
pub fn plan(items: &[ShelfItem]) -> Vec<Planned> {
    let natural: Vec<Option<String>> = items
        .iter()
        .map(|item| {
            item.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    let reserved: HashSet<String> = items
        .iter()
        .zip(&natural)
        .filter(|(item, _)| item.region.is_none())
        .filter_map(|(_, name)| name.as_deref().map(str::to_lowercase))
        .collect();
    let mut taken = HashSet::new();

    items
        .iter()
        .zip(natural)
        .map(|(item, name)| {
            let reject = |reason: &str| {
                Planned::Reject(ExportFailure {
                    source: item.path.clone(),
                    reason: reason.to_owned(),
                })
            };
            if item.region.is_some() {
                return reject(REGION_UNSUPPORTED);
            }
            let Some(name) = name else {
                return reject("the path has no file name");
            };
            let name = if taken.insert(name.to_lowercase()) {
                name
            } else {
                (2..)
                    .map(|k| suffixed(&name, k))
                    .find(|candidate| {
                        let key = candidate.to_lowercase();
                        !reserved.contains(&key) && taken.insert(key)
                    })
                    .expect("a free suffix exists among finitely many names")
            };
            Planned::Copy {
                source: item.path.clone(),
                name,
            }
        })
        .collect()
}

/// `kick.wav` → `kick-2.wav`, `kick` → `kick-2`, `.hidden` → `.hidden-2`.
fn suffixed(name: &str, k: u32) -> String {
    let path = Path::new(name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => {
            format!("{}-{k}.{}", stem.to_string_lossy(), ext.to_string_lossy())
        }
        _ => format!("{name}-{k}"),
    }
}

/// The directory name for a shelf (spec §7): `/`, `\0` and each leading `.` become `_`.
pub fn sanitise_shelf_name(name: &ShelfName) -> String {
    let mut leading = true;
    name.as_str()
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

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::Region;

    fn names(paths: &[&str]) -> Vec<String> {
        let items: Vec<_> = paths.iter().map(ShelfItem::whole_file).collect();
        plan(&items)
            .into_iter()
            .map(|p| match p {
                Planned::Copy { name, .. } => name,
                Planned::Reject(f) => format!("<rejected: {}>", f.reason),
            })
            .collect()
    }

    #[test]
    fn clash_naming_table() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                "unique names are kept",
                &["/a/k.wav", "/b/s.wav"],
                &["k.wav", "s.wav"],
            ),
            (
                "later clashes count up from 2",
                &["/a/x.wav", "/b/x.wav", "/c/x.wav"],
                &["x.wav", "x-2.wav", "x-3.wav"],
            ),
            (
                "a member's natural suffixed name is reserved",
                &["/a/x.wav", "/b/x.wav", "/c/x-2.wav"],
                &["x.wav", "x-3.wav", "x-2.wav"],
            ),
            (
                "reservation holds when the suffixed name comes first",
                &["/c/x-2.wav", "/a/x.wav", "/b/x.wav"],
                &["x-2.wav", "x.wav", "x-3.wav"],
            ),
            (
                "a natural name that clashes itself still gets suffixed",
                &["/a/x.wav", "/b/x-2.wav", "/c/x-2.wav", "/d/x.wav"],
                &["x.wav", "x-2.wav", "x-2-2.wav", "x-3.wav"],
            ),
            ("no extension", &["/a/kick", "/b/kick"], &["kick", "kick-2"]),
            ("dotfile", &["/a/.hit", "/b/.hit"], &[".hit", ".hit-2"]),
            (
                "suffix goes before the last extension only",
                &["/a/l.tar.gz", "/b/l.tar.gz"],
                &["l.tar.gz", "l.tar-2.gz"],
            ),
            (
                "names clash case-insensitively, spelling is kept",
                &["/a/Kick.WAV", "/b/kick.wav"],
                &["Kick.WAV", "kick-2.wav"],
            ),
            (
                "a path without a file name is rejected",
                &["/"],
                &["<rejected: the path has no file name>"],
            ),
        ];
        for (label, input, expected) in cases {
            assert_eq!(names(input), *expected, "{label}");
        }
    }

    #[test]
    fn plan_is_deterministic() {
        let paths = ["/a/x.wav", "/b/x.wav", "/c/x-2.wav", "/d/X.wav", "/e/y"];
        assert_eq!(names(&paths), names(&paths));
    }

    #[test]
    fn region_items_are_rejected_and_reserve_no_name() {
        let region = Region::whole(10).unwrap();
        let items = [
            ShelfItem {
                path: "/a/x-2.wav".into(),
                region: Some(region),
            },
            ShelfItem::whole_file("/b/x.wav"),
            ShelfItem::whole_file("/c/x.wav"),
        ];
        assert_eq!(
            plan(&items),
            [
                Planned::Reject(ExportFailure {
                    source: "/a/x-2.wav".into(),
                    reason: REGION_UNSUPPORTED.into(),
                }),
                Planned::Copy {
                    source: "/b/x.wav".into(),
                    name: "x.wav".into(),
                },
                Planned::Copy {
                    source: "/c/x.wav".into(),
                    name: "x-2.wav".into(),
                },
            ]
        );
    }

    #[test]
    fn sanitise_shelf_name_table() {
        let cases = [
            ("Kicks", "Kicks"),
            ("a/b", "a_b"),
            ("a\0b", "a_b"),
            (".hidden", "_hidden"),
            ("..", "__"),
            ("..a.b", "__a.b"),
        ];
        for (input, expected) in cases {
            let name = ShelfName::new(input).unwrap();
            assert_eq!(sanitise_shelf_name(&name), expected, "{input:?}");
        }
    }
}
