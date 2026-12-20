//! Resolves the theme's font families against the installed system fonts.

use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query};

use crate::theme::Theme;

/// egui's built-in fonts with the theme's families put first. The built-in fonts stay behind them
/// as fallbacks for glyphs the chosen font lacks. A family that is not installed logs a warning
/// and leaves the built-in font in charge.
pub(crate) fn definitions(theme: &Theme) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let wanted = [
        (FontFamily::Proportional, theme.font.as_deref()),
        (FontFamily::Monospace, theme.mono_font.as_deref()),
    ];
    if wanted.iter().all(|(_, name)| name.is_none()) {
        return defs;
    }
    // Scanning the system fonts takes noticeable time, so only when a family is configured.
    let db = system_fonts();
    for (family, name) in wanted {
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
                "font family {name:?} is not installed (see `fc-list : family`); using the built-in font"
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
            ..Theme::default()
        }
    }

    #[test]
    fn no_configured_font_keeps_the_built_in_definitions() {
        assert_eq!(
            definitions(&Theme::default()).families,
            FontDefinitions::default().families
        );
    }

    #[test]
    fn an_unknown_family_falls_back_to_the_built_in_font() {
        let defs = definitions(&theme("No Such Font Family 7f3a"));
        assert_eq!(defs.families, FontDefinitions::default().families);
        assert_eq!(
            defs.font_data.keys().collect::<Vec<_>>(),
            FontDefinitions::default()
                .font_data
                .keys()
                .collect::<Vec<_>>()
        );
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
        let defs = definitions(&theme(&upper));
        assert_eq!(defs.families[&FontFamily::Proportional][0], upper);
        assert_eq!(defs.families[&FontFamily::Monospace][0], upper);
        assert!(
            defs.families[&FontFamily::Proportional].len()
                > FontDefinitions::default().families[&FontFamily::Proportional].len(),
            "built-in fonts stay as fallbacks"
        );

        // egui panics on a font it cannot parse, so lay out text with it.
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("samplebrowser 0:01.250 ⏵⏷★⚠");
        })
        .textures_delta
        .clear();
        eprintln!("resolved {name:?} as {upper:?}");
    }
}
