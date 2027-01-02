//! What stands between a disc and its files, and the way past it: installing something, or a MakeMKV key.
use super::disc::log_lines;
use crate::app::App;
use crate::kit::{self, button, card, dim, link, notice, primary_button};
use crate::setup::Drives;
use crate::theme::{self, t};
use crate::{commands, icons};
use eframe::egui::{self, Align, Layout, Ui, vec2};
use mrr_core::{DiscKind, Need};
use mrr_engine::makemkv_status::{DriveReport, Reads4k};
use mrr_engine::setup::{self, Part, Way};

/// The card on the page of a disc that needs something.
pub fn for_disc(app: &mut App, ui: &mut Ui, need: Need) {
    let kind = app.state.tab().and_then(|t| t.disc()).map(|d| d.kind).unwrap_or_default();
    let (title, text) = setup::words(need);
    card(ui, |ui| {
        ui.add_space(4.0);
        ui.horizontal_top(|ui| {
            let icon = match need {
                Need::DvdReader | Need::MakeMkv => icons::LOCK,
                Need::TrialOver | Need::KeyExpired | Need::TrialNotStarted => icons::KEY,
                Need::Java => icons::INFO,
                _ => icons::WARNING,
            };
            ui.label(egui::RichText::new(icon).font(theme::icon(22.0)).color(t().accent_ink));
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(egui::RichText::new(title).font(theme::semibold(15.0)));
                ui.add(egui::Label::new(egui::RichText::new(text).size(13.0)).wrap());
                ui.add_space(4.0);
                match need {
                    Need::TrialOver | Need::KeyExpired | Need::TrialNotStarted => {
                        key(app, ui);
                        ui.add_space(2.0);
                        commands::link(app, ui, commands::Command::Rescan);
                    }
                    Need::Drive4k => {
                        ui.horizontal(|ui| {
                            page_link(app, ui, "Which drives work", setup::DRIVES_4K);
                            page_link(app, ui, "Why this is", setup::ABOUT_LIBREDRIVE);
                        });
                    }
                    _ => {
                        for part in setup::parts(need, &app.state.setup.system) {
                            let way = match (&app.state.tools.makemkvcon, need) {
                                (Some(tool), Need::MakeMkvTooOld) => setup::update_makemkv(&app.state.setup.system, tool),
                                _ => setup::way(part, &app.state.setup.system),
                            };
                            let verb = if need == Need::MakeMkvTooOld { "Update" } else { "Install" };
                            install(app, ui, &way, verb);
                        }
                        if need == Need::MakeMkvTooOld {
                            dim(ui, "A key also keeps this version going:");
                            key(app, ui);
                        }
                    }
                }
                // A protected DVD has a second way in when the first does not work out.
                let first = setup::parts(need, &app.state.setup.system);
                if need == Need::DvdReader && !first.contains(&Part::MakeMkv) && app.state.setup.tried(Part::DvdCss, Part::MakeMkv) {
                    ui.add_space(4.0);
                    dim(ui, "MakeMKV reads protected DVDs as well, for free:");
                    let way = setup::way(Part::MakeMkv, &app.state.setup.system);
                    install(app, ui, &way, "Install");
                }
                if kind == DiscKind::Dvd && matches!(need, Need::DvdReader | Need::MakeMkv) {
                    dim(ui, "This is needed once. Copying protected discs is not allowed everywhere; check the law where you live.");
                } else if need == Need::MakeMkv {
                    dim(ui, "This is needed once. MakeMKV has its own licence terms. Copying protected discs is not allowed everywhere; check the law where you live.");
                }
            });
        });
        ui.add_space(4.0);
    });
}

fn page_link(app: &mut App, ui: &mut Ui, text: &str, url: &str) {
    if link(ui, text).on_hover_text(url).clicked() {
        app.state.browse(url);
    }
}

/// The button that gets a part, what it will do, and how that is going.
pub fn install(app: &mut App, ui: &mut Ui, way: &Way, verb: &str) {
    let part = match way {
        Way::Install { part, .. } | Way::Page { part, .. } => *part,
    };
    if let Some(running) = app.state.setup.running.as_ref().filter(|r| r.part == part) {
        let (step, cancel) = (running.step, running.cancel.clone());
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(18.0).color(t().accent));
            ui.label(egui::RichText::new(step).font(theme::medium(13.0)));
            if button(ui, icons::X, "Stop").clicked() {
                cancel.cancel();
            }
        });
        // Only the last lines: they show that something is happening.
        let from = app.state.setup.log.len().saturating_sub(5);
        log_lines(ui, "installing", app.state.setup.log[from..].iter(), 100.0);
        return;
    }
    let busy = app.state.setup.running.is_some();
    let label = match (verb, part) {
        (_, Part::DriveDriver) => "Load the driver".to_owned(),
        (_, Part::DriveAccess) => "Give me access".to_owned(),
        (verb, part) => format!("{verb} {}", part.name()),
    };
    let width = label.len() as f32 * 7.6 + 54.0;
    match way {
        Way::Install { from, commands, .. } => {
            let admin = commands.iter().any(|c| c.admin);
            ui.horizontal(|ui| {
                if primary_button(ui, icons::DOWNLOAD, &label, vec2(width, 36.0), !busy).clicked() {
                    app.state.install(way);
                }
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    dim(ui, format!("From {from}.{}", if admin { " Asks for your password." } else { "" }));
                    let shown = app.state.setup.show_commands;
                    if link(ui, if shown { "Hide what it runs" } else { "Show what it runs" }).clicked() {
                        app.state.setup.show_commands = !shown;
                    }
                });
            });
            if app.state.setup.show_commands {
                let lines: Vec<_> = commands.iter().map(|c| (mrr_core::LogLevel::Info, c.to_string())).collect();
                log_lines(ui, "commands", lines.iter(), 160.0);
                if button(ui, icons::COPY, "Copy, to run it in a terminal").clicked() {
                    ui.ctx().copy_text(lines.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join("\n"));
                }
            }
        }
        Way::Page { url, steps, .. } => {
            ui.add(egui::Label::new(egui::RichText::new(*steps).size(12.5)).wrap());
            ui.horizontal(|ui| {
                let label = if part == Part::DriveAccess { "Show how" } else { "Open the download page" };
                if primary_button(ui, icons::BROWSE, label, vec2(222.0, 36.0), true).on_hover_text(*url).clicked() {
                    app.state.install_by_hand(part, url);
                }
                if app.state.setup.waiting.as_ref().is_some_and(|(p, _)| *p == part) {
                    ui.add_space(4.0);
                    ui.add(egui::Spinner::new().size(16.0).color(t().accent));
                    dim(ui, format!("Looking for {}…", part.name()));
                }
            });
        }
    }
    if let Some((_, reason)) = app.state.setup.failed.as_ref().filter(|(failed, _)| *failed == part) {
        notice(ui, icons::WARNING_CIRCLE, t().error, reason);
        log_lines(ui, "failed", app.state.setup.log.iter(), 130.0);
    }
}

/// A field for a MakeMKV key and where to get one.
pub fn key(app: &mut App, ui: &mut Ui) {
    if app.state.tools.makemkvcon.is_none() && !app.state.demo {
        return;
    }
    ui.horizontal(|ui| {
        let busy = app.state.setup.key_busy;
        let field = egui::TextEdit::singleline(&mut app.state.setup.key).hint_text("Paste your MakeMKV key").font(theme::mono(12.0)).desired_width((ui.available_width() - 130.0).min(420.0));
        let field = ui.add_enabled(!busy, field);
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let some = !app.state.setup.key.trim().is_empty();
        let clicked = primary_button(ui, icons::KEY, "Use it", vec2(96.0, theme::t().control_height + 2.0), some && !busy).clicked();
        if (clicked || entered) && some {
            app.state.register_key();
        }
    });
    if let Some(error) = &app.state.setup.key_error {
        ui.label(egui::RichText::new(error).size(12.0).color(t().error));
    }
    ui.horizontal(|ui| {
        page_link(app, ui, "Buy a key", setup::BUY_KEY);
        page_link(app, ui, "Free key while MakeMKV is in beta", setup::BETA_KEY);
    });
}

/// Whether each drive reads 4K discs, as far as MakeMKV can tell.
pub fn drives(app: &mut App, ui: &mut Ui) {
    let reading = app.state.tabs.iter().any(|tab| tab.is_drive() && app.state.is_reading(&tab.source));
    let asking = matches!(app.state.setup.drives, Drives::Asking);
    match &app.state.setup.drives {
        Drives::Unknown | Drives::Asking => {}
        Drives::Failed(error) => {
            ui.label(egui::RichText::new(error).color(t().error));
        }
        Drives::Known(drives) if drives.is_empty() => {
            dim(ui, "MakeMKV sees no drive.");
        }
        Drives::Known(drives) => {
            for drive in drives.clone() {
                drive_line(ui, &drive);
            }
        }
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let free = !reading && !asking && app.state.tools.makemkvcon.is_some();
        if ui.add_enabled_ui(free, |ui| button(ui, icons::DISC, "Check my drives")).inner.clicked() {
            app.state.check_drives();
        }
        if asking {
            ui.add(egui::Spinner::new().size(16.0).color(t().accent));
        }
        page_link(app, ui, "Which drives work", setup::DRIVES_4K);
        if reading {
            dim(ui, "Not while a drive is being read.");
        } else if app.state.tools.makemkvcon.is_none() {
            dim(ui, "Needs MakeMKV.");
        }
    });
}

fn drive_line(ui: &mut Ui, drive: &DriveReport) {
    let verdict = drive.reads_4k();
    let (icon, color) = match verdict {
        Reads4k::Yes => (icons::CHECK_CIRCLE, t().good),
        Reads4k::WithOtherFirmware | Reads4k::No => (icons::MINUS, t().dim),
        Reads4k::Unknown => (icons::INFO, t().dim),
    };
    ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
        ui.label(egui::RichText::new(icon).font(theme::icon_fill(19.0)).color(color));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(egui::RichText::new(&drive.name).font(theme::medium(13.0)));
            kit::dim(ui, verdict.to_string());
            for line in &drive.details {
                ui.label(egui::RichText::new(line).font(theme::mono(11.0)).color(t().dim));
            }
        });
    });
}
