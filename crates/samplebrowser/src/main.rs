use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use samplebrowser::{Cli, Locations, compose, load_theme};
use sb_audio::GstPlayer;
use sb_core::{AdapterEvent, EventSink};
use sb_stores::TomlStateStore;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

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
    // ADR-0036: one state store shared between the app and the frontend; the frontend loads
    // and saves its UI slices through it, and the adapter debounces the disk writes.
    let state = Arc::new(TomlStateStore::new(&locations.state));

    #[cfg(feature = "gst-output")]
    gstreamer::init().map_err(|e| format!("GStreamer is not available: {e}"))?;
    let (sink, queue, wake) = sb_core::event_channel();
    let player =
        GstPlayer::new(sink.clone()).map_err(|e| format!("cannot open the audio output: {e}"))?;
    quit_on_signals(sink.clone())?;
    let app = compose(
        cli,
        &locations,
        state.clone(),
        Box::new(player),
        sink,
        queue,
    );

    let mut native = sb_egui::NativeOptions::default();
    native.viewport = native
        .viewport
        .with_title("samplebrowser")
        .with_app_id("samplebrowser")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([640.0, 400.0]);
    let options = sb_egui::Options { native, theme };
    sb_egui::run(Box::new(app), wake, options, state).map_err(|e| format!("window: {e}"))?;
    Ok(())
}

/// SIGINT, SIGTERM and SIGHUP quit the way `q` does, so the clean quit flushes the session and
/// the UI state. A second signal exits at once, in case the clean quit never gets a frame to run
/// in.
fn quit_on_signals(sink: EventSink) -> Result<(), String> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])
        .map_err(|e| format!("cannot install signal handlers: {e}"))?;
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            let mut pending = signals.forever();
            if let Some(signal) = pending.next() {
                log::info!("signal {signal} received, quitting");
                sink.emit(AdapterEvent::QuitRequested);
            }
            if let Some(signal) = pending.next() {
                std::process::exit(128 + signal);
            }
        })
        .map_err(|e| format!("cannot start the signal thread: {e}"))?;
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
