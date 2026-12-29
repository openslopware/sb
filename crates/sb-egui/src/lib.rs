//! egui/eframe frontend (ADR-0002): renders the sb-core `ViewModel` and translates keyboard,
//! pointer and scroll input into sb-core `Input`s. It holds no application logic.

mod detail;
mod fonts;
mod format;
mod frontend;
mod input;
mod layout;
mod playhead;
mod spectrogram;
mod theme;
mod wave_view;
mod waveform;

use std::sync::Arc;

use sb_core::{AppHandle, StateKey, StateStore, StateStoreExt, WakeSlot};
use serde::de::DeserializeOwned;

pub use eframe::{NativeOptions, Result};
pub use layout::{Layout, WaveMode, Waveform};
pub use theme::{ColorName, Flavour, FontSize, Hex, Palette, Theme};

/// Window options and the look of the UI.
#[derive(Default)]
pub struct Options {
    pub native: NativeOptions,
    pub theme: Theme,
}

/// Opens the main window and runs until it closes or the app asks to quit. Closing the window
/// calls [`AppHandle::close`], which flushes the shared state store.
///
/// The pane layout and the waveform zoom are loaded from `state` at startup and saved back on
/// every change (ADR-0036); the adapter debounces the disk writes.
///
/// Installs a wake function into `wake` that requests a repaint, so adapter events reach the UI
/// without polling. Each frame calls `tick` and renders `view()`; while `view().animating` the
/// window redraws at the display rate, otherwise only on input and wake-ups.
pub fn run(
    app: Box<dyn AppHandle>,
    wake: WakeSlot,
    options: Options,
    state: Arc<dyn StateStore>,
) -> Result<()> {
    let Options { native, theme } = options;
    eframe::run_native(
        "samplebrowser",
        native,
        Box::new(move |cc| {
            install(&cc.egui_ctx, &theme);
            let ctx = cc.egui_ctx.clone();
            wake.set(move || ctx.request_repaint());
            Ok(Box::new(frontend::Frontend::new(app, theme, state)))
        }),
    )
}

/// The frontend's starting cells: the layout and waveform slices loaded from the shared state
/// store and clamped into range (ADR-0036). The third return is the legacy `files_height`
/// value a browser-persisted table carried, read once from the raw table so the frontend can
/// migrate it to a player height on its first frame; `None` when there is nothing to migrate
/// (first run, a player-persisted table, or an unreadable one).
pub(crate) fn initial_state(state: &Arc<dyn StateStore>) -> (Layout, Waveform, Option<f32>) {
    let (layout, legacy_files_height) = load_layout_or(state);
    (
        layout.clamped(),
        load_slice_or::<Waveform>(state, &StateKey::Waveform, "waveform zoom").clamped(),
        legacy_files_height,
    )
}

/// Loads the layout slice like [`load_slice_or`], also reporting the legacy `files_height`
/// value the raw table carries (finite only) — the migration input for the player-persisted
/// model. A missing or unreadable table falls back to the default with nothing to migrate.
fn load_layout_or(state: &Arc<dyn StateStore>) -> (Layout, Option<f32>) {
    match state.load_value(&StateKey::Layout) {
        Ok(Some(value)) => {
            let legacy = value
                .get("files_height")
                .and_then(|v| v.as_float())
                .map(|h| h as f32)
                .filter(|h| h.is_finite());
            match value.try_into() {
                Ok(layout) => (layout, legacy),
                Err(e) => {
                    log::warn!("cannot load the saved pane layout: {e}; starting from defaults");
                    (Layout::default(), None)
                }
            }
        }
        Ok(None) => {
            log::warn!("no saved pane layout yet; starting from defaults");
            (Layout::default(), None)
        }
        Err(e) => {
            log::warn!("cannot load the saved pane layout: {e}; starting from defaults");
            (Layout::default(), None)
        }
    }
}

/// Loads one slice through the store, falling back to `T::default()` with a warning when the
/// slice is missing or cannot be read.
fn load_slice_or<T: DeserializeOwned + Default>(
    state: &Arc<dyn StateStore>,
    key: &StateKey,
    what: &str,
) -> T {
    match state.load_value(key) {
        Ok(Some(_)) => state.load_slice::<T>(key).unwrap_or_else(|e| {
            log::warn!("cannot load the saved {what}: {e}; starting from defaults");
            T::default()
        }),
        Ok(None) => {
            log::warn!("no saved {what} yet; starting from defaults");
            T::default()
        }
        Err(e) => {
            log::warn!("cannot load the saved {what}: {e}; starting from defaults");
            T::default()
        }
    }
}

/// Writes the theme into both of egui's light and dark styles, so the desktop's light/dark
/// preference cannot swap in egui's own visuals.
pub(crate) fn install(ctx: &egui::Context, theme: &Theme) {
    ctx.set_fonts(fonts::definitions(theme));
    ctx.all_styles_mut(|style| theme.apply(style));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_fixes_the_theme_regardless_of_the_desktop_preference() {
        let latte = Theme {
            palette: Palette::of(Flavour::Latte),
            ..Theme::default()
        };
        for theme in [Theme::default(), latte] {
            let ctx = egui::Context::default();
            install(&ctx, &theme);
            let mut raw = egui::RawInput::default();
            for system in [egui::Theme::Dark, egui::Theme::Light] {
                raw.system_theme = Some(system);
                ctx.run_ui(raw.clone(), |_| {}).textures_delta.clear();
                let visuals = ctx.global_style().visuals.clone();
                assert_eq!(visuals.panel_fill, theme.color(ColorName::Base));
                assert_eq!(visuals.dark_mode, theme.palette.dark());
            }
        }
    }
}
