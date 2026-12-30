//! Copies of whole discs, and the way to rip from them.
use super::column;
use crate::app::{App, Place};
use crate::kit::{self, bytes, card};
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Label, Layout, Sense, Ui, vec2};
use mrr_core::LogLevel;
use mrr_engine::backups::Backup;
use mrr_engine::names::with_year;
use std::path::Path;

/// More than this many are easier to search than to scroll.
const MANY: usize = 8;

pub fn show(app: &mut App, ui: &mut Ui) {
    let folders = app.state.backups.take();
    let lbl = theme::labels();
    column(ui, "backups", 860.0, |ui| {
        kit::heading(ui, &lbl.backups, 22.0, |ui| {
            if folders.is_some() && kit::icon_button(ui, icons::REFRESH, "Look again").clicked() {
                app.state.find_backups();
            }
        });
        kit::dim(ui, &lbl.backups_subtitle);
        ui.add_space(6.0);
        ui.spacing_mut().item_spacing.y = 10.0;
        match &folders {
            None => waiting(ui),
            Some(folders) => {
                let all: Vec<&Backup> = folders.iter().filter_map(|folder| folder.found.as_ref().ok()).flatten().collect();
                list(app, ui, &all);
            }
        }
        places(app, ui, folders.as_deref().unwrap_or_default());
    });
    if app.state.backups.is_none() {
        app.state.backups = folders;
    }
}

fn waiting(ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.spinner();
        kit::dim(ui, "Looking for backups");
    });
}

fn list(app: &mut App, ui: &mut Ui, all: &[&Backup]) {
    if all.is_empty() {
        let lbl = theme::labels();
        card(ui, |ui| {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(&lbl.backups_empty_heading).font(theme::semibold(14.0)));
            kit::dim(ui, "Put a film disc in and press “Back up disc”, under the Rip button. Backups made with MakeMKV work too: add their folder below.");
            ui.add_space(6.0);
        });
        return;
    }
    let id = ui.scope_id().with("search");
    let mut search = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    if all.len() > MANY {
        if ui.add(egui::TextEdit::singleline(&mut search).hint_text(format!("Search {} backups", all.len())).desired_width(f32::INFINITY)).changed() {
            ui.data_mut(|d| d.insert_temp(id, search.clone()));
        }
    } else {
        search.clear();
    }
    let wanted = search.trim().to_lowercase();
    let shown: Vec<_> = all.iter().filter(|b| wanted.is_empty() || b.name.to_lowercase().contains(&wanted) || b.path.to_string_lossy().to_lowercase().contains(&wanted)).collect();
    if shown.is_empty() {
        kit::dim(ui, "None has that name.");
        return;
    }
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        for (index, backup) in shown.into_iter().enumerate() {
            if index > 0 {
                ui.separator();
            }
            ui.push_id(&backup.path, |ui| entry(app, ui, backup));
        }
    });
}

fn entry(app: &mut App, ui: &mut Ui, backup: &Backup) {
    let tokens = t();
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(32.0, 38.0), Sense::hover());
        kit::icon_text(ui, rect.center(), icons::DISC, 23.0, tokens.accent);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if kit::icon_button_colored(ui, icons::FOLDER_OPEN, "Show in its folder", tokens.dim).clicked() {
                show_folder(app, backup.path.parent().unwrap_or(&backup.path));
            }
            if kit::button(ui, icons::DOWNLOAD, "Rip from this").clicked() {
                app.state.open_backup(backup);
                app.place = Place::Disc;
            }
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(3.0);
                ui.add(Label::new(egui::RichText::new(with_year(&backup.name, &backup.year)).font(theme::semibold(13.5))).truncate())
                    .on_hover_text(backup.path.display().to_string());
                ui.label(egui::RichText::new(format!("{}  ·  {}", backup.kind.label(), bytes(backup.bytes))).size(12.0).color(tokens.dim));
            });
        });
    });
}

fn show_folder(app: &mut App, folder: &Path) {
    if let Err(error) = open::that_detached(folder) {
        app.state.toast(LogLevel::Error, format!("{}: {error}", folder.display()));
    }
}

/// Where backups go and where else they are looked for.
fn places(app: &mut App, ui: &mut Ui, folders: &[crate::state::Folder]) {
    // The own folder is made with the first backup; until then it is no trouble that it is not there.
    let own = app.state.settings.backup_dir.clone();
    let trouble = |path: &Path| folders.iter().find(|f| f.path == path && (path != own || path.exists())).and_then(|f| f.found.as_ref().err()).cloned();
    let row = |ui: &mut Ui, path: &Path, note: &str, buttons: &mut dyn FnMut(&mut Ui)| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                buttons(ui);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(Label::new(egui::RichText::new(path.display().to_string()).size(13.0)).truncate());
                    match trouble(path) {
                        Some(reason) => ui.label(egui::RichText::new(format!("Cannot be opened: {reason}")).size(11.5).color(t().error)),
                        None => kit::dim(ui, note),
                    };
                });
            });
        });
    };
    kit::heading(ui, "Folders", 15.0, |ui| {
        if kit::link(ui, "Add a folder…").clicked() {
            app.state.pick_backup_folder(true);
        }
    });
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        row(ui, &own, "New backups are saved here", &mut |ui| {
            if kit::link(ui, "Change").clicked() {
                app.state.pick_backup_folder(false);
            }
        });
        let mut drop = None;
        for (index, folder) in app.state.settings.backup_folders.iter().enumerate() {
            ui.separator();
            ui.push_id(index, |ui| {
                row(ui, folder, "Only looked into, nothing is written here", &mut |ui| {
                    if kit::icon_button_colored(ui, icons::X, "Stop looking here; the files stay", t().dim).clicked() {
                        drop = Some(index);
                    }
                });
            });
        }
        if let Some(index) = drop {
            app.state.settings.backup_folders.remove(index);
            app.state.find_backups();
        }
    });
}
