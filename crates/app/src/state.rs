//! What the window knows: sources (one row of the sidebar each), selections, and the threads that feed them.
use crate::setup::{News, Setup};
use eframe::egui;
use mrr_core::{Album, CancelToken, Disc, DiscKind, Event, LogLevel, Need, Progress, Source, StreamKind};
use mrr_engine::backups::{self, Backup};
use mrr_engine::film::{Candidate, Film, tmdb::Tmdb};
use mrr_engine::events::{self, DriveNews, EventKind, Happening};
use mrr_engine::job::{JobSpec, TitlePick, Work};
use mrr_engine::makemkv_status::Licence;
use mrr_engine::plugins::{self, Dispatcher, Plugin, Plugins};
use mrr_engine::queue::{Queue, Resources};
use mrr_engine::session::{self, Scan};
use mrr_engine::settings::{AudioFormat, GameFormat, Settings, VideoFormat};
use mrr_engine::tools::Tools;
use mrr_engine::watch::{self, DriveStatus, TrayState};
use mrr_engine::{names, picks};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// What kind of job to build from the current tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RipMode {
    Default,
    Backup,
    Iso,
}

/// How the search for the film on a disc stands.
#[derive(Default)]
pub enum Lookup {
    #[default]
    Idle,
    Searching,
    Found(Vec<Candidate>),
    Failed(String),
}

/// The film database's key, as far as it was tried out.
#[derive(Default)]
pub struct FilmKey {
    pub busy: bool,
    pub answer: Option<Result<(), String>>,
}

#[derive(Default)]
pub struct Selection {
    /// Picked titles and the streams kept of each. A title keeps its stream choice while it is not picked.
    pub titles: BTreeSet<u32>,
    pub streams: BTreeMap<u32, BTreeSet<u32>>,
    pub tracks: BTreeSet<u8>,
    pub album: Album,
    pub album_index: usize,
    /// The film's or show's name, used by file name templates.
    pub name: String,
    pub year: String,
    /// The film this is, once found or chosen.
    pub film: Option<Box<Film>>,
    pub lookup: Lookup,
    /// Titles whose tracks are listed, and whether extras are.
    pub expanded: BTreeSet<u32>,
    pub show_others: bool,
}

impl Selection {
    pub fn new(scan: &Scan, settings: &Settings) -> Self {
        let disc = &scan.disc;
        let titles: BTreeSet<u32> = picks::default_titles(disc).into_iter().collect();
        Self {
            // A film shows its tracks at once; a list of episodes stays short.
            expanded: if titles.len() == 1 { titles.clone() } else { BTreeSet::new() },
            film: None,
            lookup: Lookup::Idle,
            show_others: false,
            titles,
            streams: disc.titles.iter().map(|t| (t.id, picks::default_streams(t, settings).into_iter().collect())).collect(),
            tracks: disc.tracks.iter().filter(|t| t.audio).map(|t| t.number).collect(),
            album: scan.albums.first().cloned().unwrap_or_default(),
            album_index: 0,
            name: disc.name.clone(),
            year: String::new(),
        }
    }
}

#[expect(clippy::large_enum_variant, reason = "one per open disc")]
pub enum TabState {
    /// A drive without a disc, or with its tray open.
    Empty { tray_open: bool },
    Scanning { step: String, progress: Progress, cancel: CancelToken },
    Ready { scan: Box<Scan>, selection: Selection },
    Failed { message: String, need: Option<Need> },
}

pub struct Tab {
    pub key: u64,
    pub source: Source,
    pub label: String,
    pub model: String,
    pub state: TabState,
    /// A name and year that are known better than from the disc: a backup's file name.
    pub name: Option<(String, String)>,
    pub log: Vec<(LogLevel, String)>,
    /// Rip as soon as the film is known.
    rip_when_known: bool,
}

impl Tab {
    pub fn is_drive(&self) -> bool {
        matches!(self.source, Source::Drive(_))
    }
    pub fn title(&self) -> String {
        match &self.state {
            TabState::Ready { scan, selection } => {
                let name = if scan.disc.kind == DiscKind::AudioCd { &selection.album.title } else { &selection.name };
                if name.is_empty() { scan.disc.kind.label().to_owned() } else { name.clone() }
            }
            _ => self.label.clone(),
        }
    }
    pub fn disc(&self) -> Option<&Disc> {
        match &self.state {
            TabState::Ready { scan, .. } => Some(&scan.disc),
            _ => None,
        }
    }
}

pub enum Message {
    Drives(Vec<DriveStatus>),
    ScanEvent(u64, u64, Event),
    ScanDone(u64, u64, Box<mrr_core::Result<Scan>>),
    Tools(Box<Tools>),
    Open(Option<PathBuf>),
    OutputDir(Option<PathBuf>, DiscKind),
    Note(LogLevel, String),
    Cover(u64, usize, Vec<u8>),
    Setup(News),
    /// What a search found, and the film if there is no doubt.
    FilmsFound(u64, u64, Box<mrr_core::Result<(Vec<Candidate>, Option<Film>)>>),
    Film(u64, u64, Box<mrr_core::Result<Film>>),
    FilmKey(String, Result<(), String>),
    Backups(Vec<Folder>),
    BackupDir(Option<PathBuf>),
    BackupFolder(Option<PathBuf>),
    ThemeImport(Option<PathBuf>),
    ThemeExport(Option<PathBuf>, String),
    /// A file for a field of a plugin: the plugin, which use of it, and the field.
    PluginFile(String, usize, String, Option<PathBuf>),
}

/// A folder with backups, or why it cannot be looked into.
pub struct Folder {
    pub path: PathBuf,
    pub found: Result<Vec<Backup>, String>,
}

pub struct Toast {
    pub level: LogLevel,
    pub text: String,
    pub until: f64,
}

pub struct State {
    pub settings: Settings,
    saved_settings: Settings,
    pub tools: Arc<Tools>,
    pub tools_ready: bool,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub queue: Arc<Queue>,
    pub toasts: Vec<Toast>,
    pub setup: Setup,
    /// `None` until they were looked for.
    pub backups: Option<Vec<Folder>>,
    pub film_key: FilmKey,
    /// Set when the user imports a theme file, so the app switches to it on the next frame.
    pub imported_theme: Option<String>,
    pub plugins: Plugins,
    pub dispatcher: Dispatcher,
    /// What was told about the disc in each drive, by tab: reading it again is no news.
    told: BTreeMap<u64, Vec<EventKind>>,
    /// When MakeMKV was last asked about its licence.
    licence_asked: std::time::Instant,
    next_key: u64,
    /// Scan runs per tab: a late message from a replaced scan is dropped.
    runs: BTreeMap<u64, u64>,
    /// The size of the disc last seen in each drive, by tab.
    sectors: BTreeMap<u64, u64>,
    finished: BTreeSet<u64>,
    /// Covers that were asked for already, by tab and release.
    covers: BTreeSet<(u64, usize)>,
    sender: Sender<Message>,
    receiver: Receiver<Message>,
    pub(crate) ctx: egui::Context,
    watcher: Option<watch::Watcher>,
    pub demo: bool,
}

impl State {
    pub fn new(ctx: &egui::Context, demo: bool) -> Self {
        let (sender, receiver) = channel();
        let resources = Arc::new(Resources::default());
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new({
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        });
        let dispatcher = Dispatcher::new(wake.clone());
        let queue = Queue::new(resources.clone(), Arc::new(session::run), wake).with_reports(Arc::new({
            let dispatcher = dispatcher.clone();
            move |happening| {
                dispatcher.report(&happening);
            }
        }));
        let queue = Arc::new(queue);
        let (settings, trouble) = if demo { Default::default() } else { Settings::load() };
        let mut state = Self {
            saved_settings: settings.clone(),
            settings,
            tools: Arc::default(),
            tools_ready: false,
            tabs: Vec::new(),
            active: 0,
            queue,
            toasts: Vec::new(),
            setup: Setup::default(),
            backups: None,
            film_key: FilmKey::default(),
            imported_theme: None,
            plugins: Plugins::default(),
            dispatcher,
            told: BTreeMap::new(),
            licence_asked: std::time::Instant::now(),
            next_key: 1,
            runs: BTreeMap::new(),
            sectors: BTreeMap::new(),
            finished: BTreeSet::new(),
            covers: BTreeSet::new(),
            sender,
            receiver,
            ctx: ctx.clone(),
            watcher: None,
            demo,
        };
        if let Some(trouble) = trouble {
            let text = match Settings::keep_damaged() {
                Ok(path) => {
                    // Now, or the next start would find no file at all.
                    if let Err(error) = state.settings.save(&state.settings) {
                        log::warn!("the settings were not saved: {error}");
                    }
                    format!("{trouble}. The old file was kept as {}", path.display())
                }
                Err(error) => format!("{trouble}. It could not be kept: {error}"),
            };
            state.toasts.push(Toast { level: LogLevel::Warning, text, until: 30.0 });
        }
        state.load_plugins();
        if !demo {
            state.detect_tools();
            let (dispatcher, news) = (state.dispatcher.clone(), Mutex::new(DriveNews::default()));
            let (sender, ctx) = (Mutex::new(state.sender.clone()), ctx.clone());
            state.watcher = Some(watch::Watcher::start(resources, move |drives| {
                for happening in news.lock().map(|mut news| news.look(&drives)).unwrap_or_default() {
                    dispatcher.report(&happening);
                }
                if let Ok(sender) = sender.lock() {
                    let _ = sender.send(Message::Drives(drives));
                }
                ctx.request_repaint();
            }));
        }
        state
    }

    pub(crate) fn spawn(&self, work: impl FnOnce(&Sender<Message>) + Send + 'static) {
        let (sender, ctx) = (self.sender.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            work(&sender);
            ctx.request_repaint();
        });
    }

    pub fn detect_tools(&mut self) {
        self.tools_ready = false;
        self.find_tools();
    }

    /// Looks for the tools again while what is known stays in use.
    pub fn find_tools(&mut self) {
        let paths = self.settings.tool_paths.clone();
        self.spawn(move |sender| {
            let _ = sender.send(Message::Tools(Box::new(Tools::detect(&paths))));
        });
    }

    pub fn toast(&mut self, level: LogLevel, text: impl Into<String>) {
        let seconds = if level == LogLevel::Error { 9.0 } else { 4.5 };
        let until = self.ctx.input(|i| i.time) + seconds;
        self.toasts.push(Toast { level, text: text.into(), until });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.ctx.request_repaint();
    }

    pub fn add_tab(&mut self, source: Source, label: String, model: String, state: TabState) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        self.tabs.push(Tab { key, source, label, model, state, name: None, log: Vec::new(), rip_when_known: false });
        key
    }

    pub fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }
    pub fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// Makes a backup the disc to rip from.
    pub fn open_backup(&mut self, backup: &Backup) {
        self.open_named(&backup.path, Some((backup.name.clone(), backup.year.clone())));
    }
    pub fn open_path(&mut self, path: &Path) {
        self.open_named(path, None);
    }
    fn open_named(&mut self, path: &Path, name: Option<(String, String)>) {
        let source = Source::guess(path);
        if let Some(index) = self.tabs.iter().position(|tab| tab.source == source) {
            self.active = index;
            return;
        }
        let label = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        let key = self.add_tab(source, label, String::new(), TabState::Empty { tray_open: false });
        self.active = self.tabs.len() - 1;
        self.tabs[self.active].name = name;
        self.scan(key);
    }

    pub fn close_tab(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get(index) {
            if let TabState::Scanning { cancel, .. } = &tab.state {
                cancel.cancel();
            }
            self.runs.remove(&tab.key);
            self.tabs.remove(index);
            if self.active >= index && self.active > 0 {
                self.active -= 1;
            }
        }
    }

    pub fn scan(&mut self, key: u64) {
        if self.demo {
            return;
        }
        let run = self.runs.entry(key).or_default();
        *run += 1;
        let run = *run;
        self.covers.retain(|(tab, _)| *tab != key);
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.key == key) else { return };
        if let TabState::Scanning { cancel, .. } = &tab.state {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        tab.state = TabState::Scanning { step: "Looking at the disc".into(), progress: Progress::default(), cancel: cancel.clone() };
        tab.log.clear();
        let source = tab.source.clone();
        let (settings, paths) = (self.settings.clone(), self.settings.tool_paths.clone());
        let tools = if self.tools_ready { Some(self.tools.clone()) } else { None };
        let resources = self.queue.resources.clone();
        let ctx = self.ctx.clone();
        self.spawn(move |sender| {
            let events = Mutex::new(sender.clone());
            let sink = move |event: Event| {
                if let Ok(events) = events.lock() {
                    let _ = events.send(Message::ScanEvent(key, run, event));
                }
                ctx.request_repaint();
            };
            let tools = tools.unwrap_or_else(|| Arc::new(Tools::detect(&paths)));
            let reader = resources.reader(&source);
            let result = reader.acquire(&cancel).and_then(|_slot| session::scan(&source, &settings, &tools, &sink, &cancel));
            let _ = sender.send(Message::ScanDone(key, run, Box::new(result)));
        });
    }

    /// Reads messages from the threads. Called once a frame.
    pub fn update(&mut self) {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                Message::Drives(drives) => self.update_drives(drives),
                Message::ScanEvent(key, run, event) => {
                    if self.runs.get(&key) != Some(&run) {
                        continue;
                    }
                    let Some(tab) = self.tabs.iter_mut().find(|tab| tab.key == key) else { continue };
                    match event {
                        Event::Log { level, message } => tab.log.push((level, message)),
                        Event::Step { name } => {
                            tab.log.push((LogLevel::Info, name.clone()));
                            if let TabState::Scanning { step, progress, .. } = &mut tab.state {
                                *step = name;
                                *progress = Progress::default();
                            }
                        }
                        Event::Progress(now) => {
                            if let TabState::Scanning { progress, .. } = &mut tab.state {
                                *progress = now;
                            }
                        }
                        _ => {}
                    }
                }
                Message::ScanDone(key, run, result) => {
                    if self.runs.get(&key) != Some(&run) {
                        continue;
                    }
                    let Some(index) = self.tabs.iter().position(|tab| tab.key == key) else { continue };
                    self.scan_news(index, &result);
                    self.tabs[index].state = match *result {
                        Ok(scan) => {
                            let mut selection = Selection::new(&scan, &self.settings);
                            if let Some((name, year)) = self.tabs[index].name.clone() {
                                (selection.name, selection.year) = (name, year);
                            }
                            TabState::Ready { scan: Box::new(scan), selection }
                        }
                        Err(mrr_core::Error::NoDisc) => TabState::Empty { tray_open: false },
                        Err(error) => {
                            self.tabs[index].log.push((LogLevel::Error, error.to_string()));
                            let need = if let mrr_core::Error::Blocked { need, .. } = &error { Some(*need) } else { None };
                            TabState::Failed { message: error.to_string(), need }
                        }
                    };
                    let readable = self.tabs[index].disc().is_some_and(|disc| disc.protection.readable);
                    if readable && self.settings.auto_rip && self.tabs[index].is_drive() {
                        if self.settings.film_database().is_some() && self.holds_one_film(key) {
                            self.tabs[index].rip_when_known = true;
                            self.look_up_film(key);
                        } else {
                            self.rip(index, RipMode::Default);
                        }
                    }
                }
                Message::Tools(tools) => {
                    self.tools = Arc::new(*tools);
                    self.tools_ready = true;
                    self.tools_changed();
                }
                Message::Setup(news) => self.setup_news(news),
                Message::Open(path) => {
                    if let Some(path) = path {
                        self.open_path(&path);
                    }
                }
                Message::OutputDir(path, kind) => {
                    if let Some(path) = path {
                        *self.output_dir_mut(kind) = path;
                    }
                }
                Message::FilmsFound(key, run, result) => {
                    if self.runs.get(&key) == Some(&run) {
                        self.films_found(key, *result);
                    }
                }
                Message::Film(key, run, result) => {
                    if self.runs.get(&key) == Some(&run) {
                        match *result {
                            Ok(film) => self.set_film(key, film),
                            Err(error) => self.toast(LogLevel::Error, error.to_string()),
                        }
                    }
                }
                Message::FilmKey(key, answer) => {
                    if key == self.settings.tmdb_key {
                        self.film_key = FilmKey { busy: false, answer: Some(answer) };
                    }
                }
                Message::Backups(folders) => self.backups = Some(folders),
                Message::BackupDir(path) => {
                    if let Some(path) = path {
                        self.settings.backup_dir = path;
                        self.find_backups();
                    }
                }
                Message::BackupFolder(path) => {
                    if let Some(path) = path.filter(|path| *path != self.settings.backup_dir && !self.settings.backup_folders.contains(path)) {
                        self.settings.backup_folders.push(path);
                        self.find_backups();
                    }
                }
                Message::ThemeImport(path) => {
                    if let Some(path) = path {
                        match crate::theme::library::import_file(&path) {
                            Ok(ids) => {
                                if let Some(first) = ids.first() {
                                    let name = crate::theme::library::name(first);
                                    self.imported_theme = Some(first.clone());
                                    let extra = if ids.len() > 1 { format!(" (and {} more)", ids.len() - 1) } else { String::new() };
                                    self.toast(LogLevel::Info, format!("Added theme “{name}”{extra}"));
                                }
                            }
                            Err(error) => self.toast(LogLevel::Error, error),
                        }
                    }
                }
                Message::ThemeExport(path, text) => {
                    if let Some(path) = path {
                        match std::fs::write(&path, text.as_bytes()) {
                            Ok(()) => self.toast(LogLevel::Info, format!("Exported theme to {}", path.display())),
                            Err(error) => self.toast(LogLevel::Error, format!("Could not save theme: {error}")),
                        }
                    }
                }
                Message::PluginFile(plugin, index, ask, path) => {
                    let chosen = self.settings.plugins.get_mut(&plugin).and_then(|choices| choices.uses.get_mut(index));
                    if let (Some(chosen), Some(path)) = (chosen, path) {
                        chosen.answers.insert(ask, path.to_string_lossy().into_owned());
                    }
                }
                Message::Note(level, text) => self.toast(level, text),
                Message::Cover(key, index, data) => {
                    let tab = self.tabs.iter_mut().find(|tab| tab.key == key);
                    if let Some(TabState::Ready { scan, selection }) = tab.map(|tab| &mut tab.state) {
                        if selection.album_index == index {
                            selection.album.cover = Some(data.clone());
                        }
                        if let Some(album) = scan.albums.get_mut(index) {
                            album.cover = Some(data);
                        }
                    }
                }
            }
        }
        self.watch_setup();
        for job in self.queue.jobs() {
            let (over, failed, lost) = {
                let state = job.state();
                let failed = if let mrr_engine::job::Phase::Failed(reason) = &state.phase { Some(reason.clone()) } else { None };
                (state.phase == mrr_engine::job::Phase::Done || failed.is_some(), failed, state.lost_sectors())
            };
            if over && self.finished.insert(job.id) && !self.demo {
                if matches!(job.spec.work, Work::Backup | Work::Iso { .. }) {
                    self.find_backups();
                }
                match failed {
                    None if lost > 0 => self.toast(LogLevel::Warning, format!("{} has problems: {lost} sectors could not be read", job.spec.title())),
                    None => self.toast(LogLevel::Info, format!("{} is ready", job.spec.title())),
                    Some(reason) => self.toast(LogLevel::Error, format!("{}: {reason}", job.spec.title())),
                }
            }
        }
        for (name, reason) in self.dispatcher.take_troubles() {
            self.toast(LogLevel::Error, format!("{name}: {reason}"));
        }
        if self.settings != self.saved_settings && !self.demo && !self.ctx.input(|i| i.pointer.any_down()) {
            let plugins = self.saved_settings.plugins.clone();
            match self.settings.save(&self.saved_settings) {
                // With what another window changed in the meantime.
                Ok(all) => self.settings = all,
                Err(error) => self.toast(LogLevel::Error, format!("Settings were not saved: {error}")),
            }
            self.saved_settings = self.settings.clone();
            if self.settings.plugins != plugins {
                self.dispatcher.configure(self.plugins.clone(), self.settings.plugins.clone());
            }
        }
    }

    fn update_drives(&mut self, drives: Vec<DriveStatus>) {
        let gone: Vec<usize> = (0..self.tabs.len())
            .rev()
            .filter(|&i| matches!(&self.tabs[i].source, Source::Drive(path) if !drives.iter().any(|d| d.path == *path)))
            .collect();
        for index in gone {
            self.close_tab(index);
        }
        let mut scan = Vec::new();
        for drive in drives {
            let source = Source::Drive(drive.path.clone());
            let empty = TabState::Empty { tray_open: drive.tray == TrayState::Open };
            let position = self.tabs.iter().position(|tab| tab.source == source);
            let index = position.unwrap_or_else(|| {
                let at = self.tabs.iter().filter(|tab| tab.is_drive()).count();
                self.add_tab(source.clone(), drive.name.clone(), drive.model.clone(), TabState::Empty { tray_open: false });
                if let Some(tab) = self.tabs.pop() {
                    self.tabs.insert(at, tab);
                    if self.tabs.len() > 1 && at <= self.active {
                        self.active += 1;
                    }
                }
                at
            });
            let tab = &mut self.tabs[index];
            match drive.tray {
                TrayState::Busy => {}
                TrayState::Loaded => {
                    let before = self.sectors.insert(tab.key, drive.sectors).unwrap_or(0);
                    let swapped = before != 0 && drive.sectors != 0 && before != drive.sectors;
                    if swapped {
                        self.told.remove(&tab.key);
                    }
                    if swapped || matches!(tab.state, TabState::Empty { .. }) {
                        scan.push(tab.key);
                    }
                }
                TrayState::Incompatible => {
                    let had_disc = self.sectors.remove(&tab.key).is_some_and(|s| s > 0);
                    if had_disc || matches!(tab.state, TabState::Empty { .. }) {
                        scan.push(tab.key);
                    }
                }
                TrayState::Open | TrayState::Empty => {
                    if let TabState::Scanning { cancel, .. } = &tab.state {
                        cancel.cancel();
                    }
                    self.runs.entry(tab.key).and_modify(|run| *run += 1);
                    self.sectors.remove(&tab.key);
                    self.told.remove(&tab.key);
                    tab.state = empty;
                }
            }
        }
        for key in scan {
            self.scan(key);
        }
    }

    /// Tells about the disc in a drive, once for each kind of news.
    fn disc_news(&mut self, index: usize, happening: Happening) {
        let tab = &self.tabs[index];
        let Some(kind) = happening.kind.filter(|_| tab.is_drive() && !self.demo) else { return };
        let told = self.told.entry(tab.key).or_default();
        if !told.contains(&kind) {
            told.push(kind);
            self.dispatcher.report(&happening);
        }
    }

    fn scan_news(&mut self, index: usize, result: &mrr_core::Result<Scan>) {
        if let Some(happening) = events::scanned(&self.tabs[index].source, result) {
            self.disc_news(index, happening);
        }
        // The window can stay open for weeks.
        if self.licence_asked.elapsed() > std::time::Duration::from_secs(24 * 3600) {
            self.licence_asked = std::time::Instant::now();
            self.ask_status();
        }
    }

    /// Tells that MakeMKV's licence is about to end, once for each end.
    pub(crate) fn licence_news(&mut self, licence: &Licence) {
        let end = licence.to_string();
        if !self.demo
            && self.settings.licence_told != end
            && let Some(happening) = events::licence_ends(licence)
            && self.dispatcher.report(&happening)
        {
            self.settings.licence_told = end;
        }
    }

    /// Looks into the folder of added plugins.
    pub fn load_plugins(&mut self) {
        // The demo shows no one's own.
        self.plugins = Plugins::load(&if self.demo { PathBuf::new() } else { plugins::folder() });
        if !self.demo {
            self.dispatcher.configure(self.plugins.clone(), self.settings.plugins.clone());
        }
    }

    pub fn open_plugins_folder(&mut self) {
        let folder = plugins::folder();
        if !self.demo
            && let Err(error) = std::fs::create_dir_all(&folder).and_then(|()| open::that_detached(&folder))
        {
            self.toast(LogLevel::Error, format!("{}: {error}", folder.display()));
        }
    }

    /// Puts a pasted link into its plugin and turns that on. A second link gets a use of its own.
    pub fn use_link(&mut self, plugin: &Plugin, link: String) {
        let Some(ask) = plugin.manifest.ask.first().map(|ask| ask.id.clone()) else { return };
        let choices = self.settings.plugins.entry(plugin.id.clone()).or_default();
        // An added plugin is only turned on by the button that says what it does.
        choices.on |= plugin.is_built_in();
        let is = |chosen: &plugins::Use, wanted: &str| chosen.answers.get(&ask).map_or("", |a| a.trim()) == wanted;
        if choices.uses.iter().any(|chosen| is(chosen, &link)) {
            return;
        }
        let index = choices.uses.iter().position(|chosen| is(chosen, "")).unwrap_or_else(|| {
            choices.uses.push(plugin.new_use());
            choices.uses.len() - 1
        });
        choices.uses[index].answers.insert(ask, link);
    }

    pub fn pick_plugin_file(&self, plugin: String, index: usize, ask: String) {
        self.spawn(move |sender| {
            let _ = sender.send(Message::PluginFile(plugin, index, ask, rfd::FileDialog::new().set_title("Choose a program or script").pick_file()));
        });
    }

    /// Fetches the cover of a release other than the first, once.
    pub fn fetch_cover(&mut self, key: u64, index: usize) {
        if self.demo || !self.settings.online_metadata || !self.covers.insert((key, index)) {
            return;
        }
        let Some(TabState::Ready { scan, .. }) = self.tabs.iter().find(|tab| tab.key == key).map(|tab| &tab.state) else { return };
        let Some(release) = scan.albums.get(index).map(|album| album.musicbrainz_release.clone()) else { return };
        self.spawn(move |sender| {
            if let Ok(Some(data)) = mrr_engine::cover(&release) {
                let _ = sender.send(Message::Cover(key, index, data));
            }
        });
    }

    /// Whether a tab holds one film, rather than episodes, music or data.
    pub fn holds_one_film(&self, key: u64) -> bool {
        let disc = self.tabs.iter().find(|tab| tab.key == key).and_then(Tab::disc);
        disc.is_some_and(|disc| disc.kind.is_video() && disc.titles.iter().filter(|t| t.main && t.duplicate_of.is_none()).count() == 1)
    }

    /// Whether the film's name and year may still fill in by themselves.
    pub fn looks_up_films(&self, selection: &Selection) -> bool {
        self.settings.film_database().is_some() && matches!(selection.lookup, Lookup::Idle | Lookup::Searching)
    }

    fn selection_mut(&mut self, key: u64) -> Option<&mut Selection> {
        match self.tabs.iter_mut().find(|tab| tab.key == key).map(|tab| &mut tab.state) {
            Some(TabState::Ready { selection, .. }) => Some(selection),
            _ => None,
        }
    }

    /// Searches for the film unless that was done before.
    pub fn look_up_once(&mut self, key: u64) {
        if self.selection_mut(key).is_some_and(|selection| matches!(selection.lookup, Lookup::Idle)) {
            self.look_up_film(key);
        }
    }

    /// Searches for the film by the name and year that are filled in.
    pub fn look_up_film(&mut self, key: u64) {
        let (Some(database), Some(&run), false) = (self.settings.film_database(), self.runs.get(&key), self.demo) else { return };
        let Some(length) = self.tabs.iter().find(|tab| tab.key == key).and_then(Tab::disc).and_then(Disc::main_title).map(|t| t.duration) else { return };
        let Some(selection) = self.selection_mut(key) else { return };
        selection.lookup = Lookup::Searching;
        let (name, year) = (selection.name.clone(), selection.year.clone());
        self.spawn(move |sender| {
            let _ = sender.send(Message::FilmsFound(key, run, Box::new(database.identify(&name, &year, length))));
        });
    }

    pub fn choose_film(&mut self, key: u64, id: u64) {
        let (Some(database), Some(&run)) = (self.settings.film_database(), self.runs.get(&key)) else { return };
        self.spawn(move |sender| {
            let _ = sender.send(Message::Film(key, run, Box::new(database.film(id))));
        });
    }

    fn films_found(&mut self, key: u64, result: mrr_core::Result<(Vec<Candidate>, Option<Film>)>) {
        let Some(selection) = self.selection_mut(key) else { return };
        let film = match result {
            Ok((found, film)) => {
                selection.lookup = Lookup::Found(found);
                film
            }
            Err(error) => {
                selection.lookup = Lookup::Failed(error.to_string());
                None
            }
        };
        let Some(index) = self.tabs.iter().position(|tab| tab.key == key) else { return };
        let rips = std::mem::take(&mut self.tabs[index].rip_when_known);
        let source = self.tabs[index].source.clone();
        if let Some(film) = &film {
            self.disc_news(index, events::film_identified(&source, &film.title, film.year()));
        } else if rips {
            self.disc_news(index, events::film_unknown(&source, &self.tabs[index].title()));
        }
        if let Some(film) = film {
            self.set_film(key, film);
        }
        if rips {
            self.rip(index, RipMode::Default);
        }
    }

    fn set_film(&mut self, key: u64, film: Film) {
        let Some(selection) = self.selection_mut(key) else { return };
        selection.name.clone_from(&film.title);
        selection.year = film.year().to_owned();
        selection.film = Some(Box::new(film));
    }

    /// A new key deserves new searches.
    pub fn film_key_changed(&mut self) {
        self.film_key = FilmKey::default();
        for tab in &mut self.tabs {
            if let TabState::Ready { selection, .. } = &mut tab.state
                && selection.film.as_ref().is_none_or(|film| film.backdrop.is_none())
            {
                selection.lookup = Lookup::Idle;
            }
        }
    }

    pub fn check_film_key(&mut self) {
        let Some(database) = Tmdb::new(&self.settings.tmdb_key) else { return };
        self.film_key = FilmKey { busy: true, answer: None };
        let key = self.settings.tmdb_key.clone();
        self.spawn(move |sender| {
            let _ = sender.send(Message::FilmKey(key, database.check().map_err(|e| e.to_string())));
        });
    }

    pub fn eject(&mut self) {
        let Some(tab) = self.tab() else { return };
        let Source::Drive(path) = tab.source.clone() else { return };
        let open = !matches!(tab.state, TabState::Empty { tray_open: true });
        self.spawn(move |sender| {
            if let Err(error) = watch::set_tray(&path, open) {
                let _ = sender.send(Message::Note(LogLevel::Error, format!("The tray did not move: {error}")));
            }
        });
    }

    /// Whether the open disc is being backed up already: doing it twice only makes a second copy.
    pub fn is_backing_up(&self) -> bool {
        let source = self.tab().map(|tab| &tab.source);
        self.queue.jobs().iter().any(|job| Some(&job.spec.source) == source && job.spec.work == Work::Backup && !job.state().phase.is_over())
    }

    /// Whether the open disc is currently being copied to an ISO image.
    pub fn is_pulling_iso(&self) -> bool {
        let source = self.tab().map(|tab| &tab.source);
        self.queue.jobs().iter().any(|job| Some(&job.spec.source) == source && matches!(job.spec.work, Work::Iso { .. }) && !job.state().phase.is_over())
    }

    pub fn is_reading(&self, source: &Source) -> bool {
        self.queue.resources.is_reading(source)
    }

    pub fn pick_iso(&self) {
        self.spawn(|sender| {
            let path = rfd::FileDialog::new().add_filter("Disc images", &["iso", "img", "udf", "ISO", "IMG"]).set_title("Open a disc image").pick_file();
            let _ = sender.send(Message::Open(path));
        });
    }
    pub fn pick_folder(&self) {
        self.spawn(|sender| {
            let _ = sender.send(Message::Open(rfd::FileDialog::new().set_title("Open a disc folder").pick_folder()));
        });
    }
    pub fn pick_output(&self, kind: DiscKind) {
        let start = self.output_dir(kind).to_owned();
        self.spawn(move |sender| {
            let path = rfd::FileDialog::new().set_title("Save rips to").set_directory(start).pick_folder();
            let _ = sender.send(Message::OutputDir(path, kind));
        });
    }

    /// Looks into the backup folders; one may be on a slow or sleeping network drive.
    pub fn find_backups(&mut self) {
        if self.demo {
            return;
        }
        let folders: Vec<PathBuf> = std::iter::once(&self.settings.backup_dir).chain(&self.settings.backup_folders).cloned().collect();
        self.spawn(move |sender| {
            let looked = folders.into_iter().map(|path| Folder { found: backups::find(&path).map_err(|e| e.to_string()), path });
            let _ = sender.send(Message::Backups(looked.collect()));
        });
    }
    /// Asks for the folder new backups go to, or for one more to look in.
    pub fn pick_backup_folder(&self, more: bool) {
        self.spawn(move |sender| {
            let title = if more { "Add a folder that holds disc backups" } else { "Save disc backups to" };
            let path = rfd::FileDialog::new().set_title(title).pick_folder();
            let _ = sender.send(if more { Message::BackupFolder(path) } else { Message::BackupDir(path) });
        });
    }

    /// Asks for a `.json` or `.zip` theme file to install.
    pub fn pick_theme_import(&self) {
        self.spawn(|sender| {
            let path = rfd::FileDialog::new()
                .add_filter("Mr. Ripper themes", &["json", "zip", "JSON", "ZIP"])
                .set_title("Import a theme")
                .pick_file();
            let _ = sender.send(Message::ThemeImport(path));
        });
    }
    /// Asks where to save an exported standalone `.json` theme file.
    pub fn pick_theme_export(&self, default_name: String, text: String) {
        self.spawn(move |sender| {
            let path = rfd::FileDialog::new()
                .add_filter("Theme file", &["json"])
                .set_title("Export theme")
                .set_file_name(&default_name)
                .save_file();
            let _ = sender.send(Message::ThemeExport(path, text));
        });
    }

    pub fn output_dir(&self, kind: DiscKind) -> &Path {
        match kind {
            DiscKind::AudioCd => &self.settings.music_dir,
            DiscKind::Game => &self.settings.games_dir,
            _ => &self.settings.video_dir,
        }
    }
    fn output_dir_mut(&mut self, kind: DiscKind) -> &mut PathBuf {
        match kind {
            DiscKind::AudioCd => &mut self.settings.music_dir,
            DiscKind::Game => &mut self.settings.games_dir,
            _ => &mut self.settings.video_dir,
        }
    }

    /// The job the current choices of a tab describe.
    pub fn job_spec(&self, index: usize, mode: RipMode) -> Option<JobSpec> {
        let tab = self.tabs.get(index)?;
        let TabState::Ready { scan, selection } = &tab.state else { return None };
        let disc = &scan.disc;
        let work = match mode {
            RipMode::Iso => {
                if disc.kind == DiscKind::AudioCd || matches!(tab.source, Source::Folder(_)) || disc.sectors == 0 {
                    return None;
                }
                let iso_name = if disc.kind == DiscKind::Game {
                    selection.name.clone()
                } else {
                    names::with_year(&selection.name, &selection.year)
                };
                Work::Iso { name: iso_name }
            }
            RipMode::Backup => Work::Backup,
            RipMode::Default if disc.kind == DiscKind::AudioCd => {
                Work::Audio { tracks: selection.tracks.iter().copied().collect(), album: selection.album.clone(), format: self.settings.audio_format }
            }
            RipMode::Default if disc.kind == DiscKind::Game => {
                Work::Game { format: self.settings.game_format, name: selection.name.clone() }
            }
            RipMode::Default => {
                let picked: Vec<_> = disc.titles.iter().filter(|t| selection.titles.contains(&t.id)).collect();
                let stems = names::video_stems(&self.settings, disc, &picked, &selection.name, &selection.year);
                let titles = picked
                    .iter()
                    .zip(stems)
                    .map(|(title, file_stem)| TitlePick {
                        id: title.id,
                        streams: selection.streams.get(&title.id).map(|s| s.iter().copied().collect()).unwrap_or_default(),
                        file_stem,
                    })
                    .collect();
                Work::Video { titles, format: self.settings.video_format }
            }
        };
        let empty = match &work {
            Work::Video { titles, .. } => titles.is_empty(),
            Work::Audio { tracks, .. } => tracks.is_empty(),
            Work::Game { .. } | Work::Iso { .. } | Work::Backup => false,
        };
        let mut disc = disc.clone();
        let out_dir = if matches!(mode, RipMode::Backup | RipMode::Iso) {
            &self.settings.backup_dir
        } else {
            self.output_dir(disc.kind)
        }
        .to_owned();
        if !matches!(disc.kind, DiscKind::AudioCd | DiscKind::Game) && !selection.name.trim().is_empty() {
            disc.name = names::with_year(&selection.name, &selection.year);
        }
        let film = selection.film.clone().filter(|_| mode == RipMode::Default && disc.kind.is_video() && self.settings.film_database().is_some());
        (!empty).then(|| JobSpec { source: tab.source.clone(), disc, work, out_dir, film })
    }

    pub fn rip(&mut self, index: usize, mode: RipMode) {
        match self.job_spec(index, mode) {
            Some(spec) => {
                let title = spec.title();
                self.queue.submit(spec, self.settings.clone(), self.tools.clone());
                let msg = match mode {
                    RipMode::Iso => format!("Pulling ISO for {title}"),
                    RipMode::Backup => format!("Backing up {title}"),
                    RipMode::Default => format!("Ripping {title}"),
                };
                self.toast(LogLevel::Info, msg);
            }
            None => self.toast(LogLevel::Warning, "Nothing is selected"),
        }
    }

    /// A rough size of what the current selection writes.
    pub fn estimate(&self, index: usize) -> u64 {
        let Some(TabState::Ready { scan, selection }) = self.tabs.get(index).map(|t| &t.state) else { return 0 };
        let disc = &scan.disc;
        if disc.kind == DiscKind::AudioCd {
            let sectors: u64 = disc.tracks.iter().filter(|t| selection.tracks.contains(&t.number)).map(|t| u64::from(t.sectors)).sum();
            let ratio = match self.settings.audio_format {
                AudioFormat::Wav => 1.0,
                AudioFormat::Flac | AudioFormat::Alac => 0.62,
                AudioFormat::Mp3 | AudioFormat::Aac => 0.18,
                AudioFormat::Opus => 0.115,
            };
            return (sectors as f64 * 2352.0 * ratio) as u64;
        }
        if disc.kind == DiscKind::Game {
            return match self.settings.game_format {
                GameFormat::PlayableBundle => disc.bytes.saturating_mul(2),
                GameFormat::IsoWithLaunchers => disc.bytes,
            };
        }
        let bytes: u64 = disc.titles.iter().filter(|t| selection.titles.contains(&t.id)).map(|t| t.bytes).sum();
        let ratio = match self.settings.video_format {
            VideoFormat::LosslessMkv => 1.0,
            VideoFormat::Hevc => 0.28,
            VideoFormat::H264 => 0.4,
            VideoFormat::Av1 => 0.22,
        };
        (bytes as f64 * ratio) as u64
    }
}

pub fn stream_line(stream: &mrr_core::Stream) -> String {
    let mut parts = Vec::new();
    match stream.kind {
        StreamKind::Video => {
            parts.push(stream.codec.clone());
            if stream.height > 0 {
                parts.push(format!("{}×{}", stream.width, stream.height));
            }
            if stream.frame_rate > 0.0 {
                parts.push(format!("{} fps", (stream.frame_rate * 1000.0).round() / 1000.0));
            }
            if !stream.hdr.is_empty() {
                parts.push(stream.hdr.clone());
            }
        }
        StreamKind::Audio => {
            parts.push(mrr_core::lang::name(&stream.language));
            parts.push(format!("{} {}", stream.codec, stream.layout).trim().to_owned());
        }
        StreamKind::Subtitle => {
            parts.push(mrr_core::lang::name(&stream.language));
            parts.push(stream.codec.clone());
        }
    }
    if stream.forced {
        parts.push("forced".into());
    }
    if stream.commentary {
        parts.push("commentary".into());
    }
    if !stream.note.is_empty() {
        parts.push(stream.note.clone());
    }
    parts.retain(|p| !p.is_empty());
    parts.join("  ·  ")
}
