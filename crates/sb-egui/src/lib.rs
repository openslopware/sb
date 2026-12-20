//! egui/eframe frontend (ADR-0002): renders the sb-core `ViewModel` and translates keyboard,
//! pointer and scroll input into sb-core `Input`s. It holds no application logic.

mod format;
mod frontend;
mod input;
mod waveform;

use sb_core::{AppHandle, WakeSlot};

pub use eframe::{NativeOptions, Result};

/// Opens the main window and runs until it closes or the app asks to quit.
///
/// Installs a wake function into `wake` that requests a repaint, so adapter events reach the UI
/// without polling. Each frame calls `tick` and renders `view()`; while `view().animating` the
/// window redraws at the display rate, otherwise only on input and wake-ups.
pub fn run(app: Box<dyn AppHandle>, wake: WakeSlot, options: NativeOptions) -> Result {
    eframe::run_native(
        "samplebrowser",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            wake.set(move || ctx.request_repaint());
            Ok(Box::new(frontend::Frontend::new(app)))
        }),
    )
}
