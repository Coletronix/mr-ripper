//! A drawn disc whose data rings show what is selected, what has been read
//! and where the drive had trouble.
use crate::theme::{self, mix, t};
use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Shape, Stroke, pos2, vec2};
use mrr_core::DiscKind;
use std::f32::consts::TAU;

pub struct DiscPicture<'a> {
    pub kind: DiscKind,
    pub sectors: u64,
    /// Sector ranges of the selected titles or tracks.
    pub selected: &'a [(u64, u64)],
    /// Sector ranges that have been read.
    pub read: &'a [(u64, u64)],
    pub head: Option<u64>,
    /// (lba, count, recovered)
    pub issues: &'a [(u64, u32, bool)],
    pub spinning: bool,
    /// 0 when there is no disc: only an outline is drawn.
    pub presence: f32,
}

// Radii of a 120 mm disc over its outer radius of 60 mm.
const HOLE: f32 = 7.5 / 60.0;
const HUB: f32 = 17.0 / 60.0;
const DATA_IN: f32 = 24.0 / 60.0;
const DATA_OUT: f32 = 58.0 / 60.0;

/// Constant linear density puts as much data in every equal area: radius grows with the square root.
fn radius_of(fraction: f32) -> f32 {
    (DATA_IN * DATA_IN + (DATA_OUT * DATA_OUT - DATA_IN * DATA_IN) * fraction.clamp(0.0, 1.0)).sqrt()
}

fn spectrum(hue: f32) -> [f32; 3] {
    let channel = |shift: f32| (0.5 + 0.5 * (TAU * (hue + shift)).cos()).powf(1.3);
    [channel(0.0), channel(0.67), channel(0.33)]
}

fn add_light(base: Color32, light: [f32; 3], amount: f32) -> Color32 {
    let up = |b: u8, l: f32| (f32::from(b) + l * amount * 255.0).min(255.0) as u8;
    Color32::from_rgba_premultiplied(up(base.r(), light[0]), up(base.g(), light[1]), up(base.b(), light[2]), base.a())
}

/// An annulus as a mesh, coloured per vertex by `color(angle, radius)`.
fn annulus(center: Pos2, radii: &[f32], segments: usize, color: impl Fn(f32, f32) -> Color32) -> Mesh {
    let mut mesh = Mesh::default();
    for &radius in radii {
        for segment in 0..=segments {
            let angle = TAU * segment as f32 / segments as f32;
            mesh.colored_vertex(center + radius * vec2(angle.cos(), angle.sin()), color(angle, radius));
        }
    }
    let row = segments as u32 + 1;
    for ring in 0..radii.len() as u32 - 1 {
        for segment in 0..segments as u32 {
            let a = ring * row + segment;
            mesh.add_triangle(a, a + 1, a + row);
            mesh.add_triangle(a + 1, a + row + 1, a + row);
        }
    }
    mesh
}

fn arc(center: Pos2, radius: f32, from: f32, sweep: f32) -> Vec<Pos2> {
    let steps = ((sweep.abs() * radius / 3.0) as usize).clamp(4, 200);
    (0..=steps)
        .map(|i| {
            let angle = from + sweep * i as f32 / steps as f32;
            center + radius * vec2(angle.cos(), angle.sin())
        })
        .collect()
}

pub fn paint(painter: &egui::Painter, rect: Rect, picture: &DiscPicture<'_>, time: f64) {
    if theme::is_spaceballs() {
        paint_spaceballs_radar(painter, rect, picture, time);
        return;
    }
    let tokens = t();
    let center = rect.center();
    let outer = rect.width().min(rect.height()) * 0.5;
    if outer < 20.0 {
        return;
    }
    if picture.presence <= 0.0 {
        let line = Stroke::new(1.5, mix(tokens.base, tokens.dim, 0.55));
        for index in 0..60 {
            painter.add(Shape::line(arc(center, outer, TAU * index as f32 / 60.0, TAU / 110.0), line));
        }
        painter.circle_stroke(center, outer * HUB, line);
        painter.circle_stroke(center, outer * HOLE, line);
        return;
    }

    // Shadow under the disc.
    for step in 0..10 {
        let spread = step as f32 * outer * 0.012;
        painter.circle_filled(center + vec2(0.0, outer * 0.035), outer + spread, Color32::from_black_alpha(if tokens.dark { 14 } else { 7 }));
    }

    let base = match picture.kind {
        DiscKind::UltraHd => Color32::from_rgb(52, 54, 66),
        DiscKind::BluRay => Color32::from_rgb(70, 86, 122),
        DiscKind::Dvd => Color32::from_rgb(122, 116, 142),
        DiscKind::Game => Color32::from_rgb(82, 134, 132),
        _ => Color32::from_rgb(142, 150, 158),
    };
    let turn = if picture.spinning { (time * 0.55) as f32 % TAU } else { 0.35 };
    // Light on a disc makes opposite wedges, with a spectrum across the radius.
    let shine = |angle: f32, radius: f32| {
        let r = radius / outer;
        let wedge = |offset: f32, sharp: i32| (angle - turn - offset).cos().abs().powi(sharp);
        let rainbow = wedge(0.0, 14) * 0.42 + wedge(1.25, 40) * 0.30;
        let white = wedge(0.55, 26) * 0.26 + wedge(2.2, 60) * 0.18;
        let lit = add_light(base, spectrum(r * 1.7 + angle.sin() * 0.09), rainbow);
        let lit = add_light(lit, [1.0, 1.0, 1.0], white);
        mix(lit, Color32::BLACK, 0.12 + 0.10 * (1.0 - r))
    };
    let rings: Vec<f32> = (0..=14).map(|i| outer * (HUB + (1.0 - HUB) * i as f32 / 14.0)).collect();
    painter.add(Shape::mesh(annulus(center, &rings, 240, shine)));
    theme::decor::disc(painter, center, outer * 0.985);

    let total = picture.sectors.max(1) as f32;
    let band = |range: &(u64, u64)| (outer * radius_of(range.0 as f32 / total), outer * radius_of(range.1 as f32 / total));
    // Everything not picked is dimmed, so the picked titles keep their shine.
    if !picture.selected.is_empty() {
        let mut ranges: Vec<_> = picture.selected.to_vec();
        ranges.sort_unstable();
        let mut at = 0;
        let mut gaps = Vec::new();
        for (from, to) in ranges {
            if from > at {
                gaps.push((at, from));
            }
            at = at.max(to);
        }
        if at < picture.sectors {
            gaps.push((at, picture.sectors));
        }
        for gap in gaps {
            let (inner, end) = band(&gap);
            if end - inner > 0.4 {
                painter.add(Shape::mesh(annulus(center, &[inner, end], 160, |_, _| Color32::from_black_alpha(96))));
            }
        }
    }
    for range in picture.read {
        let (inner, end) = band(range);
        if end > inner {
            let accent = tokens.accent;
            painter.add(Shape::mesh(annulus(center, &[inner, end], 160, |angle, _| {
                let glow = 0.42 + 0.12 * (angle - turn).cos().abs().powi(10);
                accent.gamma_multiply(glow)
            })));
            painter.circle_stroke(center, end, Stroke::new(1.0, mix(accent, Color32::WHITE, 0.35)));
        }
    }

    // Rings that give the surface its fine structure, and clean edges over the unsmoothed mesh.
    for fraction in [0.0, 0.25, 0.5, 0.75, 1.0] {
        painter.circle_stroke(center, outer * radius_of(fraction), Stroke::new(0.6, Color32::from_black_alpha(46)));
    }
    painter.circle_stroke(center, outer, Stroke::new(1.6, mix(base, Color32::WHITE, 0.45)));
    painter.circle_stroke(center, outer * 0.985, Stroke::new(0.8, Color32::from_black_alpha(60)));

    for &(lba, count, recovered) in picture.issues.iter().rev().take(600) {
        let radius = outer * radius_of(lba as f32 / total);
        // Neighbouring sectors land at well spread angles, as they do on a real spiral.
        let angle = (lba as f32 * 0.618_034).fract() * TAU + turn;
        let sweep = 0.05 + (count as f32).ln_1p() * 0.03;
        let color = if recovered { tokens.warning } else { tokens.error };
        painter.add(Shape::line(arc(center, radius, angle, sweep), Stroke::new(3.0, color)));
    }

    if let Some(head) = picture.head {
        let radius = outer * radius_of(head as f32 / total);
        // The pickup moves on a fixed rail, so it stays at the bottom while the disc turns.
        let spot = center + vec2(0.0, radius);
        painter.line_segment([center + vec2(0.0, outer * HUB), center + vec2(0.0, outer)], Stroke::new(1.0, Color32::from_white_alpha(34)));
        for (size, alpha) in [(0.075, 26), (0.045, 60), (0.028, 130)].map(|(s, a)| ((outer * s).max(s * 90.0), a)) {
            painter.circle_filled(spot, size, Color32::from_rgba_unmultiplied(255, 90, 80, alpha));
        }
        painter.circle_filled(spot, 2.4, Color32::WHITE);
    }

    // Hub: the clear plastic ring and the hole.
    let clear = mix(tokens.base, Color32::WHITE, if tokens.dark { 0.14 } else { 0.55 });
    painter.add(Shape::mesh(annulus(center, &[outer * HOLE, outer * HUB], 120, |angle, _| {
        mix(clear, Color32::WHITE, 0.22 * (angle - turn - 0.5).cos().abs().powi(12))
    })));
    painter.circle_stroke(center, outer * HUB, Stroke::new(1.4, mix(base, Color32::WHITE, 0.5)));
    painter.circle_stroke(center, outer * (HUB + HOLE) * 0.5, Stroke::new(0.8, Color32::from_black_alpha(50)));
    painter.circle_filled(center, outer * HOLE, tokens.base);
    painter.circle_stroke(center, outer * HOLE, Stroke::new(1.2, mix(clear, Color32::BLACK, 0.3)));
}

/// Spaceballs 2000 "Mr. DVD" bolted metallic porthole targeting scope: brushed-steel 8-bolt rim,
/// phosphor green reticle & rotating sweep, drifting starfield/space blips, subtle cracked glass
/// corner (nod to the Spaceballs logo smashing the DVD intro screen), and live disc read overlay.
fn paint_spaceballs_radar(painter: &egui::Painter, rect: Rect, picture: &DiscPicture<'_>, time: f64) {
    let tokens = t();
    let center = rect.center();
    let outer = rect.width().min(rect.height()) * 0.5;
    if outer < 20.0 {
        return;
    }
    let crt_bg = Color32::from_rgb(0x05, 0x11, 0x0b);
    let phosphor = tokens.good;
    let grid = phosphor.gamma_multiply(0.26);

    // Brushed metallic steel circular porthole housing with 3D rim + 8 perimeter bolts.
    painter.circle_filled(center + vec2(0.0, 2.0), outer, Color32::from_black_alpha(90));
    painter.circle_filled(center, outer, Color32::from_rgb(0x3a, 0x45, 0x54));
    painter.circle_stroke(center, outer, Stroke::new(1.8, Color32::from_rgb(0x6b, 0x7b, 0x8f)));
    painter.circle_stroke(center, outer * 0.965, Stroke::new(1.2, Color32::from_rgb(0x16, 0x1b, 0x22)));
    for i in 0..8 {
        let a = TAU * i as f32 / 8.0 + TAU / 16.0;
        let bolt = center + (outer * 0.945) * vec2(a.cos(), a.sin());
        painter.circle_filled(bolt, (outer * 0.028).clamp(1.8, 3.0), Color32::from_rgb(0x88, 0x97, 0xaa));
        painter.circle_stroke(bolt, (outer * 0.028).clamp(1.8, 3.0), Stroke::new(0.7, Color32::from_rgb(0x1c, 0x22, 0x2b)));
    }

    let screen_r = outer * 0.89;
    painter.circle_filled(center, screen_r, crt_bg);
    theme::decor::disc(painter, center, screen_r * 0.96);
    painter.circle_stroke(center, screen_r, Stroke::new(1.6, phosphor.gamma_multiply(0.72)));

    // Subtle deep-space twinkling stars inside the Mr. DVD porthole.
    for s in 0..18 {
        let angle = (s as f32 * 2.399_963) % TAU;
        let r = screen_r * (0.28 + 0.64 * ((s * 37 % 100) as f32 / 100.0));
        let drift = ((time * 0.04 + s as f64 * 0.13) as f32).fract();
        let twinkle = 0.25 + 0.45 * ((time * 2.1 + s as f64 * 1.7).sin().abs() as f32);
        let p = center + r * vec2((angle + drift * 0.08).cos(), (angle + drift * 0.08).sin());
        painter.circle_filled(p, 1.0, Color32::from_rgb(0xbe, 0xf8, 0xd0).gamma_multiply(twinkle));
    }

    // Range rings, cardinal degree ticks, and targeting crosshairs with center lock box.
    for frac in [0.25, 0.5, 0.75, 1.0] {
        painter.circle_stroke(center, screen_r * radius_of(frac), Stroke::new(0.8, grid));
    }
    for tick in 0..24 {
        let a = TAU * tick as f32 / 24.0;
        let inner = screen_r * if tick % 6 == 0 { 0.88 } else { 0.93 };
        let p0 = center + inner * vec2(a.cos(), a.sin());
        let p1 = center + screen_r * vec2(a.cos(), a.sin());
        painter.line_segment([p0, p1], Stroke::new(if tick % 6 == 0 { 1.4 } else { 0.8 }, phosphor.gamma_multiply(0.5)));
    }
    painter.line_segment([center - vec2(screen_r, 0.0), center + vec2(screen_r, 0.0)], Stroke::new(0.8, grid));
    painter.line_segment([center - vec2(0.0, screen_r), center + vec2(0.0, screen_r)], Stroke::new(0.8, grid));
    let lock = Rect::from_center_size(center, vec2(screen_r * 0.55, screen_r * 0.55));
    let corner = screen_r * 0.09;
    let reticle_stroke = Stroke::new(1.2, phosphor.gamma_multiply(0.55));
    for (p, dx, dy) in [
        (lock.left_top(), corner, corner),
        (lock.right_top(), -corner, corner),
        (lock.left_bottom(), corner, -corner),
        (lock.right_bottom(), -corner, -corner),
    ] {
        painter.line_segment([p, pos2(p.x + dx, p.y)], reticle_stroke);
        painter.line_segment([p, pos2(p.x, p.y + dy)], reticle_stroke);
    }

    // Rotating phosphor radar sweep wedge.
    let speed = if picture.spinning { 1.85 } else { 0.52 };
    let sweep_angle = ((time * speed) as f32) % TAU;
    let tail_slices = 14;
    let tail_arc = 0.78f32;
    for s in 0..tail_slices {
        let f0 = s as f32 / tail_slices as f32;
        let f1 = (s + 1) as f32 / tail_slices as f32;
        let a0 = sweep_angle - tail_arc * (1.0 - f0);
        let a1 = sweep_angle - tail_arc * (1.0 - f1);
        let alpha = (f1 * f1 * if picture.presence > 0.0 { 0.28 } else { 0.18 }).clamp(0.0, 0.36);
        let p0 = center + screen_r * vec2(a0.cos(), a0.sin());
        let p1 = center + screen_r * vec2(a1.cos(), a1.sin());
        painter.add(Shape::convex_polygon(vec![center, p0, p1], phosphor.gamma_multiply(alpha), Stroke::NONE));
    }
    let beam_tip = center + screen_r * vec2(sweep_angle.cos(), sweep_angle.sin());
    painter.line_segment([center, beam_tip], Stroke::new(1.7, phosphor.gamma_multiply(0.9)));

    // Tiny drifting space-RV / target blip crossing the Mr. DVD scope when idle!
    if picture.presence <= 0.0 {
        let phase = ((time * 0.12) as f32).fract();
        let x = center.x + (phase * 1.4 - 0.7) * screen_r;
        let y = center.y - 0.24 * screen_r + (phase * TAU).sin() * screen_r * 0.08;
        let rv = pos2(x, y);
        if (rv - center).length() < screen_r * 0.82 {
            // Miniature Eagle 5 winged Winnebago blip!
            painter.rect_filled(Rect::from_center_size(rv, vec2(10.0, 5.0)), 1, tokens.accent);
            painter.line_segment([pos2(rv.x - 8.0, rv.y + 1.0), pos2(rv.x + 8.0, rv.y + 1.0)], Stroke::new(1.5, phosphor));
            painter.circle_stroke(rv, 8.5, Stroke::new(1.0, Color32::from_rgb(0xf2, 0x3d, 0x4c).gamma_multiply(0.7)));
        }
    }

    if picture.presence > 0.0 {
        let total = picture.sectors.max(1) as f32;
        let band = |range: &(u64, u64)| (screen_r * radius_of(range.0 as f32 / total), screen_r * radius_of(range.1 as f32 / total));
        // Selected title/track bands in soft phosphor glow.
        for range in picture.selected {
            let (inner, end) = band(range);
            if end > inner {
                painter.add(Shape::mesh(annulus(center, &[inner, end], 120, |_, _| phosphor.gamma_multiply(0.16))));
            }
        }
        // Completed read sectors in bright Spaceballs yellow-gold.
        for range in picture.read {
            let (inner, end) = band(range);
            if end > inner {
                painter.add(Shape::mesh(annulus(center, &[inner, end], 120, |_, _| tokens.accent.gamma_multiply(0.46))));
                painter.circle_stroke(center, end, Stroke::new(1.1, tokens.accent_ink));
            }
        }
        // Raspberry-jam bad/recovered sector blips!
        for &(lba, count, recovered) in picture.issues.iter().rev().take(600) {
            let radius = screen_r * radius_of(lba as f32 / total);
            let angle = (lba as f32 * 0.618_034).fract() * TAU + sweep_angle * 0.1;
            let sweep = 0.06 + (count as f32).ln_1p() * 0.03;
            let color = if recovered { tokens.warning } else { tokens.error };
            painter.add(Shape::line(arc(center, radius, angle, sweep), Stroke::new(3.2, color)));
        }
        // Optical head target blip with targeting ring.
        if let Some(head) = picture.head {
            let radius = screen_r * radius_of(head as f32 / total);
            let spot = center + vec2(0.0, radius);
            painter.circle_filled(spot, 7.0, tokens.highlight_edge.gamma_multiply(0.35));
            painter.circle_stroke(spot, 6.0, Stroke::new(1.0, tokens.accent));
            painter.circle_filled(spot, 2.8, tokens.accent_ink);
        }
    }

    // Center hub aperture.
    painter.circle_filled(center, screen_r * HUB, Color32::from_rgb(0x0b, 0x16, 0x10));
    painter.circle_stroke(center, screen_r * HUB, Stroke::new(1.2, phosphor.gamma_multiply(0.6)));
    painter.circle_filled(center, screen_r * HOLE, tokens.base);
    painter.circle_stroke(center, screen_r * HOLE, Stroke::new(1.0, phosphor.gamma_multiply(0.45)));

    // Subtle horizontal CRT scanlines across the porthole glass.
    let mut y = center.y - screen_r + 2.0;
    while y < center.y + screen_r {
        let dy = y - center.y;
        let dx = (screen_r * screen_r - dy * dy).max(0.0).sqrt();
        painter.line_segment(
            [pos2(center.x - dx, y), pos2(center.x + dx, y)],
            Stroke::new(0.8, Color32::from_black_alpha(40)),
        );
        y += 3.5;
    }

    // Signature 2000 Mr. DVD subtle glass crack in the upper-right rim (from the Spaceballs logo hit).
    let impact = center + vec2(screen_r * 0.62, -screen_r * 0.56);
    let crack = Stroke::new(0.9, Color32::from_white_alpha(68));
    for branch in [
        vec![impact, impact + vec2(screen_r * 0.14, -screen_r * 0.10)],
        vec![impact, impact + vec2(-screen_r * 0.12, screen_r * 0.04), impact + vec2(-screen_r * 0.21, screen_r * 0.13)],
        vec![impact, impact + vec2(screen_r * 0.06, screen_r * 0.14)],
    ] {
        painter.add(Shape::line(branch, crack));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn data_radius_grows_from_hub_to_rim() {
        assert!((super::radius_of(0.0) - super::DATA_IN).abs() < 1e-6);
        assert!((super::radius_of(1.0) - super::DATA_OUT).abs() < 1e-6);
        assert!(super::radius_of(0.5) > (super::DATA_IN + super::DATA_OUT) / 2.0);
    }
}
