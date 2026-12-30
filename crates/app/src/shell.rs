//! What surrounds the pages: the sidebar, the window's own buttons and edges, and short messages.
use crate::app::{App, Place};
use crate::commands::{self, Command};
use crate::kit::{elide, ring};
use crate::state::TabState;
use crate::theme::{self, mix, t};
use crate::{icons, kit};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Layout, Rect, ResizeDirection, Role, Sense, Stroke, StrokeKind, Ui, UiBuilder, ViewportCommand,
    WidgetInfo, pos2, vec2,
};
use mrr_core::{DiscKind, LogLevel};

pub const SIDEBAR: f32 = 236.0;
/// The strip along the top that moves the window.
pub const TOP: f32 = 40.0;

/// What a row of the sidebar shows.
struct Item<'a> {
    icon: &'a str,
    /// Drawn round the icon while something is being read.
    progress: Option<f32>,
    title: &'a str,
    note: &'a str,
    selected: bool,
    badge: Option<usize>,
    /// Room kept free at the right for a button.
    reserve: f32,
}

fn item(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, item: &Item<'_>) -> egui::Response {
    let tokens = t();
    let height = if item.note.is_empty() { 38.0 } else { 50.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let response = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, item.selected, item.title));
    let hot = response.hovered() || response.has_focus();
    let sb = theme::is_spaceballs();
    if item.selected || hot {
        let r = if sb { tokens.radius } else { 8 };
        ui.painter().rect_filled(rect, r, if item.selected { tokens.accent_soft } else { tokens.hover });
        if sb {
            let stroke = if item.selected {
                Stroke::new(1.5, tokens.highlight_edge)
            } else {
                Stroke::new(1.0, tokens.border)
            };
            ui.painter().rect_stroke(rect, r, stroke, StrokeKind::Inside);
            if item.selected {
                // Classic DVD-remote glowing selector arrow notch on the left edge.
                let notch = Rect::from_min_size(pos2(rect.left() + 2.0, rect.top() + 6.0), vec2(3.5, rect.height() - 12.0));
                ui.painter().rect_filled(notch, 1, tokens.accent);
            }
        }
    }
    let ink = if item.selected { tokens.accent_ink } else { tokens.text };
    let spot = pos2(rect.left() + 23.0, rect.center().y);
    match item.progress {
        Some(fraction) => {
            ring(ui.painter(), spot, 11.5, fraction, tokens.accent, 2.4);
            kit::icon_text(ui, spot, item.icon, 12.0, ink);
        }
        None => kit::icon_text(ui, spot, item.icon, 20.0, ink),
    }
    let room = rect.width() - 52.0 - item.reserve;
    let title = elide(ui, item.title, theme::medium(13.5), ink, room);
    if item.note.is_empty() {
        ui.painter().galley(pos2(rect.left() + 44.0, rect.center().y - title.size().y * 0.5), title, ink);
    } else {
        ui.painter().galley(pos2(rect.left() + 44.0, rect.top() + 7.0), title, ink);
        let quiet = if item.selected { mix(ink, tokens.accent_soft, 0.3) } else { tokens.dim };
        let note = elide(ui, item.note, theme::body(11.5), quiet, room);
        ui.painter().galley(pos2(rect.left() + 44.0, rect.top() + 26.0), note, quiet);
    }
    if let Some(count) = item.badge {
        let spot = pos2(rect.right() - 20.0, rect.center().y);
        ui.painter().circle_filled(spot, 10.0, tokens.accent);
        ui.painter().text(spot, Align2::CENTER_CENTER, count.to_string(), theme::semibold(11.5), tokens.on_accent);
    }
    response
}

fn label(ui: &mut Ui, text: &str) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(egui::RichText::new(text).font(theme::semibold(11.5)).color(t().dim));
    });
    ui.add_space(2.0);
}

pub fn sidebar(app: &mut App, ui: &mut Ui, rect: Rect) {
    let tokens = t();
    let lbl = theme::labels();
    let sb = theme::is_spaceballs();
    ui.painter().rect_filled(rect, 0, tokens.side);
    theme::decor::sidebar(ui.painter(), rect);
    ui.painter().vline(rect.right() - 0.5, rect.y_range(), Stroke::new(if sb { 1.5 } else { 1.0 }, tokens.border));
    move_window(ui, Rect::from_min_size(rect.min, vec2(rect.width(), if sb { 66.0 } else { 54.0 })), "side top");

    let left = rect.left() + if cfg!(target_os = "macos") { 84.0 } else if sb { 12.0 } else { 18.0 };
    if sb {
        // Vertical brushed-steel bevel highlight along sidebar seam.
        ui.painter().vline(rect.right() - 2.0, rect.y_range(), Stroke::new(1.0, Color32::from_white_alpha(18)));

        // 1980s bolted brushed-metal & putty appliance faceplate.
        let plate = Rect::from_min_max(pos2(left, rect.top() + 10.0), pos2(rect.right() - 12.0, rect.top() + 64.0));
        let metal = Color32::from_rgb(0xd8, 0xd4, 0xc8);
        let hi = Color32::from_rgb(0xf2, 0xef, 0xe6);
        let sh = Color32::from_rgb(0x6e, 0x6a, 0x60);
        let ink = Color32::from_rgb(0x16, 0x18, 0x1b);
        let sb_red = tokens.highlight_edge;
        let painter = ui.painter();
        painter.rect_filled(plate, 3, metal);
        // 3D machined plate bevel.
        painter.hline(plate.x_range(), plate.top() + 0.5, Stroke::new(1.5, hi));
        painter.vline(plate.left() + 0.5, plate.y_range(), Stroke::new(1.5, hi));
        painter.hline(plate.x_range(), plate.bottom() - 0.5, Stroke::new(1.8, sh));
        painter.vline(plate.right() - 0.5, plate.y_range(), Stroke::new(1.8, sh));
        // Classic yellow/red racing stripe across bottom of faceplate.
        let stripe = Rect::from_min_max(pos2(plate.left() + 4.0, plate.bottom() - 8.0), pos2(plate.right() - 4.0, plate.bottom() - 4.0));
        painter.rect_filled(stripe, 1, sb_red);
        painter.hline(stripe.x_range(), stripe.top() + 1.0, Stroke::new(1.5, tokens.accent));
        // Four corner Phillips-head screws.
        for corner in [
            pos2(plate.left() + 6.5, plate.top() + 6.5),
            pos2(plate.right() - 6.5, plate.top() + 6.5),
            pos2(plate.left() + 6.5, plate.bottom() - 13.0),
            pos2(plate.right() - 6.5, plate.bottom() - 13.0),
        ] {
            painter.circle_filled(corner, 2.3, Color32::from_rgb(0x9a, 0x96, 0x8c));
            painter.circle_stroke(corner, 2.3, Stroke::new(0.7, sh));
            painter.line_segment([corner - vec2(1.4, 0.0), corner + vec2(1.4, 0.0)], Stroke::new(0.7, ink));
        }
        // Mini recessed CRT disc emblem on left of faceplate.
        let disc_badge = Rect::from_min_size(pos2(plate.left() + 13.0, plate.top() + 10.0), vec2(28.0, 28.0));
        painter.rect(disc_badge, 3, Color32::from_rgb(0x08, 0x15, 0x0e), Stroke::new(1.2, Color32::from_rgb(0x2a, 0x33, 0x3d)), StrokeKind::Inside);
        painter.circle_stroke(disc_badge.center(), 8.5, Stroke::new(1.8, tokens.good));
        painter.circle_stroke(disc_badge.center(), 4.5, Stroke::new(0.8, tokens.good.gamma_multiply(0.5)));
        painter.circle_filled(disc_badge.center(), 2.2, tokens.accent);
        // Bold appliance title (elided to fit beside the LED) with offset shadow + subtitle.
        let title_room = (plate.right() - 24.0 - (disc_badge.right() + 8.0)).max(40.0);
        let title_shadow = elide(ui, &lbl.app_title, theme::semibold(15.5), sb_red, title_room);
        let title_main = elide(ui, &lbl.app_title, theme::semibold(15.5), ink, title_room);
        painter.galley(pos2(disc_badge.right() + 9.0, plate.top() + 18.0 - title_shadow.size().y * 0.5), title_shadow, sb_red);
        painter.galley(pos2(disc_badge.right() + 8.0, plate.top() + 17.0 - title_main.size().y * 0.5), title_main, ink);
        let sub = elide(ui, &lbl.app_subtitle, theme::mono(8.8), Color32::from_rgb(0x3f, 0x43, 0x4a), title_room + 10.0);
        painter.galley(pos2(disc_badge.right() + 8.0, plate.top() + 34.0 - sub.size().y * 0.5), sub, Color32::from_rgb(0x3f, 0x43, 0x4a));
        // Lit green power LED in top-right corner of faceplate.
        let led = pos2(plate.right() - 15.0, plate.top() + 18.0);
        painter.circle_filled(led, 5.0, tokens.good.gamma_multiply(0.30));
        painter.circle_filled(led, 2.8, tokens.good);
    } else {
        let badge = Rect::from_min_size(pos2(left, rect.top() + 15.0), vec2(26.0, 26.0));
        ui.painter().rect_filled(badge, 7, tokens.accent);
        ui.painter().circle_stroke(badge.center(), 7.6, Stroke::new(2.0, tokens.on_accent));
        ui.painter().circle_filled(badge.center(), 2.4, tokens.on_accent);
        ui.painter().text(pos2(badge.right() + 10.0, badge.center().y), Align2::LEFT_CENTER, &lbl.app_title, theme::semibold(15.0), tokens.text);
    }

    let inner = Rect::from_min_max(rect.min + vec2(10.0, if sb { 72.0 } else { 52.0 }), rect.max - vec2(11.0, 10.0));
    let has_sticker = !lbl.bumper_sticker.is_empty();
    let sticker_h = if has_sticker { 30.0 } else { 0.0 };
    let bottom = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 122.0), inner.max);
    let lists = Rect::from_min_max(inner.min, pos2(inner.right(), bottom.top() - 6.0 - sticker_h));
    let mut ui_lists = ui.new_child(UiBuilder::new().max_rect(lists).id_salt("sources"));
    egui::ScrollArea::vertical().id_salt("sources").auto_shrink([false, false]).show(&mut ui_lists, |ui| sources(app, ui));

    if has_sticker {
        let sticker = Rect::from_min_max(pos2(inner.left() + 4.0, bottom.top() - 28.0), pos2(inner.right() - 4.0, bottom.top() - 6.0));
        let p = ui.painter();
        p.rect(sticker, 2, Color32::from_rgb(0x11, 0x12, 0x14), Stroke::new(1.2, tokens.accent), StrokeKind::Inside);
        let text = elide(ui, &lbl.bumper_sticker, theme::mono(10.0), tokens.accent, sticker.width() - 12.0);
        p.galley(pos2(sticker.center().x - text.size().x * 0.5, sticker.center().y - text.size().y * 0.5), text, tokens.accent);
    }

    let mut ui = ui.new_child(UiBuilder::new().max_rect(bottom).id_salt("places"));
    ui.spacing_mut().item_spacing.y = 2.0;
    let running = app.state.queue.active();
    let rips = Item { icon: icons::STACK, progress: None, title: &lbl.rips, note: "", selected: app.place == Place::Rips, badge: (running > 0).then_some(running), reserve: 30.0 };
    if item(&mut ui, "rips", &rips).clicked() {
        Command::Rips.run(app);
    }
    let backups = Item { icon: icons::ARCHIVE, progress: None, title: &lbl.backups, note: "", selected: app.place == Place::Backups, badge: None, reserve: 0.0 };
    if item(&mut ui, "backups", &backups).clicked() {
        Command::Backups.run(app);
    }
    let settings = Item { icon: icons::GEAR, progress: None, title: &lbl.settings, note: "", selected: app.place == Place::Settings, badge: None, reserve: 0.0 };
    if item(&mut ui, "settings", &settings).clicked() {
        Command::Settings.run(app);
    }
}

fn sources(app: &mut App, ui: &mut Ui) {
    let lbl = theme::labels();
    ui.spacing_mut().item_spacing.y = 2.0;
    let jobs = app.state.queue.jobs();
    let mut close = None;
    for drives in [true, false] {
        let indices: Vec<usize> = (0..app.state.tabs.len()).filter(|&i| app.state.tabs[i].is_drive() == drives).collect();
        if !indices.is_empty() || drives {
            label(ui, if drives { &lbl.drives } else { &lbl.opened_from_disk });
        }
        if indices.is_empty() && drives {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                kit::dim(ui, &lbl.no_drive_connected);
            });
        }
        for index in indices {
            let tab = &app.state.tabs[index];
            let (icon, title, note) = match &tab.state {
                TabState::Ready { scan, .. } => {
                    (if scan.disc.kind == DiscKind::AudioCd { icons::VINYL } else { icons::DISC }, tab.title(), scan.disc.kind.label().to_owned())
                }
                TabState::Scanning { .. } => (icons::HOURGLASS, lbl.reading_disc.clone(), tab.label.clone()),
                TabState::Failed { .. } => (icons::WARNING, lbl.read_failed.clone(), tab.label.clone()),
                TabState::Empty { tray_open } => (
                    icons::DRIVE,
                    if *tray_open { lbl.tray_open.clone() } else { lbl.no_disc.clone() },
                    tab.label.clone(),
                ),
            };
            let job = jobs.iter().find(|job| job.spec.source == tab.source && !job.state().phase.is_over());
            let progress = job.map(|job| job.state().fraction());
            let note = match progress {
                Some(fraction) => format!("{}, {:.0}%", lbl.ripping_verb, fraction * 100.0),
                None => note,
            };
            let row = Item { icon, progress, title: &title, note: &note, selected: app.place == Place::Disc && index == app.state.active, badge: None, reserve: 30.0 };
            let response = item(ui, ("source", tab.key), &row);
            let spot = Rect::from_center_size(pos2(response.rect.right() - 20.0, response.rect.center().y), vec2(30.0, 30.0));
            let (drive, busy, empty) = (tab.is_drive(), app.state.is_reading(&tab.source), matches!(tab.state, TabState::Empty { .. }));
            let hovered = ui.rect_contains_pointer(response.rect);
            if !busy && (hovered || (drive && !empty)) {
                let (icon, tip) = if drive { (icons::EJECT, "Open or close the tray") } else { (icons::X, "Take off the list") };
                // Not `ui.put`, which would move the next row up.
                let mut corner = ui.new_child(UiBuilder::new().max_rect(spot).id_salt(("end", tab.key)));
                let hit = kit::icon_button_colored(&mut corner, icon, tip, tokens_ink(row.selected));
                if hit.clicked() {
                    if drive {
                        app.state.active = index;
                        app.state.eject();
                    } else {
                        close = Some(index);
                    }
                }
            }
            if response.clicked() {
                app.state.active = index;
                app.place = Place::Disc;
            }
        }
    }
    if let Some(index) = close {
        app.state.close_tab(index);
    }
    ui.add_space(6.0);
    let open = Item { icon: icons::PLUS, progress: None, title: "Open from disk…", note: "", selected: false, badge: None, reserve: 0.0 };
    let response = item(ui, "open", &open);
    egui::Popup::menu(&response).show(|ui| {
        commands::menu_item(app, ui, Command::OpenImage);
        commands::menu_item(app, ui, Command::OpenFolder);
    });
}

fn tokens_ink(selected: bool) -> Color32 {
    if selected { t().accent_ink } else { t().dim }
}

fn move_window(ui: &mut Ui, rect: Rect, id: &str) {
    let drag = ui.interact(rect, ui.scope_id().with(id), Sense::click_and_drag());
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    if drag.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// The empty strip over a page: moves the window and holds its buttons.
pub fn top_strip(app: &App, ui: &mut Ui, rect: Rect) {
    move_window(ui, rect, "top");
    if theme::is_spaceballs() {
        let tokens = t();
        let lbl = theme::labels();
        let painter = ui.painter();
        painter.rect_filled(rect, 0, tokens.side);
        // Machined steel top highlight & heavy bottom rail seam.
        painter.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, Color32::from_white_alpha(22)));
        painter.hline(rect.x_range(), rect.bottom() - 1.5, Stroke::new(1.0, Color32::from_black_alpha(120)));
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, tokens.border));

        let active = app.state.queue.active();
        let blink = ((ui.input(|i| i.time) * 2.4) as u64).is_multiple_of(2);
        // Chunky backlit 1980s bridge console status buttons.
        let mut x = rect.left() + 14.0;
        let lamps: [(&str, Color32, f32); 3] = [
            (&lbl.lamp_1, tokens.warning, 0.30),
            (&lbl.lamp_2, tokens.good, 0.30),
            (&lbl.lamp_3, tokens.error, if active > 0 { if blink { 0.50 } else { 0.24 } } else { 0.0 }),
        ];
        for (caption, color, glow) in lamps {
            let lit = glow > 0.0;
            let w = (caption.len() as f32 * 6.5 + 16.0).max(52.0);
            let box_r = Rect::from_min_size(pos2(x, rect.center().y - 10.0), vec2(w, 20.0));
            let fill = if lit { mix(tokens.field, color, glow) } else { tokens.field };
            let edge = if lit { color.gamma_multiply((0.55 + glow).min(1.0)) } else { tokens.border };
            painter.rect(box_r, 2, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
            painter.hline(box_r.left() + 1.5..=box_r.right() - 1.5, box_r.top() + 1.0, Stroke::new(1.0, Color32::from_white_alpha(if lit { 50 } else { 15 })));
            let text_c = if lit { mix(color, Color32::WHITE, 0.55) } else { tokens.dim.gamma_multiply(0.6) };
            painter.text(box_r.center(), Align2::CENTER_CENTER, caption, theme::mono(9.5), text_c);
            x += w + 6.0;
        }

        // Recessed phosphor-green CRT telemetry strip.
        let status = if active > 0 { &lbl.status_active } else { &lbl.status_ready };
        let readout_w = (rect.right() - 140.0 - (x + 8.0)).clamp(120.0, 320.0);
        if readout_w > 130.0 {
            let crt = Rect::from_min_size(pos2(x + 6.0, rect.center().y - 10.0), vec2(readout_w, 20.0));
            painter.rect(crt, 2, tokens.field, Stroke::new(1.0, tokens.field_border), StrokeKind::Inside);
            let galley = elide(ui, status, theme::mono(10.0), tokens.good, crt.width() - 16.0);
            painter.galley(pos2(crt.left() + 8.0, crt.center().y - galley.size().y * 0.5), galley, tokens.good);
        }
    }
    if cfg!(target_os = "macos") {
        return;
    }
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let mut row = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 0.0))).layout(Layout::right_to_left(Align::Center)).id_salt("window buttons"));
    row.spacing_mut().item_spacing.x = 2.0;
    let mut button = |icon: &str, tip: &str, danger: bool, command: ViewportCommand| {
        let (rect, response) = row.allocate_exact_size(vec2(36.0, 28.0), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, tip));
        let hot = response.hovered();
        if hot {
            row.painter().rect_filled(rect, 6, if danger { t().error } else { t().hover });
        }
        kit::icon_text(&row, rect.center(), icon, 14.0, if hot && danger { Color32::WHITE } else { t().dim });
        if response.clicked() {
            ctx.send_viewport_cmd(command);
        }
    };
    button(icons::X, "Close", true, ViewportCommand::Close);
    let (icon, tip) = if maximized { (icons::COPY, "Restore") } else { (icons::SQUARE, "Maximise") };
    button(icon, tip, false, ViewportCommand::Maximized(!maximized));
    button(icons::MINUS, "Minimise", false, ViewportCommand::Minimized(true));
}

/// Without system decorations the window has to offer its own edges to pull.
pub fn resize_edges(ui: &mut Ui, full: Rect) {
    theme::decor::window(ui.painter(), full);
    if cfg!(target_os = "macos") || ui.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)) {
        return;
    }
    ui.painter().rect_stroke(full, 0, Stroke::new(1.0, t().border), StrokeKind::Inside);
    const EDGE: f32 = 5.0;
    const CORNER: f32 = 14.0;
    let (l, r, top, b) = (full.left(), full.right(), full.top(), full.bottom());
    let edges = [
        (Rect::from_min_max(pos2(l + CORNER, top), pos2(r - CORNER, top + EDGE)), ResizeDirection::North, CursorIcon::ResizeNorth),
        (Rect::from_min_max(pos2(l + CORNER, b - EDGE), pos2(r - CORNER, b)), ResizeDirection::South, CursorIcon::ResizeSouth),
        (Rect::from_min_max(pos2(l, top + CORNER), pos2(l + EDGE, b - CORNER)), ResizeDirection::West, CursorIcon::ResizeWest),
        (Rect::from_min_max(pos2(r - EDGE, top + CORNER), pos2(r, b - CORNER)), ResizeDirection::East, CursorIcon::ResizeEast),
        (Rect::from_min_max(pos2(l, top), pos2(l + CORNER, top + EDGE)), ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest),
        (Rect::from_min_max(pos2(r - CORNER, top), pos2(r, top + EDGE)), ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast),
        (Rect::from_min_max(pos2(l, b - EDGE), pos2(l + CORNER, b)), ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest),
        (Rect::from_min_max(pos2(r - CORNER, b - EDGE), pos2(r, b)), ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast),
    ];
    for (index, (rect, direction, cursor)) in edges.into_iter().enumerate() {
        let response = ui.interact(rect, ui.scope_id().with(("edge", index)), Sense::drag()).on_hover_cursor(cursor);
        if response.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

/// Short messages that go away by themselves.
pub fn toasts(app: &mut App, ui: &mut Ui, area: Rect) {
    let now = ui.input(|i| i.time);
    app.state.toasts.retain(|toast| toast.until > now);
    let mut bottom = area.bottom() - 100.0;
    let tokens = t();
    for toast in app.state.toasts.iter().rev() {
        let (icon, color) = match toast.level {
            LogLevel::Error => (icons::WARNING_CIRCLE, tokens.error),
            LogLevel::Warning => (icons::WARNING, tokens.warning),
            _ => (icons::CHECK_CIRCLE, tokens.good),
        };
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("toasts")));
        let galley = painter.layout(toast.text.clone(), theme::body(13.0), tokens.text, 460.0);
        let size = galley.size() + vec2(50.0, 20.0);
        let fade = ((toast.until - now) as f32 / 0.4).clamp(0.0, 1.0);
        let rect = Rect::from_min_size(pos2(area.center().x - size.x * 0.5, bottom - size.y), size);
        painter.add(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha((90.0 * fade) as u8) }.as_shape(rect, 8));
        painter.rect(rect, 8, tokens.raised.gamma_multiply(fade), Stroke::new(1.0, mix(tokens.border, color, 0.5).gamma_multiply(fade)), StrokeKind::Inside);
        painter.text(pos2(rect.left() + 22.0, rect.center().y), Align2::CENTER_CENTER, icon, theme::icon_fill(17.0), color.gamma_multiply(fade));
        painter.galley(rect.min + vec2(40.0, 10.0), galley, tokens.text);
        bottom = rect.top() - 8.0;
    }
    if !app.state.toasts.is_empty() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
    }
}
