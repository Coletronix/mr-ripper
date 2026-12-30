//! Theme pictures: a theme's `images` (PNG, JPEG, WebP or SVG pictures, embedded in the file as
//! `data:` URLs) and its `decor`, which says where they go: nine-slice frames around windows,
//! cards/panels and buttons, background patterns behind the page or sidebar, ornaments pinned to
//! corners, and circular artwork inside the disc visual. `docs/themes.md` describes the format.
//!
//! Pictures are hostile input: each is capped in bytes and pixels before it is decoded, SVG
//! files are read without fonts and never load anything they link to (files, URLs or embedded
//! pictures), and an SVG is rendered at most [`MAX_RASTER`] pixels on a side, by a thread of its
//! own, so that one that takes long never holds up the window. A theme with no
//! `decor` draws exactly as before: every hook returns at once.

use super::base64;
use super::file::ThemeFile;
use eframe::egui::{self, Color32, ColorImage, Context, Mesh, Painter, Pos2, Rect, TextureId, TextureOptions, Vec2, pos2, vec2};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f32::consts::TAU;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Most pictures in one theme, and the largest picture file.
pub const MAX_IMAGES: usize = 64;
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;
/// Largest picture side and pixel count (raster pictures, checked before decoding).
const MAX_SIDE: u32 = 2048;
const MAX_PIXELS: u64 = 4 * 1024 * 1024;
/// Largest side, in pixels, an SVG picture is rendered at.
pub const MAX_RASTER: f32 = 1024.0;
/// Most filter steps in one SVG picture, and the largest radius, in pixels, of thickening ones.
const MAX_FILTERS: usize = 64;
const MAX_MORPHOLOGY: f32 = 32.0;
/// Most ornaments, and the largest ornament side (points).
const MAX_ORNAMENTS: usize = 32;
const MAX_ORNAMENT: f32 = 160.0;
/// Strongest picture behind the page or sidebar so text stays readable.
pub const BACKDROP_OPACITY: f32 = 0.50;
pub const SIDEBAR_OPACITY: f32 = 0.50;

/// Picture file extensions and their media types.
const FORMATS: [(&str, &str); 5] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
];

/// Whether `file` (a name in a zip) is a picture a theme can use.
pub fn is_picture(file: &str) -> bool {
    let lower = file.to_lowercase();
    FORMATS.iter().any(|(ext, _)| lower.ends_with(&format!(".{ext}")))
}

/// A picture file as the `data:` URL a theme's `images` keeps.
pub fn data_url(file: &str, bytes: &[u8]) -> Result<String, String> {
    let lower = file.to_lowercase();
    let mime = FORMATS
        .iter()
        .find(|(ext, _)| lower.ends_with(&format!(".{ext}")))
        .map(|(_, m)| *m)
        .ok_or_else(|| format!("{file} is not a PNG, JPEG, WebP or SVG picture"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("{file} is larger than {} KB", MAX_IMAGE_BYTES / 1024));
    }
    Ok(format!("data:{mime};base64,{}", base64::encode(bytes)))
}

/// The media type and bytes of an `images` entry, checked for type and size (not decoded).
pub fn read_data_url(name: &str, value: &str) -> Result<(&'static str, Vec<u8>), String> {
    let bad = || format!("image {name}: expected a data:image/...;base64, URL (PNG, JPEG, WebP or SVG)");
    let (mime, b64) = value.strip_prefix("data:").and_then(|r| r.split_once(";base64,")).ok_or_else(bad)?;
    let mime = FORMATS.iter().map(|(_, m)| *m).find(|m| m.eq_ignore_ascii_case(mime.trim())).ok_or_else(bad)?;
    if b64.len() > MAX_IMAGE_BYTES / 3 * 4 + 8 {
        return Err(format!("image {name} is larger than {} KB", MAX_IMAGE_BYTES / 1024));
    }
    let bytes = base64::decode(b64).map_err(|e| format!("image {name}: {e}"))?;
    Ok((mime, bytes))
}

/// The picture names `decor` refers to (its `image` fields).
pub fn references(decor: &Map<String, Value>) -> BTreeSet<String> {
    fn walk(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    match v {
                        Value::String(s) if k == "image" => {
                            out.insert(s.clone());
                        }
                        _ => walk(v, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    walk(&Value::Object(decor.clone()), &mut out);
    out
}

/// A decoded picture.
enum Picture {
    Raster(Arc<ColorImage>),
    Vector(Arc<resvg::usvg::Tree>),
}

impl Picture {
    fn decode(name: &str, value: &str) -> Result<Picture, String> {
        let (mime, bytes) = read_data_url(name, value)?;
        if mime == "image/svg+xml" {
            // Nothing outside the theme is read: no files, URLs or embedded pictures.
            let opt = resvg::usvg::Options {
                image_href_resolver: resvg::usvg::ImageHrefResolver {
                    resolve_data: Box::new(|_, _, _| None),
                    resolve_string: Box::new(|_, _| None),
                },
                resources_dir: None,
                ..Default::default()
            };
            let tree = resvg::usvg::Tree::from_data(&bytes, &opt).map_err(|e| format!("image {name}: {e}"))?;
            let s = tree.size();
            if !(s.width() >= 1.0 && s.height() >= 1.0 && s.width() <= MAX_SIDE as f32 && s.height() <= MAX_SIDE as f32) {
                return Err(format!("image {name}: an SVG picture must be 1 to {MAX_SIDE} units on a side"));
            }
            check_filters(tree.root(), MAX_RASTER / s.width().max(s.height()), &mut 0).map_err(|e| format!("image {name}: {e}"))?;
            return Ok(Picture::Vector(Arc::new(tree)));
        }
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| format!("image {name}: {e}"))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_PIXELS * 8);
        reader.limits(limits);
        let img = reader.decode().map_err(|e| format!("image {name}: {e}"))?.to_rgba8();
        if u64::from(img.width()) * u64::from(img.height()) > MAX_PIXELS {
            return Err(format!("image {name} has more than {MAX_PIXELS} pixels"));
        }
        let size = [img.width() as usize, img.height() as usize];
        Ok(Picture::Raster(Arc::new(ColorImage::from_rgba_unmultiplied(size, img.as_raw()))))
    }

    /// Natural size in points (a pixel or an SVG unit is a point).
    fn size(&self) -> Vec2 {
        match self {
            Picture::Raster(img) => vec2(img.resolution()[0] as f32, img.resolution()[1] as f32),
            Picture::Vector(tree) => vec2(tree.size().width(), tree.size().height()),
        }
    }
}

/// Refuses filters that would keep a processor busy for minutes. `scale` is how much larger than
/// its own units the picture can be drawn.
fn check_filters(group: &resvg::usvg::Group, scale: f32, count: &mut usize) -> Result<(), String> {
    use resvg::usvg::filter::Kind;
    let (sx, sy) = group.abs_transform().get_scale();
    for primitive in group.filters().iter().flat_map(|f| f.primitives()) {
        *count += 1;
        let fine = match primitive.kind() {
            Kind::Morphology(m) => m.radius_x().get() * sx * scale <= MAX_MORPHOLOGY && m.radius_y().get() * sy * scale <= MAX_MORPHOLOGY,
            Kind::ConvolveMatrix(m) => m.matrix().columns() * m.matrix().rows() <= 64,
            Kind::Turbulence(t) => t.num_octaves() <= 8,
            _ => true,
        };
        if !fine || *count > MAX_FILTERS {
            return Err("its filters take too long to draw; use smaller or fewer ones".into());
        }
    }
    for node in group.children() {
        let mut result = Ok(());
        let mut look = |inner: &resvg::usvg::Group| {
            if result.is_ok() {
                result = check_filters(inner, scale, count);
            }
        };
        if let resvg::usvg::Node::Group(inner) = node {
            look(inner);
        }
        // Clip paths, masks and patterns.
        node.subroots(&mut look);
        result?;
    }
    Ok(())
}

/// Edge widths: one number for all four, or `[left, top, right, bottom]`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Edges {
    All(f32),
    Each([f32; 4]),
}

impl Edges {
    fn get(self) -> [f32; 4] {
        match self {
            Edges::All(v) => [v; 4],
            Edges::Each(v) => v,
        }
    }
}

/// A side length, or `[width, height]`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Size {
    Side(f32),
    Both([f32; 2]),
}

fn one() -> f32 {
    1.0
}

/// A picture stretched around a rectangle as a nine-slice frame.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    image: String,
    /// Where to cut the picture, in its own pixels (SVG units) from each edge.
    slice: Edges,
    /// How wide the frame is drawn, in points (the slice, when left out).
    #[serde(default)]
    width: Option<Edges>,
    /// How far outside the rectangle the frame sits (negative: inside).
    #[serde(default)]
    outset: f32,
    #[serde(default = "one")]
    opacity: f32,
    /// Also draw the middle of the picture over the rectangle.
    #[serde(default)]
    center: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FillMode {
    #[default]
    Tile,
    Stretch,
    Cover,
}

/// A picture filling a background.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fill {
    image: String,
    #[serde(default)]
    mode: FillMode,
    /// Size of one tile relative to the picture's own size.
    #[serde(default = "one")]
    scale: f32,
    #[serde(default = "one")]
    opacity: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Place {
    Window,
    TopBar,
    Sidebar,
    Panel,
    Page,
    BottomBar,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Anchor {
    #[default]
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// A picture pinned to a point of the window, sidebar, panel or page.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ornament {
    image: String,
    on: Place,
    #[serde(default)]
    at: Anchor,
    size: Size,
    #[serde(default)]
    offset: [f32; 2],
    #[serde(default = "one")]
    opacity: f32,
}

/// Circular artwork inside the disc graphic.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Art {
    image: String,
    #[serde(default = "one")]
    opacity: f32,
}

/// The `decor` section, merged.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Spec {
    window: Option<Frame>,
    top_bar: Option<Frame>,
    sidebar_frame: Option<Frame>,
    page_frame: Option<Frame>,
    bottom_bar: Option<Frame>,
    panel: Option<Frame>,
    button: Option<Frame>,
    backdrop: Option<Fill>,
    sidebar: Option<Fill>,
    disc: Option<Art>,
    ornaments: Vec<Ornament>,
}

fn check_range(what: &str, v: f32, lo: f32, hi: f32) -> Result<(), String> {
    if (lo..=hi).contains(&v) { Ok(()) } else { Err(format!("decor {what}: {v} is outside {lo} to {hi}")) }
}

impl Spec {
    /// Every value in range; every picture named is one the theme has.
    fn check(&self, has: &dyn Fn(&str) -> bool) -> Result<(), String> {
        let image = |what: &str, name: &str| {
            if has(name) {
                Ok(())
            } else {
                Err(format!("decor {what}: there is no picture \"{name}\" (put it in the theme's zip, or in its \"images\")"))
            }
        };
        for (what, f) in [
            ("window", &self.window),
            ("top_bar", &self.top_bar),
            ("sidebar_frame", &self.sidebar_frame),
            ("page_frame", &self.page_frame),
            ("bottom_bar", &self.bottom_bar),
            ("panel", &self.panel),
            ("button", &self.button),
        ] {
            let Some(f) = f else { continue };
            image(what, &f.image)?;
            for v in f.slice.get() {
                check_range(&format!("{what}.slice"), v, 0.0, MAX_SIDE as f32)?;
            }
            for v in f.width.map(Edges::get).unwrap_or_default() {
                check_range(&format!("{what}.width"), v, 0.0, 128.0)?;
            }
            check_range(&format!("{what}.outset"), f.outset, -64.0, 64.0)?;
            check_range(&format!("{what}.opacity"), f.opacity, 0.0, 1.0)?;
        }
        for (what, f) in [("backdrop", &self.backdrop), ("sidebar", &self.sidebar)] {
            let Some(f) = f else { continue };
            image(what, &f.image)?;
            check_range(&format!("{what}.scale"), f.scale, 0.05, 8.0)?;
            check_range(&format!("{what}.opacity"), f.opacity, 0.0, 1.0)?;
        }
        if let Some(art) = &self.disc {
            image("disc", &art.image)?;
            check_range("disc.opacity", art.opacity, 0.0, 1.0)?;
        }
        if self.ornaments.len() > MAX_ORNAMENTS {
            return Err(format!("decor: at most {MAX_ORNAMENTS} ornaments"));
        }
        for o in &self.ornaments {
            image("ornaments", &o.image)?;
            let size = match o.size {
                Size::Side(s) => [s, s],
                Size::Both(s) => s,
            };
            for v in size {
                check_range("ornaments.size", v, 1.0, MAX_ORNAMENT)?;
            }
            for v in o.offset {
                check_range("ornaments.offset", v, -256.0, 256.0)?;
            }
            check_range("ornaments.opacity", o.opacity, 0.0, 1.0)?;
        }
        Ok(())
    }

    fn names(&self) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        for f in [
            &self.window,
            &self.top_bar,
            &self.sidebar_frame,
            &self.page_frame,
            &self.bottom_bar,
            &self.panel,
            &self.button,
        ]
        .into_iter()
        .flatten()
        {
            out.insert(f.image.as_str());
        }
        for f in [&self.backdrop, &self.sidebar].into_iter().flatten() {
            out.insert(f.image.as_str());
        }
        if let Some(a) = &self.disc {
            out.insert(a.image.as_str());
        }
        out.extend(self.ornaments.iter().map(|o| o.image.as_str()));
        out
    }
}

/// Texture cache key: picture, pixel size (0 for a raster picture's own).
type Key = (String, u32, u32);
const MAX_TEXTURES: usize = 256;
const MAX_TILES: f32 = 4096.0;
/// How long the window waits for a theme's pictures, all together, so that it appears complete.
const PATIENCE: Duration = Duration::from_millis(400);

#[derive(Default)]
struct Textures {
    done: HashMap<Key, Option<(egui::TextureHandle, Vec2)>>,
    asked: HashSet<Key>,
}

/// An SVG picture to be drawn at a size.
struct Drawing {
    ctx: Context,
    key: Key,
    tree: Arc<resvg::usvg::Tree>,
}

/// Draws SVG pictures in the background, one after the other.
struct Painting {
    textures: Mutex<Textures>,
    changed: Condvar,
}

impl Painting {
    fn lock(&self) -> MutexGuard<'_, Textures> {
        self.textures.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&self, ctx: &Context, key: Key, image: Option<ColorImage>, natural: Vec2) {
        let options = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
        let made = image.map(|image| (ctx.load_texture(format!("theme-{}", key.0), image, options), natural));
        let mut textures = self.lock();
        if textures.done.len() >= MAX_TEXTURES {
            textures.done.clear();
        }
        textures.asked.remove(&key);
        textures.done.insert(key, made);
        drop(textures);
        self.changed.notify_all();
    }

    /// Ends when the theme is no longer used.
    fn start(self: &Arc<Self>) -> Sender<Drawing> {
        let (sender, receiver) = channel::<Drawing>();
        let painting = self.clone();
        std::thread::spawn(move || {
            for Drawing { ctx, key, tree } in receiver {
                let image = rasterize(&tree, key.1, key.2);
                painting.keep(&ctx, key, image, vec2(tree.size().width(), tree.size().height()));
                ctx.request_repaint();
            }
        });
        sender
    }
}

/// A theme's pictures and where they go.
pub struct Decor {
    spec: Spec,
    pictures: BTreeMap<String, Picture>,
    painting: Arc<Painting>,
    painter: Mutex<Option<Sender<Drawing>>>,
    patience: Mutex<Duration>,
}

impl std::fmt::Debug for Decor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decor").field("pictures", &self.pictures.keys().collect::<Vec<_>>()).finish()
    }
}

/// Checks a theme file's `images` (count, type and size; not decoded).
pub fn check_images(f: &ThemeFile) -> Result<(), String> {
    if f.images.len() > MAX_IMAGES {
        return Err(format!("A theme can hold at most {MAX_IMAGES} pictures."));
    }
    for (name, value) in &f.images {
        if name.is_empty() || name.len() > 128 {
            return Err("Picture names must be 1 to 128 characters.".into());
        }
        read_data_url(name, value)?;
    }
    Ok(())
}

/// The decor of a merged theme: `None` when it has none. Pictures the decor uses are decoded
/// now so broken pictures fail on import instead of at draw time.
pub fn resolve(f: &ThemeFile) -> Result<Option<Decor>, String> {
    if f.decor.is_empty() {
        return Ok(None);
    }
    let spec: Spec = serde_json::from_value(Value::Object(f.decor.clone())).map_err(|e| format!("decor: {e}"))?;
    spec.check(&|name| f.images.contains_key(name))?;
    let mut pictures = BTreeMap::new();
    for name in spec.names() {
        if let Some(value) = f.images.get(name) {
            pictures.insert(name.to_string(), Picture::decode(name, value)?);
        }
    }
    let painting = Arc::new(Painting { textures: Mutex::default(), changed: Condvar::new() });
    Ok(Some(Decor { spec, pictures, painting, painter: Mutex::default(), patience: Mutex::new(PATIENCE) }))
}

fn id() -> egui::Id {
    egui::Id::unique("mr-ripper-decor")
}

/// Makes `decor` the active decor drawn (none: nothing extra is drawn).
pub fn install(ctx: &Context, decor: Option<Arc<Decor>>) {
    ctx.data_mut(|d| match decor {
        Some(x) => {
            d.insert_temp(id(), x);
        }
        None => d.remove::<Arc<Decor>>(id()),
    });
}

/// The decor drawn, if any.
pub fn get(ctx: &Context) -> Option<Arc<Decor>> {
    ctx.data(|d| d.get_temp::<Arc<Decor>>(id()))
}

const STEPS: [f32; 13] = [16.0, 24.0, 32.0, 48.0, 64.0, 96.0, 128.0, 192.0, 256.0, 384.0, 512.0, 768.0, 1024.0];

fn step(px: f32) -> u32 {
    STEPS.iter().copied().find(|s| *s >= px).unwrap_or(MAX_RASTER) as u32
}

impl Decor {
    /// A picture ready to be drawn, about as large as wanted. An SVG that is still being drawn is
    /// left out, or shown at the size there is.
    fn texture(&self, ctx: &Context, name: &str, want: Vec2) -> Option<(TextureId, Vec2)> {
        let pic = self.pictures.get(name)?;
        let natural = pic.size();
        let found = |made: &Option<(egui::TextureHandle, Vec2)>| made.as_ref().map(|(h, n)| (h.id(), *n));
        let tree = match pic {
            Picture::Raster(image) => {
                let key = (name.to_owned(), 0, 0);
                if !self.painting.lock().done.contains_key(&key) {
                    self.painting.keep(ctx, key.clone(), Some((**image).clone()), natural);
                }
                return self.painting.lock().done.get(&key).and_then(found);
            }
            Picture::Vector(tree) => tree,
        };
        let target = if want.x > 0.0 && want.y > 0.0 { want } else { natural };
        let long = (target.x.max(target.y) * ctx.pixels_per_point()).max(1.0);
        let k = step(long) as f32 / natural.x.max(natural.y);
        let key = (name.to_owned(), (natural.x * k).round().max(1.0) as u32, (natural.y * k).round().max(1.0) as u32);

        let mut textures = self.painting.lock();
        if let Some(made) = textures.done.get(&key) {
            return found(made);
        }
        if textures.asked.insert(key.clone()) {
            let mut painter = self.painter.lock().unwrap_or_else(PoisonError::into_inner);
            let drawing = Drawing { ctx: ctx.clone(), key: key.clone(), tree: tree.clone() };
            // Without a painter, as after a picture that broke it, this one stays out.
            painter.get_or_insert_with(|| self.painting.start()).send(drawing).ok();
        }
        let other = textures.done.iter().filter(|(k, made)| k.0 == name && made.is_some()).max_by_key(|(k, _)| k.1);
        if let Some((_, made)) = other {
            return found(made);
        }
        let mut patience = self.patience.lock().unwrap_or_else(PoisonError::into_inner);
        let began = Instant::now();
        while !textures.done.contains_key(&key) && began.elapsed() < *patience {
            let left = patience.saturating_sub(began.elapsed());
            textures = self.painting.changed.wait_timeout(textures, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        *patience = patience.saturating_sub(began.elapsed());
        textures.done.get(&key).and_then(found)
    }

    fn frame(&self, p: &Painter, f: &Frame, rect: Rect) {
        let Some((tex, nat)) = self.texture(p.ctx(), &f.image, Vec2::ZERO) else { return };
        let outer = rect.expand(f.outset);
        let s = f.slice.get();
        let mut w = f.width.unwrap_or(f.slice).get();
        let kx = outer.width() / (w[0] + w[2]).max(1e-3);
        let ky = outer.height() / (w[1] + w[3]).max(1e-3);
        let k = kx.min(ky).min(1.0);
        w.iter_mut().for_each(|v| *v *= k);
        let xs = [outer.min.x, outer.min.x + w[0], outer.max.x - w[2], outer.max.x];
        let ys = [outer.min.y, outer.min.y + w[1], outer.max.y - w[3], outer.max.y];
        let us = [0.0, s[0] / nat.x, 1.0 - s[2] / nat.x, 1.0];
        let vs = [0.0, s[1] / nat.y, 1.0 - s[3] / nat.y, 1.0];
        let tint = Color32::WHITE.gamma_multiply(f.opacity);
        let mut mesh = Mesh::with_texture(tex);
        let mut put = |r: Rect, uv: Rect| {
            if r.width() > 0.0 && r.height() > 0.0 && uv.width() >= 0.0 && uv.height() >= 0.0 {
                mesh.add_rect_with_uv(r, uv, tint);
            }
        };
        let cell = |i: usize, j: usize| {
            (
                Rect::from_min_max(pos2(xs[i], ys[j]), pos2(xs[i + 1], ys[j + 1])),
                Rect::from_min_max(pos2(us[i], vs[j]), pos2(us[i + 1], vs[j + 1])),
            )
        };
        for (i, j) in [(0, 0), (2, 0), (0, 2), (2, 2)] {
            let (r, uv) = cell(i, j);
            put(r, uv);
        }
        let mid_w = (nat.x - s[0] - s[2]).max(1.0);
        let mid_h = (nat.y - s[1] - s[3]).max(1.0);
        for (j, thick, slice) in [(0, w[1], s[1]), (2, w[3], s[3])] {
            let (r, uv) = cell(1, j);
            let tile = if slice > 0.0 { mid_w * thick / slice } else { r.width() };
            let n = (r.width() / tile.max(1.0)).round().max(1.0);
            for c in 0..n as usize {
                let x0 = r.min.x + r.width() * c as f32 / n;
                put(Rect::from_min_max(pos2(x0, r.min.y), pos2(x0 + r.width() / n, r.max.y)), uv);
            }
        }
        for (i, thick, slice) in [(0, w[0], s[0]), (2, w[2], s[2])] {
            let (r, uv) = cell(i, 1);
            let tile = if slice > 0.0 { mid_h * thick / slice } else { r.height() };
            let n = (r.height() / tile.max(1.0)).round().max(1.0);
            for c in 0..n as usize {
                let y0 = r.min.y + r.height() * c as f32 / n;
                put(Rect::from_min_max(pos2(r.min.x, y0), pos2(r.max.x, y0 + r.height() / n)), uv);
            }
        }
        if f.center {
            let (r, uv) = cell(1, 1);
            put(r, uv);
        }
        p.add(mesh);
    }

    fn fill(&self, p: &Painter, f: &Fill, outline: &[Pos2], max_opacity: f32) {
        let Some(bounds) = bounds(outline) else { return };
        let natural = self.pictures.get(&f.image).map_or(Vec2::ZERO, Picture::size);
        let Some((tex, nat)) = self.texture(p.ctx(), &f.image, natural * f.scale) else { return };
        let tint = Color32::WHITE.gamma_multiply(f.opacity.min(max_opacity));
        let mut mesh = Mesh::with_texture(tex);
        match f.mode {
            FillMode::Stretch => {
                let uv = |q: Pos2| ((q - bounds.min) / bounds.size().max(vec2(1.0, 1.0))).to_pos2();
                fan_into(&mut mesh, outline, uv, tint);
            }
            FillMode::Cover => fan_into(&mut mesh, outline, |q| cover(q, bounds, nat), tint),
            FillMode::Tile => {
                let mut tile = nat * f.scale;
                let count = (bounds.width() / tile.x).ceil() * (bounds.height() / tile.y).ceil();
                if count > MAX_TILES {
                    tile *= (count / MAX_TILES).sqrt();
                }
                let (nx, ny) = ((bounds.width() / tile.x).ceil() as usize, (bounds.height() / tile.y).ceil() as usize);
                for j in 0..ny {
                    for i in 0..nx {
                        let cell = Rect::from_min_size(bounds.min + vec2(i as f32 * tile.x, j as f32 * tile.y), tile);
                        let piece = clip_convex(&corners(cell), outline);
                        fan_into(&mut mesh, &piece, |q| ((q - cell.min) / tile).to_pos2(), tint);
                    }
                }
            }
        }
        p.add(mesh);
    }

    fn ornaments(&self, p: &Painter, place: Place, rect: Rect) {
        for o in self.spec.ornaments.iter().filter(|o| o.on == place) {
            let natural = self.pictures.get(&o.image).map_or(vec2(1.0, 1.0), Picture::size);
            let size = match o.size {
                Size::Side(w) => vec2(w, w * natural.y / natural.x.max(1e-3)),
                Size::Both([w, h]) => vec2(w, h),
            };
            let Some((tex, _)) = self.texture(p.ctx(), &o.image, size) else { continue };
            let at = match o.at {
                Anchor::TopLeft => rect.left_top(),
                Anchor::Top => rect.center_top(),
                Anchor::TopRight => rect.right_top(),
                Anchor::Left => rect.left_center(),
                Anchor::Center => rect.center(),
                Anchor::Right => rect.right_center(),
                Anchor::BottomLeft => rect.left_bottom(),
                Anchor::Bottom => rect.center_bottom(),
                Anchor::BottomRight => rect.right_bottom(),
            };
            let r = Rect::from_center_size(at + vec2(o.offset[0], o.offset[1]), size);
            let tint = Color32::WHITE.gamma_multiply(o.opacity);
            p.image(tex, r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), tint);
        }
    }
}

fn rasterize(tree: &resvg::usvg::Tree, w: u32, h: u32) -> Option<ColorImage> {
    let mut pm = resvg::tiny_skia::Pixmap::new(w.min(MAX_RASTER as u32), h.min(MAX_RASTER as u32))?;
    let s = tree.size();
    let tf = resvg::tiny_skia::Transform::from_scale(pm.width() as f32 / s.width(), pm.height() as f32 / s.height());
    resvg::render(tree, tf, &mut pm.as_mut());
    Some(ColorImage::from_rgba_premultiplied([pm.width() as usize, pm.height() as usize], pm.data()))
}

fn bounds(pts: &[Pos2]) -> Option<Rect> {
    if pts.len() < 3 {
        return None;
    }
    Some(pts.iter().fold(Rect::NOTHING, |r, q| r.union(Rect::from_min_max(*q, *q))))
}

fn cover(q: Pos2, bounds: Rect, nat: Vec2) -> Pos2 {
    let k = (bounds.width() / nat.x.max(1e-3)).max(bounds.height() / nat.y.max(1e-3)).max(1e-3);
    let c = bounds.center();
    pos2((q.x - c.x) / (nat.x * k) + 0.5, (q.y - c.y) / (nat.y * k) + 0.5)
}

fn fan_into(mesh: &mut Mesh, pts: &[Pos2], uv: impl Fn(Pos2) -> Pos2, tint: Color32) {
    let n = pts.len();
    if n < 3 {
        return;
    }
    let centre = (pts.iter().fold(Vec2::ZERO, |s, q| s + q.to_vec2()) / n as f32).to_pos2();
    let first = mesh.vertices.len() as u32;
    let vertex = |q: Pos2| egui::epaint::Vertex { pos: q, uv: uv(q), color: tint };
    mesh.vertices.push(vertex(centre));
    mesh.vertices.extend(pts.iter().map(|q| vertex(*q)));
    for i in 0..n as u32 {
        mesh.add_triangle(first, first + 1 + i, first + 1 + (i + 1) % n as u32);
    }
}

fn fan(p: &Painter, tex: TextureId, pts: &[Pos2], uv: impl Fn(Pos2) -> Pos2, tint: Color32) {
    let mut mesh = Mesh::with_texture(tex);
    fan_into(&mut mesh, pts, uv, tint);
    p.add(mesh);
}

fn clip_convex(subject: &[Pos2], clip: &[Pos2]) -> Vec<Pos2> {
    let n = clip.len();
    let cross = |u: Vec2, v: Vec2| u.x * v.y - u.y * v.x;
    let area: f32 = (0..n).map(|i| cross(clip[i].to_vec2(), clip[(i + 1) % n].to_vec2())).sum();
    let sign = if area < 0.0 { -1.0 } else { 1.0 };
    let mut out = subject.to_vec();
    for i in 0..n {
        let (a, b) = (clip[i], clip[(i + 1) % n]);
        let side = |q: Pos2| sign * cross(b - a, q - a);
        let input = std::mem::take(&mut out);
        for k in 0..input.len() {
            let (cur, prev) = (input[k], input[(k + input.len() - 1) % input.len()]);
            let (sc, sp) = (side(cur), side(prev));
            if sc >= 0.0 {
                if sp < 0.0 {
                    out.push(prev + (cur - prev) * (sp / (sp - sc)));
                }
                out.push(cur);
            } else if sp >= 0.0 {
                out.push(prev + (cur - prev) * (sp / (sp - sc)));
            }
        }
        if out.is_empty() {
            break;
        }
    }
    out
}

/// Frame and ornaments over the outer window.
pub fn window(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.window {
        d.frame(p, f, rect);
    }
    d.ornaments(p, Place::Window, rect);
}

/// Frame and ornaments over the top chrome strip; returns `true` when a frame was painted.
pub fn top_bar(p: &Painter, rect: Rect) -> bool {
    let Some(d) = get(p.ctx()) else { return false };
    let drew = if let Some(f) = &d.spec.top_bar {
        d.frame(p, f, rect);
        true
    } else {
        false
    };
    d.ornaments(p, Place::TopBar, rect);
    drew
}

/// Background fill and ornaments on the sidebar.
pub fn sidebar(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.sidebar {
        d.fill(p, f, &corners(rect), SIDEBAR_OPACITY);
    }
    if let Some(f) = &d.spec.sidebar_frame {
        d.frame(p, f, rect);
    }
    d.ornaments(p, Place::Sidebar, rect);
}

/// Frame around the main page viewport (drawn over the page edge, e.g. a CRT monitor bezel).
pub fn page_frame(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.page_frame {
        d.frame(p, f, rect);
    }
}

/// Frame and ornaments over the bottom rip bar.
pub fn bottom_bar(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.bottom_bar {
        d.frame(p, f, rect);
    }
    d.ornaments(p, Place::BottomBar, rect);
}

/// Frame and ornaments over a card or bottom panel.
pub fn panel(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.panel {
        d.frame(p, f, rect);
    }
    d.ornaments(p, Place::Panel, rect);
}

/// Frame over a button.
pub fn button(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.button {
        d.frame(p, f, rect);
    }
}

/// Picture behind the main page area (capped in opacity so text stays readable) and page ornaments.
pub fn backdrop(p: &Painter, rect: Rect) {
    let Some(d) = get(p.ctx()) else { return };
    if let Some(f) = &d.spec.backdrop {
        d.fill(p, f, &corners(rect), BACKDROP_OPACITY);
    }
    d.ornaments(p, Place::Page, rect);
}

/// Circular art clipped to the disc surface; returns `false` when the theme has none.
pub fn disc(p: &Painter, center: Pos2, radius: f32) -> bool {
    let Some(d) = get(p.ctx()) else { return false };
    let Some(art) = &d.spec.disc else { return false };
    let bounds = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
    let Some((tex, nat)) = d.texture(p.ctx(), &art.image, bounds.size()) else { return false };
    let outline: Vec<Pos2> = (0..64)
        .map(|i| {
            let a = TAU * i as f32 / 64.0;
            center + radius * vec2(a.cos(), a.sin())
        })
        .collect();
    fan(p, tex, &outline, |q| cover(q, bounds, nat), Color32::WHITE.gamma_multiply(art.opacity));
    true
}

fn corners(r: Rect) -> [Pos2; 4] {
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><circle cx="4" cy="4" r="3" fill="red"/></svg>"#;

    fn theme(decor: &str, images: &[(&str, &str)]) -> ThemeFile {
        let images: Map<String, Value> = images
            .iter()
            .map(|(n, svg)| (n.to_string(), Value::String(data_url("x.svg", svg.as_bytes()).unwrap())))
            .collect();
        let text = format!(r#"{{"format":"mr-ripper-theme/1","name":"t","decor":{decor},"images":{}}}"#, Value::Object(images));
        super::super::file::parse(&text).unwrap()
    }

    #[test]
    fn decor_resolves_and_checks() {
        let f = theme(
            r#"{"window":{"image":"dot","slice":3},"disc":{"image":"dot","opacity":0.8},
                "ornaments":[{"image":"dot","on":"page","at":"bottom-right","size":20}]}"#,
            &[("dot", DOT)],
        );
        let d = resolve(&f).unwrap().unwrap();
        assert_eq!(d.pictures.len(), 1);
        assert_eq!(d.pictures["dot"].size(), vec2(8.0, 8.0));
        for (decor, want) in [
            (r#"{"window":{"image":"nope","slice":3}}"#, "no picture"),
            (r#"{"backdrop":{"image":"dot","opacity":2}}"#, "outside"),
            (r#"{"wallpaper":{}}"#, "unknown field"),
        ] {
            let e = resolve(&theme(decor, &[("dot", DOT)])).unwrap_err();
            assert!(e.contains(want), "{decor}: {e}");
        }
    }

    #[test]
    fn hostile_pictures_are_refused() {
        let e = read_data_url("x", "data:text/html;base64,PGI+").unwrap_err();
        assert!(e.contains("data:image"), "{e}");
        let broken = theme(r#"{"button":{"image":"b","slice":1}}"#, &[("b", "<svg")]);
        assert!(resolve(&broken).is_err());
        let huge = r#"<svg xmlns="http://www.w3.org/2000/svg" width="99999" height="10"/>"#;
        let e = resolve(&theme(r#"{"button":{"image":"h","slice":1}}"#, &[("h", huge)])).unwrap_err();
        assert!(e.contains("on a side"), "{e}");
        let mut png = Vec::new();
        image::RgbaImage::new(MAX_SIDE + 1, 1)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let url = data_url("big.png", &png).unwrap();
        assert!(Picture::decode("big", &url).is_err());
    }

    #[test]
    fn svg_never_reads_outside_files() {
        let dir = std::env::temp_dir().join("mr-ripper-decor-test.png");
        let link = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8"><image width="8" height="8" xlink:href="{}"/></svg>"#,
            dir.display()
        );
        let Picture::Vector(tree) = Picture::decode("l", &data_url("l.svg", link.as_bytes()).unwrap()).unwrap() else {
            panic!("not a vector");
        };
        assert!(!tree.root().has_children());
    }

    #[test]
    fn slow_filters_are_refused() {
        let svg = |radius: u32, scale: u32| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024"><filter id="f"><feMorphology operator="dilate" radius="{radius}"/></filter><g transform="scale({scale})"><rect width="9" height="9" filter="url(#f)"/></g></svg>"#);
        let decode = |svg: String| Picture::decode("f", &data_url("f.svg", svg.as_bytes()).unwrap()).map(|_| ());
        assert_eq!(decode(svg(4, 1)), Ok(()));
        assert!(decode(svg(200, 1)).unwrap_err().contains("too long"));
        assert!(decode(svg(4, 50)).unwrap_err().contains("too long"));
    }

    #[test]
    fn pictures_are_drawn_beside_the_window() {
        let ctx = Context::default();
        let d = resolve(&theme(r#"{"window":{"image":"dot","slice":3}}"#, &[("dot", DOT)])).unwrap().unwrap();
        // Out of patience: nothing yet, and no waiting for it.
        *d.patience.lock().unwrap() = Duration::ZERO;
        let busy = d.painting.lock();
        assert!(busy.done.is_empty());
        drop(busy);
        d.texture(&ctx, "dot", vec2(8.0, 8.0));
        let mut textures = d.painting.lock();
        while textures.done.is_empty() {
            textures = d.painting.changed.wait_timeout(textures, Duration::from_secs(10)).unwrap().0;
        }
        drop(textures);
        let (small, _) = d.texture(&ctx, "dot", vec2(8.0, 8.0)).unwrap();
        // While a larger one is drawn, the one there is stays.
        let (other, _) = d.texture(&ctx, "dot", vec2(900.0, 900.0)).unwrap();
        assert!(other == small || d.painting.lock().done.len() == 2);
    }

    #[test]
    fn references_find_all_images() {
        let decor: Map<String, Value> = serde_json::from_str(
            r#"{"window":{"image":"a.png","slice":2},"ornaments":[{"image":"b.svg"}],"disc":{"image":"c.svg"}}"#,
        )
        .unwrap();
        let refs: Vec<String> = references(&decor).into_iter().collect();
        assert_eq!(refs, ["a.png", "b.svg", "c.svg"]);
    }

    #[test]
    fn tiles_are_cut_to_the_outline() {
        let tile = [pos2(0.0, 0.0), pos2(10.0, 0.0), pos2(10.0, 10.0), pos2(0.0, 10.0)];
        for clip in [
            vec![pos2(0.0, 0.0), pos2(20.0, 20.0), pos2(0.0, 20.0)],
            vec![pos2(0.0, 20.0), pos2(20.0, 20.0), pos2(0.0, 0.0)],
        ] {
            let piece = clip_convex(&tile, &clip);
            let area: f32 = (0..piece.len())
                .map(|i| {
                    let (a, b) = (piece[i], piece[(i + 1) % piece.len()]);
                    a.x * b.y - a.y * b.x
                })
                .sum::<f32>()
                .abs()
                / 2.0;
            assert!((area - 50.0).abs() < 1e-3, "{area}");
        }
        let outside = [pos2(50.0, 50.0), pos2(60.0, 50.0), pos2(60.0, 60.0)];
        assert!(clip_convex(&tile, &outside).is_empty());
    }

    #[test]
    fn svg_sizes_step() {
        assert_eq!(step(1.0), 16);
        assert_eq!(step(33.0), 48);
        assert_eq!(step(5000.0), 1024);
    }
}
