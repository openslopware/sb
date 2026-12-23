//! Case-insensitive substring matching shared by visible-row and whole-library search.
//!
//! The app and every `Library` adapter use this exact matcher, so a highlighted range means the
//! same thing everywhere (ADR-0029, ADR-0030).

use std::ops::Range;

/// The first case-insensitive occurrence of `term` in `name`, as a byte range of `name`. An empty
/// term matches nothing.
///
/// Lowercasing can change a character's byte length (`ẞ` → `ß`), so offsets into a lowercased
/// copy would not slice the original. This walks `name` itself instead, comparing each
/// character's lowercase expansion; a match must consume whole characters of `name`.
pub fn find(name: &str, term: &str) -> Option<Range<usize>> {
    let needle: Vec<char> = term.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return None;
    }
    name.char_indices().find_map(|(start, _)| {
        let mut want = needle.iter();
        for (offset, c) in name[start..].char_indices() {
            if !c.to_lowercase().all(|l| want.next() == Some(&l)) {
                return None;
            }
            if want.as_slice().is_empty() {
                return Some(start..start + offset + c.len_utf8());
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::find;

    fn matched<'a>(name: &'a str, term: &str) -> Option<&'a str> {
        find(name, term).map(|r| &name[r])
    }

    #[test]
    fn matches_case_insensitively_anywhere_in_the_name() {
        assert_eq!(matched("Big_KICK_01.wav", "kick"), Some("KICK"));
        assert_eq!(matched("kick.wav", "KICK"), Some("kick"));
        assert_eq!(matched("snare.wav", "kick"), None);
        assert_eq!(matched("snare.wav", ""), None);
    }

    #[test]
    fn ranges_slice_the_original_when_lowercasing_changes_byte_length() {
        // `ẞ` is three bytes, its lowercase `ß` two; `İ` is two, its lowercase `i̇` three.
        assert_eq!(matched("ẞASS_Kick.wav", "kick"), Some("Kick"));
        assert_eq!(matched("İstanbul Kick.wav", "kick"), Some("Kick"));
        assert_eq!(matched("ẞASS.wav", "ßa"), Some("ẞA"));
    }

    #[test]
    fn a_match_never_ends_inside_a_character() {
        assert_eq!(matched("İ.wav", "i"), None);
        assert_eq!(matched("İ.wav", "i\u{307}"), Some("İ"));
    }
}
