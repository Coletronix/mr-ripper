//! The rip queue. A drive reads for one job at a time; muxing and encoding run beside the next read.
use crate::job::{Job, JobSpec, Phase};
use crate::settings::Settings;
use crate::tools::Tools;
use mrr_core::{CancelToken, Error, EventSink, Result, Source};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Slots that threads wait for, giving up when they are cancelled.
pub struct Slots {
    free: Mutex<usize>,
    waiting: AtomicUsize,
    changed: Condvar,
}

pub struct SlotGuard<'a>(&'a Slots);

impl Slots {
    pub fn new(count: usize) -> Self {
        Self { free: Mutex::new(count), waiting: AtomicUsize::new(0), changed: Condvar::new() }
    }
    pub fn acquire(&self, cancel: &CancelToken) -> Result<SlotGuard<'_>> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let got = self.wait(cancel);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        got
    }
    fn wait(&self, cancel: &CancelToken) -> Result<SlotGuard<'_>> {
        let mut free = lock(&self.free);
        loop {
            cancel.check()?;
            if *free > 0 {
                *free -= 1;
                return Ok(SlotGuard(self));
            }
            free = self.changed.wait_timeout(free, Duration::from_millis(200)).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
    /// Acquire a slot immediately if one is free and no one else is waiting.
    pub fn try_acquire(&self) -> Option<SlotGuard<'_>> {
        let mut free = lock(&self.free);
        if *free > 0 && self.waiting.load(Ordering::SeqCst) == 0 {
            *free -= 1;
            Some(SlotGuard(self))
        } else {
            None
        }
    }
    /// Whether someone is in line for a slot.
    pub fn is_wanted(&self) -> bool {
        self.waiting.load(Ordering::SeqCst) > 0
    }
    pub fn is_busy(&self) -> bool {
        *lock(&self.free) == 0
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *lock(&self.0.free) += 1;
        self.0.changed.notify_one();
    }
}

/// One reader per drive (or file) and a limit on encoders.
pub struct Resources {
    readers: Mutex<HashMap<Source, Arc<Slots>>>,
    pub encoders: Slots,
}

impl Default for Resources {
    fn default() -> Self {
        Self { readers: Mutex::default(), encoders: Slots::new(1) }
    }
}

impl Resources {
    pub fn reader(&self, source: &Source) -> Arc<Slots> {
        lock(&self.readers).entry(source.clone()).or_insert_with(|| Arc::new(Slots::new(1))).clone()
    }
    pub fn is_reading(&self, source: &Source) -> bool {
        lock(&self.readers).get(source).is_some_and(|slots| slots.is_busy())
    }
}

/// Runs one job; a parameter so that the queue is tested without discs.
pub type Runner = dyn Fn(&Job, &Settings, &Tools, &Resources) -> Result<()> + Send + Sync;

pub struct Queue {
    jobs: Mutex<Vec<Job>>,
    next_id: AtomicU64,
    pub resources: Arc<Resources>,
    runner: Arc<Runner>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Queue {
    pub fn new(resources: Arc<Resources>, runner: Arc<Runner>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { jobs: Mutex::default(), next_id: AtomicU64::new(1), resources, runner, wake }
    }

    pub fn jobs(&self) -> Vec<Job> {
        lock(&self.jobs).clone()
    }

    pub fn submit(&self, spec: JobSpec, settings: Settings, tools: Arc<Tools>) -> Job {
        let job = Job::new(self.next_id.fetch_add(1, Ordering::Relaxed), spec, self.wake.clone());
        lock(&self.jobs).push(job.clone());
        let (runner, resources, running) = (self.runner.clone(), self.resources.clone(), job.clone());
        let spawned = std::thread::Builder::new().name(format!("rip-{}", job.id)).spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner(&running, &settings, &tools, &resources)));
            let phase = match outcome {
                Ok(Ok(())) => Phase::Done,
                Ok(Err(Error::Cancelled)) => Phase::Cancelled,
                Ok(Err(error)) => Phase::Failed(error.to_string()),
                Err(_) => Phase::Failed("internal error; the log has details".into()),
            };
            if let Phase::Failed(reason) = &phase {
                running.warn(reason);
            }
            running.set_phase(phase);
        });
        if let Err(error) = spawned {
            job.set_phase(Phase::Failed(format!("could not start: {error}")));
        }
        job
    }

    /// Show a job that is run elsewhere.
    pub fn adopt(&self, job: Job) {
        lock(&self.jobs).push(job);
    }

    /// Take a finished job off the list.
    pub fn remove(&self, id: u64) {
        lock(&self.jobs).retain(|job| job.id != id || !job.state().phase.is_over());
    }
    pub fn clear_finished(&self) {
        lock(&self.jobs).retain(|job| !job.state().phase.is_over());
    }
    pub fn cancel_all(&self) {
        for job in self.jobs() {
            job.cancel.cancel();
        }
    }
    pub fn active(&self) -> usize {
        lock(&self.jobs).iter().filter(|job| !job.state().phase.is_over()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Work;
    use std::sync::atomic::AtomicUsize;

    fn spec(drive: &str) -> JobSpec {
        JobSpec { source: Source::Drive(drive.into()), disc: Default::default(), work: Work::Backup, out_dir: Default::default(), film: None }
    }
    fn wait(queue: &Queue) {
        for _ in 0..500 {
            if queue.active() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("queue did not finish");
    }

    #[test]
    fn a_waiting_job_is_seen() {
        let slots = Slots::new(1);
        let cancel = CancelToken::new();
        std::thread::scope(|scope| {
            let slot = slots.acquire(&cancel).unwrap();
            assert!(!slots.is_wanted());
            let second = scope.spawn(|| slots.acquire(&cancel).is_ok());
            while !slots.is_wanted() {
                std::thread::yield_now();
            }
            drop(slot);
            assert!(second.join().unwrap());
        });
        assert!(!slots.is_wanted());
    }

    #[test]
    fn one_reader_per_drive_and_failures_are_kept() {
        static NOW: AtomicUsize = AtomicUsize::new(0);
        let runner = |job: &Job, _: &Settings, _: &Tools, resources: &Resources| {
            let reader = resources.reader(&job.spec.source);
            let _slot = reader.acquire(&job.cancel)?;
            assert_eq!(NOW.fetch_add(1, Ordering::SeqCst), 0, "two jobs read the drive at once");
            std::thread::sleep(Duration::from_millis(20));
            NOW.fetch_sub(1, Ordering::SeqCst);
            if job.id == 2 { Err(Error::NoDisc) } else { Ok(()) }
        };
        let queue = Queue::new(Arc::default(), Arc::new(runner), Arc::new(|| {}));
        for _ in 0..3 {
            queue.submit(spec("a"), Settings::default(), Arc::default());
        }
        wait(&queue);
        let phases: Vec<Phase> = queue.jobs().iter().map(|j| j.state().phase.clone()).collect();
        assert_eq!(phases, [Phase::Done, Phase::Failed("no disc in the drive".into()), Phase::Done]);
        queue.clear_finished();
        assert!(queue.jobs().is_empty());
    }

    #[test]
    fn cancel_while_waiting() {
        let resources = Arc::new(Resources::default());
        let reader = resources.reader(&Source::Drive("a".into()));
        let held = reader.acquire(&CancelToken::new()).unwrap();
        let runner = |job: &Job, _: &Settings, _: &Tools, r: &Resources| r.reader(&job.spec.source).acquire(&job.cancel).map(|_| ());
        let queue = Queue::new(resources.clone(), Arc::new(runner), Arc::new(|| {}));
        let job = queue.submit(spec("a"), Settings::default(), Arc::default());
        assert!(resources.is_reading(&Source::Drive("a".into())));
        job.cancel.cancel();
        wait(&queue);
        assert_eq!(job.state().phase, Phase::Cancelled);
        drop(held);
    }
}
