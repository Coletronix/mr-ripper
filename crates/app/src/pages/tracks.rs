//! An audio CD: the album's details and its tracks.
use crate::app::App;
use crate::commands::{self, Command};
use crate::kit::{self, card, choice, clock, tick_box};
use crate::state::TabState;
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Layout, TextEdit, TextureHandle, Ui, vec2};
use mrr_core::{TrackMeta, TrackVerification};

/// The cover of the chosen release, once decoded.
pub fn cover(app: &mut App, ctx: &egui::Context) -> Option<TextureHandle> {
    let tab = app.state.tab()?;
    let TabState::Ready { selection, .. } = &tab.state else { return None };
    let data = selection.album.cover.as_ref()?;
    let id = (selection.album.musicbrainz_release.clone(), data.len());
    app.covers
        .entry(id)
        .or_insert_with_key(|id| {
            let picture = image::load_from_memory(data).ok()?.thumbnail(512, 512).to_rgba8();
            let size = [picture.width() as usize, picture.height() as usize];
            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, picture.as_raw());
            Some(ctx.load_texture(format!("cover {id:?}"), pixels, egui::TextureOptions::LINEAR))
        })
        .clone()
}

pub fn fields(app: &mut App, ui: &mut Ui) {
    let key = app.state.tab().map(|t| t.key).unwrap_or_default();
    let Some(TabState::Ready { scan, selection }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
    let album = &mut selection.album;
    ui.add(TextEdit::singleline(&mut album.title).font(theme::semibold(19.0)).hint_text("Album").desired_width(ui.available_width().min(560.0) - 16.0));
    ui.horizontal(|ui| {
        // In a small window all three give way, so that the last one is not cut off.
        let room = ui.available_width() - 2.0 * ui.spacing().item_spacing.x;
        let (date, genre) = if room < 464.0 { (102.0, 106.0) } else { (104.0, 130.0) };
        ui.add(TextEdit::singleline(&mut album.artist).hint_text("Artist").desired_width((room - date - genre).clamp(90.0, 230.0)));
        ui.add(TextEdit::singleline(&mut album.date).hint_text("Year").desired_width(date));
        ui.add(TextEdit::singleline(&mut album.genre).hint_text("Genre").desired_width(genre));
    });
    if scan.albums.len() > 1 {
        let labels: Vec<String> = scan
            .albums
            .iter()
            .map(|a| [a.title.as_str(), &a.date, &a.country, &a.label].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", "))
            .collect();
        let options: Vec<(usize, &str, &str)> = labels.iter().enumerate().map(|(i, l)| (i, l.as_str(), "")).collect();
        let mut index = selection.album_index;
        ui.horizontal(|ui| {
            kit::dim(ui, "Release");
            ui.set_max_width(440.0);
            if choice(ui, "release", &mut index, &options) {
                selection.album_index = index;
                selection.album = scan.albums[index].clone();
            }
        });
        if index != 0 && selection.album.cover.is_none() {
            app.state.fetch_cover(key, index);
        }
    }
}

fn verdict(status: &TrackVerification) -> (&'static str, egui::Color32) {
    let tokens = t();
    match status {
        TrackVerification::AccurateRip { .. } => (icons::SEAL, tokens.good),
        TrackVerification::TestAndCopy => (icons::CHECK_CIRCLE, tokens.good),
        TrackVerification::ReadOnce => (icons::CHECK, tokens.dim),
        TrackVerification::Mismatch => (icons::WARNING, tokens.warning),
        TrackVerification::Errors { .. } => (icons::WARNING_CIRCLE, tokens.error),
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    kit::heading(ui, "Tracks", 15.0, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        commands::link(app, ui, Command::PickNone);
        commands::link(app, ui, Command::PickAll);
    });
    let source = app.state.tab().map(|t| t.source.clone());
    let results = app.state.queue.jobs().iter().rfind(|j| Some(&j.spec.source) == source.as_ref()).map(|j| j.state().tracks.clone()).unwrap_or_default();
    let Some(TabState::Ready { scan, selection }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        for track in &scan.disc.tracks {
            ui.push_id(track.number, |ui| {
                ui.horizontal(|ui| {
                    let on = selection.tracks.contains(&track.number);
                    if !track.audio {
                        ui.add_space(26.0);
                        kit::dim(ui, format!("{}   Data for computers, not music", track.number));
                        return;
                    }
                    if tick_box(ui, on, &format!("Track {}", track.number)).clicked() && !selection.tracks.remove(&track.number) {
                        selection.tracks.insert(track.number);
                    }
                    ui.allocate_ui_with_layout(vec2(24.0, 28.0), Layout::right_to_left(Align::Center), |ui| {
                        ui.label(egui::RichText::new(track.number.to_string()).size(12.5).color(t().dim));
                    });
                    let album = &mut selection.album;
                    if !album.tracks.iter().any(|m| m.number == track.number) {
                        album.tracks.push(TrackMeta { number: track.number, title: track.title.clone(), ..Default::default() });
                    }
                    let Some(meta) = album.tracks.iter_mut().find(|m| m.number == track.number) else { return };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let slot = vec2(24.0, 28.0);
                        ui.allocate_ui_with_layout(slot, Layout::right_to_left(Align::Center), |ui| {
                            if let Some((_, status)) = results.iter().find(|(number, _)| *number == track.number) {
                                let (icon, color) = verdict(status);
                                ui.label(egui::RichText::new(icon).font(theme::icon_fill(17.0)).color(color)).on_hover_text(status.words());
                            }
                        });
                        ui.allocate_ui_with_layout(vec2(48.0, 28.0), Layout::right_to_left(Align::Center), |ui| {
                            ui.label(egui::RichText::new(clock(track.duration())).size(12.5).color(t().dim));
                        });
                        let hint = format!("Track {:02}", track.number);
                        let color = if on { t().text } else { t().dim };
                        let edit = TextEdit::singleline(&mut meta.title).hint_text(hint).text_color(color).background_color(egui::Color32::TRANSPARENT);
                        ui.add_sized(vec2(ui.available_width(), 28.0), edit);
                    });
                });
            });
        }
    });
}
