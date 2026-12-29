//! The config file: `--config`, the `[theme]` table next to the settings, and hand-edited files
//! that the app must never rewrite beyond its own keys.

mod common;

use std::fs;

use clap::Parser;
use common::*;
use samplebrowser::{Cli, load_theme};
use sb_core::{Action, Level, StateKey, StateStore, StateStoreExt, ViewsState};
use sb_egui::{ColorName, Layout, Theme, WaveMode, Waveform};
use sb_stores::TomlStateStore;

const CONFIG: &str = r#"# my samplebrowser setup
autoplay = false
loop = true

[theme]
accent = "teal" # easier on the eyes
font_size = 15.0
pill_font = "JetBrains Mono"
pill_font_size = 9.0
"#;

#[test]
fn config_flag_parses() {
    let cli =
        Cli::try_parse_from(["samplebrowser", "--config", "/tmp/sb.toml", "/samples"]).unwrap();
    assert_eq!(cli.config.as_deref(), Some("/tmp/sb.toml".as_ref()));
    assert_eq!(cli.root.as_deref(), Some("/samples".as_ref()));
    assert!(!cli.reindex);
}

#[test]
fn reindex_flag_parses() {
    let cli = Cli::try_parse_from(["samplebrowser", "--reindex", "/samples"]).unwrap();
    assert!(cli.reindex);
    assert_eq!(cli.root.as_deref(), Some("/samples".as_ref()));
}

#[test]
fn config_flag_feeds_settings_and_theme_and_saves_keep_the_theme() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    noise_wav(&lib.join("a.wav"), 0.2, 1);
    let locations = locations(tmp.path());
    let config = tmp.path().join("elsewhere/sb.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, CONFIG).unwrap();
    let cli = Cli {
        root: Some(lib.clone()),
        export_root: None,
        config: Some(config.clone()),
        reindex: false,
    };

    let theme = load_theme(&cli.config_path(&locations));
    assert_eq!(theme.accent, ColorName::Teal);
    assert_eq!(theme.font_size.map(|s| s.get()), Some(15.0));
    assert_eq!(theme.pill_font.as_deref(), Some("JetBrains Mono"));
    assert_eq!(theme.pill_font_size.get(), 9.0);

    let mut d = Driver::start(cli, &locations);
    assert!(!d.view().autoplay, "autoplay = false from --config");
    assert!(d.view().looping, "loop = true from --config");
    d.ch('a');
    d.act(Action::Quit);

    let saved = fs::read_to_string(&config).unwrap();
    assert!(
        saved.starts_with("# my samplebrowser setup\nautoplay = true\nloop = true\n"),
        "{saved}"
    );
    assert!(
        saved.contains(&format!("last_root = {:?}", lib.display().to_string())),
        "{saved}"
    );
    assert!(
        saved.ends_with(
            "[theme]\naccent = \"teal\" # easier on the eyes\nfont_size = 15.0\npill_font = \"JetBrains Mono\"\npill_font_size = 9.0\n"
        ),
        "{saved}"
    );
    assert!(
        !saved.contains("[layout]"),
        "the app no longer writes UI state into the config file (ADR-0036): {saved}"
    );
    assert!(
        !locations.config.exists(),
        "the default location is not touched"
    );
}

#[test]
fn an_invalid_config_file_is_never_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    noise_wav(&lib.join("a.wav"), 0.2, 1);
    let locations = locations(tmp.path());
    let invalid = "# mid-edit\nautoplay = = false\n\n[theme]\naccent = \"teal\"\n";
    fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
    fs::write(&locations.config, invalid).unwrap();

    let mut d = Driver::start(
        Cli {
            root: Some(lib),
            ..Cli::default()
        },
        &locations,
    );
    let status = d.view().status.clone().expect("startup warning");
    assert_eq!(status.level, Level::Warn);
    let file = locations.config.display().to_string();
    assert!(
        status.text.contains(&file) && status.text.contains("line 2, column"),
        "{}",
        status.text
    );
    assert_eq!(
        fs::read_to_string(&locations.config).unwrap(),
        invalid,
        "after startup"
    );

    d.ch('a');
    d.ch('l');
    d.act(Action::Quit);
    assert_eq!(
        fs::read_to_string(&locations.config).unwrap(),
        invalid,
        "after settings changes and quitting"
    );
    assert_eq!(
        fs::read_dir(locations.config.parent().unwrap())
            .unwrap()
            .count(),
        1,
        "no backup or temp file"
    );
    assert_eq!(load_theme(&locations.config), Theme::default());
}

#[test]
fn a_bad_theme_falls_back_without_losing_the_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    noise_wav(&lib.join("a.wav"), 0.2, 1);
    let locations = locations(tmp.path());
    fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
    fs::write(
        &locations.config,
        "autoplay = false\n\n[theme]\npalette = \"mochaa\"\n",
    )
    .unwrap();

    assert_eq!(load_theme(&locations.config), Theme::default());
    let d = Driver::start(
        Cli {
            root: Some(lib),
            ..Cli::default()
        },
        &locations,
    );
    assert!(!d.view().autoplay, "settings still load");
    assert_eq!(
        d.view().status,
        None,
        "the settings are fine, so no warning"
    );
}

#[test]
fn ui_state_lives_in_the_state_file_through_the_shared_store() {
    // ADR-0036/ADR-0047: [layout], [waveform] and [views] are StateStore slices in
    // state.toml, written through the shared store; the config file is not involved.
    // The layout slice persists the player height; the deprecated browser/player height
    // keys are never written.
    let tmp = tempfile::tempdir().unwrap();
    let locations = locations(tmp.path());
    fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
    fs::write(&locations.config, CONFIG).unwrap();

    let store = TomlStateStore::new(&locations.state);
    let layout = Layout {
        files_height: None,
        player_height: Some(500.0),
        tempo_width: 360.0,
        minimap_height: 96.0,
        waveform_pane_height: None,
    };
    let waveform = Waveform {
        zoom_seconds: Some(2.5),
        mode: WaveMode::Spectrogram,
    };
    let views = ViewsState {
        tree: true,
        shelves: false,
        tempo: true,
    };
    store.save_slice(&StateKey::Layout, &layout).unwrap();
    store.save_slice(&StateKey::Waveform, &waveform).unwrap();
    store.save_slice(&StateKey::Views, &views).unwrap();
    store.flush().unwrap();

    let state = fs::read_to_string(&locations.state).unwrap();
    assert!(state.contains("[layout]"), "{state}");
    assert!(state.contains("[waveform]"), "{state}");
    assert!(state.contains("[views]"), "{state}");
    assert!(state.contains("player_height"), "{state}");
    assert!(!state.contains("files_height"), "{state}");
    assert!(!state.contains("waveform_pane_height"), "{state}");
    assert_eq!(
        store.load_slice::<Layout>(&StateKey::Layout).unwrap(),
        layout
    );
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        waveform
    );
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        views
    );
    assert_eq!(
        fs::read_to_string(&locations.config).unwrap(),
        CONFIG,
        "the config file is untouched"
    );
}

#[test]
fn an_old_layout_table_in_the_config_is_ignored_and_preserved() {
    // ADR-0036: no migration. An existing [layout] table in config.toml is never read again;
    // settings saves leave it untouched as dead weight.
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    noise_wav(&lib.join("a.wav"), 0.2, 1);
    let locations = locations(tmp.path());
    let old = format!("{CONFIG}\n[layout]\nwaveform_pane_height = 333.0\nminimap_height = 96.0\n");
    fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
    fs::write(&locations.config, &old).unwrap();

    let mut d = Driver::start(
        Cli {
            root: Some(lib),
            ..Cli::default()
        },
        &locations,
    );
    d.ch('a');
    d.act(Action::Quit);

    let saved = fs::read_to_string(&locations.config).unwrap();
    assert!(saved.contains("[layout]"), "{saved}");
    assert!(saved.contains("waveform_pane_height = 333.0"), "{saved}");
    assert!(saved.contains("minimap_height = 96.0"), "{saved}");
}
