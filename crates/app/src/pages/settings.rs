//! Choices that hold for every disc.
use super::column;
use crate::app::App;
use crate::{icons, pages};
use crate::kit::{self, card, choice, dim, icon_button, section, segmented, switch};
use crate::theme::{self, ACCENTS, mix, t};
use eframe::egui::{self, Align, Align2, Layout, Rect, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2};
use mrr_core::{Disc, DiscKind, LogLevel, Title};
use mrr_engine::names;
use mrr_engine::settings::{CdMode, EngineChoice, Names, Settings};
use mrr_engine::setup::{self, Part};
use mrr_engine::tools::Tool;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    General,
    Video,
    Music,
    Names,
    Tools,
    About,
}

const PAGES: [(Page, &str); 6] = [
    (Page::General, "General"),
    (Page::Video, "Video"),
    (Page::Music, "Music"),
    (Page::Names, "File names"),
    (Page::Tools, "Tools"),
    (Page::About, "About"),
];

impl Page {
    pub fn named(name: &str) -> Self {
        PAGES.iter().find(|(_, label)| label.eq_ignore_ascii_case(name)).map_or(Self::General, |p| p.0)
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    column(ui, "settings", 680.0, |ui| {
        kit::heading(ui, &theme::labels().settings, 22.0, |_| {});
        ui.add_space(4.0);
        segmented(ui, &mut app.settings_page, &PAGES);
        ui.add_space(8.0);
        card(ui, |ui| match app.settings_page {
            Page::General => general(app, ui),
            Page::Video => video(ui, &mut app.state.settings),
            Page::Music => music(app, ui),
            Page::Names => names(app, ui),
            Page::Tools => tools(app, ui),
            Page::About => about(ui),
        });
    });
}

fn general(app: &mut App, ui: &mut Ui) {
    section(ui, "When a disc goes in");
    switch(ui, &mut app.state.settings.auto_rip, "Rip it right away", "Starts with the suggested titles as soon as the disc has been read. Good for a stack of discs.");
    switch(ui, &mut app.state.settings.eject_when_done, "Open the tray when finished", "Ejects the disc once all output files are written and saved");
    appearance(app, ui);
}

fn languages(ui: &mut Ui, id: &str, value: &mut Vec<String>) {
    // The text is kept while it is typed, so a half-written code is not thrown away.
    let id = ui.scope_id().with(id);
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| value.join(", "));
    let response = ui.add(egui::TextEdit::singleline(&mut text).hint_text("Every language").desired_width(ui.available_width()));
    if response.changed() {
        *value = text.split([',', ' ']).filter(|c| (2..=3).contains(&c.len())).map(str::to_owned).collect();
    }
    // Asked before the data is locked: both take the same lock.
    let focused = response.has_focus();
    ui.data_mut(|d| {
        if focused {
            d.insert_temp(id, text);
        } else {
            d.remove::<String>(id);
        }
    });
    if !value.is_empty() {
        let names: Vec<String> = value.iter().map(|code| mrr_core::lang::name(code)).collect();
        dim(ui, names.join(", "));
    }
}

fn video(ui: &mut Ui, settings: &mut Settings) {
    section(ui, "Audio languages to keep");
    languages(ui, "audio languages", &mut settings.audio_languages);
    section(ui, "Subtitle languages to keep");
    languages(ui, "subtitle languages", &mut settings.subtitle_languages);
    dim(ui, "Codes such as en, fr, ja. The first audio track of a title is always kept.");
    ui.add_space(6.0);
    switch(ui, &mut settings.keep_commentary, "Keep commentary tracks", "");
    section(ui, "Hide titles shorter than");
    ui.add(egui::Slider::new(&mut settings.min_title_seconds, 0..=1200).step_by(10.0).suffix(" s"));
    section(ui, "Encoding quality");
    let mut custom = settings.video_quality.is_some();
    if switch(ui, &mut custom, "Set the quality by hand", "Otherwise a good value for the chosen codec is used").changed() {
        settings.video_quality = custom.then_some(20);
    }
    if let Some(quality) = &mut settings.video_quality {
        ui.add(egui::Slider::new(quality, 10..=40).text("lower is better and larger"));
    }
    section(ui, "Reading engine for video discs");
    let options = [
        (EngineChoice::Auto, "Automatic", "Built-in reader first, MakeMKV when the disc needs it"),
        (EngineChoice::Native, "Built in", "Never start MakeMKV"),
        (EngineChoice::MakeMkv, "MakeMKV", "Always use MakeMKV for video discs"),
    ];
    choice(ui, "engine", &mut settings.engine, &options);
}

fn music(app: &mut App, ui: &mut Ui) {
    let settings = &mut app.state.settings;
    section(ui, "Album details");
    switch(ui, &mut settings.online_metadata, "Look up discs on MusicBrainz", "Sends the disc's track layout, nothing about you");
    switch(ui, &mut settings.accurate_rip, "Check rips with AccurateRip", "Compares checksums with other people's rips");
    section(ui, "Reading");
    segmented(ui, &mut settings.cd_mode, &[(CdMode::Fast, "Fast"), (CdMode::Secure, "Secure"), (CdMode::Paranoid, "Paranoid")]);
    dim(ui, match settings.cd_mode {
        CdMode::Fast => "Reads everything once. For discs in good shape.",
        CdMode::Secure => "Re-reads anything doubtful until it agrees.",
        CdMode::Paranoid => "Reads everything twice and compares. Slow, for scratched discs.",
    });
    section(ui, "Files beside the music");
    switch(ui, &mut settings.write_cue, "Cue sheet", "Lets players and burners rebuild the disc");
    switch(ui, &mut settings.write_log, "Rip log", "Proof of how each track was read");
    section(ui, "Read offset");
    dim(ui, "Drives start reading a few samples early or late. With the right offset, rips can match AccurateRip. Look your drive up at accuraterip.com/driveoffsets.htm.");
    let models: Vec<String> = app.state.tabs.iter().filter(|tab| tab.is_drive() && !tab.model.is_empty()).map(|tab| tab.model.clone()).collect();
    if models.is_empty() {
        dim(ui, "No drive is connected.");
    }
    for model in models {
        ui.horizontal(|ui| {
            let mut offset = settings.drive_offsets.get(&model).copied().unwrap_or(0);
            if ui.add(egui::DragValue::new(&mut offset).range(-2939..=2939).suffix(" samples")).changed() {
                settings.drive_offsets.insert(model.clone(), offset);
            }
            ui.label(&model);
        });
    }
}

fn names(app: &mut App, ui: &mut Ui) {
    let settings = &mut app.state.settings;
    let defaults = Settings::default();
    let wide = |ui: &mut Ui, text: &mut String, default: &str| {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(text).font(theme::mono(12.5)).desired_width(ui.available_width() - 46.0));
            if text != default && icon_button(ui, icons::UNDO, "Back to the default").clicked() {
                *text = default.to_owned();
            }
        });
    };
    section(ui, "Name films for");
    let mut names = settings.names();
    if segmented(ui, &mut names, &[(Some(Names::Plain), "Any player"), (Some(Names::Jellyfin), "Jellyfin")])
        && let Some(names) = names
    {
        settings.movie_template = names.film().into();
    }
    let film = Title { main: true, ..Default::default() };
    let disc = |kind| Disc { kind, ..Default::default() };
    let show = |disc: &Disc, titles: &[&Title]| names::video_stems(settings, disc, titles, "Some Film", "2018");
    let mut examples = show(&disc(DiscKind::Dvd), &[&film, &Title::default()]);
    if names != Some(Names::Plain) {
        examples.insert(1, show(&disc(DiscKind::BluRay), &[&film]).remove(0));
    }
    for example in examples {
        ui.label(egui::RichText::new(format!("{example}.{}", settings.video_format.extension())).font(theme::mono(11.5)).color(t().dim));
    }
    match names {
        Some(Names::Jellyfin) => {
            dim(ui, "Copy the film's folder into Jellyfin's movies folder. A DVD and a Blu-ray of the same film show up as two versions, extras under the film.");
        }
        Some(Names::Plain) => {}
        None => {
            dim(ui, "These are your own names, as written below.");
        }
    }
    // Only Jellyfin naming looks films up: other layouts send nothing online.
    if names == Some(Names::Jellyfin) {
        super::film::lookup(app, ui);
    }
    let settings = &mut app.state.settings;
    section(ui, "Films");
    wide(ui, &mut settings.movie_template, &defaults.movie_template);
    section(ui, "Several titles from one disc");
    wide(ui, &mut settings.episode_template, &defaults.episode_template);
    section(ui, "Extras ripped together with the film");
    wide(ui, &mut settings.extra_template, &defaults.extra_template);
    dim(ui, "{name}  {film}  {year}  {source}  {title}  {title_no:02}  {label}  {kind}");
    section(ui, "Music");
    wide(ui, &mut settings.music_template, &defaults.music_template);
    dim(ui, "{artist}  {album}  {track:02}  {title}  {track_artist}  {year}  {genre}  {disc}");
    ui.add_space(6.0);
    dim(ui, "A slash makes a folder. Characters that some systems do not allow in file names are replaced. Files that exist are never overwritten.");
}

fn appearance(app: &mut App, ui: &mut Ui) {
    let tokens = t();
    section(ui, "Theme");
    let mut system = app.looks.theme == "system";
    if switch(ui, &mut system, "Follow the system", "Light by day and dark by night, if your desktop does that").changed() {
        app.looks.theme = if system { "system" } else if tokens.dark { "dark" } else { "light" }.into();
    }
    switch(
        ui,
        &mut app.looks.theme_labels,
        "Use theme's custom labels",
        "Let themes rename buttons and sections (for example Spaceballs' “Ludicrous Rip!” and “MR. DVD”). Off keeps Mr. Ripper's standard names.",
    );
    ui.add_space(4.0);
    let themes = theme::library::list();
    let width = (ui.available_width() - 20.0) / 3.0;
    egui::Grid::new("themes").spacing(vec2(10.0, 10.0)).show(ui, |ui| {
        for (index, entry) in themes.iter().enumerate() {
            let (rect, mut response) = ui.allocate_exact_size(vec2(width, 96.0), Sense::click());
            let on = app.looks.theme == entry.id;
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, &entry.name));
            let look = theme::resolve(&entry.id, app.looks.accent);
            let picture = Rect::from_min_size(rect.min, vec2(width, 72.0));
            let painter = ui.painter();
            painter.rect_filled(picture, 7, look.base);
            let side = Rect::from_min_size(picture.min, vec2(width * 0.28, 72.0));
            painter.rect_filled(side, egui::CornerRadius { nw: 7, sw: 7, ne: 0, se: 0 }, look.side);
            for line in 0..3 {
                let y = side.top() + 16.0 + line as f32 * 11.0;
                painter.hline(side.left() + 8.0..=side.right() - 8.0, y, Stroke::new(3.0, if line == 0 { look.accent } else { mix(look.dim, look.side, 0.5) }));
            }
            let pane = Rect::from_min_max(pos2(side.right() + 9.0, picture.top() + 11.0), picture.max - vec2(9.0, 26.0));
            painter.rect(pane, 4, look.panel, Stroke::new(1.0, look.border), StrokeKind::Inside);
            if look.spaceballs {
                // Mini 1980s console faceplate + stripe + porthole radar scope + framed launch switch.
                let plate = Rect::from_min_size(side.min + vec2(4.0, 4.0), vec2(side.width() - 8.0, 9.0));
                painter.rect_filled(plate, 1, egui::Color32::from_rgb(0xd8, 0xd4, 0xc8));
                painter.hline(plate.left() + 1.0..=plate.right() - 1.0, plate.bottom() - 1.5, Stroke::new(1.5, look.highlight_edge));
                let sticker = Rect::from_min_max(pos2(side.left() + 4.0, side.bottom() - 12.0), pos2(side.right() - 4.0, side.bottom() - 6.0));
                painter.rect(sticker, 1, egui::Color32::from_rgb(0x11, 0x12, 0x14), Stroke::new(0.8, look.accent), StrokeKind::Inside);
                let radar = pos2(pane.left() + 14.0, pane.center().y);
                painter.circle_filled(radar, 9.5, egui::Color32::from_rgb(0x3a, 0x45, 0x54));
                painter.circle_filled(radar, 7.5, egui::Color32::from_rgb(0x05, 0x14, 0x0b));
                painter.circle_stroke(radar, 7.5, Stroke::new(0.9, look.good));
                painter.line_segment([radar, radar + vec2(5.2, -4.2)], Stroke::new(1.2, look.good));
                painter.hline(pane.left() + 28.0..=pane.right() - 10.0, pane.top() + 12.0, Stroke::new(3.0, look.text));
                painter.hline(pane.left() + 28.0..=pane.right() - 24.0, pane.top() + 22.0, Stroke::new(3.0, look.dim));
                let btn = Rect::from_min_max(pos2(pane.right() - 34.0, pane.bottom() + 7.0), pos2(pane.right(), pane.bottom() + 18.0));
                painter.rect(btn, 2, look.accent, Stroke::new(1.2, look.highlight_edge), StrokeKind::Inside);
            } else {
                painter.hline(pane.left() + 8.0..=pane.right() - 22.0, pane.top() + 12.0, Stroke::new(3.0, look.text));
                painter.hline(pane.left() + 8.0..=pane.right() - 40.0, pane.top() + 22.0, Stroke::new(3.0, look.dim));
                painter.rect_filled(Rect::from_min_max(pos2(pane.right() - 34.0, pane.bottom() + 7.0), pos2(pane.right(), pane.bottom() + 18.0)), 3, look.accent);
            }
            let edge = if on { Stroke::new(2.0, tokens.accent) } else { Stroke::new(1.0, if response.hovered() { tokens.dim } else { tokens.border }) };
            painter.rect_stroke(picture, 7, edge, StrokeKind::Outside);
            let name_galley = kit::elide(ui, &entry.name, if on { theme::semibold(12.5) } else { theme::body(12.5) }, tokens.text, if entry.builtin { width - 4.0 } else { width - 50.0 });
            painter.galley(pos2(rect.left() + 2.0, rect.bottom() - name_galley.size().y - 1.0), name_galley, tokens.text);
            if !entry.builtin {
                painter.text(pos2(rect.right() - 2.0, rect.bottom() - 2.0), Align2::RIGHT_BOTTOM, "Custom", theme::body(10.5), tokens.dim);
            }
            if !entry.description.is_empty() || !entry.author.is_empty() {
                let mut tip = entry.description.clone();
                if !entry.author.is_empty() {
                    if !tip.is_empty() {
                        tip.push('\n');
                    }
                    tip.push_str(&format!("By {}", entry.author));
                }
                response = response.on_hover_text(tip);
            }
            if response.clicked() {
                app.looks.theme = entry.id.clone();
            }
            if index % 3 == 2 {
                ui.end_row();
            }
        }
    });
    ui.add_space(8.0);
    let active_id = match app.looks.theme.as_str() {
        "system" => if tokens.dark { "dark" } else { "light" }.to_owned(),
        id => id.to_owned(),
    };
    let own = themes.iter().any(|entry| entry.id == active_id && !entry.builtin);
    let folder = theme::library::folder();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if kit::button(ui, icons::PLUS, "Import Theme…")
            .on_hover_text("Add a theme file (.json) or a .zip of theme files and pictures, and switch to it")
            .clicked()
        {
            app.state.pick_theme_import();
        }
        if kit::button(ui, icons::DOWNLOAD, "Export…")
            .on_hover_text("Save the selected theme as a standalone .json file to share, or as a starting point for your own")
            .clicked()
            && let Some((name, text)) = theme::library::export(&active_id)
        {
            app.state.pick_theme_export(name, text);
        }
        ui.add_enabled_ui(own, |ui| {
            if kit::button(ui, icons::X, "Remove")
                .on_hover_text("Remove the selected custom theme")
                .clicked()
            {
                theme::library::remove(&active_id);
                app.looks.theme = theme::library::DEFAULT.to_owned();
            }
        });
        if kit::button(ui, icons::FOLDER_OPEN, "Open Folder")
            .on_hover_text(format!("Open the themes folder ({}): drop or edit .json files there, then press Reload", folder.display()))
            .clicked()
            && let Err(error) = std::fs::create_dir_all(&folder).and_then(|()| open::that_detached(&folder))
        {
            app.state.toast(LogLevel::Error, format!("{}: {error}", folder.display()));
        }
        if kit::button(ui, icons::REFRESH, "Reload")
            .on_hover_text("Read the themes folder again")
            .clicked()
        {
            theme::library::reload();
            app.state.toast(LogLevel::Info, "Reloaded custom themes");
        }
    });
    for problem in theme::library::problems().iter().take(4) {
        ui.add_space(4.0);
        kit::notice(ui, icons::WARNING, tokens.warning, problem);
    }
    section(ui, "Accent");
    ui.horizontal(|ui| {
        let mut swatch = |ui: &mut Ui, color: Option<u32>, name: &str| {
            let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
            let on = app.looks.accent == color;
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, name));
            let fill = theme::resolve(&app.looks.theme, color).accent;
            ui.painter().circle_filled(rect.center(), 10.0, fill);
            if on {
                ui.painter().circle_stroke(rect.center(), 13.0, Stroke::new(2.0, tokens.text));
            }
            if response.on_hover_text(name).clicked() {
                app.looks.accent = color;
            }
        };
        swatch(ui, None, "The theme's own");
        for (name, color) in ACCENTS {
            swatch(ui, Some(*color), name);
        }
    });
    section(ui, "Size");
    segmented(ui, &mut app.looks.zoom, &[(0.9, "Small"), (1.0, "Normal"), (1.15, "Large"), (1.35, "Larger")]);
}

fn tools(app: &mut App, ui: &mut Ui) {
    let found = app.state.tools.clone();
    let system = app.state.setup.system.clone();
    ui.add_space(4.0);
    dim(ui, "Mr. Ripper reads discs itself and leans on these when they are installed.");
    let mut changed = false;
    let mut row = |app: &mut App, ui: &mut Ui, part: Part, what: &str, place: Option<String>, needed: bool| {
        let there = setup::has(part, &app.state.tools);
        let open = app.open_part == Some(part);
        let pressed = line(ui, part.name(), what, there, needed, place.as_deref(), !there && !open);
        if pressed {
            app.open_part = Some(part);
        }
        if there || !(open || pressed) {
            return;
        }
        ui.indent(part.name(), |ui| {
            pages::setup::install(app, ui, &setup::way(part, &system), "Install");
            let path = match part {
                Part::Ffmpeg => &mut app.state.settings.tool_paths.ffmpeg,
                Part::MakeMkv => &mut app.state.settings.tool_paths.makemkvcon,
                _ => return,
            };
            let mut text = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            let edit = ui.add(egui::TextEdit::singleline(&mut text).hint_text("Or its path, if it is installed somewhere unusual").desired_width(ui.available_width()));
            if edit.changed() {
                *path = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
            }
            changed |= edit.lost_focus();
        });
    };
    let place = |tool: &Option<Tool>| tool.as_ref().map(|t| if t.before.is_empty() { t.path.display().to_string() } else { "Flatpak".to_owned() });
    row(app, ui, Part::Ffmpeg, "Writes MKV files, encodes video and music", place(&found.ffmpeg), true);
    row(app, ui, Part::DvdCss, "Reads copy-protected DVDs", None, false);
    row(app, ui, Part::MakeMkv, "Reads copy-protected Blu-ray and 4K discs, and DVDs too", found.makemkvcon.as_ref().and_then(|t| Some(format!("{}, {}", t.version, place(&found.makemkvcon)?))), false);
    #[cfg(not(windows))]
    line(ui, "Wine", "Runs ripped Windows PC games on Linux", found.wine.is_some(), false, place(&found.wine).as_deref(), false);
    line(ui, "DOSBox", "Runs ripped DOS PC games on Windows and Linux", found.dosbox.is_some(), false, place(&found.dosbox).as_deref(), false);
    line(ui, "libbluray and libaacs", "Another way to read Blu-rays, for people who have their own key file", found.libbluray && found.libaacs, false, None, false);
    ui.add_space(6.0);
    if ui.button("Look again").clicked() || changed {
        app.state.detect_tools();
    }
    if found.makemkvcon.is_some() {
        section(ui, "MakeMKV's licence");
        if let Some(status) = &app.state.setup.status {
            ui.add(egui::Label::new(status.licence().to_string()).wrap());
        }
        ui.add_space(2.0);
        pages::setup::key(app, ui);
    }
    section(ui, "4K discs");
    dim(ui, "Only some drives hand out the data of 4K Ultra HD discs. MakeMKV can tell whether yours does.");
    pages::setup::drives(app, ui);
}

/// One tool and whether it is there. True when its button was pressed.
fn line(ui: &mut Ui, name: &str, what: &str, found: bool, needed: bool, place: Option<&str>, offer: bool) -> bool {
    let tokens = t();
    let mut pressed = false;
    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        let (icon, color) = match (found, needed) {
            (true, _) => (icons::CHECK_CIRCLE, tokens.good),
            (false, true) => (icons::WARNING_CIRCLE, tokens.error),
            (false, false) => (icons::MINUS, tokens.dim),
        };
        ui.label(egui::RichText::new(icon).font(theme::icon_fill(19.0)).color(color));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(egui::RichText::new(name).font(theme::medium(13.0)));
            dim(ui, what);
            if let Some(place) = place {
                ui.label(egui::RichText::new(place).font(theme::mono(11.0)).color(tokens.dim));
            }
        });
        if offer {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| pressed = kit::button(ui, icons::DOWNLOAD, "Install…").clicked());
        }
    });
    pressed
}

fn about(ui: &mut Ui) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(format!("Mr. Ripper {}", env!("CARGO_PKG_VERSION"))).font(theme::semibold(15.0)));
    let tagline = &theme::labels().about_tagline;
    if !tagline.is_empty() {
        ui.label(egui::RichText::new(tagline).size(12.5).color(t().accent_ink));
    }
    ui.label("Copies the CDs, DVDs, Blu-rays and 4K discs you own to files you can keep.");
    ui.add_space(6.0);
    dim(ui, "Copying protected discs is not allowed everywhere, even for yourself. Check the law where you live.");
    section(ui, "Built with");
    for (what, whose) in [
        ("egui", "MIT or Apache-2.0"),
        ("IBM Plex", "SIL Open Font License 1.1"),
        ("Phosphor Icons", "MIT"),
        ("MusicBrainz, Cover Art Archive and AccurateRip", "online services"),
        ("The Movie Database (TMDB)", mrr_engine::film::tmdb::NOTICE),
        ("Wikidata", "facts about films, CC0"),
        ("FFmpeg, libdvdcss, libbluray and MakeMKV", "separate programs, not included"),
    ] {
        ui.horizontal(|ui| {
            ui.label(what);
            dim(ui, whose);
        });
    }
}
