//! The command entry's registry (ADR-0048): the one table completion and execution share, so
//! the two cannot drift apart. Command names are domain vocabulary; the key bound to open the
//! entry lives in the keymap, not here.

use sb_core::{Action, FolderSort, Pane, find_match};

/// One command of the status-bar command entry (ADR-0048).
pub(crate) struct Command {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) effect: Effect,
}

/// What running a command does (ADR-0048).
#[derive(Clone)]
pub(crate) enum Effect {
    /// Re-order the tree's directories; files keep their natural order.
    Sort(FolderSort),
    /// Dispatch through the app's normal action handling, like the key or status pill behind
    /// the same toggle.
    Action(Action),
    /// Start playback unless it is already playing.
    Play,
    /// Pause playback unless it is already paused or stopped.
    Pause,
}

/// Every command, in completion-list order.
pub(crate) const COMMANDS: &[Command] = &[
    Command {
        name: "sort-folders-by-iname",
        description: "folders A to Z, tracks in name order",
        effect: Effect::Sort(FolderSort::Iname),
    },
    Command {
        name: "sort-folders-by-mtime",
        description: "folders by modification time, newest first",
        effect: Effect::Sort(FolderSort::Mtime),
    },
    Command {
        name: "sort-folders-by-btime",
        description: "folders by creation time, newest first",
        effect: Effect::Sort(FolderSort::Btime),
    },
    Command {
        name: "sort-folders-by-ctime",
        description: "folders by metadata-change time, newest first",
        effect: Effect::Sort(FolderSort::Ctime),
    },
    Command {
        name: "toggle-files",
        description: "show / hide the file browser",
        effect: Effect::Action(Action::TogglePane(Pane::Tree)),
    },
    Command {
        name: "toggle-shelves",
        description: "show / hide the shelves pane",
        effect: Effect::Action(Action::TogglePane(Pane::Shelves)),
    },
    Command {
        name: "toggle-tempo",
        description: "show / hide the tempo pane",
        effect: Effect::Action(Action::TogglePane(Pane::Tempo)),
    },
    Command {
        name: "toggle-loop",
        description: "toggle loop mode",
        effect: Effect::Action(Action::ToggleLoop),
    },
    Command {
        name: "toggle-grid",
        description: "toggle beat grid extrapolation",
        effect: Effect::Action(Action::ToggleGridMode),
    },
    Command {
        name: "toggle-offbeat",
        description: "toggle the offbeat grid shift",
        effect: Effect::Action(Action::ToggleOffbeat),
    },
    Command {
        name: "toggle-play-next",
        description: "toggle play next",
        effect: Effect::Action(Action::TogglePlayNext),
    },
    Command {
        name: "toggle-play-on-select",
        description: "toggle play on select",
        effect: Effect::Action(Action::ToggleAutoplay),
    },
    Command {
        name: "output",
        description: "choose the output device",
        effect: Effect::Action(Action::ToggleOutputPopup),
    },
    Command {
        name: "sync",
        description: "choose a player to sync with",
        effect: Effect::Action(Action::ToggleSyncPopup),
    },
    Command {
        name: "cycle-hold-width",
        description: "cycle the hold loop width",
        effect: Effect::Action(Action::CycleHoldWidth),
    },
    Command {
        name: "play",
        description: "start playback",
        effect: Effect::Play,
    },
    Command {
        name: "pause",
        description: "pause playback",
        effect: Effect::Pause,
    },
];

/// The command with this exact name.
pub(crate) fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

/// The commands matching `text` as a case-insensitive substring, in registry order: the
/// completion candidates (ADR-0051 amendment: substrings match, not only prefixes). An empty
/// text offers every command. A command whose name equals the text exactly (ignoring case)
/// ranks first, so typing a full command name highlights that command rather than an earlier
/// command that merely contains it.
pub(crate) fn completing(text: &str) -> impl Iterator<Item = &'static Command> {
    let mut exact = Vec::new();
    let mut rest = Vec::new();
    for command in COMMANDS {
        if !text.is_empty() && find_match(command.name, text).is_none() {
            continue;
        }
        if !text.is_empty() && command.name.eq_ignore_ascii_case(text) {
            exact.push(command);
        } else {
            rest.push(command);
        }
    }
    exact.into_iter().chain(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_lowercase_hyphenated() {
        for (i, command) in COMMANDS.iter().enumerate() {
            assert!(
                command
                    .name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-'),
                "{} is not lowercase-hyphenated",
                command.name
            );
            assert!(
                !COMMANDS[i + 1..]
                    .iter()
                    .any(|other| other.name == command.name),
                "{} is registered twice",
                command.name
            );
        }
    }

    #[test]
    fn find_is_exact_and_completing_matches_substrings() {
        assert_eq!(find("play").unwrap().name, "play");
        assert!(find("pla").is_none(), "find does not complete");
        assert!(find(" toggle-files").is_none(), "find does not trim");
        let names: Vec<&str> = completing("sort-folders-by-").map(|c| c.name).collect();
        assert_eq!(names.len(), 4, "{names:?}");
        assert_eq!(
            completing("toggle-").map(|c| c.name).collect::<Vec<_>>(),
            [
                "toggle-files",
                "toggle-shelves",
                "toggle-tempo",
                "toggle-loop",
                "toggle-grid",
                "toggle-offbeat",
                "toggle-play-next",
                "toggle-play-on-select"
            ]
        );
        assert_eq!(completing("").count(), COMMANDS.len());
        assert_eq!(completing("zzz").count(), 0);
    }

    #[test]
    fn completing_matches_substrings_case_insensitively() {
        assert_eq!(
            completing("time").map(|c| c.name).collect::<Vec<_>>(),
            [
                "sort-folders-by-mtime",
                "sort-folders-by-btime",
                "sort-folders-by-ctime"
            ],
            "a substring in the middle matches"
        );
        assert_eq!(
            completing("SHE").map(|c| c.name).collect::<Vec<_>>(),
            ["toggle-shelves"],
            "matching ignores case"
        );
        assert_eq!(
            completing("folders").count(),
            4,
            "a substring shared by the sort commands matches all of them"
        );
        assert_eq!(
            completing("play").map(|c| c.name).collect::<Vec<_>>(),
            ["play", "toggle-play-next", "toggle-play-on-select"],
            "an exact match ranks first, then registry order"
        );
    }
}
