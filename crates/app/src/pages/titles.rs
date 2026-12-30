//! The films and episodes on a disc, and the tracks kept of each.
use crate::app::App;
use crate::commands::{self, Command};
use crate::kit::{self, bytes, caret, card, chip, clock, tick_box};
use crate::state::{TabState, stream_line};
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Label, Layout, Role, Sense, Ui, WidgetInfo, vec2};
use mrr_core::{Stream, StreamKind, Title};
use std::collections::BTreeSet;

/// The name and year, which become the file's name.
pub fn fields(app: &mut App, ui: &mut Ui) {
    let Some(TabState::Ready { selection, .. }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 104.0).min(560.0);
        ui.add(egui::TextEdit::singleline(&mut selection.name).font(theme::semibold(19.0)).hint_text("Name of the film or show").desired_width(width - 16.0));
        ui.add(egui::TextEdit::singleline(&mut selection.year).font(theme::body(19.0)).hint_text(egui::RichText::new("Year").font(theme::body(19.0))).desired_width(84.0).char_limit(4));
    });
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(tab) = app.state.tab() else { return };
    let Some(disc) = tab.disc() else { return };
    let titles: Vec<Title> = disc.titles.iter().filter(|t| t.duplicate_of.is_none()).cloned().collect();
    let duplicates = disc.titles.len() - titles.len();
    let episodes = titles.iter().filter(|t| t.main).count() > 1;
    let (main, others): (Vec<_>, Vec<_>) = titles.into_iter().partition(|t| t.main);
    // Without a clear favourite everything is listed.
    let (main, others) = if main.is_empty() { (others, Vec::new()) } else { (main, others) };

    let lbl = theme::labels();
    let heading_text = if episodes { &lbl.episodes_heading } else { &lbl.scene_heading };
    kit::heading(ui, heading_text, 15.0, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for command in [Command::PickNone, Command::PickAll, Command::PickBest] {
            commands::link(app, ui, command);
        }
    });
    ui.spacing_mut().item_spacing.y = 8.0;
    for (index, title) in main.iter().enumerate() {
        let name = if episodes {
            format!("Episode {}", index + 1)
        } else if main.len() == 1 && title.main {
            lbl.main_film.clone()
        } else {
            title.name.clone()
        };
        row(app, ui, title, &name);
    }
    if !others.is_empty() {
        let Some(TabState::Ready { selection, .. }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
        let ticked = others.iter().filter(|t| selection.titles.contains(&t.id)).count();
        let label = format!("{} other title{}{}", others.len(), if others.len() == 1 { "" } else { "s" }, if ticked > 0 { format!(", {ticked} ticked") } else { String::new() });
        if fold(ui, selection.show_others, &label, &lbl.extras_note).clicked() {
            selection.show_others = !selection.show_others;
        }
        if selection.show_others {
            for title in &others {
                row(app, ui, title, &title.name);
            }
        }
    }
    if duplicates > 0 {
        kit::dim(ui, format!("{duplicates} more title{} the same and {} left out.", if duplicates == 1 { " is" } else { "s are" }, if duplicates == 1 { "is" } else { "are" }));
    }
}

/// A line that opens and closes what is under it.
fn fold(ui: &mut Ui, open: bool, label: &str, note: &str) -> egui::Response {
    let tokens = t();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, open, label));
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, tokens.radius.max(3), tokens.hover);
    }
    kit::icon_text(ui, rect.left_center() + vec2(14.0, 0.0), caret(open), 13.0, tokens.dim);
    let text = ui.painter().text(rect.left_center() + vec2(28.0, 0.0), egui::Align2::LEFT_CENTER, label, theme::medium(13.0), tokens.text);
    ui.painter().text(egui::pos2(text.right() + 12.0, rect.center().y), egui::Align2::LEFT_CENTER, note, theme::body(12.0), tokens.dim);
    response
}

/// "HEVC 2160p HDR10 · 4 audio tracks · 3 subtitles · 24 chapters"
fn summary(title: &Title, kept: &BTreeSet<u32>) -> String {
    let mut parts = Vec::new();
    if let Some(video) = title.streams.iter().find(|s| s.kind == StreamKind::Video) {
        let height = if video.height > 0 { format!("{}p", video.height) } else { String::new() };
        parts.push([video.codec.as_str(), &height, &video.hdr].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" "));
    }
    let count = |kind: StreamKind| {
        let of_kind = || title.streams.iter().filter(move |s| s.kind == kind);
        (of_kind().filter(|s| kept.contains(&s.index)).count(), of_kind().count())
    };
    for (kind, one, many) in [(StreamKind::Audio, "audio track", "audio tracks"), (StreamKind::Subtitle, "subtitle", "subtitles")] {
        let (kept, all) = count(kind);
        if all > 0 {
            let number = if kept == all { all.to_string() } else { format!("{kept} of {all}") };
            parts.push(format!("{number} {}", if all == 1 { one } else { many }));
        }
    }
    if title.chapters.len() > 1 {
        parts.push(format!("{} chapters", title.chapters.len()));
    }
    parts.join("  ·  ")
}

fn row(app: &mut App, ui: &mut Ui, title: &Title, name: &str) {
    let tokens = t();
    let Some(TabState::Ready { selection, .. }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
    let mut open = selection.expanded.contains(&title.id);
    let picked = selection.titles.contains(&title.id);
    let kept = selection.streams.entry(title.id).or_default();
    let mut toggle = false;
    ui.push_id(title.id, |ui| {
        card(ui, |ui| {
            let line = ui.horizontal(|ui| {
                toggle = tick_box(ui, picked, name).clicked();
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.add(Label::new(egui::RichText::new(name).font(theme::semibold(14.0)).color(if picked { tokens.text } else { tokens.dim })).selectable(false));
                        if title.angles > 1 {
                            chip(ui, &format!("{} angles", title.angles), tokens.dim);
                        }
                    })
                    .response
                    .on_hover_text(if title.reason.is_empty() { title.origin.clone() } else { format!("{}\n{}", title.reason, title.origin) });
                    ui.add(Label::new(egui::RichText::new(summary(title, kept)).size(12.0).color(tokens.dim)).selectable(false).truncate());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if kit::icon_button_colored(ui, caret(open), if open { "Hide the tracks" } else { "Choose audio and subtitles" }, tokens.dim).clicked() {
                        open = !open;
                    }
                    ui.allocate_ui_with_layout(vec2(64.0, 30.0), Layout::right_to_left(Align::Center), |ui| {
                        ui.label(egui::RichText::new(bytes(title.bytes)).size(12.5).color(tokens.dim));
                    });
                    ui.label(egui::RichText::new(clock(title.duration)).font(theme::medium(13.0)));
                });
            });
            // The whole line opens the tracks; the tick has its own place.
            let rest = line.response.rect.with_min_x(line.response.rect.left() + 28.0).with_max_x(line.response.rect.right() - 36.0);
            if ui.interact(rest, ui.scope_id().with("open"), Sense::click()).clicked() {
                open = !open;
            }
            if open {
                ui.add_space(4.0);
                ui.separator();
                tracks(ui, title, kept);
            }
        });
    });
    if toggle && !selection.titles.remove(&title.id) {
        selection.titles.insert(title.id);
    }
    if open { selection.expanded.insert(title.id) } else { selection.expanded.remove(&title.id) };
}

fn tracks(ui: &mut Ui, title: &Title, kept: &mut BTreeSet<u32>) {
    let of = |kinds: &[StreamKind]| title.streams.iter().filter(|s| kinds.contains(&s.kind)).collect::<Vec<_>>();
    let groups = [("Audio", icons::SPEAKER, of(&[StreamKind::Audio])), ("Subtitles", icons::SUBTITLES, of(&[StreamKind::Subtitle]))];
    let shown = groups.iter().filter(|g| !g.2.is_empty()).count().max(1);
    ui.columns(shown, |columns| {
        for (ui, (label, icon, streams)) in columns.iter_mut().zip(groups.iter().filter(|g| !g.2.is_empty())) {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(*icon).font(theme::icon(16.0)).color(t().dim));
                ui.label(egui::RichText::new(*label).font(theme::semibold(12.5)));
                let all = streams.iter().all(|s| kept.contains(&s.index));
                if streams.len() > 1 && kit::link(ui, if all { "None" } else { "All" }).clicked() {
                    for stream in streams {
                        if all { kept.remove(&stream.index) } else { kept.insert(stream.index) };
                    }
                }
            });
            for stream in streams {
                track(ui, stream, kept);
            }
        }
    });
}

fn track(ui: &mut Ui, stream: &Stream, kept: &mut BTreeSet<u32>) {
    let on = kept.contains(&stream.index);
    let text = stream_line(stream);
    let line = ui.horizontal(|ui| {
        let clicked = tick_box(ui, on, &text).clicked();
        let color = if on { t().text } else { t().dim };
        let label = ui.add(Label::new(egui::RichText::new(&text).size(12.5).color(color)).truncate().selectable(false).sense(Sense::click()));
        clicked || label.clicked()
    });
    if line.inner && !kept.remove(&stream.index) {
        kept.insert(stream.index);
    }
}
