//! Which film the disc holds, for its details in Jellyfin: found by itself, corrected by the user.
use crate::app::{App, Place};
use crate::kit;
use crate::state::{Lookup, TabState};
use crate::theme::t;
use crate::icons;
use eframe::egui::{self, Ui, vec2};
use mrr_engine::names::with_year;
use mrr_engine::settings::Names;

/// How many search results are offered.
const OFFERED: usize = 8;

/// One line under the film's name. Nothing at all unless films are named for Jellyfin.
pub fn line(app: &mut App, ui: &mut Ui) {
    let Some(key) = app.state.tab().map(|tab| tab.key) else { return };
    if app.state.settings.names() != Some(Names::Jellyfin) || !app.state.holds_one_film(key) {
        return;
    }
    if app.state.settings.film_database().is_none() {
        ui.horizontal(|ui| {
            kit::dim(ui, "Jellyfin details and pictures need a free key.");
            if kit::link(ui, "Set up").clicked() {
                app.settings_page = super::settings::Page::Names;
                app.place = Place::Settings;
            }
        });
        return;
    }
    app.state.look_up_once(key);
    let Some(TabState::Ready { selection, .. }) = app.state.tab().map(|tab| &tab.state) else { return };
    let known = selection.film.as_ref().map(|film| with_year(&film.title, film.year()));
    let (icon, color, text) = match (&known, &selection.lookup) {
        (_, Lookup::Idle | Lookup::Searching) => (None, t().dim, "Looking up the film's details".to_owned()),
        (Some(film), _) => (Some(icons::CHECK_CIRCLE), t().good, format!("{film}, with details and pictures")),
        (None, Lookup::Failed(reason)) => (Some(icons::WARNING), t().warning, reason.clone()),
        (None, Lookup::Found(found)) if found.is_empty() => (Some(icons::INFO), t().dim, "TMDB knows no film of this name".to_owned()),
        (None, Lookup::Found(_)) => (Some(icons::INFO), t().warning, "Which film is this?".to_owned()),
    };
    let found = if let Lookup::Found(found) = &selection.lookup { found.clone() } else { Vec::new() };
    let mut chosen = None;
    let (mut search, mut forget) = (false, false);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let Some(icon) = icon else {
            ui.add(egui::Spinner::new().size(13.0));
            kit::dim(ui, text);
            return;
        };
        let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
        kit::icon_text(ui, rect.center(), icon, 15.0, color);
        ui.add(egui::Label::new(egui::RichText::new(text).size(12.5)).truncate());
        let menu = kit::link(ui, if known.is_some() { "Not this one?" } else { "Choose" });
        egui::Popup::menu(&menu).show(|ui| {
            for candidate in found.iter().take(OFFERED) {
                if ui.button(with_year(&candidate.title, &candidate.year)).clicked() {
                    chosen = Some(candidate.tmdb);
                }
            }
            if !found.is_empty() {
                ui.separator();
            }
            search = ui.button("Search for the name and year above").clicked();
            forget = known.is_some() && ui.button("Leave the details out").clicked();
        });
    });
    if let Some(id) = chosen {
        app.state.choose_film(key, id);
    }
    if search {
        app.state.look_up_film(key);
    }
    if forget && let Some(TabState::Ready { selection, .. }) = app.state.tab_mut().map(|tab| &mut tab.state) {
        selection.film = None;
    }
}

/// The key, where films' names are chosen.
pub fn key(app: &mut App, ui: &mut Ui) {
    kit::section(ui, "Film details and pictures for Jellyfin");
    kit::dim(ui, "Writes movie.nfo, poster, background and logo beside each film, and fills in its year. They come from The Movie Database (TMDB), which gives everyone a free key. Only the film's name and year are sent, with your key.");
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 100.0).min(460.0);
        let field = egui::TextEdit::singleline(&mut app.state.settings.tmdb_key).password(true).hint_text("Paste your TMDB key").desired_width(width);
        if ui.add(field).changed() {
            app.state.film_key_changed();
        }
        let some = !app.state.settings.tmdb_key.trim().is_empty();
        if ui.add_enabled_ui(some && !app.state.film_key.busy, |ui| kit::button(ui, icons::KEY, "Check")).inner.clicked() {
            app.state.check_film_key();
        }
    });
    match &app.state.film_key.answer {
        Some(Ok(())) => {
            ui.label(egui::RichText::new("The key works.").size(12.0).color(t().good));
        }
        Some(Err(reason)) => {
            ui.label(egui::RichText::new(reason).size(12.0).color(t().error));
        }
        None => {}
    }
    if kit::link(ui, "Get a free key at themoviedb.org").clicked()
        && let Err(error) = open::that_detached(mrr_engine::film::KEY_PAGE)
    {
        app.state.toast(mrr_core::LogLevel::Error, format!("{}: {error}", mrr_engine::film::KEY_PAGE));
    }
    kit::dim(ui, mrr_engine::film::NOTICE);
}
