//! The config file: `--config`, the `[theme]` table next to the settings, and hand-edited files
//! that the app must never rewrite beyond its own keys.

mod common;

use std::fs;

use clap::Parser;
use common::*;
use samplebrowser::{Cli, load_layout, load_theme, save_layout};
use sb_core::{Action, Level};
use sb_egui::{ColorName, Layout, Theme};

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
fn the_layout_round_trips_beside_the_theme_and_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("sb.toml");
    fs::write(&config, CONFIG).unwrap();
    assert_eq!(load_layout(&config), Layout::default());

    let tall = Layout {
        waveform_pane_height: 333.0,
        minimap_height: 96.0,
    };
    save_layout(&config, &tall);

    assert_eq!(load_layout(&config), tall);
    let saved = fs::read_to_string(&config).unwrap();
    assert!(saved.starts_with(CONFIG), "{saved}");
    assert_eq!(load_theme(&config).accent, ColorName::Teal);
}

#[test]
fn a_layout_is_not_saved_into_a_config_that_does_not_parse() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("sb.toml");
    let invalid = "autoplay = = true\n";
    fs::write(&config, invalid).unwrap();
    save_layout(&config, &Layout::default());
    assert_eq!(fs::read_to_string(&config).unwrap(), invalid);
    assert_eq!(load_layout(&config), Layout::default());
}
