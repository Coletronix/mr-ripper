//! What is done when something happens. One page lists the plugins; each has a page of its own, made from what its
//! description asks for.
use super::column;
use crate::app::App;
use crate::kit::{self, card, dim, section};
use crate::theme::{self, t};
use crate::icons;
use eframe::egui::{self, Align, Color32, Label, Layout, Rect, RichText, Role, Sense, Ui, WidgetInfo, pos2, vec2};
use mrr_core::LogLevel;
use mrr_engine::events::{EventKind, Group};
use mrr_engine::plugins::{Ask, AskKind, Choices, Outcome, Plugin, Use, Values, Wanted};
use std::sync::Arc;

pub fn show(app: &mut App, ui: &mut Ui) {
    let open = app.open_plugin.as_ref().and_then(|id| app.state.plugins.get(id)).cloned();
    match open {
        Some(plugin) => {
            // Its own scroll position and texts for every plugin.
            ui.push_id(&plugin.id, |ui| column(ui, "plugin", 680.0, |ui| page(app, ui, &plugin)));
        }
        None => column(ui, "plugins", 680.0, |ui| overview(app, ui)),
    }
}

/// What a plugin's row and page say about how it stands.
fn standing(app: &App, plugin: &Plugin) -> (&'static str, Color32) {
    let tokens = t();
    let Some(choices) = app.state.settings.plugins.get(&plugin.id).filter(|c| c.on) else { return ("Off", tokens.dim) };
    let missing = choices.uses.iter().any(|chosen| Values { plugin, answers: &chosen.answers, happening: None }.missing().is_some());
    let failed = (0..choices.uses.len()).any(|i| app.state.dispatcher.outcome(&plugin.id, i).is_some_and(|o| matches!(o.result, Some(Err(_)))));
    if !plugin.is_allowed(choices) {
        ("Changed, look at it", tokens.warning)
    } else if missing || choices.uses.is_empty() {
        ("Not set up yet", tokens.warning)
    } else if failed {
        ("Last message failed", tokens.error)
    } else {
        ("On", tokens.good)
    }
}

fn overview(app: &mut App, ui: &mut Ui) {
    kit::heading(ui, "Plugins", 22.0, |_| {});
    dim(ui, "They tell you, or something else, when a rip is done, a disc cannot be read and so on.");
    ui.add_space(6.0);
    ui.spacing_mut().item_spacing.y = 10.0;
    paste(app, ui);
    let plugins = app.state.plugins.clone();
    let (own, added): (Vec<_>, Vec<_>) = plugins.list.iter().partition(|plugin| plugin.is_built_in());
    card(ui, |ui| rows(app, ui, &own));

    kit::heading(ui, "Added by you", 15.0, |ui| {
        if kit::icon_button_colored(ui, icons::REFRESH, "Look for plugins again", t().dim).clicked() {
            app.state.load_plugins();
        }
        if kit::link(ui, "Open the plugins folder").clicked() {
            app.state.open_plugins_folder();
        }
    });
    card(ui, |ui| {
        if added.is_empty() && plugins.broken.is_empty() {
            dim(ui, "None. A plugin is a folder with a plugin.toml in it. Put it into the plugins folder and it shows up here.");
        }
        rows(app, ui, &added);
        for broken in &plugins.broken {
            let name = broken.path.file_name().unwrap_or_default().to_string_lossy();
            kit::notice(ui, icons::WARNING, t().warning, &format!("{name}: {}", broken.reason));
        }
    });
}

/// A pasted link says itself which plugin it is for.
fn paste(app: &mut App, ui: &mut Ui) {
    let id = ui.scope_id().with("paste");
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    let response = ui.add(egui::TextEdit::singleline(&mut text).hint_text("Paste a webhook link from Discord, Slack, Home Assistant…").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
    let link = text.trim().to_owned();
    // A link that is typed is only complete once Enter is pressed.
    let pasted = response.changed() && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
    let entered = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if (pasted || entered) && !link.is_empty() {
        if let Some(plugin) = app.state.plugins.for_link(&link).cloned() {
            app.state.use_link(&plugin, link);
            app.open_plugin = Some(plugin.id.clone());
            text.clear();
        } else if entered {
            app.state.toast(LogLevel::Warning, "A link begins with https://");
        }
    }
    ui.data_mut(|d| d.insert_temp(id, text));
}

fn rows(app: &mut App, ui: &mut Ui, plugins: &[&Arc<Plugin>]) {
    let tokens = t();
    ui.spacing_mut().item_spacing.y = 2.0;
    for plugin in plugins {
        let (state, color) = standing(app, plugin);
        let manifest = &plugin.manifest;
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{}, {state}", manifest.name)));
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect.expand2(vec2(6.0, 0.0)), 8, tokens.hover);
        }
        kit::icon_text(ui, pos2(rect.left() + 18.0, rect.center().y), icons::named(&manifest.icon), 23.0, tokens.accent);
        kit::icon_text(ui, pos2(rect.right() - 8.0, rect.center().y), icons::CARET_RIGHT, 13.0, tokens.dim);
        let state = ui.painter().layout_no_wrap(state.to_owned(), theme::medium(12.0), color);
        let right = rect.right() - 26.0 - state.size().x;
        ui.painter().galley(pos2(right, rect.center().y - state.size().y * 0.5), state, color);
        let room = right - rect.left() - 56.0;
        let name = kit::elide(ui, &manifest.name, theme::semibold(13.5), tokens.text, room);
        ui.painter().galley(pos2(rect.left() + 42.0, rect.top() + 8.0), name, tokens.text);
        let about = kit::elide(ui, &manifest.about, theme::body(12.0), tokens.dim, room);
        ui.painter().galley(pos2(rect.left() + 42.0, rect.top() + 28.0), about, tokens.dim);
        if response.clicked() {
            app.open_plugin = Some(plugin.id.clone());
        }
    }
}

fn page(app: &mut App, ui: &mut Ui, plugin: &Arc<Plugin>) {
    let manifest = &plugin.manifest;
    ui.horizontal(|ui| {
        if kit::link(ui, "‹ All plugins").clicked() {
            app.open_plugin = None;
        }
    });
    let (state, color) = standing(app, plugin);
    kit::heading(ui, &manifest.name, 22.0, |ui| {
        ui.label(RichText::new(state).font(theme::medium(12.5)).color(color));
    });
    dim(ui, &manifest.about);
    ui.add_space(6.0);
    ui.spacing_mut().item_spacing.y = 10.0;

    let mut choices = app.state.settings.plugins.get(&plugin.id).cloned().unwrap_or_default();
    if choices.uses.is_empty() {
        choices.uses.push(plugin.new_use());
    }
    card(ui, |ui| permission(app, ui, plugin, &mut choices));
    if !manifest.help.is_empty() || !manifest.website.is_empty() {
        card(ui, |ui| {
            ui.add(Label::new(RichText::new(manifest.help.trim()).size(13.0)).wrap());
            if !manifest.website.is_empty() && kit::link(ui, &manifest.website).clicked() {
                app.state.browse(&manifest.website);
            }
        });
    }
    let mut remove = None;
    let several = choices.uses.len() > 1;
    for (index, chosen) in choices.uses.iter_mut().enumerate() {
        ui.push_id(index, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                if several {
                    kit::heading(ui, &format!("{} {}", manifest.name, index + 1), 14.0, |ui| {
                        if kit::icon_button_colored(ui, icons::TRASH, "Remove this one", t().dim).clicked() {
                            remove = Some(index);
                        }
                    });
                }
                one_use(app, ui, plugin, index, chosen);
            });
        });
    }
    if let Some(index) = remove {
        choices.uses.remove(index);
        app.state.dispatcher.forget(&plugin.id);
    }
    ui.horizontal(|ui| {
        if kit::link(ui, "Set up another one").on_hover_text("With its own settings and its own events").clicked() {
            choices.uses.push(plugin.new_use());
        }
    });
    if let Some(folder) = &plugin.folder {
        dim(ui, format!("Added from {}", folder.display()));
    }
    app.state.settings.plugins.insert(plugin.id.clone(), choices);
}

/// The switch; for an added plugin also what it does, which has to be agreed to first.
fn permission(app: &mut App, ui: &mut Ui, plugin: &Plugin, choices: &mut Choices) {
    if !plugin.is_built_in() {
        let runs = plugin.manifest.run.is_some();
        ui.add(Label::new(RichText::new(if runs { "It runs this on your computer:" } else { "It sends what happens to this address:" }).size(13.0)).wrap());
        let mut previews: Vec<_> = choices.uses.iter().map(|chosen| Values { plugin, answers: &chosen.answers, happening: None }.preview()).collect();
        previews.dedup();
        for preview in previews {
            ui.add(Label::new(RichText::new(preview).font(theme::mono(12.0))).wrap());
        }
        ui.add_space(4.0);
        if !plugin.is_allowed(choices) {
            if choices.on {
                kit::notice(ui, icons::WARNING, t().warning, "This has changed since you allowed it, so the plugin is waiting for you.");
            }
            dim(ui, if runs { "It can do anything you can do. Only allow it if you trust where it came from." } else { "Only allow it if you trust where it came from." });
            if kit::button(ui, icons::CHECK, "Allow and turn on").clicked() {
                choices.allowed = plugin.fingerprint.clone();
                choices.on = true;
            }
            return;
        }
    }
    let had = choices.on;
    kit::switch(ui, &mut choices.on, "Turned on", "");
    let missing = choices.uses.iter().find_map(|chosen| Values { plugin, answers: &chosen.answers, happening: None }.missing());
    if let Some(missing) = missing.filter(|_| choices.on) {
        if !had {
            app.state.toast(LogLevel::Warning, missing);
        } else {
            dim(ui, format!("Nothing is sent yet: {missing}."));
        }
    }
}

fn one_use(app: &mut App, ui: &mut Ui, plugin: &Arc<Plugin>, index: usize, chosen: &mut Use) {
    let asks = &plugin.manifest.ask;
    for ask in asks.iter().filter(|ask| !ask.more) {
        field(app, ui, plugin, index, chosen, ask);
    }
    if asks.iter().any(|ask| ask.more) && unfold(ui, "more settings", "More settings") {
        for ask in asks.iter().filter(|ask| ask.more) {
            field(app, ui, plugin, index, chosen, ask);
        }
    }
    ui.add_space(2.0);
    events(ui, plugin, chosen);
    ui.add_space(4.0);
    ui.separator();
    test(app, ui, plugin, index, chosen);
}

/// A line that shows or hides what comes after it. Returns whether it is open.
fn unfold(ui: &mut Ui, id: &str, label: &str) -> bool {
    let id = ui.scope_id().with(id);
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(RichText::new(kit::caret(open)).font(theme::icon(12.0)).color(t().accent_ink));
        if kit::link(ui, label).clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_temp(id, open));
        }
    });
    open
}

fn field(app: &mut App, ui: &mut Ui, plugin: &Plugin, index: usize, chosen: &mut Use, ask: &Ask) {
    let mut value = chosen.answers.get(&ask.id).cloned().unwrap_or_else(|| ask.value.clone());
    let before = value.clone();
    if ask.kind != AskKind::Switch {
        section(ui, &ask.label);
    }
    match ask.kind {
        AskKind::Switch => {
            let mut on = value == "true";
            kit::switch(ui, &mut on, &ask.label, &ask.note);
            value = on.to_string();
        }
        AskKind::Choice => {
            let options: Vec<_> = ask.options.iter().map(|o| (o.value.as_str(), o.label.as_str(), "")).collect();
            let mut picked = value.as_str();
            if kit::choice(ui, &ask.id, &mut picked, &options) {
                value = picked.to_owned();
            }
        }
        _ if !ask.qr.is_empty() => {
            ui.horizontal_top(|ui| {
                let code = Values { plugin, answers: &chosen.answers, happening: None }.fill(&ask.qr);
                qr(ui, &code, 168.0);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    line(app, ui, plugin, index, ask, &mut value);
                    note(ui, plugin, ask, &value);
                });
            });
        }
        _ => line(app, ui, plugin, index, ask, &mut value),
    }
    if ask.kind != AskKind::Switch && ask.qr.is_empty() {
        note(ui, plugin, ask, &value);
    }
    if value != before {
        chosen.answers.insert(ask.id.clone(), value);
    }
}

fn note(ui: &mut Ui, plugin: &Plugin, ask: &Ask, value: &str) {
    if !ask.note.is_empty() {
        dim(ui, &ask.note);
    }
    let first = plugin.manifest.ask.first().is_some_and(|a| a.id == ask.id);
    if first && !plugin.manifest.matches.is_empty() && !value.trim().is_empty() && !plugin.takes_link(value.trim()) {
        ui.label(RichText::new(format!("This does not look like a link from {}", plugin.manifest.name)).size(11.5).color(t().warning));
    }
}

/// A field to type in, with the buttons its kind has.
fn line(app: &mut App, ui: &mut Ui, plugin: &Plugin, index: usize, ask: &Ask, value: &mut String) {
    let id = ui.scope_id().with(("seen", &ask.id));
    let mut seen = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            match ask.kind {
                AskKind::Secret => {
                    if kit::icon_button_colored(ui, if seen { icons::EYE_SLASH } else { icons::EYE }, if seen { "Hide" } else { "Show" }, t().dim).clicked() {
                        seen = !seen;
                        ui.data_mut(|d| d.insert_temp(id, seen));
                    }
                }
                AskKind::File => {
                    if kit::icon_button_colored(ui, icons::FOLDER_OPEN, "Choose a file", t().dim).clicked() {
                        app.state.pick_plugin_file(plugin.id.clone(), index, ask.id.clone());
                    }
                }
                AskKind::Channel => {
                    if kit::icon_button_colored(ui, icons::REFRESH, "Make up a new one; the phone has to be set up again", t().dim).clicked() {
                        *value = mrr_engine::plugins::channel();
                    }
                    if kit::icon_button_colored(ui, icons::COPY, "Copy", t().dim).clicked() {
                        ui.ctx().copy_text(value.clone());
                    }
                }
                _ => {}
            }
            let edit = egui::TextEdit::singleline(value).hint_text(&ask.hint).password(ask.kind == AskKind::Secret && !seen).desired_width(ui.available_width());
            let edit = if ask.kind == AskKind::Channel { edit.font(theme::mono(12.5)) } else { edit };
            let label = ask.label.clone();
            ui.add(edit).widget_info(|| WidgetInfo::labeled(Role::TextInput, true, &label));
        });
    });
}

fn qr(ui: &mut Ui, text: &str, size: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Code to scan with a phone"));
    // Scanners want dark on light with a margin, whatever the theme.
    ui.painter().rect_filled(rect, 6, Color32::WHITE);
    let Ok(code) = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium) else { return };
    let step = size / (code.size() + 8) as f32;
    let corner = |x: i32, y: i32| rect.min + vec2((x + 4) as f32 * step, (y + 4) as f32 * step);
    let mut mesh = egui::Mesh::default();
    for y in 0..code.size() {
        for x in (0..code.size()).filter(|&x| code.get_module(x, y)) {
            mesh.add_colored_rect(Rect::from_min_max(corner(x, y), corner(x + 1, y + 1)), Color32::BLACK);
        }
    }
    ui.painter().add(mesh);
}

fn events(ui: &mut Ui, plugin: &Plugin, chosen: &mut Use) {
    ui.spacing_mut().interact_size.y = 22.0;
    section(ui, if plugin.manifest.run.is_some() { "Run it when" } else { "Send a message when" });
    if plugin.manifest.run.is_some() {
        let mut every = chosen.every_event();
        if kit::segmented(ui, &mut every, &[(true, "Anything happens"), (false, "One of these happens")]) {
            chosen.set_every_event(every);
        }
        if every {
            count(ui, chosen);
            return;
        }
        ui.add_space(4.0);
    }
    for kind in EventKind::ALL.iter().filter(|kind| kind.usual()) {
        tick(ui, chosen, *kind);
    }
    let more = EventKind::ALL.iter().filter(|kind| !kind.usual() && chosen.events.contains(kind.id())).count();
    let label = if more > 0 { format!("More events ({more} ticked)") } else { "More events".to_owned() };
    if unfold(ui, "more events", &label) {
        for group in Group::ALL {
            let list: Vec<_> = EventKind::ALL.iter().filter(|kind| !kind.usual() && kind.group() == group).collect();
            if !list.is_empty() {
                section(ui, group.label());
                list.into_iter().for_each(|kind| tick(ui, chosen, *kind));
            }
        }
        count(ui, chosen);
    }
}

fn count(ui: &mut Ui, chosen: &mut Use) {
    section(ui, "For events about rips, count");
    kit::segmented(ui, &mut chosen.wanted, &[(Wanted::All, "Rips and backups"), (Wanted::Rips, "Only rips"), (Wanted::Backups, "Only backups")]);
}

fn tick(ui: &mut Ui, chosen: &mut Use, kind: EventKind) {
    let on = chosen.events.contains(kind.id());
    let pressed = ui
        .horizontal(|ui| {
            let tick = kit::tick_box(ui, on, kind.label()).clicked();
            let label = ui.add(Label::new(RichText::new(kind.label()).size(13.0)).selectable(false).sense(Sense::click())).clicked();
            if !kind.note().is_empty() {
                ui.add(Label::new(RichText::new(kind.note()).size(11.5).color(t().dim)).truncate());
            }
            tick || label
        })
        .inner;
    if pressed && !chosen.events.remove(kind.id()) {
        chosen.events.insert(kind.id().to_owned());
    }
}

fn test(app: &mut App, ui: &mut Ui, plugin: &Arc<Plugin>, index: usize, chosen: &Use) {
    let tokens = t();
    let outcome = app.state.dispatcher.outcome(&plugin.id, index);
    let missing = Values { plugin, answers: &chosen.answers, happening: None }.missing();
    let choices = app.state.settings.plugins.get(&plugin.id);
    let allowed = plugin.is_built_in() || choices.is_some_and(|choices| plugin.is_allowed(choices));
    let busy = matches!(outcome, Some(Outcome { result: None, .. }));
    ui.horizontal(|ui| {
        let button = ui.add_enabled_ui(missing.is_none() && allowed && !busy, |ui| kit::button(ui, icons::PAPER_PLANE, "Test")).inner;
        if button.clicked() && !app.state.demo {
            app.state.dispatcher.test(plugin, index, chosen);
        }
        let (text, color) = match &outcome {
            None => return,
            Some(Outcome { result: None, .. }) => ("On its way…".to_owned(), tokens.dim),
            Some(Outcome { title, when, result: Some(Ok(())) }) => (format!("Worked {} ago: {title}", kit::about(when.elapsed())), tokens.good),
            Some(Outcome { result: Some(Err(reason)), .. }) => (reason.clone(), tokens.error),
        };
        ui.add(Label::new(RichText::new(text).size(12.0).color(color)).wrap());
    });
}
