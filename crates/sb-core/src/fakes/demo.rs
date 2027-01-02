use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::analysis::{AudioProps, Codec, PeakBucket, Peaks};
use crate::index::{IndexPersistence, IndexStatus, ScanCoverage};
use crate::input::{Action, Input, Key, KeyPress, Pane};
use crate::ports::{Clock, SystemClock};
use crate::timeline::Frame;
use crate::view::{
    AppHandle, CommandBox, EntryKind, FolderTempo, HoldWidth, Level, ListView, Modal, NowPlaying,
    OutputPane, OutputTargetRow, PickerItem, PlayState, SearchBox, ShelfRow, Status, SyncPane,
    TreeRow, ViewModel,
};

const RATE: u32 = 44_100;
const FRAMES: u64 = 52_920;
const SHELVES: [&str; 2] = ["drum loops", "one shots"];

/// A frontend stand-in for `sb-app`: an [`AppHandle`] over a canned, believable `ViewModel`.
///
/// It reacts to a small set of inputs so a frontend can be built and exercised without the real
/// core: `Up`/`Down`/`j`/`k` and `SelectRow` move the cursor of the focused pane, `Tab` switches
/// panes, `Space` toggles play (the playhead advances on `tick` and wraps), `Left`/`Right`,
/// `SeekToFraction`, the scrub actions and the scroll actions move the playhead, `s` opens the shelf picker
/// (`Input::Text` filters it, `Up`/`Down` select, `Enter` "adds" and closes, `Esc` cancels; other
/// keys are ignored while it is open), `?` toggles help, `L` and `a` toggle loop
/// and autoplay, `Esc` closes a modal or stops, `q` quits. Nothing is persisted.
pub struct DemoApp {
    view: ViewModel,
    clock: Box<dyn Clock>,
    /// Playback start: the instant and the frame playback resumed from.
    playing_since: Option<(Instant, u64)>,
    quit: bool,
}

impl Default for DemoApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoApp {
    pub fn new() -> Self {
        Self::with_clock(Box::new(SystemClock))
    }

    pub fn with_clock(clock: Box<dyn Clock>) -> Self {
        let mut app = Self {
            view: canned_view(),
            clock,
            playing_since: None,
            quit: false,
        };
        app.set_playing(true);
        app
    }

    fn now_playing(&mut self) -> &mut NowPlaying {
        self.view
            .now_playing
            .as_mut()
            .expect("demo always has a file")
    }

    fn position(&self) -> u64 {
        let np = self
            .view
            .now_playing
            .as_ref()
            .expect("demo always has a file");
        match self.playing_since {
            Some((since, from)) => {
                let elapsed = self.clock.now().saturating_duration_since(since);
                (from + (elapsed.as_secs_f64() * f64::from(RATE)) as u64) % FRAMES
            }
            None => np.position.0,
        }
    }

    fn set_playing(&mut self, playing: bool) {
        let position = self.position();
        self.playing_since = playing.then(|| (self.clock.now(), position));
        let np = self.now_playing();
        np.position = Frame(position);
        np.state = if playing {
            PlayState::Playing
        } else {
            PlayState::Paused
        };
        self.view.animating = playing;
    }

    fn seek_to(&mut self, frame: i64) {
        let frame = frame.clamp(0, FRAMES as i64) as u64;
        if self.playing_since.is_some() {
            self.playing_since = Some((self.clock.now(), frame));
        }
        self.now_playing().position = Frame(frame);
    }

    fn seek_by(&mut self, frames: i64) {
        let position = self.position() as i64;
        self.seek_to(position + frames);
    }

    /// Scripts the background index state shown by frontend tests.
    pub fn set_index_status(&mut self, status: IndexStatus) {
        self.view.index_status = Some(status);
    }

    fn status(&mut self, text: impl Into<String>) {
        self.view.status = Some(Status {
            text: text.into(),
            level: Level::Info,
        });
    }

    fn move_cursor(&mut self, delta: isize) {
        let (len, cursor) = match self.view.focus {
            Pane::Tree => (self.view.tree.rows.len(), &mut self.view.tree.cursor),
            Pane::Shelves => (self.view.shelves.rows.len(), &mut self.view.shelves.cursor),
            // The tempo pane has no list cursor.
            Pane::Tempo => return,
        };
        if len > 0 {
            let at = cursor.unwrap_or(0) as isize + delta;
            *cursor = Some(at.clamp(0, len as isize - 1) as usize);
        }
    }

    fn picker_key(&mut self, key: KeyPress) {
        let Some(Modal::ShelfPicker {
            filter,
            items,
            selected,
        }) = &mut self.view.modal
        else {
            return;
        };
        match key.key {
            Key::Up => *selected = selected.saturating_sub(1),
            Key::Down => *selected = (*selected + 1).min(items.len().saturating_sub(1)),
            Key::Backspace => {
                filter.pop();
                *items = picker_items(filter);
                *selected = 0;
            }
            Key::Enter => {
                let target = match items.get(*selected) {
                    Some(PickerItem::Shelf { name, .. }) => format!("added to \"{name}\""),
                    Some(PickerItem::NewShelf { name }) => format!("created \"{name}\" and added"),
                    None => "nothing selected".into(),
                };
                self.view.modal = None;
                self.status(format!("demo: {target}"));
            }
            Key::Esc => self.view.modal = None,
            _ => {}
        }
    }

    fn key(&mut self, key: KeyPress) {
        if matches!(self.view.modal, Some(Modal::ShelfPicker { .. })) {
            return self.picker_key(key);
        }
        if self.view.help.is_some() {
            if matches!(key.key, Key::Esc | Key::Char('?')) {
                self.view.help = None;
            }
            return;
        }
        let action = match key.key {
            Key::Up | Key::Char('k') => Action::CursorUp,
            Key::Down | Key::Char('j') => Action::CursorDown,
            Key::Tab => Action::FocusNext,
            Key::Space => Action::TogglePlay,
            Key::Left | Key::Right => Action::SeekStep {
                forward: key.key == Key::Right,
                large: key.mods.shift,
            },
            Key::Char('r') => Action::Restart,
            Key::Char('s') => Action::OpenShelfPicker,
            Key::Char('?') => Action::ToggleHelp,
            Key::Char('L') => Action::ToggleLoop,
            Key::Char('a') => Action::ToggleAutoplay,
            Key::Esc => Action::Stop,
            Key::Char('q') => Action::Quit,
            _ => return,
        };
        self.action(action);
    }

    fn action(&mut self, action: Action) {
        let step = (FRAMES / 50) as i64;
        match action {
            Action::CursorUp => self.move_cursor(-1),
            Action::CursorDown => self.move_cursor(1),
            Action::SelectRow { pane, index } => {
                self.view.focus = pane;
                let list = match pane {
                    Pane::Tree => &mut self.view.tree.cursor,
                    Pane::Shelves => &mut self.view.shelves.cursor,
                    Pane::Tempo => return,
                };
                *list = Some(index);
            }
            Action::FocusNext => {
                self.view.focus = match self.view.focus {
                    Pane::Tree => Pane::Shelves,
                    Pane::Shelves => Pane::Tree,
                    Pane::Tempo => Pane::Tree,
                }
            }
            Action::TogglePlay => {
                let playing = self.playing_since.is_some();
                self.set_playing(!playing);
            }
            Action::Restart => self.seek_to(0),
            Action::Stop => {
                self.set_playing(false);
                self.seek_to(0);
                self.now_playing().state = PlayState::Stopped;
                self.now_playing().hand = None;
            }
            Action::SeekStep { forward, large } => {
                let n = if large { step * 5 } else { step };
                self.seek_by(if forward { n } else { -n });
            }
            Action::SeekToFraction(f) | Action::ScrubHold(f) | Action::RubberTo(f) => {
                self.seek_to((f * FRAMES as f64).round() as i64);
                self.now_playing().hand = None;
            }
            Action::RubberBy(f) => {
                // Like the app: the hand accumulates unclamped, the position stays clamped.
                let from = self
                    .view
                    .now_playing
                    .as_ref()
                    .and_then(|np| np.hand)
                    .unwrap_or(self.position() as f64);
                let to = from + f64::from(f) * FRAMES as f64;
                self.seek_to(to.round() as i64);
                self.now_playing().hand = Some(to);
            }
            Action::RubberRelease => {
                self.now_playing().hand = None;
            }
            Action::SeekByWidthFraction(f) | Action::ScrubScroll(f) => {
                self.seek_by((f64::from(f) * FRAMES as f64).round() as i64)
            }
            Action::SeekLines(lines) => {
                self.seek_by((f64::from(lines) * step as f64).round() as i64)
            }
            Action::ToggleLoop => self.view.looping = !self.view.looping,
            Action::ToggleAutoplay => self.view.autoplay = !self.view.autoplay,
            Action::ToggleGridMode => self.view.grid_mode = !self.view.grid_mode,
            Action::ToggleOffbeat => self.view.offbeat = !self.view.offbeat,
            Action::OpenShelfPicker => {
                self.view.modal = Some(Modal::ShelfPicker {
                    filter: String::new(),
                    items: picker_items(""),
                    selected: 1,
                })
            }
            Action::ToggleHelp => {
                self.view.help = match self.view.help {
                    Some(_) => None,
                    None => Some(help_rows()),
                }
            }
            Action::Cancel => {
                self.view.modal = None;
                self.view.help = None;
            }
            Action::Quit => self.quit = true,
            _ => {}
        }
    }
}

impl AppHandle for DemoApp {
    fn dispatch(&mut self, input: Input) {
        match input {
            Input::Key(key) => self.key(key),
            Input::Text(text) => {
                if let Some(Modal::ShelfPicker {
                    filter,
                    items,
                    selected,
                }) = &mut self.view.modal
                {
                    filter.push_str(&text);
                    *items = picker_items(filter);
                    *selected = 0;
                }
            }
            Input::Action(action) => self.action(action),
        }
    }

    fn tick(&mut self) -> bool {
        if self.playing_since.is_none() {
            return false;
        }
        let position = Frame(self.position());
        let np = self.now_playing();
        let changed = np.position != position;
        np.position = position;
        changed
    }

    fn view(&self) -> &ViewModel {
        &self.view
    }

    fn should_quit(&self) -> bool {
        self.quit
    }

    fn close(&mut self) {}
}

fn picker_items(filter: &str) -> Vec<PickerItem> {
    let needle = filter.trim().to_lowercase();
    let mut items: Vec<PickerItem> = SHELVES
        .iter()
        .filter(|name| name.contains(&needle))
        .map(|name| PickerItem::Shelf {
            name: (*name).into(),
            count: if *name == "one shots" { 3 } else { 2 },
        })
        .collect();
    if !needle.is_empty() && !SHELVES.contains(&needle.as_str()) {
        items.push(PickerItem::NewShelf {
            name: filter.trim().into(),
        });
    }
    items
}

fn help_rows() -> Vec<(String, String)> {
    [
        ("Space", "play / pause"),
        ("Left / Right", "seek, small step"),
        ("Shift+Left / Shift+Right", "seek, large step"),
        ("Up / Down, k / j", "move cursor"),
        ("s", "add to shelf"),
        ("Tab", "switch pane"),
        ("?", "close help"),
        ("q", "quit"),
    ]
    .into_iter()
    .map(|(k, d)| (k.into(), d.into()))
    .collect()
}

fn tree_row(depth: u16, name: &str, kind: EntryKind, expanded: bool, shelves: &[&str]) -> TreeRow {
    TreeRow {
        depth,
        name: name.into(),
        kind,
        expanded,
        loading: false,
        search_hits: None,
        shelves: shelves.iter().map(|s| (*s).into()).collect(),
        matched: None,
        tempo: None,
        folder_tempo: None,
    }
}

/// A decaying drum-like envelope.
fn synthetic_peaks() -> Peaks {
    let n = 512;
    Peaks {
        buckets: (0..n)
            .map(|i| {
                let t = i as f32 / n as f32;
                let envelope = (-6.0 * t).exp() * (0.6 + 0.4 * (t * 90.0).sin().abs());
                PeakBucket {
                    min: -envelope * 0.9,
                    max: envelope,
                    low: envelope * 0.6,
                    mid: envelope * 0.3 * (1.0 - t),
                    high: envelope * 0.1 * t,
                }
            })
            .collect(),
        frames: FRAMES,
    }
}

fn canned_view() -> ViewModel {
    use EntryKind::{Dir, File};
    let root = PathBuf::from("/home/demo/samples");
    let mut loops = tree_row(1, "loops", Dir, true, &[]);
    loops.loading = true;
    let mut kicks = tree_row(1, "kicks", Dir, true, &[]);
    kicks.folder_tempo = Some(FolderTempo::Summary {
        min: 120.0,
        max: 140.0,
        avg: 130.0,
        stddev: 10.0,
    });
    let tree = vec![
        tree_row(0, "drums", Dir, true, &[]),
        kicks,
        tree_row(2, "kick_01.wav", File, false, &["one shots"]),
        tree_row(2, "kick_02.wav", File, false, &[]),
        tree_row(2, "kick_10.wav", File, false, &["drum loops", "one shots"]),
        loops,
        tree_row(1, "snares", Dir, false, &[]),
        tree_row(0, "synths", Dir, false, &[]),
        tree_row(0, "pad_c3.flac", File, false, &[]),
    ];
    let member = |name: &str, missing| ShelfRow::Member {
        name: name.into(),
        missing,
    };
    let shelves = vec![
        ShelfRow::Shelf {
            name: "drum loops".into(),
            count: 2,
            expanded: false,
            last_used: false,
        },
        ShelfRow::Shelf {
            name: "one shots".into(),
            count: 3,
            expanded: true,
            last_used: true,
        },
        member("kick_01.wav", false),
        member("kick_10.wav", false),
        member("hat_x.wav", true),
    ];
    ViewModel {
        now_playing: Some(NowPlaying {
            path: root.join("drums/kicks/kick_02.wav"),
            name: "kick_02.wav".into(),
            state: PlayState::Paused,
            position: Frame(0),
            rate: 1.0,
            frames: Some(FRAMES),
            sample_rate: Some(RATE),
            properties: Some(AudioProps {
                sample_rate: RATE,
                channels: 2,
                bit_depth: Some(24),
                frames: Some(FRAMES),
                codec: Codec::Wav,
            }),
            peaks: Some(Arc::new(synthetic_peaks())),
            tempo: Vec::new(),
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        root: root.clone(),
        focus: Pane::Tree,
        search: SearchBox::default(),
        search_hints: Vec::new(),
        command: CommandBox::default(),
        command_hints: Vec::new(),
        command_selected: None,
        tree: ListView {
            rows: tree,
            cursor: Some(3),
        },
        tree_visible: true,
        shelves: ListView {
            rows: shelves,
            cursor: Some(0),
        },
        shelves_visible: true,
        modal: None,
        tempo: None,
        help: None,
        status: Some(Status {
            text: "demo mode: canned data".into(),
            level: Level::Info,
        }),
        index_status: Some(IndexStatus {
            root: root.clone(),
            generation: 1,
            coverage: ScanCoverage::Complete,
            persistence: IndexPersistence::Volatile,
            directories: 6,
            files: 4,
            errors: 0,
            skipped: 0,
            tempo_running: false,
            tempo_total: 0,
            tempo_completed: 0,
        }),
        autoplay: true,
        looping: false,
        play_next: false,
        grid_mode: false,
        offbeat: false,
        hold: HoldWidth::default(),
        output: OutputPane {
            current: "Default".into(),
            targets: vec![
                OutputTargetRow::default_row(true),
                OutputTargetRow {
                    id: Some("demo-interface".into()),
                    label: "Demo Interface".into(),
                    current: false,
                },
            ],
            popup: false,
            selected: None,
            notice: None,
        },
        sync: SyncPane::default(),
        animating: false,
    }
}
