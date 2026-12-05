use crate::{
    auth::Session,
    catalog::{Catalog, Track},
    latest_worker::{self, LatestWorker},
    watch::WatchMode,
};
use anyhow::{Context, Result};
use std::sync::Arc;

pub type Event = latest_worker::Event<Track>;

/// Refresh the current song without replacing radio or text requests.
pub type Worker = LatestWorker<(Track, Arc<Session>)>;

impl Worker {
    pub fn start() -> (Self, async_channel::Receiver<Event>) {
        Self::spawn("current-song", "start current song worker", || {
            let catalog = Catalog::new();
            move |(track, session): (Track, Arc<Session>)| {
                catalog
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error:#}"))?
                    .for_session(Some(session))
                    .watch(&track, WatchMode::Details)?
                    .current
                    .filter(|current| current.id == track.id)
                    .context("YouTube Music did not return the current song's account state")
            }
        })
    }

    pub fn load(&self, track: Track, session: Arc<Session>) -> Result<u64> {
        self.submit((track, session))
            .context("The current song connection stopped. Restart the app.")
    }
}
