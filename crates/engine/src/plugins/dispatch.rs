//! Brings happenings to the plugins, in the background: a service that is slow or away never holds up a rip.
use super::{Action, Choices, Plugin, Plugins, Use, Values};
use crate::events::Happening;
use mrr_core::CancelToken;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A plugin and which of its uses.
type Key = (String, usize);

/// How the last message of one use went.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub title: String,
    pub when: Instant,
    /// `None` while it is on its way.
    pub result: Option<Result<(), String>>,
}

struct Delivery {
    plugin: Arc<Plugin>,
    chosen: Use,
    happening: Happening,
    action: Action,
}

struct Inner {
    now: Mutex<(Plugins, BTreeMap<String, Choices>)>,
    /// One line per use, so that messages arrive in order and a stuck script holds up nothing but itself.
    lines: Mutex<HashMap<Key, Sender<Delivery>>>,
    outcomes: Mutex<HashMap<Key, Outcome>>,
    /// Failures nobody has been told of yet: the plugin's name and the reason.
    troubles: Mutex<Vec<(String, String)>>,
    pending: Mutex<usize>,
    done: Condvar,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// How long to wait before each new try.
    pauses: Vec<Duration>,
}

#[derive(Clone)]
pub struct Dispatcher(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Dispatcher {
    /// `wake` is called whenever an outcome changed.
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_pauses(wake, vec![Duration::from_secs(5), Duration::from_secs(40)])
    }

    pub(super) fn with_pauses(wake: Arc<dyn Fn() + Send + Sync>, pauses: Vec<Duration>) -> Self {
        Self(Arc::new(Inner {
            now: Mutex::default(),
            lines: Mutex::default(),
            outcomes: Mutex::default(),
            troubles: Mutex::default(),
            pending: Mutex::default(),
            done: Condvar::new(),
            wake,
            pauses,
        }))
    }

    /// What holds from the next happening on.
    pub fn configure(&self, plugins: Plugins, choices: BTreeMap<String, Choices>) {
        *lock(&self.0.now) = (plugins, choices);
    }

    /// Passes something on to everyone who wants to know. Returns at once; false when nobody does.
    pub fn report(&self, happening: &Happening) -> bool {
        let mut heard = false;
        let (plugins, choices) = &*lock(&self.0.now);
        for plugin in &plugins.list {
            let Some(choices) = choices.get(&plugin.id).filter(|choices| plugin.is_on(choices)) else { continue };
            for (index, chosen) in choices.uses.iter().enumerate().filter(|(_, chosen)| chosen.wants(plugin, happening)) {
                self.deliver(plugin, index, chosen, happening.clone());
                heard = true;
            }
        }
        heard
    }

    /// Tries one use with a made-up happening, whether the plugin is on or not.
    pub fn test(&self, plugin: &Arc<Plugin>, index: usize, chosen: &Use) {
        self.deliver(plugin, index, chosen, Happening::test());
    }

    fn deliver(&self, plugin: &Arc<Plugin>, index: usize, chosen: &Use, happening: Happening) {
        let key = (plugin.id.clone(), index);
        let title = happening.details.get("title").and_then(|t| t.as_str()).unwrap_or_default().to_owned();
        let action = match (Values { plugin, answers: &chosen.answers, happening: Some(&happening) }).action() {
            Ok(action) => action,
            Err(reason) => return self.0.settle(&key, &plugin.manifest.name, title, Err(reason), happening.kind.is_some()),
        };
        lock(&self.0.outcomes).insert(key.clone(), Outcome { title, when: Instant::now(), result: None });
        *lock(&self.0.pending) += 1;
        let delivery = Delivery { plugin: plugin.clone(), chosen: chosen.clone(), happening, action };
        let mut lines = lock(&self.0.lines);
        let line = lines.entry(key.clone()).or_insert_with(|| {
            let (sender, receiver) = channel::<Delivery>();
            let inner = self.0.clone();
            std::thread::spawn(move || {
                for delivery in receiver {
                    inner.perform(&key, delivery);
                    *lock(&inner.pending) -= 1;
                    inner.done.notify_all();
                }
            });
            sender
        });
        if line.send(delivery).is_err() {
            *lock(&self.0.pending) -= 1;
        }
    }

    pub fn outcome(&self, plugin: &str, index: usize) -> Option<Outcome> {
        lock(&self.0.outcomes).get(&(plugin.to_owned(), index)).cloned()
    }
    /// Uses were taken away, so their numbers mean others now.
    pub fn forget(&self, plugin: &str) {
        lock(&self.0.outcomes).retain(|(id, _), _| id != plugin);
    }
    pub fn take_troubles(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *lock(&self.0.troubles))
    }

    /// Waits until everything has been passed on, or for so long, or until `cancel`. False when something is left.
    pub fn finish(&self, limit: Duration, cancel: &CancelToken) -> bool {
        let began = Instant::now();
        let mut pending = lock(&self.0.pending);
        while *pending > 0 && began.elapsed() < limit && !cancel.is_cancelled() {
            pending = self.0.done.wait_timeout(pending, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
        *pending == 0
    }
}

impl Inner {
    fn perform(&self, key: &Key, delivery: Delivery) {
        let Delivery { plugin, chosen, happening, action } = delivery;
        // Someone who presses Test wants to know right away.
        let mut pauses = self.pauses.iter().filter(|_| happening.kind.is_some());
        let result = loop {
            // A script can have become another one since the plugin was loaded.
            if matches!(action, Action::Run { .. }) && !plugin.is_unchanged() {
                break Err("Its files have changed. On the Plugins page, look for plugins again and then allow it".to_owned());
            }
            match action.perform() {
                Ok(()) => break Ok(()),
                Err(trouble) => match pauses.next().filter(|_| trouble.passing) {
                    Some(pause) => std::thread::sleep(*pause),
                    None => break Err(trouble.reason),
                },
            }
        };
        let values = Values { plugin: &plugin, answers: &chosen.answers, happening: None };
        let result = result.map_err(|reason| values.redact(reason));
        let title = happening.details.get("title").and_then(|t| t.as_str()).unwrap_or_default().to_owned();
        self.settle(key, &plugin.manifest.name, title, result, happening.kind.is_some());
    }

    /// Notes how it went. The page shows how a test went, so only a real failure is told about elsewhere.
    fn settle(&self, key: &Key, name: &str, title: String, result: Result<(), String>, real: bool) {
        if let Err(reason) = &result {
            log::warn!("{name}: {reason}");
            if real {
                lock(&self.troubles).push((name.to_owned(), reason.clone()));
            }
        }
        lock(&self.outcomes).insert(key.clone(), Outcome { title, when: Instant::now(), result: Some(result) });
        (self.wake)();
    }
}
