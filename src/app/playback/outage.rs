//! Carries the current song through a lost connection.
//!
//! mpv waits twice as long after each failed reconnect, up to a minute, then gives up on the
//! stream. The app checks the connection itself, so the song goes on within seconds of its
//! return.

use super::*;

/// How long a song buffers without receiving anything before the connection is checked.
const STALL: Duration = Duration::from_secs(3);
/// After a longer wait the song comes back paused, so music never starts unexpectedly.
const RESUME_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Counts time the computer spent asleep, which `Instant` and timers leave out.
pub(super) fn waited(since: SystemTime) -> Duration {
    since.elapsed().unwrap_or_default()
}

pub(in crate::app) enum Outage {
    /// This playback goes on once YouTube can be reached.
    Waiting {
        track_id: u64,
        since: SystemTime,
        _pause: Task<()>,
    },
    /// This playback started again after an outage. Another failed connection ends it.
    Resumed(u64),
}

impl Music {
    /// Checks the connection while a song loads, buffers or seeks without receiving anything.
    pub(super) fn watch_for_stall(&mut self, cx: &mut Context<Self>) {
        let waiting = self.stream_to_check();
        if waiting == self.stall_check.as_ref().map(|(id, _)| *id) {
            return;
        }
        self.stall_check = waiting.map(|track_id| {
            let mut buffered = self.buffered;
            let check = cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor().timer(STALL).await;
                    let Ok(latest) = view.read_with(cx, |view, _| view.buffered) else {
                        return;
                    };
                    if latest != buffered {
                        buffered = latest;
                        continue;
                    }
                    let reachable = cx
                        .background_executor()
                        .spawn(async { cfg!(test) || crate::catalog::reachable() })
                        .await;
                    let _ = view.update(cx, |view, cx| view.stalled(track_id, reachable, cx));
                }
            });
            (track_id, check)
        });
    }

    /// A stream to check for a stall. Once an outage is confirmed, the offline
    /// banner checks the connection until it returns.
    fn stream_to_check(&self) -> Option<u64> {
        let waiting = match self.playback {
            Playback::Loading { .. } => true,
            // mpv does not call it buffering while a seek waits for the stream.
            Playback::Loaded {
                paused: false,
                buffering,
            } => buffering || self.pending_seek.is_some(),
            _ => false,
        };
        self.active_id
            .filter(|&id| waiting && self.waiting_since(id).is_none())
    }

    /// Nothing has arrived for the waiting song in a while.
    pub(in crate::app) fn stalled(
        &mut self,
        track_id: u64,
        reachable: bool,
        cx: &mut Context<Self>,
    ) {
        if self.stream_to_check() != Some(track_id) {
            return;
        }
        if !reachable {
            self.wait_for_connection(track_id, SystemTime::now(), cx);
        } else if !self.plays_live()
            && matches!(self.playback, Playback::Loaded { .. })
            && self.progressed_since_retry(self.position)
        {
            self.playback = Playback::Loading {
                paused: self.playback.is_paused(),
                retried: true,
                full_lookup: true,
            };
            match self.reload_stream() {
                Ok(()) => self.interruption_retry = self.active_id.map(|id| (id, self.position)),
                Err(error) => self.playback_failed(Some(error.to_string())),
            }
            self.notify_playback(cx);
        }
    }

    /// Whether the song played on since it was last reopened, so reopening it again is not
    /// just failing at the same spot.
    pub(super) fn progressed_since_retry(&self, seconds: f64) -> bool {
        self.interruption_retry.is_none_or(|(id, at)| {
            Some(id) != self.active_id || seconds >= at + RETRY_PROGRESS_SECONDS
        })
    }

    pub(in crate::app) fn wait_for_connection(
        &mut self,
        track_id: u64,
        since: SystemTime,
        cx: &mut Context<Self>,
    ) {
        // mpv can recover on its own before the next connection check. Pause
        // the open stream at the deadline, even if we never have to reload it.
        self.outage = Some(Outage::Waiting {
            track_id,
            since,
            _pause: cx.spawn(async move |view, cx| {
                while let left = RESUME_LIMIT.saturating_sub(waited(since))
                    && !left.is_zero()
                {
                    let check = left.min(Duration::from_secs(5));
                    cx.background_executor().timer(check).await;
                }
                let _ = view.update(cx, |view, cx| {
                    if view.active_id == Some(track_id) && !view.playback.is_paused() {
                        view.toggle_play(cx);
                    }
                });
            }),
        });
        self.connection_lost(cx);
        self.notify_playback(cx);
    }

    /// When this playback began to wait for the connection, if it does.
    pub(super) fn waiting_since(&self, playback: u64) -> Option<SystemTime> {
        match self.outage {
            Some(Outage::Waiting {
                track_id, since, ..
            }) if track_id == playback => Some(since),
            _ => None,
        }
    }

    /// YouTube can be reached again.
    pub(in crate::app) fn resume_after_outage(&mut self, cx: &mut Context<Self>) {
        if self.queue_source.retryable_failure() {
            if let Some(PendingAdvance::Queue {
                intent,
                failed_at: Some(failed_at),
            }) = &mut self.pending_advance
                && waited(*failed_at) > RESUME_LIMIT
            {
                intent.playback = intent.playback.with_pause(true);
            }
            self.retry_queue(cx);
        }
        let Some(since) = self.active_id.and_then(|id| self.waiting_since(id)) else {
            return;
        };
        if waited(since) > RESUME_LIMIT {
            self.playback = self.playback.with_pause(true);
        }
        match self.reload_stream() {
            Ok(()) => self.outage = self.active_id.map(Outage::Resumed),
            Err(error) => self.playback_failed(Some(error.to_string())),
        }
        self.notify_playback(cx);
    }
}
