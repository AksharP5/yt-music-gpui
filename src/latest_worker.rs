use crate::auth;
use anyhow::Result;
use async_channel::{Receiver, Sender};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence},
    },
    thread,
};

type PendingStarter<Input> = Box<dyn FnOnce(Arc<Pool<Input>>) -> std::io::Result<()> + Send>;

pub struct Event<Output> {
    pub id: u64,
    pub result: Result<Output, String>,
    pub session_rejected: bool,
}

/// The workers behind a request slot, shared with the workers themselves.
struct Pool<Input> {
    pending: Receiver<(u64, Input)>,
    starters: Mutex<VecDeque<PendingStarter<Input>>>,
    needs_worker: AtomicBool,
    spawned: AtomicUsize,
    /// Workers free to take a request, counting one that is still starting.
    idle: AtomicUsize,
}

impl<Input> Pool<Input> {
    fn new(pending: Receiver<(u64, Input)>) -> Self {
        Self {
            pending,
            starters: Mutex::new(VecDeque::new()),
            needs_worker: AtomicBool::new(false),
            spawned: AtomicUsize::new(0),
            idle: AtomicUsize::new(0),
        }
    }

    fn starters(&self) -> MutexGuard<'_, VecDeque<PendingStarter<Input>>> {
        self.starters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ensure_worker(self: &Arc<Self>) -> bool {
        if !self.needs_worker.load(Ordering::Acquire) {
            return true;
        }
        // Held while spawning, so concurrent callers start one worker between them.
        let mut starters = self.starters();
        // An empty slot means a worker took the request before this check.
        if self.idle.load(Ordering::SeqCst) > 0 || self.pending.is_empty() {
            return true;
        }
        while let Some(starter) = starters.pop_front() {
            self.idle.fetch_add(1, Ordering::SeqCst);
            if starter(self.clone()).is_ok() {
                self.spawned.fetch_add(1, Ordering::AcqRel);
                return true;
            }
            self.idle.fetch_sub(1, Ordering::SeqCst);
            if self.spawned.load(Ordering::Acquire) > 0 {
                return true;
            }
        }
        self.spawned.load(Ordering::Acquire) > 0
    }

    /// Wait for the next request. A caller that submitted while this worker still
    /// looked idle started no other, so start one here if a request is now waiting.
    fn take(self: &Arc<Self>) -> Option<(u64, Input)> {
        let received = self.pending.recv_blocking();
        self.idle.fetch_sub(1, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        if received.is_ok() && !self.pending.is_empty() {
            self.ensure_worker();
        }
        received.ok()
    }
}

/// Keep only the latest pending request for the worker threads to pick up.
/// Worker threads spawn lazily on first submission and grow on demand up to
/// the registered capacity. Callers serialize submissions and cancellation
/// on the UI thread.
pub struct LatestWorker<Input> {
    requests: Sender<(u64, Input)>,
    generation: Arc<AtomicU64>,
    pool: Arc<Pool<Input>>,
}

impl<Input> LatestWorker<Input> {
    pub(crate) fn new() -> Self {
        let (requests, pending) = async_channel::bounded(1);
        Self {
            requests,
            generation: Arc::new(AtomicU64::new(0)),
            pool: Arc::new(Pool::new(pending)),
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
        self.pool.starters().clear();
        self.requests.close();
        self.requests = requests;
        self.pool = Arc::new(Pool::new(pending.clone()));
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
        let starter: PendingStarter<Input> = Box::new(move |pool| {
            thread::Builder::new()
                .name(name)
                .spawn(move || {
                    let mut load = initialize();
                    while let Some((id, input)) = pool.take() {
                        let event =
                            (id == current.load(Ordering::Acquire)).then(|| load(id, input));
                        // Free before delivery, so a request made on this event reuses this worker.
                        pool.idle.fetch_add(1, Ordering::SeqCst);
                        // Callers also check the ID in case a newer request arrives during delivery.
                        if let Some(event) = event
                            && id == current.load(Ordering::Acquire)
                            && events.force_send(event).is_err()
                        {
                            pool.idle.fetch_sub(1, Ordering::SeqCst);
                            break;
                        }
                    }
                })
                .map(drop)
        });
        self.pool.starters().push_back(starter);
        self.pool.needs_worker.store(true, Ordering::Release);
        Ok(())
    }

    pub fn submit(&self, input: Input) -> Option<u64> {
        let id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.requests.force_send((id, input)).ok()?;
        fence(Ordering::SeqCst);
        if !self.pool.ensure_worker() {
            let _ = self.pool.pending.try_recv();
            return None;
        }
        Some(id)
    }

    pub fn cancel(&self) {
        self.invalidate();
        let _ = self.pool.pending.try_recv();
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
        self.pool.starters().clear();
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
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 0);

        let id = worker.submit(21).unwrap();
        let event = events.recv_blocking().unwrap();
        assert_eq!(event.id, id);
        assert_eq!(event.result.unwrap(), 42);
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 1);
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
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 0);

        let first = worker.submit("fast").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (first, "fast"));
        let second = worker.submit("fast-2").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (second, "fast-2"));
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 1);

        worker.submit("slow").unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let third = worker.submit("bypass").unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), (third, "bypass"));
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 2);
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
        assert_eq!(worker.pool.spawned.load(Ordering::Acquire), 0);
    }
}
