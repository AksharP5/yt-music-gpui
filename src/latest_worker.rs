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

/// Run one request at a time and keep only the latest pending request.
/// Callers serialize submissions and cancellation on the UI thread.
pub struct LatestWorker<Input> {
    requests: Sender<(u64, Input)>,
    pending: Receiver<(u64, Input)>,
    generation: Arc<AtomicU64>,
}

impl<Input> LatestWorker<Input> {
    fn new() -> Self {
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
        let worker = Self::new();
        let (events, completed) = async_channel::unbounded();
        let current = worker.generation.clone();
        let jobs = worker.pending.clone();
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut load = initialize();
                while let Ok((id, input)) = jobs.recv_blocking() {
                    if id != current.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = load(input);
                    let session_rejected = result.as_ref().is_err_and(auth::session_was_rejected);
                    let result = result.map_err(|error| format!("{error:#}"));
                    // Callers also check the ID in case a newer request arrives during delivery.
                    if id == current.load(Ordering::Acquire)
                        && events
                            .send_blocking(Event {
                                id,
                                result,
                                session_rejected,
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .expect(spawn_error);
        (worker, completed)
    }

    pub fn submit(&self, input: Input) -> Option<u64> {
        let id = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.requests.force_send((id, input)).ok().map(|_| id)
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _ = self.pending.try_recv();
    }
}

impl<Input> Drop for LatestWorker<Input> {
    fn drop(&mut self) {
        self.cancel();
        self.requests.close();
    }
}
