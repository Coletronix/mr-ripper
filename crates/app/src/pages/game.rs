//! A ROM game disc: detected platform, installer/autorun info, and Windows + Linux bundle preview.
use crate::app::App;
use crate::icons;
use crate::kit::{self, card, dim, notice};
use crate::state::TabState;
use crate::theme::{self, t};
use eframe::egui::{self, Ui};
#[cfg(target_os = "linux")]
use mrr_core::GamePlatform;
use mrr_engine::settings::GameFormat;

/// Editable game name, used for the output folder and ISO filename.
pub fn fields(app: &mut App, ui: &mut Ui) {
    let Some(TabState::Ready { selection, .. }) = app.state.tab_mut().map(|t| &mut t.state) else { return };
    let width = ui.available_width().min(560.0);
    ui.add(
        egui::TextEdit::singleline(&mut selection.name)
            .font(theme::semibold(19.0))
            .hint_text("Name of the game")
            .desired_width(width),
    );
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(tab) = app.state.tab() else { return };
    let Some(disc) = tab.disc() else { return };
    let Some(game) = disc.game.clone() else { return };
    let format = app.state.settings.game_format;
    let tools = app.state.tools.clone();

    kit::heading(ui, "Game disc", 15.0, |_| {});
    ui.spacing_mut().item_spacing.y = 10.0;

    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        detail(ui, "Platform", game.platform.label());
        if !game.volume_label.is_empty() {
            detail(ui, "Volume label", &game.volume_label);
        }
        if let Some(installer) = &game.installer {
            detail(ui, "Installer", installer);
        }
        if let Some(autorun) = &game.autorun {
            detail(ui, "Autorun", autorun);
        }
        if let Some(exe) = &game.executable {
            detail(ui, "Executable", exe);
        }
        if !game.win_compat.is_empty() {
            let compat_label = match game.win_compat.as_str() {
                "win98" => "Windows 98 compatibility",
                "winxp" => "Windows XP compatibility",
                "win10" => "Windows 10 compatibility",
                other => other,
            };
            detail(ui, "Compatibility", compat_label);
        }
        detail(ui, "Disc files", &format!("{} files", game.files));
    });

    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(egui::RichText::new("Playable on Windows and Linux").font(theme::semibold(13.5)));
        dim(ui, game.platform.runtime_hint());
        ui.add_space(2.0);
        let bullets = match format {
            GameFormat::PlayableBundle => [
                "Copies the entire disc to a clean ISO image.",
                "Extracts the disc files to disc/ so Linux (Wine) needs no root mounting.",
                "Creates Play.bat / Play.ps1 for Windows (mounts the ISO as a virtual CD drive).",
                "Creates play.sh and a .desktop launcher for Linux (sets up an isolated Wine prefix with D: as CD-ROM).",
            ],
            GameFormat::IsoWithLaunchers => [
                "Copies the entire disc to a clean ISO image.",
                "Creates Play.bat / Play.ps1 for Windows (mounts the ISO natively).",
                "Creates play.sh and a .desktop launcher for Linux (mounts the ISO on launch).",
                "Smaller on disk; requires udisksctl or fuseiso on Linux to mount the ISO.",
            ],
        };
        for line in bullets {
            ui.horizontal_top(|ui| {
                ui.label(egui::RichText::new("•").color(t().accent_ink));
                ui.add(egui::Label::new(egui::RichText::new(line).size(12.5)).wrap());
            });
        }
    });

    if game.has_audio_tracks {
        notice(
            ui,
            icons::WARNING,
            t().warning,
            "This disc also contains CD audio tracks. The game data will be ripped, though in-game CD soundtrack playback may need a BIN/CUE image.",
        );
    }

    #[cfg(target_os = "linux")]
    match game.platform {
        GamePlatform::WindowsPc if app.state.tools_ready && tools.wine.is_none() => {
            notice(
                ui,
                icons::INFO,
                t().accent_ink,
                "Wine was not found on this PC. The game can still be ripped now; install Wine (sudo apt install wine) to play it on Linux.",
            );
        }
        GamePlatform::DosPc if app.state.tools_ready && tools.dosbox.is_none() => {
            notice(
                ui,
                icons::INFO,
                t().accent_ink,
                "DOSBox was not found on this PC. Install DOSBox (sudo apt install dosbox) to play it on Linux.",
            );
        }
        _ => {}
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tools;
}

fn detail(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.allocate_ui(egui::vec2(100.0, 18.0), |ui| {
            ui.set_min_width(100.0);
            ui.label(egui::RichText::new(label).size(12.5).color(t().dim));
        });
        // The whole of it shows when it is pointed at.
        ui.add(egui::Label::new(egui::RichText::new(value).size(12.5)).truncate());
    });
}
