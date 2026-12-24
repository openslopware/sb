//! Resolves the theme's font families against the installed system fonts.

use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query};

use crate::theme::{PILL_FONT_FAMILY, Theme};

/// egui's built-in fonts with the theme's families put first. The built-in fonts stay behind them
/// as fallbacks for glyphs the chosen font lacks. A family that is not installed logs a warning
/// and leaves the built-in font in charge. Pills have their own family, falling back to the
/// built-in monospace rather than either configurable UI family.
pub(crate) fn definitions(theme: &Theme) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let pill = FontFamily::Name(PILL_FONT_FAMILY.into());
    defs.families
        .insert(pill.clone(), defs.families[&FontFamily::Monospace].clone());
    let wanted = [
        (
            FontFamily::Proportional,
            "font",
            "the built-in font",
            theme.font.as_deref(),
        ),
        (
            FontFamily::Monospace,
            "mono_font",
            "the built-in monospace",
            theme.mono_font.as_deref(),
        ),
        (
            pill,
            "pill_font",
            "the built-in monospace",
            theme.pill_font.as_deref(),
        ),
    ];
    if wanted.iter().all(|(_, _, _, name)| name.is_none()) {
        return defs;
    }
    // Scanning the system fonts takes noticeable time, so only when a family is configured.
    let db = system_fonts();
    for (family, key, fallback, name) in wanted {
        let Some(name) = name else { continue };
        match load(&db, name) {
            Some(data) => {
                defs.font_data.insert(name.to_owned(), Arc::new(data));
                defs.families
                    .entry(family)
                    .or_default()
                    .insert(0, name.to_owned());
            }
            None => log::warn!(
                "{key} family {name:?} is not installed (see `fc-list : family`); using {fallback}"
            ),
        }
    }
    defs
}

pub(crate) fn system_fonts() -> Database {
    let mut db = Database::new();
    db.load_system_fonts();
    db
}

/// The regular face of `name`, matched case-insensitively against every family name a font
/// declares (fc-list prints the same names).
fn load(db: &Database, name: &str) -> Option<FontData> {
    let family = db
        .faces()
        .flat_map(|face| &face.families)
        .find(|(family, _)| family.eq_ignore_ascii_case(name))?
        .0
        .clone();
    let id = db.query(&Query {
        families: &[Family::Name(&family)],
        ..Query::default()
    })?;
    db.with_face_data(id, |bytes, index| {
        let mut data = FontData::from_owned(bytes.to_vec());
        // A .ttc collection holds several faces; the index selects ours.
        data.index = index;
        data
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(font: &str) -> Theme {
        Theme {
            font: Some(font.to_owned()),
            mono_font: Some(font.to_owned()),
            pill_font: Some(font.to_owned()),
            ..Theme::default()
        }
    }

    fn pill_family() -> FontFamily {
        FontFamily::Name(PILL_FONT_FAMILY.into())
    }

    fn assert_builtin_uis_and_pill_fallback(defs: &FontDefinitions) {
        let builtin = FontDefinitions::default();
        assert_eq!(
            defs.families[&FontFamily::Proportional],
            builtin.families[&FontFamily::Proportional]
        );
        assert_eq!(
            defs.families[&FontFamily::Monospace],
            builtin.families[&FontFamily::Monospace]
        );
        assert_eq!(
            defs.families[&pill_family()],
            builtin.families[&FontFamily::Monospace]
        );
        assert_eq!(
            defs.font_data.keys().collect::<Vec<_>>(),
            builtin.font_data.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn no_configured_font_keeps_builtin_faces_and_adds_the_pill_fallback() {
        assert_builtin_uis_and_pill_fallback(&definitions(&Theme::default()));
    }

    #[test]
    fn an_unknown_family_falls_back_to_the_built_in_font() {
        assert_builtin_uis_and_pill_fallback(&definitions(&theme("No Such Font Family 7f3a")));
    }

    #[test]
    fn an_installed_family_resolves_and_renders() {
        let db = system_fonts();
        let Some(name) = db
            .faces()
            .find_map(|f| f.families.first().map(|(n, _)| n.clone()))
        else {
            eprintln!("skipped: no system fonts installed");
            return;
        };
        let upper = name.to_uppercase();
        let theme = theme(&upper);
        let defs = definitions(&theme);
        assert_eq!(defs.families[&FontFamily::Proportional][0], upper);
        assert_eq!(defs.families[&FontFamily::Monospace][0], upper);
        assert_eq!(defs.families[&pill_family()][0], upper);
        assert!(
            defs.families[&pill_family()].len()
                > FontDefinitions::default().families[&FontFamily::Monospace].len(),
            "built-in monospace fonts stay as pill fallbacks"
        );

        // egui panics on a font it cannot parse, so lay out UI and pill text with it.
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("samplebrowser 0:01.250 ⏵⏷★⚠");
            ui.label(
                egui::RichText::new("120-140 BPM · avg 130 · σ 10").font(theme.pill_font_id()),
            );
        })
        .textures_delta
        .clear();
        eprintln!("resolved {name:?} as {upper:?}");
    }
}
