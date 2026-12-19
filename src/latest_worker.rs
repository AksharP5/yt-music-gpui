use crate::auth;
use anyhow::Result;
use async_channel::{Receiver, Sender};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
};

type PendingStarter = Box<dyn FnOnce() -> std::io::Result<()> + Send>;

pub struct Event<Output> {
    pub id: u64,
    pub result: Result<Output, String>,
    pub session_rejected: bool,
}

/// Keep only the latest pending request for the worker threads to pick up.
/// Worker threads spawn lazily on first submission and grow on demand up to
/// the registered capacity. Callers serialize submissions and cancellation
/// on the UI thread.
pub struct LatestWorker<Input> {
    requests: Sender<(u64, Input)>,
    pending: Receiver<(u64, Input)>,
    generation: Arc<AtomicU64>,
    starters: Mutex<VecDeque<PendingStarter>>,
    needs_worker: AtomicBool,
    spawned: AtomicUsize,
    idle: Arc<AtomicUsize>,
}

impl<Input> LatestWorker<Input> {
    pub(crate) fn new() -> Self {
        let (requests, pending) = async_channel::bounded(1);
        Self {
            requests,
            pending,
            generation: Arc::new(AtomicU64::new(0)),
            starters: Mutex::new(VecDeque::new()),
            needs_worker: AtomicBool::new(false),
            spawned: AtomicUsize::new(0),
            idle: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn idle() -> Self {
        Self::new()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn intercept(&mut self) -> Receiver<(u64, Input)> {
        let (requests, pending) = async_channel::unbounded();
        self.needs_worker.store(false, Ordering::Release);
        self.starters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.requests.close();
        self.requests = requests;
        self.pending = pending.clone();
        pending
    }

    pub fn spawn<Output, Load>(
        name: &str,
        spawn_error: &str,
        initialize: impl FnOnce() -> Load + Send + 'static,
    ) -> (Self, Receiver<Event<Output>>)
    where
        Input: Send + 'static,
        Output: Send + 'static,
        Load: FnMut(Input) -> Result<Output>,
    {
        let _ = spawn_error;
        let (events, completed) = async_channel::unbounded();
        let worker = Self::new();
        let _ = worker.try_spawn_to(name, events, move || {
            let mut load = initialize();
            move |id, input| {
                let result = load(input);
                Event {
                    id,
                    session_rejected: result.as_ref().is_err_and(auth::session_was_rejected),
                    result: result.map_err(|error| format!("{error:#}")),
                }
            }
        });
        (worker, completed)
    }

    /// Register a worker over the pending request slot, spawned lazily on demand.
    /// Replace an unread event if the caller's event channel is full.
    pub(crate) fn try_spawn_to<Output, Load>(
        &self,
        name: &str,
        events: Sender<Output>,
        initialize: impl FnOnce() -> Load + Send + 'static,
    ) -> std::io::Result<()>
    where
        Input: Send + 'static,
        Output: Send + 'static,
        Load: FnMut(u64, Input) -> Output,
    {
        let name = name.to_owned();
        let current = self.generation.clone();
        let jobs = self.pending.clone();
        let idle = self.idle.clone();
        let starter: PendingStarter = Box::new(move || {
            thread::Builder::new()
                .name(name)
                .spawn(move || {
                    let mut load = initialize();
                    loop {
                        idle.fetch_add(1, Ordering::AcqRel);
                        let received = jobs.recv_blocking();
                        idle.fetch_sub(1, Ordering::AcqRel);
                        let Ok((id, input)) = received else {
                            break;
                        };
                        if id != current.load(Ordering::Acquire) {
                            continue;
                        }
                        let event = load(id, input);
                        // Callers also check the ID in case a newer request arrives during delivery.
                        if id == current.load(Ordering::Acquire)
                            && events.force_send(event).is_err()
                        {
                            break;
                        }
                    }
                })
                .map(drop)
        });
        self.starters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(starter);
        self.needs_worker.store(true, Ordering::Release);
        Ok(())
    }

    fn ensure_worker(&self) -> bool {
        if !self.needs_worker.load(Ordering::Acquire) {
            return true;
        }
        if self.spawned.load(Ordering::Acquire) > 0 && self.idle.load(Ordering::Acquire) > 0 {
            return true;
        }
        loop {
            let starter = self
                .starters
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            let Some(starter) = starter else {
                return self.spawned.load(Ordering::Acquire) > 0;
            };
            if starter().is_ok() {
                self.spawned.fetch_add(1, Ordering::AcqRel);
                return true;
            }
            if self.spawned.load(Ordering::Acquire) > 0 {
                return true;
            }
        }
    }

    pub fn submit(&self, input: Input) -> Option<u64> {
        let id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.requests.force_send((id, input)).ok()?;
        if !self.ensure_worker() {
            let _ = self.pending.try_recv();
            return None;
        }
        Some(id)
    }

    pub fn cancel(&self) {
        self.invalidate();
        let _ = self.pending.try_recv();
    }

    pub(crate) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

impl<Input> Drop for LatestWorker<Input> {
    fn drop(&mut self) {
        self.cancel();
        self.starters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.requests.close();
    }
}

#[cfg(test)]
mod tests {
    use super::LatestWorker;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };

    #[test]
    fn worker_thread_starts_lazily_on_first_submit() {
        let inits = Arc::new(AtomicUsize::new(0));
        let inits_clone = inits.clone();
        let (worker, events) = LatestWorker::spawn("lazy-test", "spawn lazy-test", move || {
            inits_clone.fetch_add(1, Ordering::SeqCst);
            |value: usize| Ok(value * 2)
        });
        assert_eq!(inits.load(Ordering::SeqCst), 0);
        assert_eq!(worker.spawned.load(Ordering::Acquire), 0);

        let id = worker.submit(21).unwrap();
        let event = events.recv_blocking().unwrap();
        assert_eq!(event.id, id);
        assert_eq!(event.result.unwrap(), 42);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(worker.spawned.load(Ordering::Acquire), 1);
    }

    #[test]
    fn dropping_unused_worker_closes_events_without_initializing() {
        let inits = Arc::new(AtomicUsize::new(0));
        let inits_clone = inits.clone();
        let (worker, events) = LatestWorker::<usize>::spawn("unused-test", "spawn", move || {
            inits_clone.fetch_add(1, Ordering::SeqCst);
            Ok
        });
        drop(worker);
        assert!(events.recv_blocking().is_err());
        assert_eq!(inits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn second_worker_spawns_only_when_first_is_busy() {
        let worker = LatestWorker::new();
        let (tx, rx) = async_channel::unbounded();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = async_channel::bounded::<()>(1);
        for name in ["lazy-pair-1", "lazy-pair-2"] {
            let started = started_tx.clone();
            let release = release_rx.clone();
            worker
                .try_spawn_to(name, tx.clone(), move || {
                    move |id, value: &'static str| {
                        if value == "slow" {
                            let _ = started.send(());
                            let _ = release.recv_blocking();
                        }
                        (id, value)
                    }
                })
                .unwrap();
        }
        drop(tx);
        assert_eq!(worker.spawned.load(Ordering::Acquire), 0);

        let first = worker.submit("fast").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (first, "fast"));
        // Wait briefly for the first worker to return to idle so a serial request reuses it.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while worker.idle.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let second = worker.submit("fast-2").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (second, "fast-2"));
        assert_eq!(worker.spawned.load(Ordering::Acquire), 1);

        worker.submit("slow").unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let third = worker.submit("bypass").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (third, "bypass"));
        assert_eq!(worker.spawned.load(Ordering::Acquire), 2);
        drop(release_tx);
    }

    #[cfg(unix)]
    #[test]
    fn intercept_captures_submissions_without_spawning_workers() {
        let inits = Arc::new(AtomicUsize::new(0));
        let inits_clone = inits.clone();
        let (mut worker, _events) = LatestWorker::spawn("intercept-test", "spawn", move || {
            inits_clone.fetch_add(1, Ordering::SeqCst);
            |value: &'static str| Ok(value)
        });
        let intercepted = worker.intercept();
        let id = worker.submit("hello").unwrap();
        assert_eq!(intercepted.try_recv().unwrap(), (id, "hello"));
        assert_eq!(inits.load(Ordering::SeqCst), 0);
        assert_eq!(worker.spawned.load(Ordering::Acquire), 0);
    }
}
