use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use samplebrowser::{
    Cli, Locations, compose, load_layout, load_theme, load_waveform, save_layout, save_waveform,
};
use sb_audio::GstPlayer;

fn main() -> ExitCode {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("samplebrowser=info,sb_=info"),
    )
    .init();
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("samplebrowser: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut cli: Cli) -> Result<(), String> {
    // Stored as `last_root`, so a relative path would resolve against a later working directory.
    cli.root = cli.root.map(absolute_dir).transpose()?;
    cli.export_root = cli
        .export_root
        .map(|p| std::path::absolute(&p).map_err(|e| format!("{}: {e}", p.display())))
        .transpose()?;
    let locations = Locations::platform().ok_or("no home directory is known")?;
    let config = cli.config_path(&locations);
    let theme = load_theme(&config);
    let layout = load_layout(&config);
    let waveform = load_waveform(&locations.state);

    gstreamer::init().map_err(|e| format!("GStreamer is not available: {e}"))?;
    let (sink, queue, wake) = sb_core::event_channel();
    let player =
        GstPlayer::new(sink.clone()).map_err(|e| format!("cannot open the audio output: {e}"))?;
    let app = compose(cli, &locations, Box::new(player), sink, queue);

    let mut native = sb_egui::NativeOptions::default();
    native.viewport = native
        .viewport
        .with_title("samplebrowser")
        .with_app_id("samplebrowser")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([640.0, 400.0]);
    let options = sb_egui::Options {
        native,
        theme,
        layout,
        waveform,
    };
    let (left, zoom) =
        sb_egui::run(Box::new(app), wake, options).map_err(|e| format!("window: {e}"))?;
    if left != layout {
        save_layout(&config, &left);
    }
    if zoom != waveform {
        save_waveform(&locations.state, &zoom);
    }
    Ok(())
}

fn absolute_dir(path: PathBuf) -> Result<PathBuf, String> {
    let dir = std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(format!("{} is not a directory", path.display()))
    }
}
