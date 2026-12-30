//! Installing what a disc needs, in the background: what runs, what it said, and what to do when it is done.
use crate::state::{Message, State, TabState};
use mrr_core::{CancelToken, LogLevel, Need};
use mrr_engine::makemkv_status::{self, DriveReport, Status};
use mrr_engine::setup::{self, Elevate, Part, System, Way};
use std::sync::Mutex;

pub struct Running {
    pub part: Part,
    pub step: &'static str,
    pub cancel: CancelToken,
}

pub enum Drives {
    Unknown,
    Asking,
    Known(Vec<DriveReport>),
    Failed(String),
}

pub struct Setup {
    pub system: System,
    pub running: Option<Running>,
    pub log: Vec<(LogLevel, String)>,
    pub failed: Option<(Part, String)>,
    /// A part the user installs by hand, and the version there was before: it is looked for until it shows up.
    pub waiting: Option<(Part, String)>,
    looked: f64,
    /// Read the discs again that could not be read, once the tools were looked at.
    pub again: bool,
    pub status: Option<Status>,
    pub key: String,
    pub key_busy: bool,
    pub key_error: Option<String>,
    pub drives: Drives,
    pub show_commands: bool,
}

pub enum News {
    Step(&'static str),
    Line(String),
    Done(Part, bool, Result<(), String>),
    Status(Option<Status>),
    Key(Result<(), String>),
    Drives(Result<Vec<DriveReport>, String>),
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            system: System::here(),
            running: None,
            log: Vec::new(),
            failed: None,
            waiting: None,
            looked: 0.0,
            again: false,
            status: None,
            key: String::new(),
            key_busy: false,
            key_error: None,
            drives: Drives::Unknown,
            show_commands: false,
        }
    }
}

impl Setup {
    /// Whether one part did not work out, or the other is being tried in its place.
    pub fn tried(&self, one: Part, other: Part) -> bool {
        self.failed.as_ref().is_some_and(|f| f.0 == one || f.0 == other) || self.running.as_ref().is_some_and(|r| r.part == other) || self.waiting.as_ref().is_some_and(|w| w.0 == other)
    }
}

impl State {
    fn version(&self, part: Part) -> String {
        if part == Part::MakeMkv { self.tools.makemkvcon.as_ref().map(|t| t.version.clone()).unwrap_or_default() } else { String::new() }
    }

    pub fn install(&mut self, way: &Way) {
        let Way::Install { part, commands, sign_in_again, .. } = way.clone() else { return };
        if self.demo || self.setup.running.is_some() {
            return;
        }
        let cancel = CancelToken::new();
        self.setup.running = Some(Running { part, step: "Starting", cancel: cancel.clone() });
        self.setup.log.clear();
        self.setup.failed = None;
        let ctx = self.ctx.clone();
        self.spawn(move |sender| {
            let news = Mutex::new(sender.clone());
            let say = |message: News| {
                if let Ok(news) = news.lock() {
                    let _ = news.send(Message::Setup(message));
                }
                ctx.request_repaint();
            };
            let result = setup::install(&commands, Elevate::Desktop, &mut |step| say(News::Step(step)), &|line| say(News::Line(line.to_owned())), &cancel);
            say(News::Done(part, sign_in_again, result.map_err(|e| e.to_string())));
        });
    }

    /// Opens the page a part is downloaded from and keeps an eye out for it.
    pub fn install_by_hand(&mut self, part: Part, url: &str) {
        self.browse(url);
        self.setup.waiting = Some((part, self.version(part)));
    }

    pub fn browse(&mut self, url: &str) {
        if !self.demo
            && let Err(error) = open::that_detached(url)
        {
            self.toast(LogLevel::Error, format!("The browser did not open ({error}). The address is {url}"));
        }
    }

    pub fn register_key(&mut self) {
        let Some(tool) = self.tools.makemkvcon.clone().filter(|_| !self.setup.key_busy) else { return };
        self.setup.key_busy = true;
        self.setup.key_error = None;
        let key = self.setup.key.clone();
        self.spawn(move |sender| {
            let _ = sender.send(Message::Setup(News::Key(setup::register(&tool, &key).map_err(|e| e.to_string()))));
        });
    }

    pub fn ask_status(&self) {
        let Some(tool) = self.tools.makemkvcon.clone() else { return };
        self.spawn(move |sender| {
            let _ = sender.send(Message::Setup(News::Status(makemkv_status::status(&tool).ok())));
        });
    }

    pub fn check_drives(&mut self) {
        let Some(tool) = self.tools.makemkvcon.clone() else { return };
        self.setup.drives = Drives::Asking;
        self.spawn(move |sender| {
            let _ = sender.send(Message::Setup(News::Drives(makemkv_status::drives(&tool).map_err(|e| e.to_string()))));
        });
    }

    /// Looks for a part that is being installed by hand. Called once a frame.
    pub(crate) fn watch_setup(&mut self) {
        if self.setup.waiting.is_none() || self.demo {
            return;
        }
        let now = self.ctx.input(|i| i.time);
        if now - self.setup.looked > 4.0 {
            self.setup.looked = now;
            self.find_tools();
        }
        self.ctx.request_repaint_after(std::time::Duration::from_secs(4));
    }

    /// The tools were looked at again.
    pub(crate) fn tools_changed(&mut self) {
        if let Some((part, before)) = &self.setup.waiting
            && setup::has(*part, &self.tools)
            && (before.is_empty() || self.version(*part) != *before)
        {
            self.setup.waiting = None;
            self.setup.again = true;
        }
        self.ask_status();
        if std::mem::take(&mut self.setup.again) {
            self.scan_blocked();
        }
    }

    fn scan_blocked(&mut self) {
        let blocked = self.tabs.iter().filter(|tab| match &tab.state {
            TabState::Ready { scan, .. } => !scan.disc.protection.needs.is_empty(),
            TabState::Failed { need, .. } => need.is_some(),
            _ => false,
        });
        for key in blocked.map(|tab| tab.key).collect::<Vec<_>>() {
            self.scan(key);
        }
    }

    pub(crate) fn setup_news(&mut self, news: News) {
        match news {
            News::Step(step) => {
                if let Some(running) = &mut self.setup.running {
                    running.step = step;
                }
            }
            News::Line(line) => {
                let line = line.trim();
                if !line.is_empty() {
                    self.setup.log.push((LogLevel::Info, line.to_owned()));
                }
            }
            News::Done(part, sign_in_again, result) => {
                let stopped = self.setup.running.take().is_some_and(|r| r.cancel.is_cancelled());
                match result {
                    Ok(()) => {
                        self.toast(LogLevel::Info, if sign_in_again { "Done. Sign out and in again to use the drive".to_owned() } else { format!("{} is ready", part.name()) });
                        self.setup.again = true;
                        self.find_tools();
                    }
                    Err(_) if stopped => {}
                    Err(error) => self.setup.failed = Some((part, error)),
                }
            }
            News::Status(status) => {
                if let Some(licence) = status.as_ref().map(|s| s.licence()) {
                    self.licence_news(&licence);
                }
                self.setup.status = status;
            }
            News::Key(result) => {
                self.setup.key_busy = false;
                match result {
                    Ok(()) => {
                        self.setup.key.clear();
                        self.toast(LogLevel::Info, "MakeMKV accepted the key");
                        self.ask_status();
                        self.scan_blocked();
                    }
                    Err(error) => self.setup.key_error = Some(error),
                }
            }
            News::Drives(result) => {
                self.setup.drives = match result {
                    Ok(drives) => Drives::Known(drives),
                    Err(error) => Drives::Failed(error),
                }
            }
        }
    }
}

/// What to say on a tab that needs something: the first thing in the way.
pub fn need(state: &TabState) -> Option<Need> {
    match state {
        TabState::Ready { scan, .. } => scan.disc.protection.needs.first().copied(),
        TabState::Failed { need, .. } => *need,
        _ => None,
    }
}
