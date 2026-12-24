#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use samplebrowser::{Cli, Locations, compose};
use sb_app::App;
use sb_audio::{Capture, GstPlayer};
use sb_core::conformance::{CaptureOutput, Content, FixtureSpec, Format, write_fixture};
use sb_core::{
    Action, AppHandle, EntryKind, EventSink, Input, Key, KeyPress, Mods, ShelfRow, ShelvesState,
    TreeRow, ViewModel,
};
use sb_shelves::TomlStateStore;

pub const RATE: u32 = 44_100;
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// The real app over real adapters, with the player rendering into a capture.
pub struct Driver {
    pub app: App,
    pub capture: Capture,
    /// Test-only event injection for deterministic app-state transitions over the real composition.
    pub sink: EventSink,
}

impl Driver {
    pub fn start(cli: Cli, locations: &Locations) -> Self {
        let (sink, queue, _wake) = sb_core::event_channel();
        let (player, capture) = GstPlayer::with_capture(sink.clone()).expect("player");
        // The same shared store main constructs (ADR-0036); no frontend runs here, so only the
        // app's slices ever reach it.
        let state = Arc::new(TomlStateStore::new(&locations.state));
        let app = compose(cli, locations, state, Box::new(player), sink.clone(), queue);
        Self { app, capture, sink }
    }

    pub fn view(&self) -> &ViewModel {
        self.app.view()
    }

    pub fn key(&mut self, key: Key) {
        self.app.dispatch(Input::Key(KeyPress::plain(key)));
        self.app.tick();
    }

    pub fn shift(&mut self, key: Key) {
        let mods = Mods {
            shift: true,
            ..Mods::NONE
        };
        self.app.dispatch(Input::Key(KeyPress::new(key, mods)));
        self.app.tick();
    }

    pub fn ch(&mut self, c: char) {
        self.key(Key::Char(c));
    }

    pub fn text(&mut self, s: &str) {
        self.app.dispatch(Input::Text(s.into()));
    }

    pub fn act(&mut self, action: Action) {
        self.app.dispatch(Input::Action(action));
    }

    /// Ticks as the frontend would (about every 5 ms) until `done` holds.
    pub fn wait(&mut self, what: &str, done: impl Fn(&ViewModel) -> bool) -> Duration {
        let start = Instant::now();
        loop {
            self.app.tick();
            if done(self.app.view()) {
                return start.elapsed();
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "timed out waiting for {what}; view: {:#?}",
                self.app.view()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ticks for `d` regardless, so playback can run.
    pub fn run_for(&mut self, d: Duration) {
        let start = Instant::now();
        while start.elapsed() < d {
            self.app.tick();
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn tree_cursor_to(&mut self, depth: u16, name: &str) {
        let target = self
            .view()
            .tree
            .rows
            .iter()
            .position(|r| r.depth == depth && r.name == name)
            .unwrap_or_else(|| panic!("no tree row {name} at depth {depth}: {:?}", tree(self)));
        self.move_to(target, |v| v.tree.cursor);
    }

    pub fn shelf_cursor_to(&mut self, matches: impl Fn(&ShelfRow) -> bool) {
        let target = self
            .view()
            .shelves
            .rows
            .iter()
            .position(matches)
            .unwrap_or_else(|| panic!("no such shelf row: {:?}", self.view().shelves.rows));
        self.move_to(target, |v| v.shelves.cursor);
    }

    fn move_to(&mut self, target: usize, cursor: impl Fn(&ViewModel) -> Option<usize>) {
        while let Some(at) = cursor(self.view())
            && at != target
        {
            self.key(if at < target { Key::Down } else { Key::Up });
        }
    }

    /// Rendered samples since the last call that are not silent.
    pub fn audible_samples(&self) -> usize {
        self.capture
            .take()
            .iter()
            .filter(|s| s.abs() > 1e-4)
            .count()
    }
}

pub fn tree(d: &Driver) -> Vec<String> {
    d.view().tree.rows.iter().map(row_label).collect()
}

fn row_label(r: &TreeRow) -> String {
    let indent = "  ".repeat(r.depth as usize);
    match r.kind {
        EntryKind::Dir => format!("{indent}{}/", r.name),
        EntryKind::File => format!("{indent}{}", r.name),
    }
}

pub fn locations(dir: &Path) -> Locations {
    Locations {
        config: dir.join("config/config.toml"),
        shelves: dir.join("data/shelves.json"),
        state: dir.join("state/state.toml"),
        index: Some(dir.join("cache/index")),
        locks: Some(dir.join("state/locks")),
        home: dir.to_path_buf(),
        default_export_root: dir.join("export"),
    }
}

/// The `[shelves]` table of the state file, read straight from disk. Since ADR-0035 the
/// last-used shelf is app state there, not shelf data in `shelves.json`. A missing file or
/// table reads as the default; call only after the app has flushed (`close()` or drop).
pub fn shelves_state(locations: &Locations) -> ShelvesState {
    let text = fs::read_to_string(&locations.state).unwrap_or_default();
    let mut table = toml::from_str::<toml::Table>(&text).unwrap_or_default();
    table
        .remove("shelves")
        .map(|value| value.try_into().expect("a valid [shelves] table"))
        .unwrap_or_default()
}

/// A 16-bit stereo noise WAV of `seconds`, at `path` (parents created).
pub fn noise_wav(path: &Path, seconds: f64, seed: u64) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    write_fixture(
        path,
        FixtureSpec {
            format: Format::Wav16,
            sample_rate: RATE,
            channels: 2,
            frames: (seconds * f64::from(RATE)) as u64,
            content: Content::Noise { seed },
        },
    )
    .expect("fixture")
    .path
}
