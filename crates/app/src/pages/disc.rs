//! The page of one drive or image: what it holds, and the way to rip it.
use super::{column, film, game, rip_bar, setup, titles, tracks};
use crate::app::App;
use crate::commands::{self, Command};
use crate::disc_view::{self, DiscPicture};
use crate::kit::{self, about, bar, bytes, clock, notice, primary_button};
use crate::state::TabState;
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Align2, Layout, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use mrr_core::{DiscKind, LogLevel};
use mrr_engine::job::{Job, Phase};
use mrr_engine::settings::Names;

const PICTURE: f32 = 148.0;

pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(tab) = app.state.tab() else { return no_drive(app, ui) };
    let lbl = theme::labels();
    match &tab.state {
        TabState::Empty { tray_open } => {
            let heading = if *tray_open { &lbl.empty_tray_heading } else { &lbl.empty_disc_heading };
            message(ui, 0.0, false, heading, &lbl.empty_copy, |ui| {
                commands::button(app, ui, Command::Tray);
                commands::button(app, ui, Command::OpenImage);
            });
        }
        TabState::Scanning { step, progress, cancel } => {
            let (step, fraction, cancel) = (step.clone(), progress.fraction(), cancel.clone());
            message(ui, 1.0, true, &lbl.scanning_heading, &step, |ui| {
                ui.allocate_ui(vec2(260.0, 10.0), |ui| {
                    if fraction > 0.0 {
                        bar(ui, fraction, t().accent, 6.0);
                    }
                });
                if kit::button(ui, icons::X, &lbl.stop).clicked() {
                    cancel.cancel();
                }
            });
        }
        TabState::Failed { need: Some(need), .. } => {
            let need = *need;
            column(ui, "blocked", 680.0, |ui| {
                ui.add_space(40.0);
                setup::for_disc(app, ui, need);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    commands::button(app, ui, Command::Rescan);
                    commands::button(app, ui, Command::ShowLog);
                    commands::button(app, ui, Command::Tray);
                });
            });
        }
        TabState::Failed { message: reason, .. } => {
            let reason = reason.clone();
            message(ui, 0.0, false, &lbl.failed_heading, &reason, |ui| {
                commands::button(app, ui, Command::Rescan);
                commands::button(app, ui, Command::ShowLog);
                commands::button(app, ui, Command::Tray);
            });
        }
        TabState::Ready { scan, .. } => {
            let kind = scan.disc.kind;
            let area = ui.max_rect();
            let (page, foot) = area.split_top_bottom_at_y(area.bottom() - rip_bar::HEIGHT);
            let mut body = ui.new_child(UiBuilder::new().max_rect(page).id_salt("contents"));
            column(&mut body, "disc", 940.0, |ui| {
                header(app, ui);
                ui.add_space(14.0);
                if let Some(need) = app.state.tab().and_then(|tab| crate::setup::need(&tab.state)) {
                    setup::for_disc(app, ui, need);
                    ui.add_space(14.0);
                }
                match kind {
                    DiscKind::AudioCd => tracks::show(app, ui),
                    DiscKind::Game => game::show(app, ui),
                    DiscKind::Data | DiscKind::Unknown => {
                        notice(ui, icons::INFO, t().accent_ink, "There is no film, music or game on this disc. You can pull the entire disc into a verified ISO image file.");
                    }
                    _ => titles::show(app, ui),
                }
            });
            rip_bar::show(app, ui, foot);
        }
    }
}

fn no_drive(app: &mut App, ui: &mut Ui) {
    message(ui, 0.0, false, "No drive found", "Connect a disc drive and it shows up here. Disc images and folders can be opened without one.", |ui| {
        commands::button(app, ui, Command::OpenImage);
        commands::button(app, ui, Command::OpenFolder);
    });
}

/// A page that only has one thing to say, with a disc over it and what can be done under it.
fn message(ui: &mut Ui, presence: f32, spinning: bool, title: &str, text: &str, actions: impl FnOnce(&mut Ui)) {
    let area = ui.max_rect();
    let size = (area.height() * 0.36).clamp(120.0, 260.0);
    let center = pos2(area.center().x, area.top() + area.height() * 0.32);
    let picture = DiscPicture { kind: DiscKind::Unknown, sectors: 0, selected: &[], read: &[], head: None, issues: &[], spinning, presence };
    disc_view::paint(ui.painter(), Rect::from_center_size(center, vec2(size, size)), &picture, ui.input(|i| i.time));
    if spinning || theme::is_spaceballs() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if spinning { 50 } else { 75 }));
    }
    let top = center.y + size * 0.5 + 26.0;
    ui.painter().text(pos2(center.x, top), Align2::CENTER_TOP, title, theme::semibold(20.0), t().text);
    let galley = ui.painter().layout(text.to_owned(), theme::body(13.5), t().dim, 460.0);
    let height = galley.size().y;
    ui.painter().galley(pos2(center.x - galley.size().x * 0.5, top + 32.0), galley, t().dim);
    // Buttons are centred by the width they took in the last frame.
    let id = ui.scope_id().with(("actions", title));
    let width = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(300.0);
    let row = Rect::from_min_size(pos2(center.x - width * 0.5, top + 32.0 + height + 18.0), vec2(width.max(300.0), 40.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)).id_salt("actions"));
    actions(&mut child);
    let used = child.min_rect().width();
    if (used - width).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, used));
        ui.ctx().request_repaint();
    }
}

/// The disc, its name and one sentence about what happens next.
fn header(app: &mut App, ui: &mut Ui) {
    let Some(tab) = app.state.tab() else { return };
    let source = tab.source.clone();
    let job = app.state.queue.jobs().into_iter().rfind(|job| job.spec.source == source && !job.state().phase.is_over());
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(PICTURE, PICTURE), Sense::hover());
        picture(app, ui, rect, job.as_ref());
        ui.add_space(14.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let kind = app.state.tab().and_then(|t| t.disc()).map(|d| d.kind).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(facts(app)).size(12.5).color(t().dim));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let more = kit::icon_button(ui, icons::MORE, "More");
                    egui::Popup::menu(&more).show(|ui| {
                        for command in [Command::PullIso, Command::Backup, Command::Rescan, Command::ShowLog] {
                            commands::menu_item(app, ui, command);
                        }
                    });
                    if app.state.tab().is_some_and(|tab| tab.is_drive()) {
                        commands::icon_button(app, ui, Command::Tray);
                    }
                });
            });
            match kind {
                DiscKind::AudioCd => tracks::fields(app, ui),
                DiscKind::Game => game::fields(app, ui),
                _ => titles::fields(app, ui),
            }
            if let Some(job) = &job {
                progress(app, ui, job);
            } else {
                next_step(app, ui);
            }
            film::line(app, ui);
        });
    });
}

fn facts(app: &App) -> String {
    let Some(disc) = app.state.tab().and_then(|t| t.disc()) else { return String::new() };
    let mut facts = vec![disc.kind.label().to_owned()];
    if disc.kind == DiscKind::AudioCd {
        let tracks: Vec<_> = disc.tracks.iter().filter(|t| t.audio).collect();
        facts.push(format!("{} tracks", tracks.len()));
        facts.push(clock(tracks.iter().map(|t| t.duration()).sum()));
    } else if disc.kind == DiscKind::Game {
        if let Some(info) = &disc.game {
            facts.push(info.platform.label().to_owned());
        }
        facts.push(bytes(disc.bytes));
    } else {
        facts.push(bytes(disc.bytes));
        if !disc.protection.schemes.is_empty() {
            facts.push(format!("{} protected", disc.protection.schemes.join(" and ")));
        }
        match disc.engine.as_str() {
            "makemkv" => facts.push("read with MakeMKV".into()),
            "libbluray" => facts.push("read with libbluray".into()),
            _ => {}
        }
    }
    facts.join("  ·  ")
}

fn next_step(app: &mut App, ui: &mut Ui) {
    let Some(TabState::Ready { scan, selection }) = app.state.tab().map(|t| &t.state) else { return };
    let disc = &scan.disc;
    if !disc.protection.readable {
        ui.add(egui::Label::new(egui::RichText::new("One thing is missing before this disc can be ripped.").size(13.5)).wrap());
        return;
    }
    let format = app.state.settings.video_format;
    let text = match disc.kind {
        DiscKind::AudioCd => format!("Rip makes {} files with names, tags and cover. Untick what you do not want.", app.state.settings.audio_format.label()),
        DiscKind::Game => "Press Rip the game to save a disc image and ready-to-run launchers for both Windows and Linux.".into(),
        DiscKind::Data | DiscKind::Unknown => String::new(),
        _ => {
            let main: Vec<u32> = disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).map(|t| t.id).collect();
            let picked = selection.titles.iter().copied().collect::<Vec<_>>();
            match (picked.len(), picked == main) {
                (0, _) => "Tick what you want to keep.".into(),
                (1, true) => format!("The film is picked for you. Press Rip to get it as one file: {}.", format.label()),
                (n, true) => format!("{n} episodes are picked for you. Press Rip to get one file each: {}.", format.label()),
                (1, false) => format!("One title is ticked. Rip makes one file: {}.", format.label()),
                (n, false) => format!("{n} titles are ticked. Rip makes one file each: {}.", format.label()),
            }
        }
    };
    let nameless = app.state.settings.names() == Some(Names::Jellyfin) && disc.kind.is_video() && selection.year.trim().is_empty() && !app.state.looks_up_films(selection);
    let text = if nameless { format!("{text} Add the year, so that Jellyfin finds the right film.") } else { text };
    if !text.is_empty() {
        ui.add(egui::Label::new(egui::RichText::new(text).size(13.5)).wrap());
    }
}

/// How far a running rip is, in one bar and one line.
pub fn progress(app: &mut App, ui: &mut Ui, job: &Job) {
    let sb = theme::is_spaceballs();
    let lbl = theme::labels();
    let (fraction, line, waiting) = {
        let state = job.state();
        let mut parts = vec![format!("{:.0}%", state.fraction() * 100.0), state.step.clone()];
        if state.progress.bytes_per_second > 1.0 {
            let bps = state.progress.bytes_per_second;
            let tier = match bps / 1e6 {
                s if s >= 25.0 => lbl.speed_tier_4.as_str(),
                s if s >= 10.0 => lbl.speed_tier_3.as_str(),
                s if s >= 3.0 => lbl.speed_tier_2.as_str(),
                _ => lbl.speed_tier_1.as_str(),
            };
            if tier.is_empty() {
                parts.push(format!("{}/s", bytes(bps as u64)));
            } else {
                parts.push(format!("{}/s ({tier})", bytes(bps as u64)));
            }
        }
        if let Some(left) = state.step_remaining() {
            parts.push(format!("{} left", about(left)));
        }
        (state.fraction(), parts.join("  ·  "), state.phase == Phase::Waiting)
    };
    ui.horizontal(|ui| {
        let stop_w = (lbl.stop.len() as f32 * 8.0 + 56.0).clamp(100.0, 180.0);
        let width = (ui.available_width() - stop_w).max(60.0);
        ui.allocate_ui_with_layout(vec2(width, 26.0), Layout::left_to_right(Align::Center), |ui| bar(ui, fraction, t().accent, if sb { 10.0 } else { 8.0 }));
        if kit::button(ui, icons::X, &lbl.stop).clicked() {
            job.cancel.cancel();
            app.state.toast(LogLevel::Info, format!("Stopping {}", job.spec.title()));
        }
    });
    ui.label(egui::RichText::new(if waiting { lbl.waiting_drive.clone() } else { line }).size(12.5).color(t().dim));
}

fn picture(app: &mut App, ui: &Ui, rect: Rect, job: Option<&Job>) {
    if let Some(cover) = tracks::cover(app, ui.ctx()) {
        egui::Image::new((cover.id(), rect.size())).corner_radius(8).paint_at(ui, rect);
        return;
    }
    let Some(TabState::Ready { scan, selection }) = app.state.tab().map(|t| &t.state) else { return };
    let disc = &scan.disc;
    let selected: Vec<(u64, u64)> = if matches!(disc.kind, DiscKind::Game | DiscKind::Data) && disc.sectors > 0 {
        vec![(0, disc.sectors)]
    } else {
        disc.titles
            .iter()
            .filter(|t| selection.titles.contains(&t.id))
            .flat_map(|t| t.regions.iter().copied())
            .chain(disc.tracks.iter().filter(|t| selection.tracks.contains(&t.number)).map(|t| (u64::from(t.start_lba), u64::from(t.start_lba + t.sectors))))
            .collect()
    };
    let (mut read, mut head, mut issues) = (Vec::new(), None, Vec::new());
    if let Some(job) = job {
        let state = job.state();
        head = state.progress.lba.filter(|_| state.phase == Phase::Reading);
        issues.clone_from(&state.issues);
        if let Some(head) = head {
            read = selected.iter().filter(|r| r.0 < head).map(|r| (r.0, r.1.min(head))).collect();
        }
    }
    let spinning = head.is_some();
    let picture = DiscPicture { kind: disc.kind, sectors: disc.sectors, selected: &selected, read: &read, head, issues: &issues, spinning, presence: 1.0 };
    disc_view::paint(ui.painter(), rect.shrink(4.0), &picture, ui.input(|i| i.time));
    if spinning || theme::is_spaceballs() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if spinning { 60 } else { 75 }));
    }
}

/// What the scan had to say, for when something looks wrong.
pub fn log_window(app: &mut App, ctx: &egui::Context) {
    if !app.show_log {
        return;
    }
    let Some(tab) = app.state.tab() else { return };
    let modal = egui::Modal::new(egui::Id::unique("scan log")).show(ctx, |ui| {
        ui.set_width(680.0);
        let mut close = false;
        kit::heading(ui, "Scan log", 16.0, |ui| close = kit::icon_button(ui, icons::X, "Close").clicked());
        log_lines(ui, "scan log", tab.log.iter(), 380.0);
        if primary_button(ui, icons::COPY, "Copy the log", vec2(150.0, 34.0), !tab.log.is_empty()).clicked() {
            ui.ctx().copy_text(tab.log.iter().map(|(_, line)| line.as_str()).collect::<Vec<_>>().join("\n"));
        }
        close
    });
    if modal.inner || modal.should_close() {
        app.show_log = false;
    }
}

pub fn log_lines<'a>(ui: &mut Ui, id: &str, lines: impl Iterator<Item = &'a (LogLevel, String)>, height: f32) {
    let mut lines = lines.peekable();
    if lines.peek().is_none() {
        return;
    }
    egui::Frame::new().fill(t().field).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().id_salt(id).max_height(height).auto_shrink([false, true]).stick_to_bottom(true).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (level, line) in lines {
                let color = match level {
                    LogLevel::Error => t().error,
                    LogLevel::Warning => t().warning,
                    LogLevel::Debug => t().dim,
                    LogLevel::Info => t().text,
                };
                ui.add(egui::Label::new(egui::RichText::new(line).font(theme::mono(11.5)).color(color)).wrap());
            }
        });
    });
}
