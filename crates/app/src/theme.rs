//! Colours, sizes and fonts. Everything drawn asks for a token here, so a theme is one table.
use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, vec2};
use std::cell::Cell;
use std::sync::Arc;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    /// The sidebar.
    pub side: Color32,
    /// The page behind everything.
    pub base: Color32,
    /// Cards on the page.
    pub panel: Color32,
    /// The bar along the bottom, and buttons.
    pub raised: Color32,
    pub border: Color32,
    pub field: Color32,
    pub field_border: Color32,
    pub hover: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_ink: Color32,
    pub on_accent: Color32,
    pub good: Color32,
    pub warning: Color32,
    pub error: Color32,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub tokens: Tokens,
}

const DARK: Tokens = Tokens {
    dark: true,
    side: rgb(0x131315),
    base: rgb(0x1a1a1d),
    panel: rgb(0x222226),
    raised: rgb(0x2a2a2f),
    border: rgb(0x35353b),
    field: rgb(0x151517),
    field_border: rgb(0x43434b),
    hover: rgb(0x303036),
    text: rgb(0xededf0),
    dim: rgb(0xa0a0aa),
    accent: rgb(0xf26a21),
    accent_soft: rgb(0x4a2816),
    accent_ink: rgb(0xffb48a),
    on_accent: rgb(0x1c0d04),
    good: rgb(0x4fc37f),
    warning: rgb(0xf0b04a),
    error: rgb(0xf4696b),
};

const LIGHT: Tokens = Tokens {
    dark: false,
    side: rgb(0xececef),
    base: rgb(0xf6f6f8),
    panel: Color32::WHITE,
    raised: rgb(0xf0f0f3),
    border: rgb(0xdcdce2),
    field: Color32::WHITE,
    field_border: rgb(0xc6c6cf),
    hover: rgb(0xe4e4e9),
    text: rgb(0x1d1d21),
    dim: rgb(0x65656f),
    accent: rgb(0xd9520b),
    accent_soft: rgb(0xfde3d5),
    accent_ink: rgb(0x9a3703),
    on_accent: Color32::WHITE,
    good: rgb(0x16844a),
    warning: rgb(0xa86400),
    error: rgb(0xcf2f35),
};

pub const THEMES: &[Theme] = &[
    Theme { id: "dark", name: "Dark", tokens: DARK },
    Theme { id: "light", name: "Light", tokens: LIGHT },
    Theme {
        id: "midnight",
        name: "Midnight",
        tokens: Tokens {
            side: rgb(0x000000), base: rgb(0x050507), panel: rgb(0x0f0f14), raised: rgb(0x17171e), border: rgb(0x26262f),
            field: rgb(0x000000), field_border: rgb(0x363642), hover: rgb(0x1d1d26), accent: rgb(0x9a7dfa), accent_soft: rgb(0x2b2152),
            accent_ink: rgb(0xcbbcff), on_accent: rgb(0x0e0724), ..DARK
        },
    },
    Theme {
        id: "vinyl",
        name: "Vinyl",
        tokens: Tokens {
            side: rgb(0x17120f), base: rgb(0x1f1916), panel: rgb(0x2a221d), raised: rgb(0x332a24), border: rgb(0x44392f),
            field: rgb(0x181310), field_border: rgb(0x57493d), hover: rgb(0x3b302a), text: rgb(0xf2e8dc), dim: rgb(0xb3a493),
            accent: rgb(0xdba63c), accent_soft: rgb(0x4d3a14), accent_ink: rgb(0xf5d48f), on_accent: rgb(0x1f1604), good: rgb(0x9dc264), ..DARK
        },
    },
    Theme {
        id: "fjord",
        name: "Fjord",
        tokens: Tokens {
            side: rgb(0x0e1c23), base: rgb(0x13252d), panel: rgb(0x1a303a), raised: rgb(0x213b46), border: rgb(0x2f4e5b),
            field: rgb(0x0f1f27), field_border: rgb(0x42626f), hover: rgb(0x274450), text: rgb(0xe2eff2), dim: rgb(0x97b2bb),
            accent: rgb(0x35c2b3), accent_soft: rgb(0x17504a), accent_ink: rgb(0x9cebe1), on_accent: rgb(0x04211e), ..DARK
        },
    },
    Theme {
        id: "blossom",
        name: "Blossom",
        tokens: Tokens {
            side: rgb(0xf3e3e9), base: rgb(0xfbf3f6), raised: rgb(0xf8ebf0), border: rgb(0xe8d4dc), field_border: rgb(0xd5bfc9),
            hover: rgb(0xf0dbe3), text: rgb(0x38262f), dim: rgb(0x785f6b), accent: rgb(0xc23b78), accent_soft: rgb(0xf9dbe7),
            accent_ink: rgb(0x8a2453), ..LIGHT
        },
    },
];

pub const ACCENTS: &[(&str, u32)] =
    &[("Orange", 0xf26a21), ("Amber", 0xdba63c), ("Green", 0x3fae6a), ("Teal", 0x2bb6a8), ("Blue", 0x4a8df0), ("Violet", 0x9a7dfa), ("Rose", 0xe0527f)];

thread_local! { static CURRENT: Cell<Tokens> = const { Cell::new(DARK) }; }

/// The palette of the frame being drawn.
pub fn t() -> Tokens {
    CURRENT.get()
}

pub fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * amount).round() as u8;
    Color32::from_rgba_premultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

fn luminance(c: Color32) -> f32 {
    let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

pub fn resolve(id: &str, accent: Option<u32>) -> Tokens {
    let mut tokens = THEMES.iter().find(|theme| theme.id == id).unwrap_or(&THEMES[0]).tokens;
    if let Some(accent) = accent {
        tokens.accent = rgb(accent);
        tokens.accent_soft = mix(tokens.panel, tokens.accent, if tokens.dark { 0.32 } else { 0.18 });
        tokens.accent_ink = mix(tokens.accent, if tokens.dark { Color32::WHITE } else { Color32::BLACK }, 0.45);
        tokens.on_accent = if luminance(tokens.accent) > 0.29 { rgb(0x101418) } else { Color32::WHITE };
    }
    tokens
}

pub const RADIUS: u8 = 6;
pub const PANEL_RADIUS: u8 = 10;
pub const CONTROL: f32 = 30.0;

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
    const SANS: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
    const MONO: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");
    const ICONS: &[u8] = include_bytes!("../../../assets/fonts/Phosphor.ttf");
    const ICONS_FILL: &[u8] = include_bytes!("../../../assets/fonts/Phosphor-Fill.ttf");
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

pub fn apply(ctx: &egui::Context, tokens: Tokens) {
    CURRENT.set(tokens);
    ctx.set_theme(if tokens.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|style| {
        let t = tokens;
        style.text_styles = [
            (egui::TextStyle::Heading, semibold(17.0)),
            (egui::TextStyle::Body, body(13.0)),
            (egui::TextStyle::Button, body(13.0)),
            (egui::TextStyle::Small, body(11.5)),
            (egui::TextStyle::Monospace, mono(12.0)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = vec2(8.0, 6.0);
        s.button_padding = vec2(12.0, 6.0);
        s.interact_size.y = CONTROL;
        s.icon_width = 16.0;
        s.icon_width_inner = 9.0;
        s.combo_width = 120.0;
        s.menu_margin = Margin::same(6);
        let radius = CornerRadius::same(RADIUS);
        let v = &mut style.visuals;
        v.dark_mode = t.dark;
        v.override_text_color = None;
        v.weak_text_color = Some(t.dim);
        v.panel_fill = t.panel;
        v.window_fill = t.panel;
        v.window_stroke = Stroke::new(1.0, t.border);
        v.window_corner_radius = CornerRadius::same(PANEL_RADIUS + 2);
        v.menu_corner_radius = CornerRadius::same(PANEL_RADIUS);
        let shade = if t.dark { 110 } else { 40 };
        v.window_shadow = Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(shade) };
        v.popup_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(shade) };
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
        for theme in THEMES {
            let t = theme.tokens;
            assert!(contrast(t.text, t.panel) >= 7.0, "{} text", theme.id);
            assert!(contrast(t.text, t.side) >= 7.0 && contrast(t.dim, t.side) >= 4.0, "{} sidebar", theme.id);
            assert!(contrast(t.dim, t.panel) >= 4.0, "{} dim {}", theme.id, contrast(t.dim, t.panel));
            assert!(contrast(t.accent_ink, t.accent_soft) >= 4.0, "{} selected", theme.id);
            assert!(contrast(t.on_accent, t.accent) >= 3.0, "{} button {}", theme.id, contrast(t.on_accent, t.accent));
        }
        for (name, accent) in ACCENTS {
            for theme in THEMES {
                let t = resolve(theme.id, Some(*accent));
                assert!(contrast(t.on_accent, t.accent) >= 3.0, "{name} on {}: {}", theme.id, contrast(t.on_accent, t.accent));
            }
        }
    }
}
