//! Plugins: what is done when something happens. Each is a folder with a description, `plugin.toml`; the ones that come
//! with Mr. Ripper are made the same way as anybody else's.
mod action;
mod dispatch;
mod fingerprint;
mod manifest;

pub use action::{Action, Values};
pub use dispatch::{Dispatcher, Outcome};
pub use manifest::{Ask, AskKind, Manifest};

use crate::events::{EventKind, Happening};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the user filled in, by the field's id.
pub type Answers = BTreeMap<String, String>;

/// Which work the events about rips are wanted for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wanted {
    #[default]
    All,
    Rips,
    Backups,
}

/// Stands for every event, also those that later versions add.
const EVERY: &str = "*";

/// One use of a plugin: one channel to post to, one program to run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Use {
    pub answers: Answers,
    /// Events by name, so that one this version does not know is kept.
    pub events: BTreeSet<String>,
    pub wanted: Wanted,
}

impl Default for Use {
    fn default() -> Self {
        Self { answers: Answers::new(), events: EventKind::ALL.iter().filter(|e| e.usual()).map(|e| e.id().to_owned()).collect(), wanted: Wanted::All }
    }
}

impl Use {
    fn listens_to(&self, kind: EventKind) -> bool {
        self.every_event() || self.events.contains(kind.id())
    }

    pub fn every_event(&self) -> bool {
        self.events.contains(EVERY)
    }

    /// Every event, or the usual ones to pick from.
    pub fn set_every_event(&mut self, every: bool) {
        self.events = if every { [EVERY.to_owned()].into() } else { Self::default().events };
    }

    fn wants(&self, plugin: &Plugin, happening: &Happening) -> bool {
        let Some(kind) = happening.kind else { return true };
        let work = happening.details.get("kind").and_then(|v| v.as_str());
        let fits = match self.wanted {
            Wanted::All => true,
            Wanted::Rips => work != Some("backup"),
            Wanted::Backups => work != Some("rip"),
        };
        // People need to hear of one thing once. A program may be waiting for this very event.
        let told = plugin.manifest.run.is_none() && happening.covered_by.iter().any(|other| self.listens_to(*other));
        self.listens_to(kind) && fits && !told
    }
}

/// What the user chose for one plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub on: bool,
    /// The fingerprint an added plugin had when the user allowed it. If that changes, it has to ask again.
    pub allowed: String,
    pub uses: Vec<Use>,
}

#[derive(Clone, Debug)]
pub struct Plugin {
    /// The name of its folder.
    pub id: String,
    pub manifest: Manifest,
    /// `None` for one that comes with Mr. Ripper.
    pub folder: Option<PathBuf>,
    /// Stands for everything in its folder, as it was when it was loaded. Empty for one that comes with Mr. Ripper.
    pub fingerprint: String,
}

impl Plugin {
    pub fn is_built_in(&self) -> bool {
        self.folder.is_none()
    }
    /// Whether the user agreed to what it does.
    pub fn is_allowed(&self, choices: &Choices) -> bool {
        self.is_built_in() || (!self.fingerprint.is_empty() && choices.allowed == self.fingerprint)
    }
    pub fn is_on(&self, choices: &Choices) -> bool {
        choices.on && self.is_allowed(choices)
    }
    /// Whether what it runs is still what was loaded, and so what the user agreed to.
    fn is_unchanged(&self) -> bool {
        self.folder.as_ref().is_none_or(|folder| fingerprint::of(folder).is_ok_and(|now| now == self.fingerprint))
    }
    pub fn takes_link(&self, link: &str) -> bool {
        self.manifest.matches.iter().any(|start| link.starts_with(start))
    }
    /// A use with everything filled in that needs no user.
    pub fn new_use(&self) -> Use {
        let made_up = self.manifest.ask.iter().filter(|ask| ask.kind == AskKind::Channel);
        let mut new = Use { answers: made_up.map(|ask| (ask.id.clone(), channel())).collect(), ..Default::default() };
        if self.manifest.every_event {
            new.set_every_event(true);
        }
        new
    }
}

/// A folder that is not a working plugin, and why.
#[derive(Clone, Debug)]
pub struct Broken {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct Plugins {
    pub list: Vec<Arc<Plugin>>,
    pub broken: Vec<Broken>,
}

const BUILT_IN: [(&str, &str); 5] = [
    ("phone", include_str!("../../plugins/phone/plugin.toml")),
    ("discord", include_str!("../../plugins/discord/plugin.toml")),
    ("slack", include_str!("../../plugins/slack/plugin.toml")),
    ("web", include_str!("../../plugins/web/plugin.toml")),
    ("program", include_str!("../../plugins/program/plugin.toml")),
];
/// Takes the links no other plugin knows.
const ANY_LINK: &str = "web";

/// Where added plugins live.
pub fn folder() -> PathBuf {
    crate::settings::config_dir().join("plugins")
}

impl Plugins {
    /// The built-in ones, then those in the folder by name.
    pub fn load(folder: &Path) -> Self {
        let mut plugins = Self::default();
        for (id, text) in BUILT_IN {
            match Manifest::parse(text) {
                Ok(manifest) => plugins.list.push(Arc::new(Plugin { id: id.into(), manifest, folder: None, fingerprint: String::new() })),
                Err(reason) => plugins.broken.push(Broken { path: id.into(), reason }),
            }
        }
        let mut paths: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            let file = path.join("plugin.toml");
            let hidden = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.'));
            if hidden || !path.is_dir() {
                continue;
            }
            let id = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let read = || {
                if plugins.list.iter().any(|plugin| plugin.id == id) {
                    return Err("A plugin that comes with Mr. Ripper has this folder's name; rename the folder".to_owned());
                }
                let text = std::fs::read_to_string(&file).map_err(|e| format!("plugin.toml cannot be read: {e}"))?;
                Ok((Manifest::parse(&text)?, fingerprint::of(&path)?))
            };
            match read() {
                Ok((manifest, fingerprint)) => plugins.list.push(Arc::new(Plugin { id, manifest, folder: Some(path), fingerprint })),
                Err(reason) => plugins.broken.push(Broken { path, reason }),
            }
        }
        plugins
    }

    pub fn get(&self, id: &str) -> Option<&Arc<Plugin>> {
        self.list.iter().find(|plugin| plugin.id == id)
    }

    /// The plugin a pasted link is for.
    pub fn for_link(&self, link: &str) -> Option<&Arc<Plugin>> {
        if !link.starts_with("https://") && !link.starts_with("http://") {
            return None;
        }
        self.list.iter().find(|plugin| plugin.takes_link(link)).or_else(|| self.get(ANY_LINK))
    }
}

/// A name that nobody guesses, without letters that look alike: some people have to type it in.
pub fn channel() -> String {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut random = [0; 16];
    if let Err(error) = getrandom::fill(&mut random) {
        log::error!("no random numbers: {error}");
        return String::new();
    }
    let letters: Vec<char> = random.iter().map(|b| char::from(LETTERS[usize::from(b % 32)])).collect();
    let groups: Vec<String> = letters.chunks(4).map(|group| group.iter().collect()).collect();
    format!("ripper-{}", groups.join("-"))
}

#[cfg(test)]
mod tests;
