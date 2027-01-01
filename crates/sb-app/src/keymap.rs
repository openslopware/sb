//! The keymap: one table from `(Context, KeyPress)` to `Action`. It also produces the
//! help overlay, so the two cannot drift apart.

use sb_core::{Action, Key, KeyPress, Mods, Pane, TempoSource};

/// Where a key press is resolved. A modal context takes all keyboard input and text entry
/// shadows every pane binding; otherwise the tap key's context (while the tempo pane is
/// visible but unfocused), the auto-apply flag's context (while the pane is visible, any
/// focus), the focused pane's context and `Global` are tried in that order (ADR-0047).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Context {
    Global,
    Tree,
    Shelves,
    Picker,
    Search,
    /// The command entry in the status bar (ADR-0048): Enter runs, Tab completes, Esc cancels,
    /// Backspace deletes; every character key stays free for the command text.
    Command,
    Confirm,
    Help,
    /// The tempo pane focused, Tap source (ADR-0043): the tap key records, the source
    /// toggle switches to Ext, Enter activates the tree cursor row, Esc cancels.
    TempoTap,
    /// The tempo pane focused, Ext source (ADR-0044): `t` returns to tapping, `e` toggles
    /// the source, Enter activates the tree cursor row, Esc cancels.
    TempoExt,
    /// The tap key while the tempo pane is visible but does not hold focus (ADR-0047):
    /// binds only the tap key, shadowing `Global`'s show-the-pane binding of the same key.
    /// Text entry and the focused pane's context shadow it in turn.
    TempoTapGlobal,
    /// The tempo pane's global-while-visible keys (ADR-0047 amendment): the auto-apply
    /// flag key and the apply key, resolved while the pane is visible whatever the focus.
    /// Text entry shadows them while typing.
    TempoGlobal,
    /// The output target popup (ADR-0052): the cursor keys move the highlight, Enter
    /// selects the highlighted target, Esc closes. Opening the popup unfocuses any text
    /// input, so this context owns the keyboard while it is open.
    OutputPopup,
    /// The sync peer popup (ADR-0053): the cursor keys move the highlight, Enter follows
    /// the highlighted peer, Esc closes. Owns the keyboard while it is open, like the
    /// output popup.
    SyncPopup,
}

struct Binding {
    context: Context,
    key: KeyPress,
    action: Action,
    help: &'static str,
}

pub(crate) struct Keymap {
    bindings: Vec<Binding>,
}

impl Keymap {
    /// The first binding of the first context, in order, that matches `key`.
    pub(crate) fn resolve(&self, contexts: &[Context], key: KeyPress) -> Option<Action> {
        contexts.iter().find_map(|&context| {
            self.bindings
                .iter()
                .find(|b| b.context == context && matches(b.key, key))
                .map(|b| b.action.clone())
        })
    }

    /// Labels of every key bound to one of `actions` in `context`, in table order, joined by `, `.
    pub(crate) fn keys(&self, context: Context, actions: &[Action]) -> String {
        self.bindings
            .iter()
            .filter(|b| b.context == context && actions.contains(&b.action))
            .map(|b| label(b.key))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// `(keys, description)` rows for `contexts`, one per described action, keys joined by `, `.
    pub(crate) fn help(&self, contexts: &[Context]) -> Vec<(String, String)> {
        let mut rows: Vec<(Context, &str, Vec<String>)> = Vec::new();
        for &context in contexts {
            for b in self.bindings.iter().filter(|b| b.context == context) {
                match rows
                    .iter_mut()
                    .find(|(c, help, _)| *c == context && *help == b.help)
                {
                    Some((_, _, keys)) => keys.push(label(b.key)),
                    None => rows.push((context, b.help, vec![label(b.key)])),
                }
            }
        }
        rows.into_iter()
            .map(|(_, help, keys)| (keys.join(", "), help.to_owned()))
            .collect()
    }
}

/// Letters are case-sensitive, so `shift` is ignored for `Char` keys (the character already
/// carries it); every other modifier must match exactly.
fn matches(bound: KeyPress, pressed: KeyPress) -> bool {
    match (bound.key, pressed.key) {
        (Key::Char(a), Key::Char(b)) => {
            a == b && bound.mods.ctrl == pressed.mods.ctrl && bound.mods.alt == pressed.mods.alt
        }
        (a, b) => a == b && bound.mods == pressed.mods,
    }
}

fn label(key: KeyPress) -> String {
    let name = match key.key {
        Key::Char(c) => c.to_string(),
        Key::Up => "Up".into(),
        Key::Down => "Down".into(),
        Key::Left => "Left".into(),
        Key::Right => "Right".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::Enter => "Enter".into(),
        Key::Esc => "Esc".into(),
        Key::Tab => "Tab".into(),
        Key::Backspace => "Backspace".into(),
        Key::Delete => "Delete".into(),
        Key::Space => "Space".into(),
    };
    let mut out = String::new();
    if key.mods.ctrl {
        out.push_str("Ctrl+");
    }
    if key.mods.alt {
        out.push_str("Alt+");
    }
    if key.mods.shift && !matches!(key.key, Key::Char(_)) {
        out.push_str("Shift+");
    }
    out + &name
}

const fn plain(key: Key) -> KeyPress {
    KeyPress {
        key,
        mods: Mods::NONE,
    }
}

const fn shift(key: Key) -> KeyPress {
    KeyPress {
        key,
        mods: Mods::SHIFT,
    }
}

const fn ctrl(key: Key) -> KeyPress {
    KeyPress {
        key,
        mods: Mods::CTRL,
    }
}

const fn ch(c: char) -> KeyPress {
    plain(Key::Char(c))
}

impl Default for Keymap {
    /// The default bindings. The confirm keys (`y`/`Enter`, `n`) are extras beyond the browse
    /// bindings; this table is the source of truth for current bindings.
    fn default() -> Self {
        use Action::*;
        use Context::*;
        let mut bindings = Vec::new();
        let mut bind = |context: Context, keys: &[KeyPress], action: Action, help| {
            bindings.extend(keys.iter().map(|&key| Binding {
                context,
                key,
                action: action.clone(),
                help,
            }));
        };
        let seek = |forward, large| SeekStep { forward, large };

        bind(Global, &[plain(Key::Space)], TogglePlay, "play / pause");
        bind(
            Global,
            &[plain(Key::Right)],
            seek(true, false),
            "seek forward",
        );
        bind(Global, &[plain(Key::Left)], seek(false, false), "seek back");
        bind(
            Global,
            &[shift(Key::Right)],
            seek(true, true),
            "seek forward, large step",
        );
        bind(
            Global,
            &[shift(Key::Left)],
            seek(false, true),
            "seek back, large step",
        );
        bind(Global, &[ch('r')], Restart, "restart from the beginning");
        bind(Global, &[plain(Key::Esc)], Cancel, "stop playback");
        bind(Global, &[ch('L')], ToggleLoop, "toggle loop");
        bind(
            Global,
            &[ch('b')],
            CycleHoldWidth,
            "hold loop width: ms, 1/4 to 1 beat, 1 to 4 bars",
        );
        bind(
            Global,
            &[ctrl(Key::Up)],
            StepHoldWidth { wider: true },
            "wider hold loop",
        );
        bind(
            Global,
            &[ctrl(Key::Down)],
            StepHoldWidth { wider: false },
            "narrower hold loop",
        );
        bind(Global, &[ch('a')], ToggleAutoplay, "toggle play on select");
        bind(Global, &[ch('A')], TogglePlayNext, "toggle play next");
        bind(
            Global,
            &[ch('m')],
            ToggleGridMode,
            "toggle beat grid extrapolation",
        );
        bind(
            Global,
            &[ch('o')],
            ToggleOffbeat,
            "toggle offbeat grid shift (half a beat)",
        );
        bind(Global, &[plain(Key::Tab)], FocusNext, "switch pane");
        bind(
            Global,
            &[ch('f')],
            TogglePane(Pane::Tree),
            "show / hide the file browser",
        );
        bind(
            Global,
            &[ch('c')],
            TogglePane(Pane::Shelves),
            "show / hide the shelves pane",
        );
        bind(
            Global,
            &[ch('p')],
            TogglePane(Pane::Tempo),
            "show / hide the tempo pane",
        );
        bind(Global, &[ch('?')], ToggleHelp, "help");
        bind(Global, &[ch('q'), ctrl(Key::Char('q'))], Quit, "quit");
        bind(
            Global,
            &[ch('/'), ctrl(Key::Char('k'))],
            FocusSearch,
            "search files",
        );
        bind(Global, &[ctrl(Key::Char('l'))], ClearSearch, "clear search");
        bind(Global, &[ch(':')], FocusCommand, "command entry");
        bind(
            Global,
            &[ch('t')],
            OpenTapTempo,
            "tap tempo: match the track's rate to a tapped beat",
        );

        for pane in [Tree, Shelves] {
            bind(pane, &[plain(Key::Down), ch('j')], CursorDown, "move down");
            bind(pane, &[plain(Key::Up), ch('k')], CursorUp, "move up");
        }
        bind(Tree, &[plain(Key::PageDown)], PageDown, "page down");
        bind(Tree, &[plain(Key::PageUp)], PageUp, "page up");
        bind(Tree, &[plain(Key::Home), ch('g')], First, "first row");
        bind(Tree, &[plain(Key::End), ch('G')], Last, "last row");
        bind(
            Tree,
            &[plain(Key::Enter), ch('l')],
            Activate,
            "expand / collapse, or play from the start",
        );
        bind(
            Tree,
            &[plain(Key::Backspace)],
            CollapseOrParent,
            "collapse, or go to the parent",
        );
        bind(Tree, &[ch('s')], OpenShelfPicker, "add to a shelf");
        bind(
            Tree,
            &[ch('S')],
            AddToLastShelf,
            "add to the last-used shelf",
        );
        bind(Tree, &[ch('n')], SearchNext, "next match");
        bind(Tree, &[ch('N')], SearchPrev, "previous match");

        bind(
            Shelves,
            &[plain(Key::Enter), ch('l')],
            Activate,
            "expand / collapse",
        );
        bind(
            Shelves,
            &[plain(Key::Backspace)],
            CollapseOrParent,
            "collapse",
        );
        bind(
            Shelves,
            &[ch('d'), plain(Key::Delete)],
            Delete,
            "remove member / delete shelf",
        );
        bind(Shelves, &[ch('E')], ExportShelf, "export shelf");

        bind(Picker, &[plain(Key::Up)], CursorUp, "previous shelf");
        bind(Picker, &[plain(Key::Down)], CursorDown, "next shelf");
        bind(Picker, &[plain(Key::Enter)], PickerConfirm, "add");
        bind(
            Picker,
            &[plain(Key::Backspace)],
            Delete,
            "delete the last filter character",
        );
        bind(Picker, &[plain(Key::Esc)], Cancel, "cancel");
        for n in 1..=9u8 {
            let digit = char::from(b'0' + n);
            bind(
                Picker,
                &[ctrl(Key::Char(digit))],
                PickerQuickPick(n),
                "add to shelf N",
            );
        }

        bind(OutputPopup, &[plain(Key::Up)], CursorUp, "previous output");
        bind(OutputPopup, &[plain(Key::Down)], CursorDown, "next output");
        bind(
            OutputPopup,
            &[plain(Key::Enter)],
            Activate,
            "select the output",
        );
        bind(OutputPopup, &[plain(Key::Esc)], Cancel, "close");

        bind(SyncPopup, &[plain(Key::Up)], CursorUp, "previous peer");
        bind(SyncPopup, &[plain(Key::Down)], CursorDown, "next peer");
        bind(SyncPopup, &[plain(Key::Enter)], Activate, "follow the peer");
        bind(SyncPopup, &[plain(Key::Esc)], Cancel, "close");

        bind(
            Search,
            &[plain(Key::Enter)],
            SearchDone,
            "focus the file list",
        );
        bind(
            Search,
            &[plain(Key::Backspace)],
            Delete,
            "delete the last character",
        );
        bind(Search, &[plain(Key::Esc)], Cancel, "clear the search");
        bind(Search, &[ctrl(Key::Char('l'))], ClearSearch, "clear search");

        bind(
            Command,
            &[plain(Key::Enter)],
            CommandDone,
            "run the command",
        );
        bind(
            Command,
            &[plain(Key::Tab)],
            CommandComplete,
            "complete the command",
        );
        bind(
            Command,
            &[plain(Key::Backspace)],
            Delete,
            "delete the last character",
        );
        bind(
            Command,
            &[plain(Key::Up)],
            CursorUp,
            "highlight the previous command",
        );
        bind(
            Command,
            &[plain(Key::Down)],
            CursorDown,
            "highlight the next command",
        );
        bind(Command, &[plain(Key::Esc)], Cancel, "cancel the command");

        bind(Confirm, &[ch('y'), plain(Key::Enter)], ConfirmYes, "yes");
        bind(Confirm, &[ch('n')], ConfirmNo, "no");
        bind(Confirm, &[plain(Key::Esc)], Cancel, "cancel");

        bind(Help, &[ch('?')], ToggleHelp, "close help");
        bind(Help, &[plain(Key::Esc)], Cancel, "close help");

        bind(
            Context::TempoTap,
            &[ch('t')],
            Action::TapTempo,
            "tap the beat",
        );
        bind(
            Context::TempoTap,
            &[ch('e')],
            Action::ToggleTempoSource,
            "external source: detect the beat on the input device",
        );
        // Enter is left to the file browser while the tempo pane holds focus
        // (ADR-0047 amendment): it activates the tree cursor row, as with tree focus.
        bind(
            Context::TempoTap,
            &[plain(Key::Enter)],
            Action::Activate,
            "expand / collapse, or play from the start",
        );
        bind(Context::TempoTap, &[plain(Key::Esc)], Cancel, "cancel");

        bind(
            Context::TempoExt,
            &[ch('t')],
            Action::SelectTempoSource(TempoSource::Tap),
            "back to tapping",
        );
        bind(
            Context::TempoExt,
            &[ch('e')],
            Action::ToggleTempoSource,
            "back to tapping",
        );
        bind(
            Context::TempoExt,
            &[plain(Key::Enter)],
            Action::Activate,
            "expand / collapse, or play from the start",
        );
        bind(Context::TempoExt, &[plain(Key::Esc)], Cancel, "cancel");

        // The tap key resolves while the tempo pane is visible but unfocused (ADR-0047),
        // shadowing Global's show-the-pane binding of the same key.
        bind(
            Context::TempoTapGlobal,
            &[ch('t')],
            Action::TapTempo,
            "tap the beat",
        );

        // The tempo pane's global-while-visible keys (ADR-0047 amendment): the auto-apply
        // flag and the apply key resolve while the pane is visible, whatever the focus;
        // text entry shadows them while typing.
        bind(
            Context::TempoGlobal,
            &[ctrl(Key::Char('a'))],
            Action::ToggleAutoApply,
            "auto-apply: the rate follows the tapped or detected beat",
        );
        bind(
            Context::TempoGlobal,
            &[ctrl(Key::Enter)],
            Action::ApplyTapTempo,
            "apply the matching rate",
        );

        Self { bindings }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_context_binds_each_key_at_most_once() {
        let map = Keymap::default();
        for (i, a) in map.bindings.iter().enumerate() {
            for b in &map.bindings[i + 1..] {
                assert!(
                    !(a.context == b.context && matches(a.key, b.key)),
                    "{:?} binds {} twice",
                    a.context,
                    label(a.key)
                );
            }
        }
    }

    #[test]
    fn shift_is_ignored_for_letters_but_not_for_other_keys() {
        let map = Keymap::default();
        let shifted_s = KeyPress::new(Key::Char('S'), Mods::SHIFT);
        assert_eq!(
            map.resolve(&[Context::Tree], shifted_s),
            Some(Action::AddToLastShelf)
        );
        assert_eq!(
            map.resolve(&[Context::Global], KeyPress::new(Key::Space, Mods::SHIFT)),
            None
        );
        assert_eq!(
            map.resolve(&[Context::Tree], KeyPress::new(Key::Char('s'), Mods::CTRL)),
            None,
            "ctrl must match"
        );
    }

    #[test]
    fn browse_contexts_leave_the_waveform_zoom_keys_free() {
        // The egui frontend consumes these as zoom before the keymap sees them.
        let map = Keymap::default();
        for c in ['+', '=', '-', '0'] {
            for context in [Context::Global, Context::Tree, Context::Shelves] {
                assert_eq!(
                    map.resolve(&[context], KeyPress::plain(Key::Char(c))),
                    None,
                    "{c}"
                );
            }
        }
    }

    #[test]
    fn hold_is_frontend_only_and_search_keys_are_distinct() {
        let map = Keymap::default();
        for context in [Context::Global, Context::Tree, Context::Shelves] {
            assert_eq!(map.resolve(&[context], ch('h')), None, "{context:?}");
        }
        for context in [Context::Tree, Context::Shelves] {
            assert_eq!(
                map.resolve(&[context], plain(Key::Backspace)),
                Some(Action::CollapseOrParent),
                "{context:?}"
            );
        }
        assert_eq!(
            map.resolve(&[Context::Tree], ch('f')),
            None,
            "the tree leaves f to Global's file-browser toggle"
        );
        assert_eq!(
            map.resolve(&[Context::Global], ch('/')),
            Some(Action::FocusSearch)
        );
        assert_eq!(
            map.resolve(&[Context::Global], ctrl(Key::Char('k'))),
            Some(Action::FocusSearch)
        );
        assert_eq!(
            map.resolve(&[Context::Global], ctrl(Key::Char('l'))),
            Some(Action::ClearSearch)
        );
        assert_eq!(
            map.resolve(&[Context::Search], ctrl(Key::Char('l'))),
            Some(Action::ClearSearch)
        );
        assert_eq!(
            map.resolve(&[Context::Tree], ch('n')),
            Some(Action::SearchNext)
        );
        let rows = map.help(&[Context::Global]);
        assert!(rows.contains(&("/, Ctrl+k".into(), "search files".into())));
        assert!(rows.contains(&("Ctrl+l".into(), "clear search".into())));
        let rows = map.help(&[Context::Tree]);
        assert!(rows.contains(&("n".into(), "next match".into())));
        assert!(rows.contains(&("N".into(), "previous match".into())));
        assert!(rows.contains(&("Backspace".into(), "collapse, or go to the parent".into())));
    }

    #[test]
    fn the_search_input_context_leaves_text_keys_free() {
        let map = Keymap::default();
        assert_eq!(
            map.resolve(&[Context::Search], plain(Key::Enter)),
            Some(Action::SearchDone)
        );
        assert_eq!(
            map.resolve(&[Context::Search], plain(Key::Backspace)),
            Some(Action::Delete)
        );
        assert_eq!(
            map.resolve(&[Context::Search], plain(Key::Esc)),
            Some(Action::Cancel)
        );
        for c in ['/', 'f', 'n', 'q', ' '] {
            assert_eq!(map.resolve(&[Context::Search], ch(c)), None, "{c}");
        }
    }

    #[test]
    fn the_command_entry_context_leaves_text_keys_free() {
        let map = Keymap::default();
        assert_eq!(
            map.resolve(&[Context::Global], ch(':')),
            Some(Action::FocusCommand)
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Enter)),
            Some(Action::CommandDone)
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Tab)),
            Some(Action::CommandComplete)
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Backspace)),
            Some(Action::Delete)
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Esc)),
            Some(Action::Cancel)
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Up)),
            Some(Action::CursorUp),
            "the cursor keys highlight candidates"
        );
        assert_eq!(
            map.resolve(&[Context::Command], plain(Key::Down)),
            Some(Action::CursorDown)
        );
        for c in [':', '/', 'f', 'n', 'q', ' ', 's'] {
            assert_eq!(map.resolve(&[Context::Command], ch(c)), None, "{c}");
        }
        let rows = map.help(&[Context::Global]);
        assert!(
            rows.contains(&(":".into(), "command entry".into())),
            "{rows:?}"
        );
    }

    #[test]
    fn help_groups_keys_of_one_action() {
        let rows = Keymap::default().help(&[Context::Global]);
        assert!(
            rows.contains(&("q, Ctrl+q".into(), "quit".into())),
            "{rows:?}"
        );
        assert!(rows.contains(&("Shift+Left".into(), "seek back, large step".into())));
    }

    #[test]
    fn tap_tempo_keys_are_scoped_to_their_contexts() {
        let map = Keymap::default();
        assert_eq!(
            map.resolve(&[Context::Global], ch('t')),
            Some(Action::OpenTapTempo)
        );
        assert_eq!(
            map.resolve(&[Context::TempoTap], ch('t')),
            Some(Action::TapTempo)
        );
        assert_eq!(
            map.resolve(&[Context::TempoTap], ch('e')),
            Some(Action::ToggleTempoSource)
        );
        assert_eq!(
            map.resolve(&[Context::TempoTap], plain(Key::Enter)),
            Some(Action::Activate),
            "Enter is left to the file browser while the pane holds focus"
        );
        assert_eq!(
            map.resolve(&[Context::TempoTap], plain(Key::Esc)),
            Some(Action::Cancel)
        );
        assert_eq!(
            map.resolve(&[Context::TempoTap], ch('l')),
            None,
            "l left the tempo contexts (ADR-0047 amendment)"
        );
        assert_eq!(
            map.resolve(&[Context::TempoExt], ch('t')),
            Some(Action::SelectTempoSource(TempoSource::Tap))
        );
        assert_eq!(
            map.resolve(&[Context::TempoExt], ch('e')),
            Some(Action::ToggleTempoSource)
        );
        assert_eq!(
            map.resolve(&[Context::TempoExt], plain(Key::Enter)),
            Some(Action::Activate),
            "Enter is left to the file browser while the pane holds focus"
        );
        assert_eq!(
            map.resolve(&[Context::TempoExt], plain(Key::Esc)),
            Some(Action::Cancel)
        );
        assert_eq!(
            map.resolve(&[Context::TempoExt], ch('l')),
            None,
            "l left the tempo contexts (ADR-0047 amendment)"
        );
        // The source-toggle key is pane-focus-only: Global does not bind it.
        assert_eq!(map.resolve(&[Context::Global], ch('e')), None);
        assert_eq!(
            map.resolve(&[Context::Tree], ch('t')),
            None,
            "the tree leaves t to Global"
        );
        assert_eq!(
            map.resolve(&[Context::Search], ch('t')),
            None,
            "search takes t as text"
        );
        // The tap key while the pane is visible but unfocused (ADR-0047): only the tap
        // binding, shadowing Global's OpenTapTempo.
        assert_eq!(
            map.resolve(&[Context::TempoTapGlobal], ch('t')),
            Some(Action::TapTempo)
        );
        assert_eq!(
            map.resolve(&[Context::TempoTapGlobal, Context::Global], ch('t')),
            Some(Action::TapTempo),
            "TempoTapGlobal shadows Global's show-the-pane binding"
        );
        for key in [plain(Key::Enter), plain(Key::Esc), ch('l'), ch('e')] {
            assert_eq!(
                map.resolve(&[Context::TempoTapGlobal], key),
                None,
                "TempoTapGlobal binds only the tap key"
            );
        }
        // The tempo pane's global-while-visible keys (ADR-0047 amendment): only in
        // TempoGlobal, which the app includes while the pane is visible; Global leaves
        // ctrl+a and ctrl+Enter unbound (plain a is the autoplay toggle, and bindings
        // require the exact modifier match).
        assert_eq!(
            map.resolve(&[Context::TempoGlobal], ctrl(Key::Char('a'))),
            Some(Action::ToggleAutoApply)
        );
        assert_eq!(
            map.resolve(&[Context::TempoGlobal], ctrl(Key::Enter)),
            Some(Action::ApplyTapTempo)
        );
        assert_eq!(map.resolve(&[Context::Global], ctrl(Key::Char('a'))), None);
        assert_eq!(map.resolve(&[Context::Global], ctrl(Key::Enter)), None);
        assert_eq!(
            map.resolve(&[Context::Global], ch('a')),
            Some(Action::ToggleAutoplay),
            "plain a is untouched"
        );
        // Modifier match is exact: plain Enter does not hit the ctrl+Enter binding and
        // vice versa, in every context that binds either.
        for context in [
            Context::Global,
            Context::Tree,
            Context::Shelves,
            Context::TempoTap,
            Context::TempoExt,
            Context::TempoGlobal,
            Context::Picker,
            Context::Search,
            Context::Confirm,
        ] {
            if map.resolve(&[context], plain(Key::Enter)).is_some() {
                assert_eq!(
                    map.resolve(&[context], ctrl(Key::Enter)),
                    None,
                    "plain Enter binding must not match ctrl+Enter in {context:?}"
                );
            }
            if map.resolve(&[context], ctrl(Key::Enter)).is_some() {
                assert_eq!(
                    map.resolve(&[context], plain(Key::Enter)),
                    None,
                    "ctrl+Enter binding must not match plain Enter in {context:?}"
                );
            }
        }
        for key in [ch('t'), ch('e'), plain(Key::Enter), plain(Key::Esc)] {
            assert_eq!(
                map.resolve(&[Context::TempoGlobal], key),
                None,
                "TempoGlobal binds only the flag and apply keys"
            );
        }
        let rows = map.help(&[Context::TempoGlobal]);
        assert!(rows.contains(&(
            "Ctrl+a".into(),
            "auto-apply: the rate follows the tapped or detected beat".into()
        )));
        assert!(rows.contains(&("Ctrl+Enter".into(), "apply the matching rate".into())));
        // The tempo contexts' Enter row reads like the tree's.
        let rows = map.help(&[Context::TempoTap]);
        assert!(rows.contains(&(
            "Enter".into(),
            "expand / collapse, or play from the start".into()
        )));
    }

    #[test]
    fn the_view_toggle_keys_stay_global() {
        let map = Keymap::default();
        for (key, pane) in [('f', Pane::Tree), ('c', Pane::Shelves), ('p', Pane::Tempo)] {
            assert_eq!(
                map.resolve(&[Context::Global], ch(key)),
                Some(Action::TogglePane(pane)),
                "{key}"
            );
            // Unbound in the pane and text-entry contexts, so the toggles resolve from
            // Global everywhere (ADR-0047).
            for context in [
                Context::Tree,
                Context::Shelves,
                Context::Search,
                Context::Picker,
                Context::TempoTap,
                Context::TempoExt,
                Context::TempoTapGlobal,
                Context::TempoGlobal,
            ] {
                assert_eq!(
                    map.resolve(&[context], ch(key)),
                    None,
                    "{key} in {context:?}"
                );
            }
        }
        let rows = map.help(&[Context::Global]);
        assert!(rows.contains(&("f".into(), "show / hide the file browser".into())));
        assert!(rows.contains(&("c".into(), "show / hide the shelves pane".into())));
        assert!(rows.contains(&("p".into(), "show / hide the tempo pane".into())));
    }
}
