//! The bar under a disc: what it becomes, where it goes, and the button.
use crate::app::App;
use crate::commands::Command;
use crate::kit::{bytes, choice, elide, primary_button};
use crate::state::{RipMode, TabState};
use crate::theme::{self, t};
use crate::{icons, kit};
use eframe::egui::{self, Align, Layout, Rect, Role, Sense, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo, pos2, vec2};
use mrr_core::DiscKind;
use mrr_engine::job::Work;
use mrr_engine::settings::{AudioFormat, GameFormat, VideoFormat};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const HEIGHT: f32 = 104.0;

pub fn show(app: &mut App, ui: &mut Ui, rect: Rect) {
    let tokens = t();
    ui.painter().rect_filled(rect, 0, tokens.panel);
    if tokens.bevel {
        let p = ui.painter();
        p.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.2, egui::Color32::from_black_alpha(135)));
        p.hline(rect.x_range(), rect.top() + 1.8, Stroke::new(1.2, egui::Color32::from_white_alpha(38)));
        p.hline(rect.x_range(), rect.top() + 3.0, Stroke::new(1.0, tokens.border));
    } else {
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, tokens.border));
    }
    theme::decor::bottom_bar(ui.painter(), rect);
    let index = app.state.active;
    let Some(TabState::Ready { scan, selection }) = app.state.tab().map(|t| &t.state) else { return };
    let kind = scan.disc.kind;
    let film = scan.disc.main_title().is_some_and(|t| t.main && selection.titles.len() == 1 && selection.titles.contains(&t.id));
    let (cd, game, data) = (kind == DiscKind::AudioCd, kind == DiscKind::Game, matches!(kind, DiscKind::Data | DiscKind::Unknown));
    let count = if cd { selection.tracks.len() } else { selection.titles.len() };
    let readable = scan.disc.protection.readable;
    let size = if data { scan.disc.bytes } else { app.state.estimate(index) };
    let spec = app.state.job_spec(index, if data { RipMode::Iso } else { RipMode::Default });

    let mut row = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(26.0, 14.0))).layout(Layout::left_to_right(Align::Min)).id_salt("rip bar"));
    let ui = &mut row;
    ui.spacing_mut().item_spacing.x = 18.0;
    // What a control is at its left end, and what there is to know about it at its right.
    let caption = |ui: &mut Ui, text: &str, note: &str, ink: egui::Color32| {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
        let galley = ui.painter().layout_no_wrap(note.to_owned(), theme::body(11.5), ink);
        // In a small window the numbers matter more than the caption.
        if galley.size().x < rect.width() - 56.0 {
            ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, text, theme::body(11.5), tokens.dim);
        }
        ui.painter().galley(pos2((rect.right() - galley.size().x).max(rect.left()), rect.center().y - galley.size().y * 0.5), galley, ink);
    };
    let narrow = rect.width() < 760.0;
    if !data {
        ui.vertical(|ui| {
            ui.set_width(if narrow { 160.0 } else { 220.0 });
            ui.spacing_mut().item_spacing.y = 5.0;
            caption(ui, "Format", "", tokens.dim);
            if cd {
                let options = AudioFormat::ALL.map(|f| (f, f.label(), f.note()));
                choice(ui, "audio format", &mut app.state.settings.audio_format, &options);
            } else if game {
                let options = GameFormat::ALL.map(|f| (f, f.label(), f.note()));
                choice(ui, "game format", &mut app.state.settings.game_format, &options);
            } else {
                let options = VideoFormat::ALL.map(|f| (f, f.label(), f.note()));
                choice(ui, "video format", &mut app.state.settings.video_format, &options);
            }
        });
    }
    let button_width = if narrow { 160.0 } else { 190.0 };
    let room = ui.available_width() - button_width - 18.0;
    ui.vertical(|ui| {
        ui.set_width(room);
        let dir = if data { app.state.settings.backup_dir.clone() } else { app.state.output_dir(kind).to_owned() };
        let free = looked_up(ui, "free space", &dir, mrr_engine::space::free).flatten();
        let short = free.is_some_and(|free| size > free);
        let note = match free {
            Some(free) if short => format!("needs {}, only {} free", bytes(size), bytes(free)),
            Some(free) => format!("about {} of {} free", bytes(size), bytes(free)),
            None => format!("about {}", bytes(size)),
        };
        ui.spacing_mut().item_spacing.y = 5.0;
        caption(ui, "Save to", &note, if short { tokens.error } else { tokens.dim });
        if folder(ui, &dir.to_string_lossy()).clicked() {
            if data { app.state.pick_backup_folder(false) } else { app.state.pick_output(kind) }
        }
        let file = spec.as_ref().and_then(|spec| match &spec.work {
            Work::Video { titles, format } => titles.first().map(|t| format!("{}.{}", t.file_stem, format.extension())),
            Work::Game { name, .. } => {
                // The same name the rip will use, including a " (2)" when the folder exists.
                let folder = mrr_engine::game::folder_name(name, &spec.disc.name);
                let wanted = spec.out_dir.join(&folder);
                let path = looked_up(ui, "free folder", &wanted, mrr_engine::naming::unique_folder).unwrap_or(wanted);
                let folder = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(folder);
                Some(format!("{folder}/  (ISO + Play.bat + play.sh)"))
            }
            Work::Iso { name } => {
                let raw = if !name.trim().is_empty() {
                    name.trim()
                } else if !spec.disc.name.trim().is_empty() {
                    spec.disc.name.trim()
                } else if !spec.disc.label.trim().is_empty() {
                    spec.disc.label.trim()
                } else {
                    "Disc"
                };
                let safe = mrr_engine::naming::sanitize_component(raw);
                let wanted = spec.out_dir.join(format!("{safe}.iso"));
                let path = looked_up(ui, "free file", &wanted, mrr_engine::naming::unique_path).unwrap_or(wanted);
                let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| format!("{safe}.iso"));
                Some(file)
            }
            _ => None,
        });
        if let Some(file) = file {
            let more = if count > 1 { format!("{file}  and {} more", count - 1) } else { file };
            let galley = elide(ui, &more, theme::body(11.5), tokens.dim, room);
            let label = ui.add(egui::Label::new(galley).sense(Sense::click())).on_hover_text("Change how files are named");
            if label.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                app.settings_page = super::settings::Page::Names;
                app.place = crate::app::Place::Settings;
            }
        }
    });
    let label = match (cd, game, count) {
        _ if data => "Pull disc ISO".to_owned(),
        (_, true, _) => "Rip the game".to_owned(),
        (_, _, 0) => "Nothing ticked".to_owned(),
        (true, _, n) => format!("Rip {n} track{}", if n == 1 { "" } else { "s" }),
        (false, _, _) if film => "Rip the film".to_owned(),
        (false, _, n) => format!("Rip {n} title{}", if n == 1 { "" } else { "s" }),
    };
    // Pressing twice would only make a second copy.
    let running = spec.as_ref().is_some_and(|spec| {
        app.state.queue.jobs().iter().any(|job| job.spec.source == spec.source && job.spec.work == spec.work && job.spec.out_dir == spec.out_dir && !job.state().phase.is_over())
    });
    let label = if running { if data { "Pulling ISO" } else { "Being ripped" }.to_owned() } else { label };
    let ready = spec.is_some() && readable && !running;
    // Under the main button: pull a raw ISO or back up the whole disc.
    let other = !cd && !data && app.state.tab().is_some_and(|tab| tab.is_drive());
    let top = rect.top() + if other { 16.0 } else { 28.0 };
    let place = Rect::from_min_size(pos2(rect.right() - 26.0 - button_width, top), vec2(button_width, 44.0));
    if ui.put(place, |ui: &mut Ui| primary_button(ui, icons::DOWNLOAD, &label, place.size(), ready)).clicked() {
        if data { Command::PullIso.run(app) } else { Command::Rip.run(app) }
    }
    if other {
        let iso_label = if app.state.is_pulling_iso() { "Pulling ISO" } else { "Pull ISO" };
        let backup_label = if app.state.is_backing_up() { "Backing up" } else { "Back up" };
        let spot = Rect::from_min_size(pos2(place.left(), place.bottom() + 4.0), vec2(button_width, 26.0));
        let mut under = ui.new_child(UiBuilder::new().max_rect(spot).layout(Layout::left_to_right(Align::Center)).id_salt("back up"));
        under.spacing_mut().item_spacing.x = 8.0;
        let iso_link = under.add_enabled_ui(Command::PullIso.enabled(app), |ui| kit::link(ui, iso_label)).inner;
        if iso_link.on_hover_text("Copies every sector of the disc into a verified .iso image file.").clicked() {
            Command::PullIso.run(app);
        }
        under.label(egui::RichText::new("·").color(tokens.dim));
        let backup_link = under.add_enabled_ui(Command::Backup.enabled(app), |ui| kit::link(ui, backup_label)).inner;
        if backup_link.on_hover_text("Copies the whole disc to your computer. Rip from the copy later, without the disc.").clicked() {
            Command::Backup.run(app);
        }
    }
}

/// The output folder as a button that opens the folder chooser.
fn folder(ui: &mut Ui, path: &str) -> egui::Response {
    let tokens = t();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), tokens.control_height), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Save to {path}")));
    let hot = response.hovered() || response.has_focus();
    ui.painter().rect(rect, tokens.radius, tokens.field, Stroke::new(1.0, if hot { tokens.accent } else { tokens.field_border }), StrokeKind::Inside);
    kit::icon_text(ui, pos2(rect.left() + 17.0, rect.center().y), icons::FOLDER_OPEN, 16.0, tokens.dim);
    let galley = elide(ui, path, theme::body(13.0), tokens.text, rect.width() - 100.0);
    ui.painter().galley(pos2(rect.left() + 32.0, rect.center().y - galley.size().y * 0.5), galley, tokens.text);
    ui.painter().text(pos2(rect.right() - 12.0, rect.center().y), egui::Align2::RIGHT_CENTER, "Change", theme::medium(12.0), tokens.accent_ink);
    response.on_hover_text("Choose another folder")
}

/// What a look at the disk says about a path, asked at most every few seconds and never waited for: the disk may be on a
/// network share that went away, and every question about it then takes minutes. `None` until there is an answer.
fn looked_up<T: Clone + Send + Sync + 'static>(ui: &Ui, what: &str, path: &Path, look: fn(&Path) -> T) -> Option<T> {
    struct Answer<T> {
        asked: f64,
        busy: bool,
        value: Option<T>,
    }
    let id = egui::Id::unique(what).with(path);
    let now = ui.input(|i| i.time);
    let shared = ui.data_mut(|d| d.get_temp_mut_or_insert_with(id, || Arc::new(Mutex::new(Answer::<T> { asked: f64::MIN, busy: false, value: None }))).clone());
    let mut answer = shared.lock().unwrap_or_else(|e| e.into_inner());
    if !answer.busy && now - answer.asked > 4.0 {
        (answer.asked, answer.busy) = (now, true);
        let (shared, path, ctx) = (shared.clone(), path.to_owned(), ui.ctx().clone());
        std::thread::spawn(move || {
            let value = look(&path);
            let mut answer = shared.lock().unwrap_or_else(|e| e.into_inner());
            (answer.value, answer.busy) = (Some(value), false);
            drop(answer);
            ctx.request_repaint();
        });
    }
    answer.value.clone()
}
