//! Which film the disc holds, for its details in Jellyfin: found by itself, corrected by the user.
use crate::app::App;
use crate::kit;
use crate::state::{Lookup, TabState};
use crate::theme::t;
use crate::icons;
use eframe::egui::{self, Ui, vec2};
use mrr_engine::names::with_year;

/// How many search results are offered.
const OFFERED: usize = 8;

/// One line under the film's name when automatic movie metadata lookup is enabled.
pub fn line(app: &mut App, ui: &mut Ui) {
    let Some(key) = app.state.tab().map(|tab| tab.key) else { return };
    if app.state.settings.film_database().is_none() || !app.state.holds_one_film(key) {
        return;
    }
    app.state.look_up_once(key);
    let Some(TabState::Ready { selection, .. }) = app.state.tab().map(|tab| &tab.state) else { return };
    let known = selection.film.as_ref().map(|film| (film, with_year(&film.title, film.year())));
    let (icon, color, text) = match (&known, &selection.lookup) {
        (_, Lookup::Idle | Lookup::Searching) => (None, t().dim, "Finding out which film this is".to_owned()),
        (Some((film, name)), _) => (
            Some(icons::CHECK_CIRCLE),
            t().good,
            if film.has_details() && film.poster.is_some() && (film.backdrop.is_some() || film.logo.is_some()) {
                format!("{name}, with details and artwork")
            } else if film.has_details() && film.poster.is_some() {
                format!("{name}, with details and poster")
            } else if film.has_details() {
                format!("{name}, with details")
            } else {
                format!("Recognised as {name}")
            },
        ),
        (None, Lookup::Failed(reason)) => (Some(icons::WARNING), t().warning, reason.clone()),
        (None, Lookup::Found(found)) if found.is_empty() => (Some(icons::INFO), t().dim, "No film of this name was found. Correct the name above, then search again.".to_owned()),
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
        let menu = kit::link(ui, if known.is_some() { "Not this one?" } else if found.is_empty() { "Search" } else { "Choose" });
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
            forget = known.is_some() && ui.button("Leave it to Jellyfin").clicked();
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

/// How films are looked up for Jellyfin, Kodi, and Emby metadata.
pub fn lookup(app: &mut App, ui: &mut Ui) {
    kit::section(ui, "Automatic movie metadata (Jellyfin, Kodi, Emby)");
    kit::switch(
        ui,
        &mut app.state.settings.film_lookup,
        "Fetch movie metadata and artwork automatically",
        "Works out of the box with no login or API key needed. Uses TMDB, with Wikidata, Wikipedia, and IMDb as fallback",
    );
    if !app.state.settings.film_lookup {
        return;
    }
    kit::dim(
        ui,
        "Fills in the film's name and year and saves movie.nfo (plot, tagline, rating, genres, directors, cast, age rating, studios, tags, trailers, IMDb/TMDB IDs) plus folder.jpg (poster), backdrop.jpg, landscape.jpg, and logo.png beside the ripped movie.",
    );
    kit::section(ui, "Custom TMDB API key (optional)");
    kit::dim(
        ui,
        "Not required. A built-in TMDB key is already included; paste your own key below only if you prefer to use your own TMDB account.",
    );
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
        && let Err(error) = open::that_detached(mrr_engine::film::tmdb::KEY_PAGE)
    {
        app.state.toast(mrr_core::LogLevel::Error, format!("{}: {error}", mrr_engine::film::tmdb::KEY_PAGE));
    }
    kit::dim(ui, mrr_engine::film::tmdb::NOTICE);
}
