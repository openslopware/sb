//! The colour palette, accent, fonts and text size, and their mapping onto egui's style.
//!
//! Palettes come from the vendored `assets/catppuccin-palette.json`, parsed on first use, so the
//! colours are the official ones by construction.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use egui::{Color32, FontFamily, FontId, Stroke, Style, Visuals};
use serde::Deserialize;

/// A Catppuccin flavour.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flavour {
    Latte,
    Frappe,
    Macchiato,
    #[default]
    Mocha,
}

impl Flavour {
    pub const ALL: [Flavour; 4] = [
        Flavour::Latte,
        Flavour::Frappe,
        Flavour::Macchiato,
        Flavour::Mocha,
    ];

    /// The key in the palette JSON and in the config file.
    pub fn name(self) -> &'static str {
        match self {
            Flavour::Latte => "latte",
            Flavour::Frappe => "frappe",
            Flavour::Macchiato => "macchiato",
            Flavour::Mocha => "mocha",
        }
    }
}

/// The 26 named colours every flavour defines.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorName {
    Rosewater,
    Flamingo,
    Pink,
    Mauve,
    Red,
    Maroon,
    Peach,
    Yellow,
    Green,
    Teal,
    Sky,
    Sapphire,
    Blue,
    Lavender,
    Text,
    Subtext1,
    Subtext0,
    Overlay2,
    Overlay1,
    Overlay0,
    Surface2,
    Surface1,
    Surface0,
    Base,
    Mantle,
    Crust,
}

impl ColorName {
    pub const ALL: [ColorName; 26] = {
        use ColorName::*;
        [
            Rosewater, Flamingo, Pink, Mauve, Red, Maroon, Peach, Yellow, Green, Teal, Sky,
            Sapphire, Blue, Lavender, Text, Subtext1, Subtext0, Overlay2, Overlay1, Overlay0,
            Surface2, Surface1, Surface0, Base, Mantle, Crust,
        ]
    };

    /// The key in the palette JSON and in the config file.
    pub fn name(self) -> &'static str {
        const NAMES: [&str; 26] = [
            "rosewater",
            "flamingo",
            "pink",
            "mauve",
            "red",
            "maroon",
            "peach",
            "yellow",
            "green",
            "teal",
            "sky",
            "sapphire",
            "blue",
            "lavender",
            "text",
            "subtext1",
            "subtext0",
            "overlay2",
            "overlay1",
            "overlay0",
            "surface2",
            "surface1",
            "surface0",
            "base",
            "mantle",
            "crust",
        ];
        NAMES[self as usize]
    }
}

/// One flavour's colours, indexed by [`ColorName`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    colors: [Color32; 26],
    dark: bool,
}

impl Palette {
    pub fn of(flavour: Flavour) -> Self {
        VENDORED[flavour as usize]
    }

    pub fn get(&self, name: ColorName) -> Color32 {
        self.colors[name as usize]
    }

    pub fn set(&mut self, name: ColorName, color: Color32) {
        self.colors[name as usize] = color;
    }

    /// Whether text is light on a dark background.
    pub fn dark(&self) -> bool {
        self.dark
    }
}

pub(crate) const PALETTE_JSON: &str = include_str!("../assets/catppuccin-palette.json");
pub(crate) const PILL_FONT_FAMILY: &str = "samplebrowser-pill";
pub(crate) const DEFAULT_PILL_FONT_SIZE: f32 = 10.0;

static VENDORED: LazyLock<[Palette; 4]> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Rgb {
        r: u8,
        g: u8,
        b: u8,
    }
    #[derive(Deserialize)]
    struct Entry {
        rgb: Rgb,
    }
    #[derive(Deserialize)]
    struct FlavourJson {
        dark: bool,
        colors: BTreeMap<String, Entry>,
    }
    let json: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(PALETTE_JSON).expect("the vendored palette is valid JSON");
    Flavour::ALL.map(|flavour| {
        let f: FlavourJson = serde_json::from_value(json[flavour.name()].clone())
            .expect("the vendored palette defines every flavour");
        Palette {
            dark: f.dark,
            colors: ColorName::ALL.map(|name| {
                let Rgb { r, g, b } = f.colors[name.name()].rgb;
                Color32::from_rgb(r, g, b)
            }),
        }
    })
});

/// A `#rrggbb` colour.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Hex(pub Color32);

impl TryFrom<String> for Hex {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        let bad = || format!("invalid colour {s:?}: expected \"#rrggbb\"");
        let digits = s.strip_prefix('#').ok_or_else(bad)?;
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let n = u32::from_str_radix(digits, 16).map_err(|_| bad())?;
        let [_, r, g, b] = n.to_be_bytes();
        Ok(Hex(Color32::from_rgb(r, g, b)))
    }
}

/// Text size in points; finite and positive.
#[derive(Copy, Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "f32")]
pub struct FontSize(f32);

impl FontSize {
    pub fn get(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for FontSize {
    type Error = String;

    fn try_from(size: f32) -> Result<Self, String> {
        if size.is_finite() && size > 0.0 {
            Ok(FontSize(size))
        } else {
            Err(format!(
                "invalid font_size {size}: expected a positive number"
            ))
        }
    }
}

fn deserialize_pill_font_size<'de, D>(deserializer: D) -> Result<Option<FontSize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<f32>::deserialize(deserializer)?
        .map(|size| {
            FontSize::try_from(size).map_err(|_| {
                serde::de::Error::custom(format!(
                    "invalid pill_font_size {size}: expected a positive number"
                ))
            })
        })
        .transpose()
}

/// The `[theme]` table as written. Every field is optional.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ThemeConfig {
    palette: Flavour,
    accent: Option<ColorName>,
    font: Option<String>,
    mono_font: Option<String>,
    font_size: Option<FontSize>,
    pill_font: Option<String>,
    #[serde(deserialize_with = "deserialize_pill_font_size")]
    pill_font_size: Option<FontSize>,
    colors: BTreeMap<ColorName, Hex>,
}

/// How the UI looks. `Default` is Catppuccin Mocha with a mauve accent and egui's built-in fonts.
///
/// Deserialises from the config file's `[theme]` table; unknown palettes, colour names, keys,
/// malformed colours and non-positive sizes are errors.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "ThemeConfig")]
pub struct Theme {
    /// The flavour's colours with the `[theme.colors]` overrides applied.
    pub palette: Palette,
    /// Focus frame, cursor row, picker selection and the waveform.
    pub accent: ColorName,
    /// A system font family (as `fc-list` names it) for text; `None` = built-in.
    pub font: Option<String>,
    /// A system font family for timecodes and key names; `None` = built-in.
    pub mono_font: Option<String>,
    /// Body text size; the other text styles keep egui's ratios to it. `None` = egui's sizes.
    pub font_size: Option<FontSize>,
    /// A system font family for compact pills; `None` = built-in monospace, independently of
    /// `font` and `mono_font`.
    pub pill_font: Option<String>,
    /// Pill text size in points. This is fixed rather than scaled with the UI's `font_size`.
    pub pill_font_size: FontSize,
}

impl Default for Theme {
    fn default() -> Self {
        ThemeConfig::default().into()
    }
}

impl From<ThemeConfig> for Theme {
    fn from(config: ThemeConfig) -> Self {
        let mut palette = Palette::of(config.palette);
        for (name, Hex(color)) in config.colors {
            palette.set(name, color);
        }
        Theme {
            palette,
            accent: config.accent.unwrap_or(ColorName::Mauve),
            font: config.font,
            mono_font: config.mono_font,
            font_size: config.font_size,
            pill_font: config.pill_font,
            pill_font_size: config
                .pill_font_size
                .unwrap_or(FontSize(DEFAULT_PILL_FONT_SIZE)),
        }
    }
}

impl Theme {
    pub fn color(&self, name: ColorName) -> Color32 {
        self.palette.get(name)
    }

    pub(crate) fn pill_font_id(&self) -> FontId {
        self.pill_font_id_sized(self.pill_font_size.get())
    }

    /// The pill font at `size` points, for readouts that must stand out from the compact badges.
    pub(crate) fn pill_font_id_sized(&self, size: f32) -> FontId {
        FontId::new(size, FontFamily::Name(PILL_FONT_FAMILY.into()))
    }

    /// Sets visuals and text sizes.
    pub(crate) fn apply(&self, style: &mut Style) {
        style.visuals = self.visuals();
        style.text_styles = Style::default().text_styles;
        if let Some(size) = self.font_size {
            let scale = size.get() / style.text_styles[&egui::TextStyle::Body].size;
            for font in style.text_styles.values_mut() {
                font.size *= scale;
            }
        }
        // No overscroll spring: egui applies an explicit scroll offset against the previous
        // frame's content bounds, so when the tree's row count changes (filter applied or
        // cleared, listings arriving) the rubber-band spring drags the view for many frames —
        // away from the cursor row, which the follow logic cannot correct because the cursor
        // index did not change. With rubber-banding off, the offset is clamped to this frame's
        // bounds at the end of the frame instead. Mouse-wheel scrolling is unaffected.
        style.spacing.scroll.kinetic.rubber_band = false;
    }

    pub(crate) fn visuals(&self) -> Visuals {
        use ColorName::*;
        let c = |name| self.color(name);
        let mut v = if self.palette.dark() {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        v.panel_fill = c(Base);
        v.window_fill = c(Mantle);
        v.window_stroke = Stroke::new(1.0, c(Surface1));
        v.faint_bg_color = c(Mantle);
        v.extreme_bg_color = c(Crust);
        v.hyperlink_color = c(Blue);
        v.warn_fg_color = c(Yellow);
        v.error_fg_color = c(Red);
        v.weak_text_color = Some(c(Overlay1));
        v.text_cursor.stroke.color = c(Rosewater);
        // The frontend reads the accent from here: focus frame, cursor row fill and waveform.
        // `stroke` is the text drawn on top of it.
        v.selection.bg_fill = c(self.accent);
        v.selection.stroke = Stroke::new(1.0, c(Base));

        let w = &mut v.widgets;
        for (widget, fill) in [
            (&mut w.noninteractive, Base),
            (&mut w.inactive, Surface0),
            (&mut w.hovered, Surface1),
            (&mut w.active, Surface2),
            (&mut w.open, Surface0),
        ] {
            widget.bg_fill = c(fill);
            widget.weak_bg_fill = c(fill);
            widget.fg_stroke.color = c(Text);
        }
        w.noninteractive.bg_stroke.color = c(Surface1);
        w.hovered.bg_stroke.color = c(Overlay0);
        w.active.bg_stroke.color = c(self.accent);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Theme, String> {
        toml::from_str::<Theme>(text).map_err(|e| e.message().to_owned())
    }

    fn err(text: &str) -> String {
        parse(text).expect_err(text)
    }

    #[test]
    fn every_palette_colour_equals_the_vendored_json() {
        let json: serde_json::Value = serde_json::from_str(PALETTE_JSON).unwrap();
        for flavour in Flavour::ALL {
            let f = &json[flavour.name()];
            let colors = f["colors"].as_object().unwrap();
            assert_eq!(colors.len(), ColorName::ALL.len(), "{}", flavour.name());
            let palette = Palette::of(flavour);
            assert_eq!(palette.dark(), f["dark"].as_bool().unwrap());
            for name in ColorName::ALL {
                let hex = colors[name.name()]["hex"].as_str().unwrap().to_owned();
                assert_eq!(
                    palette.get(name),
                    Hex::try_from(hex.clone()).unwrap().0,
                    "{} {} {hex}",
                    flavour.name(),
                    name.name()
                );
            }
        }
    }

    #[test]
    fn colour_names_follow_the_palette_order() {
        let json: serde_json::Value = serde_json::from_str(PALETTE_JSON).unwrap();
        for name in ColorName::ALL {
            assert_eq!(
                json["mocha"]["colors"][name.name()]["order"],
                name as usize,
                "{}",
                name.name()
            );
        }
    }

    #[test]
    fn the_default_theme_is_mocha_with_mauve_and_built_in_fonts() {
        let theme = Theme::default();
        assert_eq!(theme, parse("").unwrap());
        assert_eq!(theme.palette, Palette::of(Flavour::Mocha));
        assert_eq!(
            theme.color(ColorName::Base),
            Color32::from_rgb(0x1e, 0x1e, 0x2e)
        );
        assert_eq!(theme.accent, ColorName::Mauve);
        assert_eq!(
            (theme.font.as_deref(), theme.mono_font.as_deref()),
            (None, None)
        );
        assert_eq!(theme.font_size, None);
        assert_eq!(theme.pill_font, None);
        assert_eq!(theme.pill_font_size.get(), 10.0);
        assert_eq!(
            theme.pill_font_id().family,
            FontFamily::Name(PILL_FONT_FAMILY.into())
        );
    }

    #[test]
    fn a_full_table_parses_and_overrides_apply() {
        let theme = parse(
            r##"
palette = "latte"
accent = "peach"
font = "Inter"
mono_font = "JetBrains Mono"
font_size = 14.0
pill_font = "IBM Plex Mono"
pill_font_size = 9.0
[colors]
blue = "#010203"
base = "#FFFFFF"
"##,
        )
        .unwrap();
        let latte = Palette::of(Flavour::Latte);
        assert_eq!(theme.accent, ColorName::Peach);
        assert_eq!(theme.font.as_deref(), Some("Inter"));
        assert_eq!(theme.mono_font.as_deref(), Some("JetBrains Mono"));
        assert_eq!(theme.font_size, Some(FontSize(14.0)));
        assert_eq!(theme.pill_font.as_deref(), Some("IBM Plex Mono"));
        assert_eq!(theme.pill_font_size, FontSize(9.0));
        assert_eq!(theme.pill_font_id().size, 9.0);
        assert_eq!(theme.color(ColorName::Blue), Color32::from_rgb(1, 2, 3));
        assert_eq!(theme.color(ColorName::Base), Color32::WHITE);
        assert_eq!(theme.color(ColorName::Text), latte.get(ColorName::Text));
        assert!(!theme.palette.dark());
    }

    #[test]
    fn errors_name_what_is_wrong() {
        for (text, expected) in [
            ("palette = \"mochaa\"", "unknown variant `mochaa`"),
            ("accent = \"purple\"", "unknown variant `purple`"),
            ("[colors]\npurple = \"#000000\"", "unknown variant `purple`"),
            ("[colors]\nblue = \"89b4fa\"", "invalid colour \"89b4fa\""),
            ("[colors]\nblue = \"#89b4f\"", "invalid colour"),
            ("[colors]\nblue = \"#89b4fg\"", "invalid colour"),
            ("font_size = 0.0", "invalid font_size 0"),
            ("font_size = -3.0", "invalid font_size -3"),
            ("font_size = nan", "invalid font_size NaN"),
            ("pill_font_size = 0.0", "invalid pill_font_size 0"),
            ("fnot = \"Inter\"", "unknown field `fnot`"),
        ] {
            let message = err(text);
            assert!(message.contains(expected), "{text}: {message}");
        }
    }

    #[test]
    fn visuals_map_the_palette_onto_egui_roles() {
        use ColorName::*;
        let theme = Theme {
            accent: Green,
            ..Theme::default()
        };
        let c = |n| theme.color(n);
        let v = theme.visuals();
        assert!(v.dark_mode);
        assert_eq!(v.panel_fill, c(Base));
        assert_eq!(v.window_fill, c(Mantle));
        assert_eq!(v.extreme_bg_color, c(Crust));
        assert_eq!(v.text_color(), c(Text));
        assert_eq!(v.weak_text_color(), c(Overlay1));
        assert_eq!(v.selection.bg_fill, c(Green));
        assert_eq!(v.selection.stroke.color, c(Base));
        assert_eq!(v.warn_fg_color, c(Yellow));
        assert_eq!(v.error_fg_color, c(Red));
        assert_eq!(v.widgets.inactive.weak_bg_fill, c(Surface0));
        assert!(
            !Theme::from(ThemeConfig {
                palette: Flavour::Latte,
                ..ThemeConfig::default()
            })
            .visuals()
            .dark_mode
        );
    }

    #[test]
    fn text_sizes_scale_with_font_size() {
        let mut style = Style::default();
        let theme = Theme {
            font_size: Some(FontSize(26.0)),
            ..Theme::default()
        };
        theme.apply(&mut style);
        theme.apply(&mut style);
        let body = &style.text_styles[&egui::TextStyle::Body];
        assert_eq!(body.size, 26.0, "applying twice does not compound");
        let heading = style.text_styles[&egui::TextStyle::Heading].size;
        assert_eq!(
            heading,
            Style::default().text_styles[&egui::TextStyle::Heading].size * 2.0
        );
        assert_eq!(
            theme.pill_font_id().size,
            10.0,
            "UI font scaling leaves the pill size independent"
        );
    }
}
