//! Everything the user can do from more than one place: one name, icon, shortcut and rule per action, used by
//! buttons, menus and keys alike.
use crate::app::{App, Place};
use crate::state::{RipMode, Selection, TabState};
use crate::{icons, kit};
use eframe::egui::{Context, Key, KeyboardShortcut, Modifiers, Ui};
use mrr_core::{DiscKind, Source};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Rip,
    PullIso,
    Backup,
    Rescan,
    Tray,
    OpenImage,
    OpenFolder,
    PickBest,
    PickAll,
    PickNone,
    ShowLog,
    Rips,
    Backups,
    Plugins,
    Settings,
}

impl Command {
    const ALL: [Self; 15] = [
        Self::Rip, Self::PullIso, Self::Backup, Self::Rescan, Self::Tray, Self::OpenImage, Self::OpenFolder, Self::PickBest, Self::PickAll, Self::PickNone,
        Self::ShowLog, Self::Rips, Self::Backups, Self::Plugins, Self::Settings,
    ];

    pub fn icon(self) -> &'static str {
        match self {
            Self::Rip => icons::DOWNLOAD,
            Self::PullIso => icons::DISC,
            Self::Backup => icons::ARCHIVE,
            Self::Rescan => icons::REFRESH,
            Self::Tray => icons::EJECT,
            Self::OpenImage => icons::DISC,
            Self::OpenFolder => icons::FOLDER_OPEN,
            Self::PickBest => icons::STAR,
            Self::PickAll => icons::LIST_CHECKS,
            Self::PickNone => icons::SQUARE,
            Self::ShowLog => icons::TERMINAL,
            Self::Rips => icons::STACK,
            Self::Backups => icons::ARCHIVE,
            Self::Plugins => icons::PUZZLE,
            Self::Settings => icons::GEAR,
        }
    }

    pub fn label(self, app: &App) -> &'static str {
        match self {
            Self::Rip => "Rip",
            Self::PullIso => "Pull disc ISO",
            Self::Backup => "Back up the whole disc",
            Self::Rescan => "Read the disc again",
            Self::Tray if app.state.tab().is_some_and(|tab| matches!(tab.state, TabState::Empty { tray_open: true })) => "Close the tray",
            Self::Tray => "Eject",
            Self::OpenImage => "Open a disc image…",
            Self::OpenFolder => "Open a disc folder…",
            Self::PickBest => "Suggested",
            Self::PickAll => "All",
            Self::PickNone => "None",
            Self::ShowLog => "Show the scan log",
            Self::Rips => "Rips",
            Self::Backups => "Backups",
            Self::Plugins => "Plugins",
            Self::Settings => "Settings",
        }
    }

    pub fn shortcut(self) -> Option<KeyboardShortcut> {
        let key = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND, key));
        match self {
            Self::Rip => key(Key::Enter),
            Self::PullIso => key(Key::I),
            Self::Rescan => key(Key::R),
            Self::Tray => key(Key::E),
            Self::OpenImage => key(Key::O),
            Self::PickAll => key(Key::A),
            Self::Rips => key(Key::J),
            Self::Backup => key(Key::B),
            Self::Settings => key(Key::Comma),
            _ => None,
        }
    }

    pub fn enabled(self, app: &App) -> bool {
        let tab = app.state.tab();
        let on_disc = app.place == Place::Disc && tab.is_some();
        let ready = on_disc && tab.is_some_and(|t| matches!(t.state, TabState::Ready { .. }));
        let busy = tab.is_some_and(|t| app.state.is_reading(&t.source));
        match self {
            Self::Rip => ready && tab.is_some_and(|t| t.disc().is_some_and(|d| d.protection.readable)) && app.state.job_spec(app.state.active, RipMode::Default).is_some(),
            Self::PullIso => {
                ready
                    && tab.is_some_and(|t| {
                        t.disc().is_some_and(|d| d.kind != DiscKind::AudioCd && d.sectors > 0)
                            && !matches!(t.source, Source::Folder(_))
                    })
                    && !app.state.is_pulling_iso()
            }
            Self::Backup => ready && tab.is_some_and(|t| t.disc().is_some_and(|d| d.kind != DiscKind::AudioCd && d.protection.readable) && t.is_drive()) && !app.state.is_backing_up(),
            Self::Rescan => on_disc && !busy && tab.is_some_and(|t| !matches!(t.state, TabState::Empty { .. })),
            Self::Tray => on_disc && !busy && tab.is_some_and(|t| t.is_drive()),
            Self::PickBest | Self::PickAll | Self::PickNone => ready,
            Self::ShowLog => on_disc && tab.is_some_and(|t| !t.log.is_empty()),
            Self::OpenImage | Self::OpenFolder | Self::Rips | Self::Backups | Self::Plugins | Self::Settings => true,
        }
    }

    pub fn run(self, app: &mut App) {
        let index = app.state.active;
        match self {
            Self::Rip => app.state.rip(index, RipMode::Default),
            Self::PullIso => app.state.rip(index, RipMode::Iso),
            Self::Backup => app.state.rip(index, RipMode::Backup),
            Self::Rescan => {
                if let Some(key) = app.state.tab().map(|tab| tab.key) {
                    app.state.scan(key);
                }
            }
            Self::Tray => app.state.eject(),
            Self::OpenImage => app.state.pick_iso(),
            Self::OpenFolder => app.state.pick_folder(),
            Self::PickBest | Self::PickAll | Self::PickNone => {
                let settings = app.state.settings.clone();
                let Some(TabState::Ready { scan, selection }) = app.state.tab_mut().map(|tab| &mut tab.state) else { return };
                let all = self == Self::PickAll;
                if self == Self::PickBest {
                    let fresh = Selection::new(scan, &settings);
                    (selection.titles, selection.streams, selection.tracks) = (fresh.titles, fresh.streams, fresh.tracks);
                } else {
                    selection.titles = scan.disc.titles.iter().filter(|t| all && t.duplicate_of.is_none()).map(|t| t.id).collect();
                    selection.tracks = scan.disc.tracks.iter().filter(|t| all && t.audio).map(|t| t.number).collect();
                }
            }
            Self::ShowLog => app.show_log = true,
            Self::Rips => app.place = Place::Rips,
            Self::Backups => {
                app.place = Place::Backups;
                app.state.find_backups();
            }
            // Pressed while one plugin is open, it leads back to all of them.
            Self::Plugins => (app.place, app.open_plugin) = (Place::Plugins, None),
            Self::Settings => app.place = Place::Settings,
        }
    }
}

/// Runs the commands whose keys were pressed.
pub fn shortcuts(app: &mut App, ctx: &Context) {
    // Ctrl+A belongs to a text field while one is being typed in.
    let typing = ctx.egui_wants_keyboard_input();
    for command in Command::ALL {
        if let Some(shortcut) = command.shortcut()
            && !(typing && command == Command::PickAll)
            && command.enabled(app)
            && ctx.input_mut(|i| i.consume_shortcut(&shortcut))
        {
            command.run(app);
        }
    }
}

pub fn tip(app: &App, ui: &Ui, command: Command) -> String {
    match command.shortcut() {
        Some(shortcut) => format!("{} ({})", command.label(app), ui.ctx().format_shortcut(&shortcut)),
        None => command.label(app).to_owned(),
    }
}

pub fn icon_button(app: &mut App, ui: &mut Ui, command: Command) {
    let tip = tip(app, ui, command);
    if ui.add_enabled_ui(command.enabled(app), |ui| kit::icon_button(ui, command.icon(), &tip)).inner.clicked() {
        command.run(app);
    }
}

pub fn button(app: &mut App, ui: &mut Ui, command: Command) {
    if ui.add_enabled_ui(command.enabled(app), |ui| kit::button(ui, command.icon(), command.label(app))).inner.clicked() {
        command.run(app);
    }
}

pub fn link(app: &mut App, ui: &mut Ui, command: Command) {
    if ui.add_enabled_ui(command.enabled(app), |ui| kit::link(ui, command.label(app))).inner.clicked() {
        command.run(app);
    }
}

pub fn menu_item(app: &mut App, ui: &mut Ui, command: Command) {
    let mut item = eframe::egui::Button::new(command.label(app));
    if let Some(shortcut) = command.shortcut() {
        item = item.shortcut_text(ui.ctx().format_shortcut(&shortcut));
    }
    if ui.add_enabled(command.enabled(app), item).clicked() {
        command.run(app);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_not_shared() {
        let keys: Vec<_> = Command::ALL.iter().filter_map(|c| c.shortcut()).collect();
        for (index, key) in keys.iter().enumerate() {
            assert!(!keys[..index].contains(key), "{key:?} is used twice");
        }
    }
}
