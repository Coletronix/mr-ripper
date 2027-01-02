//! Every rip of this session: running, waiting and finished.
use super::{column, disc};
use crate::app::{App, Place};
use crate::kit::{self, bytes, caret, card, clock};
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Label, Layout, Sense, Ui, vec2};
use mrr_core::{DiscKind, LogLevel, TrackVerification};
use mrr_engine::job::{Job, Phase, Work};

pub fn show(app: &mut App, ui: &mut Ui) {
    let jobs = app.state.queue.jobs();
    column(ui, "rips", 860.0, |ui| {
        kit::heading(ui, "Rips", 22.0, |ui| {
            if jobs.iter().any(|job| job.state().phase.is_over()) && kit::link(ui, "Clear finished").clicked() {
                app.state.queue.clear_finished();
            }
        });
        ui.add_space(6.0);
        if jobs.is_empty() {
            card(ui, |ui| {
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Nothing has been ripped yet").font(theme::semibold(14.0)));
                kit::dim(ui, "Pick a disc on the left and press Rip. Several can wait here; each drive works through its own.");
                if kit::link(ui, "Go to the disc").clicked() {
                    app.place = Place::Disc;
                }
                ui.add_space(6.0);
            });
        }
        ui.spacing_mut().item_spacing.y = 10.0;
        for job in jobs.iter().rev() {
            ui.push_id(job.id, |ui| entry(app, ui, job));
        }
    });
}

fn entry(app: &mut App, ui: &mut Ui, job: &Job) {
    let tokens = t();
    let (phase, elapsed, files, lost) = {
        let state = job.state();
        (state.phase.clone(), state.elapsed(), state.files.clone(), state.lost_sectors())
    };
    let open = app.open_jobs.contains(&job.id);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            let (icon, color) = match &phase {
                Phase::Done if lost > 0 => (icons::WARNING_CIRCLE, tokens.warning),
                Phase::Done => (icons::CHECK_CIRCLE, tokens.good),
                Phase::Failed(_) => (icons::WARNING_CIRCLE, tokens.error),
                Phase::Cancelled => (icons::MINUS, tokens.dim),
                _ if job.spec.disc.kind == DiscKind::AudioCd => (icons::VINYL, tokens.accent),
                _ => (icons::DISC, tokens.accent),
            };
            let (rect, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icon, theme::icon_fill(26.0), color);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::icon_button_colored(ui, caret(open), if open { "Hide details" } else { "Files and log" }, tokens.dim).clicked() {
                    if open { app.open_jobs.remove(&job.id) } else { app.open_jobs.insert(job.id) };
                }
                if phase.is_over() {
                    if kit::icon_button(ui, icons::X, "Take off the list").clicked() {
                        app.state.queue.remove(job.id);
                    }
                    if phase == Phase::Done && matches!(job.spec.work, Work::Backup | Work::Iso { .. })
                        && let Some((path, _)) = files.first()
                        && kit::button(ui, icons::DOWNLOAD, "Rip from this").clicked()
                        && let Some(backup) = mrr_engine::backups::look(path)
                    {
                        app.state.open_backup(&backup);
                        app.place = Place::Disc;
                    }
                    if !files.is_empty() && kit::button(ui, icons::FOLDER_OPEN, "Show files").clicked() {
                        let folder = files.first().and_then(|f| f.0.parent()).unwrap_or(&job.spec.out_dir);
                        if let Err(error) = open::that_detached(folder) {
                            app.state.toast(LogLevel::Error, format!("{}: {error}", folder.display()));
                        }
                    }
                }
                // Last, so that a long title gets what the buttons leave.
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(Label::new(egui::RichText::new(job.spec.title()).font(theme::semibold(14.5))).truncate());
                    let size: u64 = files.iter().map(|f| f.1).sum();
                    let note = match &phase {
                        Phase::Done if size > 0 => format!("{}  ·  {} in {}", job.spec.summary(), bytes(size), clock(elapsed)),
                        Phase::Cancelled => format!("{}  ·  stopped", job.spec.summary()),
                        _ => job.spec.summary(),
                    };
                    ui.add(Label::new(egui::RichText::new(note).size(12.0).color(tokens.dim)).truncate());
                });
            });
        });
        if let Phase::Failed(reason) = &phase {
            ui.add_space(4.0);
            kit::notice(ui, icons::WARNING_CIRCLE, tokens.error, reason);
        }
        if phase == Phase::Done && lost > 0 {
            ui.add_space(4.0);
            let why = if matches!(job.spec.work, Work::Game { .. }) { " Some games have such places on purpose, as copy protection." } else { " Clean the disc and try again." };
            kit::notice(ui, icons::WARNING_CIRCLE, tokens.warning, &format!("{lost} sectors could not be read and are blank in the copy.{why}"));
        }
        if !phase.is_over() {
            ui.add_space(2.0);
            disc::progress(app, ui, job);
        }
        if open {
            details(ui, job, &files);
        }
    });
}

fn details(ui: &mut Ui, job: &Job, files: &[(std::path::PathBuf, u64)]) {
    ui.add_space(4.0);
    ui.separator();
    let state = job.state();
    if !state.tracks.is_empty() {
        let exact = state.tracks.iter().filter(|t| matches!(t.1, TrackVerification::AccurateRip { .. })).count();
        let words = format!("{exact} of {} tracks match other people's rips exactly", state.tracks.len());
        ui.horizontal(|ui| {
            let color = if exact == state.tracks.len() { t().good } else { t().dim };
            ui.label(egui::RichText::new(icons::SEAL).font(theme::icon_fill(16.0)).color(color));
            ui.label(egui::RichText::new(words).size(12.5));
        });
    }
    if !files.is_empty() {
        ui.spacing_mut().item_spacing.y = 3.0;
        for (path, size) in files.iter().take(40) {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(egui::RichText::new(bytes(*size)).size(12.0).color(t().dim));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(egui::RichText::new(path.display().to_string()).size(12.0)).truncate());
                    });
                });
            });
        }
        ui.add_space(4.0);
    }
    disc::log_lines(ui, "job log", state.log.iter(), 180.0);
}
