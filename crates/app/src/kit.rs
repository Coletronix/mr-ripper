//! The few controls every page is built from.
use crate::icons;
use crate::theme::{self, mix, t};
use eframe::egui::{
    self, Align, Align2, Color32, Frame, Layout, Margin, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
    WidgetInfo, Role, pos2, vec2,
};
use std::f32::consts::TAU;

/// A card on the page.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let tokens = t();
    let sb = theme::is_spaceballs();
    let resp = Frame::new()
        .fill(tokens.panel)
        .stroke(Stroke::new(if sb { 1.3 } else { 1.0 }, tokens.border))
        .corner_radius(tokens.panel_radius)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
    if sb {
        let r = resp.response.rect;
        let p = ui.painter();
        // Machined 1980s steel panel 3D bevel + 4 corner rivets.
        p.hline(r.left() + 1.5..=r.right() - 1.5, r.top() + 1.2, Stroke::new(1.0, Color32::from_white_alpha(28)));
        p.vline(r.left() + 1.2, r.top() + 1.5..=r.bottom() - 1.5, Stroke::new(1.0, Color32::from_white_alpha(20)));
        p.hline(r.left() + 1.5..=r.right() - 1.5, r.bottom() - 1.2, Stroke::new(1.2, Color32::from_black_alpha(115)));
        p.vline(r.right() - 1.2, r.top() + 1.5..=r.bottom() - 1.5, Stroke::new(1.2, Color32::from_black_alpha(95)));
        let inset = 5.5;
        if r.width() > 36.0 && r.height() > 28.0 {
            for rivet in [
                pos2(r.left() + inset, r.top() + inset),
                pos2(r.right() - inset, r.top() + inset),
                pos2(r.left() + inset, r.bottom() - inset),
                pos2(r.right() - inset, r.bottom() - inset),
            ] {
                p.circle_filled(rivet, 1.7, Color32::from_rgb(0x63, 0x72, 0x86));
                p.circle_stroke(rivet, 1.7, Stroke::new(0.6, Color32::from_black_alpha(135)));
                p.circle_filled(rivet - vec2(0.5, 0.5), 0.6, Color32::from_white_alpha(90));
            }
        }
    }
    theme::decor::panel(ui.painter(), resp.response.rect);
    resp.inner
}

/// A page's or list's title with things at the right end of its line.
pub fn heading(ui: &mut Ui, text: &str, size: f32, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(text).font(theme::semibold(size)));
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

/// Text that acts, without a frame.
pub fn link(ui: &mut Ui, text: &str) -> Response {
    let tokens = t();
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(12.5), tokens.accent_ink);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(12.0, 8.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), text));
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, tokens.radius, tokens.hover);
    }
    ui.painter().galley(rect.min + vec2(6.0, 4.0), galley, tokens.accent_ink);
    response
}

/// An ordinary button with an icon.
pub fn button(ui: &mut Ui, icon: &str, label: &str) -> Response {
    let tokens = t();
    let sb = theme::is_spaceballs();
    let ink = if ui.is_enabled() { tokens.text } else { tokens.dim };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::medium(13.0), ink);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 44.0, tokens.control_height + 2.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    let hot = response.hovered() || response.has_focus();
    let radius = tokens.radius;
    let edge = if sb {
        if hot { tokens.highlight_edge } else { tokens.border }
    } else if response.has_focus() {
        tokens.accent
    } else {
        tokens.field_border
    };
    ui.painter().rect(rect, radius, if hot { tokens.hover } else { tokens.raised }, Stroke::new(if sb && hot { 1.3 } else { 1.0 }, edge), StrokeKind::Inside);
    if sb {
        ui.painter().hline(rect.left() + 2.0..=rect.right() - 2.0, rect.top() + 1.2, Stroke::new(1.0, Color32::from_white_alpha(38)));
        ui.painter().hline(rect.left() + 2.0..=rect.right() - 2.0, rect.bottom() - 1.3, Stroke::new(1.4, Color32::from_black_alpha(115)));
    }
    theme::decor::button(ui.painter(), rect);
    icon_text(ui, pos2(rect.left() + 19.0, rect.center().y), icon, 16.0, ink);
    ui.painter().galley(pos2(rect.left() + 32.0, rect.center().y - galley.size().y * 0.5), galley, ink);
    response
}

/// One line of text cut off with an ellipsis where it stops fitting.
pub fn elide(ui: &Ui, text: &str, font: egui::FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(8.0));
    ui.painter().layout_job(job)
}

pub fn icon_text(ui: &Ui, pos: Pos2, icon: &str, size: f32, color: Color32) {
    ui.painter().text(pos, Align2::CENTER_CENTER, icon, theme::icon(size), color);
}

/// A square icon button without a frame until hovered.
pub fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    icon_button_colored(ui, icon, tip, t().text)
}

pub fn icon_button_colored(ui: &mut Ui, icon: &str, tip: &str, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), tip));
    let color = if ui.is_enabled() { color } else { color.gamma_multiply(0.4) };
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, t().radius, if response.is_pointer_button_down_on() { t().accent_soft } else { color.gamma_multiply(0.13) });
    }
    icon_text(ui, rect.center(), icon, 16.0, color);
    response.on_hover_text(tip)
}

/// The one button that does the obvious thing.
pub fn primary_button(ui: &mut Ui, icon: &str, label: &str, size: Vec2, enabled: bool) -> Response {
    let tokens = t();
    let sb = theme::is_spaceballs();
    let radius = tokens.radius;
    let (rect, response) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    let (fill, ink) = if !enabled {
        (mix(tokens.panel, tokens.dim, 0.18), tokens.dim)
    } else if response.is_pointer_button_down_on() {
        (mix(tokens.accent, Color32::BLACK, 0.18), tokens.on_accent)
    } else if response.hovered() {
        (mix(tokens.accent, Color32::WHITE, 0.10), tokens.on_accent)
    } else {
        (tokens.accent, tokens.on_accent)
    };
    ui.painter().rect_filled(rect, radius, fill);
    if sb && enabled {
        // Chunky 1980s cockpit launch switch: outer trim + heavy molded bevel.
        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0, tokens.highlight_edge), StrokeKind::Inside);
        ui.painter().hline(rect.left() + 3.0..=rect.right() - 3.0, rect.top() + 2.5, Stroke::new(1.5, Color32::from_white_alpha(95)));
        ui.painter().hline(rect.left() + 3.0..=rect.right() - 3.0, rect.bottom() - 2.5, Stroke::new(2.0, Color32::from_black_alpha(95)));
    } else if sb {
        ui.painter().rect_stroke(rect, radius, Stroke::new(1.2, tokens.border), StrokeKind::Inside);
    }
    theme::decor::button(ui.painter(), rect);
    if response.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), radius + 2, Stroke::new(1.5, tokens.accent_ink), StrokeKind::Outside);
    }
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), ink);
    let width = galley.size().x + 24.0;
    let left = rect.center().x - width * 0.5;
    ui.painter().text(pos2(left + 8.0, rect.center().y), Align2::CENTER_CENTER, icon, theme::icon_fill(17.0), ink);
    ui.painter().galley(pos2(left + 24.0, rect.center().y - galley.size().y * 0.5), galley, ink);
    response
}

pub fn tick_box(ui: &mut Ui, on: bool, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), on, label));
    paint_tick(ui, Rect::from_center_size(rect.center(), Vec2::splat(15.0)), on, response.hovered() || response.has_focus());
    response
}

fn paint_tick(ui: &Ui, rect: Rect, on: bool, hot: bool) {
    let tokens = t();
    let painter = ui.painter();
    let edge = if on || hot { tokens.accent } else { tokens.field_border };
    painter.rect(rect, 4, if on { tokens.accent } else { tokens.field }, Stroke::new(1.2, edge), StrokeKind::Inside);
    if on {
        let at = |x: f32, y: f32| rect.lerp_inside(vec2(x, y));
        painter.add(Shape::line(vec![at(0.24, 0.52), at(0.43, 0.70), at(0.77, 0.32)], Stroke::new(1.9, tokens.on_accent)));
    }
}

/// A switch with its label at the left and an optional note under it.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str, note: &str) -> Response {
    let tokens = t();
    let width = ui.available_width();
    let text_width = width - 48.0;
    let title = ui.painter().layout(label.to_owned(), theme::body(13.0), tokens.text, text_width);
    let note = (!note.is_empty()).then(|| ui.painter().layout(note.to_owned(), theme::body(11.5), tokens.dim, text_width));
    let height = title.size().y + note.as_ref().map_or(0.0, |n| n.size().y + 1.0) + 6.0;
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height.max(26.0)), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), *on, label));
    let mut y = rect.top() + 3.0;
    let title_height = title.size().y;
    ui.painter().galley(pos2(rect.left(), y), title, tokens.text);
    y += title_height + 1.0;
    if let Some(note) = note {
        ui.painter().galley(pos2(rect.left(), y), note, tokens.dim);
    }
    let shift = ui.ctx().animate_bool_responsive(response.id, *on);
    if theme::is_spaceballs() {
        // Chunky 1980s console rocker switch with recessed bezel and glowing phosphor indicator.
        let track = Rect::from_center_size(pos2(rect.right() - 19.0, rect.top() + 3.0 + title_height * 0.5), vec2(36.0, 18.0));
        let edge = mix(tokens.border, tokens.good, shift * 0.75);
        ui.painter().rect(track, 2.0, tokens.field, Stroke::new(1.2, edge), StrokeKind::Inside);
        if response.has_focus() {
            ui.painter().rect_stroke(track.expand(2.0), 3.0, Stroke::new(1.5, tokens.accent_ink), StrokeKind::Outside);
        }
        // Subtle recessed OFF / ON indicator pips inside the housing.
        ui.painter().circle_filled(pos2(track.left() + 6.0, track.center().y), 2.0, mix(tokens.dim.gamma_multiply(0.35), tokens.good, shift));
        let cap_x = egui::lerp(track.left() + 2.0..=track.right() - 18.0, shift);
        let cap = Rect::from_min_size(pos2(cap_x, track.top() + 2.0), vec2(16.0, 14.0));
        let cap_fill = mix(tokens.raised, mix(tokens.raised, tokens.accent, 0.35), shift);
        ui.painter().rect(cap, 1.5, cap_fill, Stroke::new(1.0, mix(tokens.border, tokens.accent, shift * 0.7)), StrokeKind::Inside);
        ui.painter().hline(cap.left() + 1.5..=cap.right() - 1.5, cap.top() + 1.2, Stroke::new(1.0, Color32::from_white_alpha(65)));
        ui.painter().hline(cap.left() + 1.5..=cap.right() - 1.5, cap.bottom() - 1.2, Stroke::new(1.2, Color32::from_black_alpha(110)));
        // Glowing phosphor-green LED bar in center of the rocker cap when ON.
        let led = Rect::from_center_size(cap.center(), vec2(3.0, 7.0));
        ui.painter().rect_filled(led, 1.0, mix(tokens.dim.gamma_multiply(0.45), tokens.good, shift));
    } else {
        let track = Rect::from_center_size(pos2(rect.right() - 17.0, rect.top() + 3.0 + title_height * 0.5), vec2(32.0, 18.0));
        let off = mix(tokens.panel, tokens.dim, 0.35);
        ui.painter().rect_filled(track, 9.0, mix(off, tokens.accent, shift));
        if response.has_focus() {
            ui.painter().rect_stroke(track.expand(2.0), 11.0, Stroke::new(1.5, tokens.accent_ink), StrokeKind::Outside);
        }
        let knob = pos2(egui::lerp(track.left() + 9.0..=track.right() - 9.0, shift), track.center().y);
        ui.painter().circle_filled(knob, 6.6, Color32::WHITE);
    }
    response
}

/// Tabs in one joined strip.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let tokens = t();
    let sb = theme::is_spaceballs();
    let radius = tokens.radius;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), tokens.control_height + 2.0), Sense::hover());
    ui.painter().rect(rect, radius, tokens.field, Stroke::new(1.0, if sb { tokens.border } else { tokens.field_border }), StrokeKind::Inside);
    let width = rect.width() / options.len() as f32;
    let mut changed = false;
    for (index, (option, label)) in options.iter().enumerate() {
        let cell = Rect::from_min_size(rect.min + vec2(width * index as f32, 0.0), vec2(width, rect.height()));
        let response = ui.interact(cell, ui.scope_id().with(("segment", *label)), Sense::click());
        let selected = *value == *option;
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, *label));
        if response.clicked() && !selected {
            *value = *option;
            changed = true;
        }
        if selected {
            let inner = cell.shrink(if sb { 2.5 } else { 3.0 });
            let ir = radius.saturating_sub(2).max(1);
            ui.painter().rect_filled(inner, ir, tokens.accent_soft);
            if sb {
                ui.painter().rect_stroke(inner, ir, Stroke::new(1.3, tokens.highlight_edge), StrokeKind::Inside);
                ui.painter().hline(inner.left() + 2.0..=inner.right() - 2.0, inner.top() + 1.2, Stroke::new(1.0, Color32::from_white_alpha(40)));
            }
        } else if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(cell.shrink(3.0), radius.saturating_sub(2).max(1), tokens.hover);
        }
        let ink = if selected { tokens.accent_ink } else { tokens.text };
        let font = if selected { theme::medium(12.5) } else { theme::body(12.5) };
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, label, font, ink);
    }
    changed
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(title).font(theme::semibold(12.0)).color(t().dim));
    ui.add_space(1.0);
}

pub fn dim(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(t().dim)).wrap())
}

pub fn chip(ui: &mut Ui, text: &str, ink: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), ink);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(12.0, 5.0), Sense::hover());
    ui.painter().rect_filled(rect, 4, mix(t().panel, ink, if t().dark { 0.18 } else { 0.12 }));
    ui.painter().galley(rect.min + vec2(6.0, 2.5), galley, ink);
    response
}

/// A ring that fills clockwise from the top.
pub fn ring(painter: &egui::Painter, center: Pos2, radius: f32, fraction: f32, color: Color32, width: f32) {
    painter.circle_stroke(center, radius, Stroke::new(width, mix(t().panel, t().dim, 0.3)));
    let steps = (64.0 * fraction).ceil() as usize;
    if steps > 0 {
        let points = (0..=steps)
            .map(|i| {
                let angle = -TAU / 4.0 + TAU * fraction * i as f32 / steps as f32;
                center + radius * vec2(angle.cos(), angle.sin())
            })
            .collect();
        painter.add(Shape::line(points, Stroke::new(width, color)));
    }
}

pub fn bar(ui: &mut Ui, fraction: f32, color: Color32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let sb = theme::is_spaceballs();
    let r = if sb { 2.0 } else { height * 0.5 };
    ui.painter().rect_filled(rect, r, if sb { t().field } else { mix(t().panel, t().dim, 0.25) });
    let mut done = rect;
    done.set_width((rect.width() * fraction).max(if fraction > 0.0 { height } else { 0.0 }));
    if sb {
        if fraction > 0.0 {
            // "They've gone to plaid!" — woven Spaceballs tartan inside a recessed cockpit gauge.
            let clip = ui.painter().with_clip_rect(done);
            clip.rect_filled(done, r, Color32::from_rgb(0x16, 0x3b, 0x26));
            let mut x = done.left();
            let mut stripe = 0usize;
            while x < done.right() {
                let w = match stripe % 4 {
                    0 => 10.0,
                    1 => 4.0,
                    2 => 8.0,
                    _ => 4.0,
                };
                let c = match stripe % 4 {
                    0 => Color32::from_rgb(0xc6, 0x28, 0x28), // tartan crimson
                    1 => Color32::from_rgb(0xf2, 0xb8, 0x24), // tartan gold
                    2 => Color32::from_rgb(0x1c, 0x4b, 0x82), // tartan navy
                    _ => Color32::from_rgb(0x2e, 0x9b, 0x57), // tartan emerald
                };
                let band = Rect::from_min_max(pos2(x, done.top()), pos2((x + w).min(done.right()), done.bottom()));
                clip.rect_filled(band, 0.0, c);
                x += w;
                stripe += 1;
            }
            // Horizontal tartan over-weave thread lines.
            let mid = done.center().y;
            clip.hline(done.x_range(), mid - height * 0.22, Stroke::new(1.2, Color32::from_rgba_unmultiplied(245, 210, 80, 150)));
            clip.hline(done.x_range(), mid + height * 0.22, Stroke::new(1.2, Color32::from_rgba_unmultiplied(220, 40, 45, 145)));
        }
        // Subtle specular glass sheen & machined steel gauge bezel.
        ui.painter().hline(rect.left() + 1.5..=rect.right() - 1.5, rect.top() + 1.4, Stroke::new(1.0, Color32::from_white_alpha(45)));
        ui.painter().rect_stroke(rect, r, Stroke::new(1.2, t().border), StrokeKind::Inside);
    } else {
        ui.painter().rect_filled(done, r, color);
    }
}

/// A drop-down over a full row.
pub fn choice<T: PartialEq + Copy>(ui: &mut Ui, id: &str, value: &mut T, options: &[(T, &str, &str)]) -> bool {
    let before = *value;
    let current = options.iter().find(|(option, ..)| option == value).map_or("", |(_, label, _)| label);
    egui::ComboBox::from_id_salt(id).width(ui.available_width()).height(420.0).selected_text(current).show_ui(ui, |ui| {
        for (option, label, note) in options {
            let mut job = egui::text::LayoutJob::default();
            job.append(label, 0.0, egui::TextFormat::simple(theme::body(13.0), t().text));
            if !note.is_empty() {
                job.append(&format!("\n{note}"), 0.0, egui::TextFormat::simple(theme::body(11.0), t().dim));
            }
            ui.selectable_value(value, *option, job);
        }
    });
    before != *value
}

/// A line of advice with an icon, in the colour of its weight.
pub fn notice(ui: &mut Ui, icon: &str, color: Color32, text: &str) {
    Frame::new().fill(mix(t().panel, color, if t().dark { 0.14 } else { 0.10 })).corner_radius(t().radius).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.label(egui::RichText::new(icon).font(theme::icon(16.0)).color(color));
            ui.add(egui::Label::new(egui::RichText::new(text).size(12.0)).wrap());
        });
    });
}

pub fn caret(open: bool) -> &'static str {
    if open { icons::CARET_DOWN } else { icons::CARET_RIGHT }
}

pub fn bytes(value: u64) -> String {
    let value = value as f64;
    match value {
        v if v >= 1e12 => format!("{:.2} TB", v / 1e12),
        v if v >= 1e9 => format!("{:.1} GB", v / 1e9),
        v if v >= 1e6 => format!("{:.0} MB", v / 1e6),
        v if v >= 1e3 => format!("{:.0} kB", v / 1e3),
        v => format!("{v:.0} B"),
    }
}

pub fn clock(duration: std::time::Duration) -> String {
    let s = duration.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "about 12 min", for times that are guesses.
pub fn about(duration: std::time::Duration) -> String {
    let s = duration.as_secs();
    match s {
        0..=59 => "less than a minute".into(),
        60..=3599 => format!("{} min", (s + 30) / 60),
        _ => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn words_for_numbers() {
        assert_eq!(bytes(32_007_831_552), "32.0 GB");
        assert_eq!(clock(Duration::from_secs(5931)), "1:38:51");
        assert_eq!(clock(Duration::from_secs(65)), "1:05");
        assert_eq!(about(Duration::from_secs(725)), "12 min");
    }
}
