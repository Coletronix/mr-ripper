//! A drawn disc whose data rings show what is selected, what has been read
//! and where the drive had trouble.
use crate::theme::{self, mix, t};
use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Shape, Stroke, vec2};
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
    let tokens = t();
    let center = rect.center();
    let outer = rect.width().min(rect.height()) * 0.5;
    if outer < 20.0 {
        return;
    }
    if picture.presence <= 0.0 {
        if theme::decor::disc(painter, center, outer * 0.96) {
            painter.circle_stroke(center, outer * 0.96, Stroke::new(1.4, tokens.border));
            return;
        }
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
    let custom_disc = theme::decor::disc(painter, center, outer * 0.985);
    if !custom_disc {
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
    }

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

    // Hub: the clear plastic ring and the hole (skipped when custom disc art provides its own face).
    if !custom_disc {
        let clear = mix(tokens.base, Color32::WHITE, if tokens.dark { 0.14 } else { 0.55 });
        painter.add(Shape::mesh(annulus(center, &[outer * HOLE, outer * HUB], 120, |angle, _| {
            mix(clear, Color32::WHITE, 0.22 * (angle - turn - 0.5).cos().abs().powi(12))
        })));
        painter.circle_stroke(center, outer * HUB, Stroke::new(1.4, mix(base, Color32::WHITE, 0.5)));
        painter.circle_stroke(center, outer * (HUB + HOLE) * 0.5, Stroke::new(0.8, Color32::from_black_alpha(50)));
        painter.circle_filled(center, outer * HOLE, tokens.base);
        painter.circle_stroke(center, outer * HOLE, Stroke::new(1.2, mix(clear, Color32::BLACK, 0.3)));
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
