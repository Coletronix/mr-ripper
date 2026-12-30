//! Colours, shapes, sizes and fonts. Everything drawn asks for a token here,
//! so a theme is one JSON file (`file.rs`, documented in `docs/themes.md`).
//!
//! Built-in themes live in `crates/app/themes/` and are embedded at build time. Users can add
//! their own `.json` or `.zip` themes in Settings (stored in `<config_dir>/themes/`), extending
//! any built-in or user theme.

pub mod base64;
pub mod decor;
pub mod file;
pub mod library;

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, vec2};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::sync::Arc;

/// A colour token: one colour, or a fixed-length list of them.
pub trait Slots {
    const LEN: usize;
    fn slots(&self) -> &[Color32];
    fn slots_mut(&mut self) -> &mut [Color32];
}

impl Slots for Color32 {
    const LEN: usize = 1;
    fn slots(&self) -> &[Color32] {
        std::slice::from_ref(self)
    }
    fn slots_mut(&mut self) -> &mut [Color32] {
        std::slice::from_mut(self)
    }
}

impl<const N: usize> Slots for [Color32; N] {
    const LEN: usize = N;
    fn slots(&self) -> &[Color32] {
        self
    }
    fn slots_mut(&mut self) -> &mut [Color32] {
        self
    }
}

/// Declares [`Tokens`] with its colour fields and the table of colour keys theme files use,
/// so a colour can't be added without becoming themeable.
macro_rules! tokens {
    (
        $(#[$meta:meta])*
        pub struct Tokens {
            $( $(#[doc = $fdoc:literal])* pub $field:ident : $fty:ty, )*
        }
        colors {
            $( $(#[doc = $cdoc:literal])* $color:ident : $cty:ty, )*
        }
    ) => {
        $(#[$meta])*
        pub struct Tokens {
            $( $(#[doc = $fdoc])* pub $field: $fty, )*
            $( $(#[doc = $cdoc])* pub $color: $cty, )*
        }

        /// Every colour key of a theme file: the key, how many colours it takes and what it colours.
        pub const COLOR_KEYS: &[(&str, usize, &str)] =
            &[$( (stringify!($color), <$cty as Slots>::LEN, concat!($($cdoc),*)) ),*];

        impl Tokens {
            #[allow(dead_code)]
            pub fn colors(&self, key: &str) -> Option<&[Color32]> {
                match key {
                    $( stringify!($color) => Some(self.$color.slots()), )*
                    _ => None,
                }
            }

            pub fn colors_mut(&mut self, key: &str) -> Option<&mut [Color32]> {
                match key {
                    $( stringify!($color) => Some(self.$color.slots_mut()), )*
                    _ => None,
                }
            }
        }
    };
}

/// A drop shadow's shape (its colour is a colour token).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowShape {
    pub offset: [i8; 2],
    pub blur: u8,
    pub spread: u8,
}

/// Spacing of egui widgets.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spacing {
    /// Horizontal and vertical gap between widgets.
    pub item: [f32; 2],
    pub button_padding: [f32; 2],
    pub menu_margin: i8,
}

/// Font sizes in points.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSizes {
    pub body: f32,
    pub button: f32,
    pub small: f32,
    pub monospace: f32,
    pub heading: f32,
}

tokens! {
    /// Theme tokens: what a theme file resolves to.
    #[derive(Clone, Copy, Debug, PartialEq, Default)]
    pub struct Tokens {
        pub dark: bool,
        /// Classic 1980s/90s raised/sunken hardware 3-D bevels on cards, buttons, switches and gauges.
        pub bevel: bool,
        /// Corner radius of controls and buttons.
        pub radius: u8,
        /// Corner radius of cards.
        pub panel_radius: u8,
        pub window_radius: u8,
        pub menu_radius: u8,
        /// Height of standard controls.
        pub control_height: f32,
        pub window_shadow: ShadowShape,
        pub popup_shadow: ShadowShape,
        pub spacing: Spacing,
        pub text_size: TextSizes,
    }
    colors {
        /// The sidebar background.
        side: Color32,
        /// The page behind everything.
        base: Color32,
        /// Cards on the page and the bar along the bottom.
        panel: Color32,
        /// Ordinary buttons and elevated controls.
        raised: Color32,
        /// Card, panel and window borders.
        border: Color32,
        /// Text fields and recessed inputs.
        field: Color32,
        /// Text field and idle control borders.
        field_border: Color32,
        /// Hovered rows and buttons.
        hover: Color32,
        /// Primary text.
        text: Color32,
        /// Secondary / quiet text.
        dim: Color32,
        /// Brand highlight and primary action button fill.
        accent: Color32,
        /// Soft highlight fill (selected sidebar rows, segmented tabs, text selection).
        accent_soft: Color32,
        /// Accent-coloured text and links.
        accent_ink: Color32,
        /// Ink drawn on top of solid `accent` fills.
        on_accent: Color32,
        /// Success and verification indicator colour.
        good: Color32,
        /// Warning and recovered-sector indicator colour.
        warning: Color32,
        /// Error and unrecovered-sector indicator colour.
        error: Color32,
        /// Active selection outline and raised primary button trim.
        highlight_edge: Color32,
        /// Ink drawn on top of a decorated top chrome bar (e.g. stamped metal title and window buttons).
        chrome_ink: Color32,
        /// Shadow colour under modal windows.
        window_shadow_color: Color32,
        /// Shadow colour under menus and popups.
        popup_shadow_color: Color32,
    }
}

pub const ACCENTS: &[(&str, u32)] =
    &[("Orange", 0xf26a21), ("Amber", 0xdba63c), ("Green", 0x3fae6a), ("Teal", 0x2bb6a8), ("Blue", 0x4a8df0), ("Violet", 0x9a7dfa), ("Rose", 0xe0527f)];

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

thread_local! {
    static CURRENT: Cell<Option<Tokens>> = const { Cell::new(None) };
}

/// The palette of the frame being drawn.
pub fn t() -> Tokens {
    CURRENT.get().unwrap_or_else(library::default_tokens)
}

pub fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * amount).round() as u8;
    Color32::from_rgba_premultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

fn luminance(c: Color32) -> f32 {
    let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

/// Applies an optional accent swatch override on top of a theme's resolved tokens.
pub fn with_accent(mut tokens: Tokens, accent: Option<u32>) -> Tokens {
    if let Some(accent) = accent {
        tokens.accent = rgb(accent);
        tokens.accent_soft = mix(tokens.panel, tokens.accent, if tokens.dark { 0.32 } else { 0.18 });
        tokens.accent_ink = mix(tokens.accent, if tokens.dark { Color32::WHITE } else { Color32::BLACK }, 0.45);
        tokens.on_accent = if luminance(tokens.accent) > 0.29 { rgb(0x101418) } else { Color32::WHITE };
        tokens.highlight_edge = tokens.accent;
    }
    tokens
}

/// Resolves theme `id` with an optional accent override, falling back to the default theme if
/// `id` is missing or broken.
pub fn resolve(id: &str, accent: Option<u32>) -> Tokens {
    let base = library::tokens(id).unwrap_or_else(|_| library::default_tokens());
    with_accent(base, accent)
}

fn family(name: &str) -> FontFamily {
    FontFamily::Name(name.into())
}
pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, family("medium"))
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, family("semibold"))
}
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}
pub fn icon(size: f32) -> FontId {
    FontId::new(size, family("icons"))
}
pub fn icon_fill(size: f32) -> FontId {
    FontId::new(size, family("icons-fill"))
}

pub fn install_fonts(ctx: &egui::Context) {
    const SANS: &[u8] = include_bytes!("../../../../assets/fonts/IBMPlexSans-Variable.ttf");
    const MONO: &[u8] = include_bytes!("../../../../assets/fonts/IBMPlexMono-Regular.ttf");
    const ICONS: &[u8] = include_bytes!("../../../../assets/fonts/Phosphor.ttf");
    const ICONS_FILL: &[u8] = include_bytes!("../../../../assets/fonts/Phosphor-Fill.ttf");
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mono_fallback = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    for (name, weight) in [("regular", 400.0), ("medium", 500.0), ("semibold", 600.0)] {
        let mut data = FontData::from_static(SANS);
        data.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
        fonts.font_data.insert(name.into(), Arc::new(data));
        let mut list = vec![name.to_owned(), "icons".to_owned()];
        list.extend(fallback.iter().cloned());
        let target = if name == "regular" { FontFamily::Proportional } else { family(name) };
        fonts.families.insert(target, list);
    }
    fonts.font_data.insert("plex-mono".into(), Arc::new(FontData::from_static(MONO)));
    fonts.families.insert(FontFamily::Monospace, std::iter::once("plex-mono".to_owned()).chain(mono_fallback).collect());
    fonts.font_data.insert("icons".into(), Arc::new(FontData::from_static(ICONS)));
    fonts.font_data.insert("icons-fill".into(), Arc::new(FontData::from_static(ICONS_FILL)));
    fonts.families.insert(family("icons"), vec!["icons".into()]);
    fonts.families.insert(family("icons-fill"), vec!["icons-fill".into(), "icons".into()]);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, tokens: Tokens, theme_decor: Option<Arc<decor::Decor>>) {
    CURRENT.set(Some(tokens));
    decor::install(ctx, theme_decor);

    ctx.set_theme(if tokens.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|style| {
        let t = tokens;
        let ts = t.text_size;
        style.text_styles = [
            (egui::TextStyle::Heading, semibold(ts.heading)),
            (egui::TextStyle::Body, body(ts.body)),
            (egui::TextStyle::Button, body(ts.button)),
            (egui::TextStyle::Small, body(ts.small)),
            (egui::TextStyle::Monospace, mono(ts.monospace)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = vec2(t.spacing.item[0], t.spacing.item[1]);
        s.button_padding = vec2(t.spacing.button_padding[0], t.spacing.button_padding[1]);
        s.interact_size.y = t.control_height;
        s.icon_width = 16.0;
        s.icon_width_inner = 9.0;
        s.combo_width = 120.0;
        s.menu_margin = Margin::same(t.spacing.menu_margin);
        let radius = CornerRadius::same(t.radius);
        let v = &mut style.visuals;
        v.dark_mode = t.dark;
        v.override_text_color = None;
        v.weak_text_color = Some(t.dim);
        v.panel_fill = t.panel;
        v.window_fill = t.panel;
        v.window_stroke = Stroke::new(if t.bevel { 1.5 } else { 1.0 }, t.border);
        v.window_corner_radius = CornerRadius::same(t.window_radius);
        v.menu_corner_radius = CornerRadius::same(t.menu_radius);
        let shadow = |sh: ShadowShape, color: Color32| Shadow { offset: sh.offset, blur: sh.blur, spread: sh.spread, color };
        v.window_shadow = shadow(t.window_shadow, t.window_shadow_color);
        v.popup_shadow = shadow(t.popup_shadow, t.popup_shadow_color);
        v.extreme_bg_color = t.field;
        v.text_edit_bg_color = Some(t.field);
        v.faint_bg_color = mix(t.panel, t.raised, 0.5);
        v.hyperlink_color = t.accent_ink;
        v.warn_fg_color = t.warning;
        v.error_fg_color = t.error;
        v.selection.bg_fill = if t.dark { t.accent_soft } else { mix(t.accent_soft, t.accent, 0.12) };
        v.selection.stroke = Stroke::new(1.0, t.accent_ink);
        let set = |w: &mut egui::style::WidgetVisuals, fill: Color32, border: Color32, ink: Color32| {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, border);
            w.fg_stroke = Stroke::new(1.2, ink);
            w.corner_radius = radius;
            w.expansion = 0.0;
        };
        set(&mut v.widgets.noninteractive, t.panel, t.border, t.text);
        set(&mut v.widgets.inactive, if t.dark { t.raised } else { t.field }, t.field_border, t.text);
        set(&mut v.widgets.hovered, t.hover, mix(t.field_border, t.accent, 0.5), t.text);
        set(&mut v.widgets.active, t.accent_soft, t.accent, t.accent_ink);
        set(&mut v.widgets.open, t.hover, t.accent, t.text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
        if a > b { a / b } else { b / a }
    }

    #[test]
    fn every_theme_is_readable() {
        for entry in library::builtin_list() {
            let t = library::builtin(&entry.id).unwrap();
            assert!(contrast(t.text, t.panel) >= 7.0, "{} text", entry.id);
            assert!(contrast(t.text, t.side) >= 7.0 && contrast(t.dim, t.side) >= 4.0, "{} sidebar", entry.id);
            assert!(contrast(t.dim, t.panel) >= 4.0, "{} dim {}", entry.id, contrast(t.dim, t.panel));
            assert!(contrast(t.accent_ink, t.accent_soft) >= 4.0, "{} selected", entry.id);
            assert!(contrast(t.on_accent, t.accent) >= 3.0, "{} button {}", entry.id, contrast(t.on_accent, t.accent));
        }
        for (name, accent) in ACCENTS {
            for entry in library::builtin_list() {
                let t = with_accent(library::builtin(&entry.id).unwrap(), Some(*accent));
                assert!(contrast(t.on_accent, t.accent) >= 3.0, "{name} on {}: {}", entry.id, contrast(t.on_accent, t.accent));
            }
        }
    }

    #[test]
    fn keys_are_unique_and_documented() {
        let docs = include_str!("../../../../docs/themes.md");
        let mut seen = std::collections::BTreeSet::new();
        for (key, ..) in COLOR_KEYS {
            assert!(seen.insert(*key), "colour key `{key}` twice");
            assert!(docs.contains(&format!("`{key}`")), "docs/themes.md does not list colour `{key}`");
        }
    }
}
