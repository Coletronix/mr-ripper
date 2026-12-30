//! Theme files: JSON with the format tag `mr-ripper-theme/1`. A theme names the theme it
//! `extends` (`dark` when it names none) and sets only what it changes; the chain is merged from
//! the root down and then resolved into [`Tokens`] and [`Labels`]. `docs/themes.md` describes the
//! format.
//!
//! ```json
//! {"format": "mr-ripper-theme/1", "name": "Night Shift", "extends": "dark",
//!  "colors": {"base": "#101418", "accent": "#ffcc66", "highlight_edge": "@accent"}}
//! ```
//!
//! A colour is `#rgb`, `#rrggbb` or `#rrggbbaa` (alpha not premultiplied), or `@key` for the
//! value of another key of the same theme (`@key[i]` for one colour of a list), either followed
//! by `*f` to fade it (`f` from 0 to 1). References are resolved after merging, so
//! `"highlight_edge": "@accent"` follows a child theme's `accent`.

use super::{COLOR_KEYS, LABEL_KEYS, Labels, ShadowShape, Spacing, TextSizes, Tokens};
use eframe::egui::Color32;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The `format` tag of a theme file.
pub const FORMAT: &str = "mr-ripper-theme/1";
/// WAVEStorm themes can also be imported directly and are translated automatically.
pub const WAVESTORM_FORMAT: &str = "wavestorm-theme/1";
/// Hostile-input caps: file size (pictures included), name length, label length, inheritance depth.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_NAME: usize = 80;
const MAX_LABEL: usize = 180;
const MAX_DEPTH: usize = 16;
/// The theme every chain ends at; it sets every key.
pub const ROOT: &str = "dark";

/// One theme file as written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeFile {
    pub format: String,
    /// Lower-case letters, digits and `-`; made from the name when left out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark: Option<bool>,
    /// `bevel`, `radius`, `panel_radius`, `window_radius`, `menu_radius`, `control_height`,
    /// `window_shadow`, `popup_shadow`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub shape: Map<String, Value>,
    /// [`Spacing`]'s fields.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub spacing: Map<String, Value>,
    /// [`TextSizes`]' fields.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub text: Map<String, Value>,
    /// Colour keys ([`COLOR_KEYS`]) to a colour, or a list of as many colours as the key takes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub colors: BTreeMap<String, Value>,
    /// Optional UI label overrides ([`LABEL_KEYS`]); only applied when the user enables custom
    /// theme labels in Settings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Where pictures go (`decor.rs`): frames, backgrounds, ornaments and disc art.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub decor: Map<String, Value>,
    /// Picture names to `data:` URLs (PNG, JPEG, WebP or SVG).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, String>,
}

/// The shape section, complete.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    bevel: bool,
    radius: u8,
    panel_radius: u8,
    window_radius: u8,
    menu_radius: u8,
    control_height: f32,
    window_shadow: ShadowShape,
    popup_shadow: ShadowShape,
}

impl ThemeFile {
    /// The theme this one builds on: its `extends`, or the root.
    pub fn parent(&self) -> Option<&str> {
        match self.extends.as_deref() {
            Some(p) => Some(p),
            None if self.id == ROOT => None,
            None => Some(ROOT),
        }
    }

    /// Colour keys this file sets that this version of Mr. Ripper does not know (ignored).
    pub fn unknown_colors(&self) -> Vec<&str> {
        self.colors.keys().map(String::as_str).filter(|k| !COLOR_KEYS.iter().any(|(c, ..)| c == k)).collect()
    }

    /// Label keys this file sets that this version of Mr. Ripper does not know (ignored).
    pub fn unknown_labels(&self) -> Vec<&str> {
        self.labels.keys().map(String::as_str).filter(|k| !LABEL_KEYS.iter().any(|(c, ..)| c == k)).collect()
    }
}

/// An id from a name: lower-case letters, digits and single dashes.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    s.trim_end_matches('-').chars().take(MAX_NAME).collect()
}

/// Checks a theme file's text: size, format tag, name, id, colours, labels and picture headers.
/// Whether references and inheritance work out is checked by [`resolve`].
pub fn parse(text: &str) -> Result<ThemeFile, String> {
    if text.len() > MAX_BYTES {
        return Err(format!("The theme file is larger than {} KB.", MAX_BYTES / 1024));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("This is not a theme file: {e}"))?;
    let format = v.get("format").and_then(Value::as_str).unwrap_or("");
    let mut f: ThemeFile = if format == WAVESTORM_FORMAT {
        translate_wavestorm(v)?
    } else if format.starts_with("wavestorm-theme/") {
        return Err(format!("The theme is {format}, made for a newer WAVEStorm (this one reads {WAVESTORM_FORMAT})."));
    } else if format.starts_with("mr-ripper-theme/") {
        if format != FORMAT {
            return Err(format!("The theme is {format}, made for a newer Mr. Ripper (this one reads {FORMAT})."));
        }
        serde_json::from_value(v).map_err(|e| format!("Theme file: {e}"))?
    } else {
        return Err(format!("This is not a theme file (it needs \"format\": \"{FORMAT}\" or \"{WAVESTORM_FORMAT}\")."));
    };
    f.name = f.name.trim().to_string();
    if f.name.is_empty() || f.name.chars().count() > MAX_NAME {
        return Err(format!("A theme needs a name of 1 to {MAX_NAME} characters."));
    }
    if f.id.is_empty() {
        f.id = slug(&f.name);
    }
    if f.id.is_empty() || f.id != slug(&f.id) || f.id == "system" {
        return Err(format!("Theme id \"{}\": use lower-case letters, digits and dashes (not \"system\").", f.id));
    }
    if f.parent() == Some(f.id.as_str()) {
        return Err(format!("Theme \"{}\" extends itself.", f.id));
    }
    for (key, value) in &f.colors {
        let len = COLOR_KEYS.iter().find(|(k, ..)| k == key).map_or(1, |(_, n, _)| *n);
        let check = |v: &Value| match v.as_str() {
            Some(s) => Term::parse(s).map(|_| ()).map_err(|e| format!("colour {key}: {e}")),
            None => Err(format!("colour {key}: expected a colour string such as \"#336699\"")),
        };
        match value {
            Value::Array(items) if items.len() == len && len > 1 => items.iter().try_for_each(check)?,
            Value::Array(items) => {
                return Err(format!("colour {key}: expected {len} colour(s), found a list of {}", items.len()));
            }
            v => check(v)?,
        }
    }
    for (key, value) in &f.labels {
        if value.chars().count() > MAX_LABEL {
            return Err(format!("label {key}: at most {MAX_LABEL} characters"));
        }
        if value.chars().any(|c| c.is_control()) {
            return Err(format!("label {key}: must be a single line of plain text"));
        }
    }
    super::decor::check_images(&f)?;
    Ok(f)
}

/// One colour term: a literal or a reference, faded by a factor.
#[derive(Debug, Clone, PartialEq)]
enum Term {
    Literal(Color32, f32),
    Ref(String, Option<usize>, f32),
}

impl Term {
    fn parse(s: &str) -> Result<Term, String> {
        let s = s.trim();
        let (base, fade) = match s.split_once('*') {
            Some((b, f)) => {
                let f: f32 = f.trim().parse().map_err(|_| format!("\"{s}\": the fade after * must be a number"))?;
                if !(0.0..=1.0).contains(&f) {
                    return Err(format!("\"{s}\": the fade after * must be between 0 and 1"));
                }
                (b.trim(), f)
            }
            None => (s, 1.0),
        };
        if let Some(r) = base.strip_prefix('@') {
            let (key, index) = match r.split_once('[') {
                Some((k, i)) => {
                    let i = i.strip_suffix(']').and_then(|i| i.trim().parse::<usize>().ok());
                    (k, Some(i.ok_or_else(|| format!("\"{s}\": write an index as @key[0]"))?))
                }
                None => (r, None),
            };
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("\"{s}\" is not a key reference"));
            }
            return Ok(Term::Ref(key.to_string(), index, fade));
        }
        parse_color(base)
            .map(|c| Term::Literal(c, fade))
            .ok_or_else(|| format!("\"{s}\" is not a colour (use #rrggbb, #rrggbbaa or @key)"))
    }
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` (alpha not premultiplied).
pub fn parse_color(s: &str) -> Option<Color32> {
    let h = s.strip_prefix('#')?;
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        3 => {
            let n = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some(Color32::from_rgb(n(0)?, n(1)?, n(2)?))
        }
        6 => Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// Translates a `wavestorm-theme/1` JSON document into a native `mr-ripper-theme/1` [`ThemeFile`].
fn translate_wavestorm(v: Value) -> Result<ThemeFile, String> {
    let obj = v.as_object().ok_or("WAVEStorm theme must be a JSON object")?;
    let str_field = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let name = str_field("name");
    let id = str_field("id");
    let description = str_field("description");
    let author = str_field("author");
    let raw_extends = obj.get("extends").and_then(Value::as_str);
    let builtin_ws = matches!(raw_extends, None | Some("classic" | "modern" | "modern-dark" | "glass"));
    let default_dark = matches!(raw_extends, Some("modern-dark" | "glass"));
    let dark = obj.get("dark").and_then(Value::as_bool).unwrap_or(default_dark);
    let extends = if builtin_ws {
        Some(if dark { "dark" } else { "light" }.to_owned())
    } else {
        raw_extends.map(str::to_owned)
    };

    // Shape, spacing, text
    let mut shape = Map::new();
    if let Some(ws_shape) = obj.get("shape").and_then(Value::as_object) {
        for key in ["bevel", "radius", "window_radius", "menu_radius", "window_shadow", "popup_shadow"] {
            if let Some(val) = ws_shape.get(key) {
                shape.insert(key.to_owned(), val.clone());
            }
        }
        if let Some(r) = ws_shape.get("radius").and_then(Value::as_u64) {
            shape.insert("panel_radius".to_owned(), Value::from(r.min(14)));
        }
    }
    if matches!(raw_extends, None | Some("classic")) && !shape.contains_key("bevel") {
        shape.insert("bevel".to_owned(), Value::Bool(true));
    }
    let mut spacing = Map::new();
    if let Some(ws_sp) = obj.get("spacing").and_then(Value::as_object) {
        for key in ["item", "button_padding", "menu_margin"] {
            if let Some(val) = ws_sp.get(key) {
                spacing.insert(key.to_owned(), val.clone());
            }
        }
        if let Some(h) = ws_sp.get("interact_height").and_then(Value::as_f64) {
            shape.insert("control_height".to_owned(), Value::from(h.clamp(24.0, 44.0)));
        }
    }
    let mut text = Map::new();
    if let Some(ws_txt) = obj.get("text").and_then(Value::as_object) {
        for key in ["body", "button", "small", "monospace", "heading"] {
            if let Some(val) = ws_txt.get(key) {
                text.insert(key.to_owned(), val.clone());
            }
        }
    }

    // Resolve WAVEStorm colour values (including local @ref and *fade) and map to Mr. Ripper keys.
    let ws_raw: BTreeMap<String, Value> = obj
        .get("colors")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let resolve_ws = |key: &str| -> Option<Color32> {
        let mut cur = key.to_owned();
        let mut fade = 1.0f32;
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(cur.clone()) {
                return None;
            }
            let s = match ws_raw.get(&cur)? {
                Value::String(s) => s.as_str(),
                Value::Array(items) => items.first()?.as_str()?,
                _ => return None,
            };
            match Term::parse(s).ok()? {
                Term::Literal(c, k) => {
                    let f = fade * k;
                    return Some(if (f - 1.0).abs() < 1e-4 { c } else { c.gamma_multiply(f) });
                }
                Term::Ref(next, _, k) => {
                    fade *= k;
                    cur = next;
                }
            }
        }
    };
    let over = |fg: Color32, bg: Color32| -> Color32 {
        let [fr, fg_c, fb, fa] = fg.to_srgba_unmultiplied();
        if fa == 255 {
            return fg;
        }
        let a = f32::from(fa) / 255.0;
        let [br, bg_c, bb, _] = bg.to_srgba_unmultiplied();
        let ch = |f: u8, b: u8| (f32::from(f) * a + f32::from(b) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgb(ch(fr, br), ch(fg_c, bg_c), ch(fb, bb))
    };
    let opaque = |k: &str| resolve_ws(k).filter(|c| c.to_srgba_unmultiplied()[3] >= 200);
    let mut colors = BTreeMap::new();
    let mut put = |k: &str, c: Color32| {
        colors.insert(k.to_owned(), Value::String(color_hex(c)));
    };
    let fallback_bg = if dark { Color32::from_rgb(0x1a, 0x1a, 0x1d) } else { Color32::from_rgb(0xf6, 0xf6, 0xf8) };
    let face = opaque("face").or_else(|| resolve_ws("face").map(|c| over(c, fallback_bg)));
    let base = opaque("canvas").or(face);
    let panel = opaque("chart_bg").or(face).or_else(|| opaque("light"));
    let raised = opaque("light").or(face);
    if let Some(c) = face { put("side", c); }
    if let Some(c) = base { put("base", c); }
    if let Some(c) = panel { put("panel", c); }
    if let Some(c) = raised { put("raised", c); }
    if let Some(c) = opaque("field") { put("field", c); }
    let panel_bg = panel.unwrap_or(fallback_bg);
    if let Some(c) = opaque("widget_hover_fill").or(raised) {
        put("hover", c);
    }
    if let Some(c) = opaque("window_line")
        .or_else(|| opaque("legend_line"))
        .or_else(|| opaque("shadow"))
        .or_else(|| opaque("grid"))
        .or_else(|| resolve_ws("shadow").map(|c| over(c, panel_bg)))
    {
        put("border", c);
    }
    if let Some(c) = opaque("grid")
        .or_else(|| opaque("legend_line"))
        .or_else(|| opaque("shadow"))
        .or_else(|| opaque("window_line"))
    {
        put("field_border", c);
    }
    if let Some(c) = opaque("text") { put("text", c); }
    if let Some(c) = opaque("text_dim") { put("dim", c); }
    let accent = opaque("select").or_else(|| opaque("arrow"));
    if let Some(ac) = accent {
        put("accent", ac);
        put("accent_soft", super::mix(panel_bg, ac, if dark { 0.30 } else { 0.20 }));
        let on_accent = opaque("select_text").unwrap_or_else(|| {
            let [r, g, b, _] = ac.to_srgba_unmultiplied();
            let lum = 0.2126 * (f32::from(r) / 255.0).powf(2.2)
                + 0.7152 * (f32::from(g) / 255.0).powf(2.2)
                + 0.0722 * (f32::from(b) / 255.0).powf(2.2);
            if lum > 0.29 { Color32::from_rgb(0x10, 0x14, 0x18) } else { Color32::WHITE }
        });
        put("on_accent", on_accent);
    }
    if let Some(c) = opaque("hyperlink").or_else(|| opaque("arrow")).or(accent) {
        put("accent_ink", c);
    }
    if let Some(c) = opaque("warning") { put("warning", c); }
    if let Some(c) = opaque("error") { put("error", c); }
    if let Some(c) = opaque("window_line").or(accent) { put("highlight_edge", c); }
    if let Some(c) = resolve_ws("window_shadow_color") { put("window_shadow_color", c); }
    if let Some(c) = resolve_ws("popup_shadow_color") { put("popup_shadow_color", c); }

    // Map WAVEStorm decor hooks to Mr. Ripper decor hooks.
    let mut decor = Map::new();
    if let Some(ws_decor) = obj.get("decor").and_then(Value::as_object) {
        let clamp_frame = |val: &Value, max_outset: f64| -> Option<Value> {
            let mut m = val.as_object()?.clone();
            if let Some(o) = m.get("outset").and_then(Value::as_f64) {
                m.insert("outset".to_owned(), Value::from(o.min(max_outset)));
            }
            Some(Value::Object(m))
        };
        if let Some(w) = ws_decor.get("window").and_then(|v| clamp_frame(v, 0.0)) {
            decor.insert("window".to_owned(), w);
        }
        if let Some(p) = ws_decor.get("panel").and_then(|v| clamp_frame(v, 3.0)) {
            decor.insert("panel".to_owned(), p);
        }
        if let Some(b) = ws_decor.get("button").and_then(|v| clamp_frame(v, 2.0)) {
            decor.insert("button".to_owned(), b);
        }
        if let Some(bg) = ws_decor.get("backdrop").filter(|v| v.is_object()) {
            decor.insert("backdrop".to_owned(), bg.clone());
            if let Some(canvas) = ws_decor.get("canvas").and_then(Value::as_object) {
                let mut side = canvas.clone();
                let op = side.get("opacity").and_then(Value::as_f64).unwrap_or(0.3).min(0.30);
                side.insert("opacity".to_owned(), Value::from(op));
                decor.insert("sidebar".to_owned(), Value::Object(side));
            }
        } else if let Some(canvas) = ws_decor.get("canvas").filter(|v| v.is_object()) {
            decor.insert("backdrop".to_owned(), canvas.clone());
        }
        if let Some(ornaments) = ws_decor.get("ornaments").and_then(Value::as_array) {
            let mut mapped = Vec::new();
            for item in ornaments {
                let Some(mut m) = item.as_object().cloned() else { continue };
                match m.get("on").and_then(Value::as_str) {
                    Some("canvas") => {
                        m.insert("on".to_owned(), Value::String("page".to_owned()));
                    }
                    Some("window" | "panel" | "sidebar" | "page" | "top-bar" | "bottom-bar") => {}
                    _ => continue,
                }
                mapped.push(Value::Object(m));
            }
            if !mapped.is_empty() {
                decor.insert("ornaments".to_owned(), Value::Array(mapped));
            }
        }
        if let Some(nodes) = ws_decor.get("nodes").and_then(Value::as_object) {
            let pick = ["subcat", "pond", "reach", "link", "catch_basin"]
                .into_iter()
                .find_map(|k| nodes.get(k).and_then(Value::as_object))
                .or_else(|| nodes.values().find_map(Value::as_object));
            if let Some(art) = pick {
                let mut disc = art.clone();
                let op = disc.get("opacity").and_then(Value::as_f64).unwrap_or(0.85).min(0.90);
                disc.insert("opacity".to_owned(), Value::from(op));
                decor.insert("disc".to_owned(), Value::Object(disc));
            }
        }
    }

    let images: BTreeMap<String, String> = obj
        .get("images")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
        .unwrap_or_default();

    Ok(ThemeFile {
        format: FORMAT.to_owned(),
        id,
        name,
        extends,
        description,
        author,
        dark: Some(dark),
        shape,
        spacing,
        text,
        colors,
        labels: BTreeMap::new(),
        decor,
        images,
    })
}

/// `#rrggbb`, or `#rrggbbaa` when translucent.
#[allow(dead_code)]
pub fn color_hex(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
}

/// The chain from `id` up to the root, nearest first.
pub fn chain<'a>(id: &str, lookup: &dyn Fn(&str) -> Option<&'a ThemeFile>) -> Result<Vec<&'a ThemeFile>, String> {
    let mut out: Vec<&ThemeFile> = Vec::new();
    let mut next = Some(id.to_string());
    while let Some(id) = next {
        if out.iter().any(|f| f.id == id) {
            return Err(format!("Theme \"{id}\" extends itself through its parents."));
        }
        if out.len() >= MAX_DEPTH {
            return Err(format!("Theme \"{}\" extends more than {MAX_DEPTH} themes.", out[0].id));
        }
        let f = lookup(&id).ok_or_else(|| match out.last() {
            Some(child) => format!("Theme \"{}\" extends \"{id}\", which is not installed.", child.id),
            None => format!("There is no theme \"{id}\"."),
        })?;
        next = f.parent().map(str::to_string);
        out.push(f);
    }
    Ok(out)
}

/// `child` over `parent`, objects merged key by key.
fn deep_merge(parent: &mut Map<String, Value>, child: &Map<String, Value>) {
    for (k, v) in child {
        match (parent.get_mut(k), v) {
            (Some(Value::Object(p)), Value::Object(c)) => deep_merge(p, c),
            _ => {
                parent.insert(k.clone(), v.clone());
            }
        }
    }
}

/// The chain (nearest first) merged into one file: the nearest theme's identity, every value the
/// nearest theme that sets it gives.
pub fn merge(chain: &[&ThemeFile]) -> ThemeFile {
    let mut merged = chain[0].clone();
    merged.colors.clear();
    merged.labels.clear();
    merged.shape.clear();
    merged.spacing.clear();
    merged.text.clear();
    merged.decor.clear();
    merged.images.clear();
    for f in chain.iter().rev() {
        deep_merge(&mut merged.decor, &f.decor);
        merged.images.extend(f.images.iter().map(|(k, v)| (k.clone(), v.clone())));
        merged.dark = f.dark.or(merged.dark);
        deep_merge(&mut merged.shape, &f.shape);
        deep_merge(&mut merged.spacing, &f.spacing);
        deep_merge(&mut merged.text, &f.text);
        for (k, v) in &f.colors {
            merged.colors.insert(k.clone(), v.clone());
        }
        for (k, v) in &f.labels {
            merged.labels.insert(k.clone(), v.clone());
        }
    }
    merged
}

/// Tokens of a merged (complete) theme.
pub fn tokens(f: &ThemeFile) -> Result<Tokens, String> {
    let section = |name: &str, m: &Map<String, Value>| -> Result<Value, String> {
        if m.is_empty() { Err(format!("the theme sets no {name}")) } else { Ok(Value::Object(m.clone())) }
    };
    let shape: Shape = serde_json::from_value(section("shape", &f.shape)?).map_err(|e| format!("shape: {e}"))?;
    if !(20.0..=56.0).contains(&shape.control_height) {
        return Err("shape: control_height must be between 20 and 56".into());
    }
    let spacing: Spacing = serde_json::from_value(section("spacing", &f.spacing)?).map_err(|e| format!("spacing: {e}"))?;
    let text_size: TextSizes = serde_json::from_value(section("text", &f.text)?).map_err(|e| format!("text: {e}"))?;
    for (name, v) in [("body", text_size.body), ("button", text_size.button), ("small", text_size.small), ("monospace", text_size.monospace), ("heading", text_size.heading)] {
        if !(8.0..=32.0).contains(&v) {
            return Err(format!("text.{name}: font size must be between 8 and 32"));
        }
    }
    let mut t = Tokens {
        dark: f.dark.ok_or("the theme does not say whether it is dark")?,
        bevel: shape.bevel,
        radius: shape.radius,
        panel_radius: shape.panel_radius,
        window_radius: shape.window_radius,
        menu_radius: shape.menu_radius,
        control_height: shape.control_height,
        window_shadow: shape.window_shadow,
        popup_shadow: shape.popup_shadow,
        spacing,
        text_size,
        ..Tokens::default()
    };
    let mut done: BTreeMap<&str, Vec<Color32>> = BTreeMap::new();
    for (key, ..) in COLOR_KEYS {
        let colors = resolve_key(f, key, &mut done, &mut BTreeSet::new())?;
        if let Some(slots) = t.colors_mut(key) {
            slots.copy_from_slice(&colors);
        }
    }
    Ok(t)
}

/// Optional UI labels of a merged theme, with standard defaults for anything left out.
pub fn labels(f: &ThemeFile) -> Labels {
    let mut out = Labels::standard();
    for (key, value) in &f.labels {
        let _ = out.set(key, value.clone());
    }
    out
}

/// The colours of `key`, resolving references (`visiting` catches loops).
fn resolve_key<'a>(
    f: &'a ThemeFile,
    key: &str,
    done: &mut BTreeMap<&'a str, Vec<Color32>>,
    visiting: &mut BTreeSet<String>,
) -> Result<Vec<Color32>, String> {
    if let Some(c) = done.get(key) {
        return Ok(c.clone());
    }
    let (stored_key, value) = f.colors.get_key_value(key).ok_or_else(|| format!("no colour for {key}"))?;
    let len = COLOR_KEYS
        .iter()
        .find(|(k, ..)| *k == key)
        .map(|(_, n, _)| *n)
        .ok_or_else(|| format!("{key} is not a colour key"))?;
    if !visiting.insert(key.to_string()) {
        return Err(format!("colour {key} refers to itself"));
    }
    let colors = resolve_value(f, key, value, len, done, visiting)?;
    visiting.remove(key);
    done.insert(stored_key.as_str(), colors.clone());
    Ok(colors)
}

fn resolve_value<'a>(
    f: &'a ThemeFile,
    key: &str,
    value: &Value,
    len: usize,
    done: &mut BTreeMap<&'a str, Vec<Color32>>,
    visiting: &mut BTreeSet<String>,
) -> Result<Vec<Color32>, String> {
    let mut one = |s: &str, whole: bool| -> Result<Vec<Color32>, String> {
        let fade = |c: Color32, k: f32| if k == 1.0 { c } else { c.gamma_multiply(k) };
        match Term::parse(s).map_err(|e| format!("colour {key}: {e}"))? {
            Term::Literal(c, k) => Ok(vec![fade(c, k)]),
            Term::Ref(r, index, k) => {
                if !COLOR_KEYS.iter().any(|(c, ..)| *c == r) {
                    return Err(format!("colour {key} refers to {r}, which is not a colour key"));
                }
                let target = resolve_key(f, &r, done, visiting)?;
                let picked = match index {
                    Some(i) => vec![*target.get(i).ok_or_else(|| format!("colour {key}: {r} has no colour [{i}]"))?],
                    None if target.len() == 1 || whole => target,
                    None => return Err(format!("colour {key}: {r} is a list; pick one colour with @{r}[0]")),
                };
                Ok(picked.into_iter().map(|c| fade(c, k)).collect())
            }
        }
    };
    let colors = match value {
        Value::Array(items) => {
            let mut v = Vec::new();
            for item in items {
                v.extend(one(item.as_str().ok_or_else(|| format!("colour {key}: expected colour strings"))?, false)?);
            }
            v
        }
        Value::String(s) => one(s, len > 1)?,
        _ => return Err(format!("colour {key}: expected a colour string")),
    };
    if colors.len() != len {
        return Err(format!("colour {key}: expected {len} colour(s), found {}", colors.len()));
    }
    Ok(colors)
}

/// The tokens of theme `id`, its parents found by `lookup`.
pub fn resolve<'a>(id: &str, lookup: &dyn Fn(&str) -> Option<&'a ThemeFile>) -> Result<Tokens, String> {
    let chain = chain(id, lookup)?;
    tokens(&merge(&chain)).map_err(|e| format!("Theme \"{}\": {e}", chain[0].name))
}

/// The merged labels of theme `id`, its parents found by `lookup`.
pub fn resolve_labels<'a>(id: &str, lookup: &dyn Fn(&str) -> Option<&'a ThemeFile>) -> Result<Labels, String> {
    let chain = chain(id, lookup)?;
    Ok(labels(&merge(&chain)))
}

/// A theme file as text: the fixed fields first, colours in [`COLOR_KEYS`] order, labels in
/// [`LABEL_KEYS`] order, then pictures, one per line.
pub fn to_text(f: &ThemeFile) -> String {
    let mut head = f.clone();
    head.colors.clear();
    head.labels.clear();
    head.images.clear();
    let mut text = serde_json::to_string_pretty(&head).unwrap_or_default();
    let line = |k: &str, v: String| format!("    {}: {v}", Value::from(k));
    let known_colors = COLOR_KEYS.iter().map(|(k, ..)| *k).filter(|k| f.colors.contains_key(*k));
    let colors: Vec<String> = known_colors
        .chain(f.unknown_colors())
        .map(|k| line(k, serde_json::to_string(&f.colors[k]).unwrap_or_default()))
        .collect();
    let known_labels = LABEL_KEYS.iter().map(|(k, ..)| *k).filter(|k| f.labels.contains_key(*k));
    let labels_lines: Vec<String> = known_labels
        .chain(f.unknown_labels())
        .map(|k| line(k, Value::from(f.labels[k].as_str()).to_string()))
        .collect();
    let images: Vec<String> = f.images.iter().map(|(k, v)| line(k, Value::from(v.as_str()).to_string())).collect();
    for (name, lines) in [("colors", colors), ("labels", labels_lines), ("images", images)] {
        if lines.is_empty() {
            continue;
        }
        text.truncate(text.trim_end().trim_end_matches('}').trim_end().len());
        text.push_str(&format!(",\n  \"{name}\": {{\n"));
        text.push_str(&lines.join(",\n"));
        text.push_str("\n  }\n}");
    }
    text + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(files: &'a [ThemeFile]) -> impl Fn(&str) -> Option<&'a ThemeFile> + 'a {
        move |id| files.iter().find(|f| f.id == id)
    }

    fn with_root(extra: &[&str]) -> Vec<ThemeFile> {
        let mut v = vec![parse(include_str!("../../themes/dark.json")).unwrap()];
        v.extend(extra.iter().map(|t| parse(t).unwrap()));
        v
    }

    #[test]
    fn colours_parse() {
        assert_eq!(parse_color("#ff8000"), Some(Color32::from_rgb(255, 128, 0)));
        assert_eq!(parse_color("#f80"), Some(Color32::from_rgb(255, 136, 0)));
        assert_eq!(parse_color("#ffffff1f"), Some(Color32::from_white_alpha(31)));
        for bad in ["ff8000", "#ff80", "#gg0000", "#ff800012ab", ""] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
        assert_eq!(color_hex(Color32::from_rgb(1, 2, 255)), "#0102ff");
    }

    #[test]
    fn a_small_theme_inherits_the_rest() {
        let files = with_root(&[
            r##"{"format":"mr-ripper-theme/1","name":"Night Shift","colors":{"base":"#101418","accent":"#ffcc66","dim":"@text*0.5"}}"##,
        ]);
        let t = resolve("night-shift", &lookup(&files)).unwrap();
        let root = resolve("dark", &lookup(&files)).unwrap();
        assert_eq!(t.base, Color32::from_rgb(0x10, 0x14, 0x18));
        assert_eq!(t.accent, Color32::from_rgb(0xff, 0xcc, 0x66));
        assert_eq!(t.dim, root.text.gamma_multiply(0.5));
        // References follow the child: dark.json sets `"highlight_edge": "@accent"`.
        assert_eq!(t.highlight_edge, t.accent);
        assert_eq!(t.text, root.text);
    }

    #[test]
    fn mistakes_are_reported() {
        let cases = [
            (r#"{"format":"mr-ripper-theme/2","name":"x"}"#, "newer"),
            (r#"{"format":"other","name":"x"}"#, "not a theme"),
            (r#"{"format":"mr-ripper-theme/1","name":" "}"#, "name"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","id":"Bad Id"}"#, "id"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","id":"system"}"#, "system"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","colors":{"base":"red"}}"#, "not a colour"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","colors":{"base":"@text*2"}}"#, "between 0 and 1"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","colour":{}}"#, "unknown field"),
            (r#"{"format":"mr-ripper-theme/1","name":"x","labels":{"rips":"line1\nline2"}}"#, "single line"),
        ];
        for (text, want) in cases {
            let e = parse(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
        let files = with_root(&[
            r#"{"format":"mr-ripper-theme/1","name":"loop","colors":{"base":"@side","side":"@base"}}"#,
            r#"{"format":"mr-ripper-theme/1","name":"unknown ref","colors":{"base":"@nothing"}}"#,
            r#"{"format":"mr-ripper-theme/1","name":"orphan","extends":"missing"}"#,
            r#"{"format":"mr-ripper-theme/1","name":"a","extends":"b"}"#,
            r#"{"format":"mr-ripper-theme/1","name":"b","extends":"a"}"#,
            r#"{"format":"mr-ripper-theme/1","name":"bad shape","shape":{"radius":"yes"}}"#,
        ]);
        for (id, want) in [
            ("loop", "refers to itself"),
            ("unknown-ref", "not a colour key"),
            ("orphan", "not installed"),
            ("a", "extends itself"),
            ("bad-shape", "shape"),
        ] {
            let e = resolve(id, &lookup(&files)).unwrap_err();
            assert!(e.contains(want), "{id}: {e}");
        }
    }

    #[test]
    fn unknown_colours_and_labels_are_ignored() {
        let files = with_root(&[
            r##"{"format":"mr-ripper-theme/1","name":"future","colors":{"hologram":"#123456"},"labels":{"future_button":"Warp"}}"##,
        ]);
        assert_eq!(files[1].unknown_colors(), ["hologram"]);
        assert_eq!(files[1].unknown_labels(), ["future_button"]);
        assert!(resolve("future", &lookup(&files)).is_ok());
        assert_eq!(resolve_labels("future", &lookup(&files)).unwrap(), Labels::standard());
    }

    #[test]
    fn wavestorm_themes_translate_cleanly() {
        let ws = r##"{
            "format": "wavestorm-theme/1",
            "name": "Bedazzled Pink",
            "extends": "glass",
            "description": "Hot pink and gold.",
            "dark": false,
            "lighting": { "shade": 0.45, "sheen": 1.4 },
            "shape": { "radius": 12, "window_radius": 22 },
            "colors": {
                "face": "#ff8cc6",
                "light": "#ffc2e0",
                "canvas": "#ffd6ea",
                "chart_bg": "#fff0f7",
                "field": "#ffe4f1",
                "text": "#4a0630",
                "text_dim": "#7d1450",
                "select": "#e6007e",
                "select_text": "#ffffff",
                "hyperlink": "#c2006b",
                "window_line": "#f2c94c",
                "subcat": ["#ff1f8f29", "#ff1f8f"]
            },
            "decor": {
                "window": { "image": "pictures/rhinestones.svg", "slice": 16, "width": 15, "outset": 7 },
                "backdrop": { "image": "pictures/quilt.svg", "scale": 1.5 },
                "ornaments": [{ "image": "pictures/flower.svg", "on": "canvas", "at": "bottom-right", "size": 100 }],
                "nodes": { "subcat": { "image": "pictures/gem-pink.svg" } },
                "icons": { "help": "pictures/icons/help.svg" }
            }
        }"##;
        let f = parse(ws).unwrap();
        assert_eq!(f.format, FORMAT);
        assert_eq!(f.id, "bedazzled-pink");
        assert_eq!(f.extends.as_deref(), Some("light"));
        assert_eq!(f.dark, Some(false));
        assert_eq!(f.colors["side"], "#ff8cc6");
        assert_eq!(f.colors["base"], "#ffd6ea");
        assert_eq!(f.colors["panel"], "#fff0f7");
        assert_eq!(f.colors["accent"], "#e6007e");
        assert_eq!(f.colors["border"], "#f2c94c");
        // Outset on outer OS window is clamped <= 0 so frames remain visible inside the viewport.
        assert_eq!(f.decor["window"]["outset"], 0.0);
        // Canvas ornament maps to page ornament, node art maps to disc, icons dropped cleanly.
        assert_eq!(f.decor["ornaments"][0]["on"], "page");
        assert_eq!(f.decor["disc"]["image"], "pictures/gem-pink.svg");
        assert!(f.decor.get("icons").is_none());

        // Newer WAVEStorm format is rejected with a clear message.
        let e = parse(r#"{"format":"wavestorm-theme/2","name":"x"}"#).unwrap_err();
        assert!(e.contains("newer WAVEStorm"), "{e}");
    }

    #[test]
    fn text_round_trips() {
        let files = with_root(&[include_str!("../../themes/mr-dvd/mr-dvd.json")]);
        for f in &files {
            let again = parse(&to_text(f)).unwrap();
            assert_eq!(again, *f);
        }
    }
}
