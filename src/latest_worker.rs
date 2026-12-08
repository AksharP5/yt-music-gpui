use crate::auth;
use anyhow::Result;
use async_channel::{Receiver, Sender};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

pub struct Event<Output> {
    pub id: u64,
    pub result: Result<Output, String>,
    pub session_rejected: bool,
}

/// Keep only the latest pending request for the worker threads to pick up.
/// Callers serialize submissions and cancellation on the UI thread.
pub struct LatestWorker<Input> {
    requests: Sender<(u64, Input)>,
    pending: Receiver<(u64, Input)>,
    generation: Arc<AtomicU64>,
}

impl<Input> LatestWorker<Input> {
    pub(crate) fn new() -> Self {
        let (requests, pending) = async_channel::bounded(1);
        Self {
            requests,
            pending,
            generation: Arc::new(AtomicU64::new(0)),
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
        self.requests.close();
        self.requests = requests;
        self.pending = pending.clone();
        pending
    }

    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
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
        let (events, completed) = async_channel::unbounded();
        let worker = Self::new();
        worker
            .try_spawn_to(name, events, move || {
                let mut load = initialize();
                move |id, input| {
                    let result = load(input);
                    Event {
                        id,
                        session_rejected: result.as_ref().is_err_and(auth::session_was_rejected),
                        result: result.map_err(|error| format!("{error:#}")),
                    }
                }
            })
            .expect(spawn_error);
        (worker, completed)
    }

    /// Start another worker over the same pending request slot.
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
        let current = self.generation.clone();
        let jobs = self.pending.clone();
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut load = initialize();
                while let Ok((id, input)) = jobs.recv_blocking() {
                    if id != current.load(Ordering::Acquire) {
                        continue;
                    }
                    let event = load(id, input);
                    // Callers also check the ID in case a newer request arrives during delivery.
                    if id == current.load(Ordering::Acquire) && events.force_send(event).is_err() {
                        break;
                    }
                }
            })
            .map(drop)
    }

    pub fn submit(&self, input: Input) -> Option<u64> {
        let id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.requests.force_send((id, input)).ok().map(|_| id)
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
        self.requests.close();
    }
}
