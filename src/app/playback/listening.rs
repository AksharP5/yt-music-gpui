//! Checkpoint resume positions and batch account listening reports off the UI thread.
use super::*;
use crate::{history::Watchtime, listening::ListeningTime};

#[derive(Default)]
pub(in crate::app) struct ListeningState {
    active: Option<ActiveListening>,
    pub(super) resume_candidate: Option<(String, Instant)>,
    /// Where the restored current song stopped before the restart, until playback starts.
    pub(in crate::app) restored: Option<LastPosition>,
}

impl ListeningState {
    /// Where Play should start `current`: where it stopped before the restart.
    pub(in crate::app) fn take_restored(&mut self, current: Option<&Track>) -> Option<f64> {
        self.restored
            .take()
            .filter(|last| current.is_some_and(|track| track.id == last.track_id))
            .map(|last| last.seconds)
    }
}

struct ActiveListening {
    track: Track,
    playback_id: u64,
    scope: String,
    session: Option<Arc<Session>>,
    time: ListeningTime,
    position: f64,
    checkpoint: Instant,
}

impl Music {
    pub(super) fn listening_scope(&self) -> String {
        self.account
            .as_ref()
            .map_or_else(|| "guest".into(), |account| account.session.resume_scope())
    }

    pub(in crate::app) fn play_current_resuming(
        &mut self,
        paused: bool,
        mode: WatchMode,
        cx: &mut Context<Self>,
    ) {
        let start = self.listening.take_restored(self.library.queue.current());
        self.play_current_at(start, paused, mode, cx);
        if self.active_id.is_some() {
            self.listening.resume_candidate = self
                .library
                .queue
                .current()
                .map(|track| (track.id.clone(), Instant::now()));
        }
    }

    pub(in crate::app) fn resume_account_position(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.library.queue.current().cloned() else {
            return;
        };
        let Some((id, at)) = &self.listening.resume_candidate else {
            return;
        };
        if id != &track.id || at.elapsed() > Duration::from_secs(10) {
            return;
        }
        let start = self.library.positions.get(&self.listening_scope(), &track);
        if start > 0. && (start - self.position).abs() > 2. {
            self.seek_current(start, cx);
        }
        if let Some(active) = &mut self.listening.active
            && active.track.id == track.id
        {
            active.track = track.clone();
        }
    }

    pub(in crate::app) fn begin_listening(&mut self, track: &Track, playback_id: u64) {
        let mut time = ListeningTime::default();
        time.sample(
            self.position,
            self.playback.is_advancing(),
            f64::from(self.library.speed),
            Instant::now(),
        );
        self.listening.active = Some(ActiveListening {
            track: track.clone(),
            playback_id,
            scope: self.listening_scope(),
            session: self.account.as_ref().map(|account| account.session.clone()),
            time,
            position: self.position,
            checkpoint: Instant::now(),
        });
    }

    pub(in crate::app) fn sample_listening(&mut self) {
        let Some(active) = &mut self.listening.active else {
            return;
        };
        active.position = self.position;
        active.time.sample(
            self.position,
            self.playback.is_advancing(),
            f64::from(self.library.speed),
            Instant::now(),
        );
        let due = active.time.due();
        let checkpoint = active.checkpoint.elapsed() >= Duration::from_secs(10);
        if due {
            self.report_listening(false);
        }
        if checkpoint {
            self.checkpoint_listening(false);
        }
    }

    pub(in crate::app) fn listening_discontinuity(&mut self) {
        self.listening.resume_candidate = None;
        if let Some(active) = &mut self.listening.active {
            active.time.discontinuity();
        }
    }

    /// Saves a changed resume position and returns whether it saved.
    pub(in crate::app) fn checkpoint_listening(&mut self, completed: bool) -> bool {
        self.checkpoint_listening_with(completed, false)
    }

    fn checkpoint_listening_with(&mut self, completed: bool, durable: bool) -> bool {
        let Some(active) = &mut self.listening.active else {
            return false;
        };
        let saved = self.library.positions.set(
            &active.scope,
            &active.track,
            active.position,
            transport::track_duration(&active.track, self.measured_duration.as_ref()),
            completed,
        );
        active.checkpoint = Instant::now();
        if saved {
            self.save_positions(durable);
        }
        saved
    }

    fn save_positions(&self, durable: bool) {
        if let Some(store) = &self.store {
            if durable {
                store.save_positions(&self.library);
            } else {
                store.save_checkpoint(&self.library);
            }
        }
    }

    pub(in crate::app) fn report_listening(&mut self, final_report: bool) {
        let Some(active) = &mut self.listening.active else {
            return;
        };
        let intervals = active.time.take();
        if intervals.is_empty() {
            return;
        }
        let Some(session) = &active.session else {
            return;
        };
        if !self
            .account
            .as_ref()
            .is_some_and(|account| Arc::ptr_eq(&account.session, session))
        {
            return;
        }
        if self
            .account_commands
            .try_send(account::Command::ReportWatchtime {
                session: session.clone(),
                report: Watchtime {
                    playback_id: active.playback_id,
                    video_id: active.track.id.clone(),
                    intervals,
                    position: active.position,
                    final_report,
                },
            })
            .is_err()
        {
            self.error =
                Some("Could not queue listening time. Restart the app to reconnect.".into());
        }
    }

    pub(in crate::app) fn finish_listening(&mut self, completed: bool) {
        if let Some(active) = &self.listening.active {
            // Saved only when listening ends, including on quit, to keep periodic writes rare.
            // Episodes also keep a per-account position; newer progress from another device
            // still wins once the account's details load after Play.
            let duration =
                transport::track_duration(&active.track, self.measured_duration.as_ref());
            let seconds =
                crate::listening::normalize(active.position, (duration > 0.).then_some(duration));
            self.library.last_position = (!completed && seconds > 0.).then(|| LastPosition {
                track_id: active.track.id.clone(),
                seconds,
                duration: (duration > 0.).then_some(duration),
            });
            if !self.checkpoint_listening_with(completed, true) {
                self.save_positions(true);
            }
        }
        self.report_listening(true);
        self.listening.active = None;
        self.listening.resume_candidate = None;
    }

    /// Stop means forget: Play after Stop, or after a restart, starts from the beginning.
    pub(in crate::app) fn forget_last_position(&mut self) {
        self.listening.restored = None;
        if self.library.last_position.take().is_some() {
            self.save_positions(true);
        }
    }

    /// Moves the restored position while nothing is loaded, so a seek before Play sticks.
    pub(in crate::app) fn seek_restored(&mut self, seconds: f64) -> bool {
        let current = self.library.queue.current();
        let Some(restored) = self
            .listening
            .restored
            .as_mut()
            .filter(|last| current.is_some_and(|track| track.id == last.track_id))
        else {
            return false;
        };
        restored.seconds = seconds.max(0.);
        self.position = restored.seconds;
        true
    }
}
