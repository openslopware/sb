//! Tree search: case-insensitive substring matching on row names.

pub(crate) use sb_core::find_match as find;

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
