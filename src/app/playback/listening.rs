//! Checkpoint resume positions and batch account listening reports off the UI thread.
use super::*;
use crate::{history::Watchtime, listening::ListeningTime};

/// Playing episodes save every 30 seconds. Pause and quit flush the latest
/// position, while repeated seeks share one save after input settles.
const CHECKPOINT: Duration = Duration::from_secs(30);

pub(super) enum Checkpoint {
    Periodic,
    Pause,
    Seek,
}

#[derive(Default)]
pub(in crate::app) struct ListeningState {
    active: Option<ActiveListening>,
    pub(super) resume_candidate: Option<ResumeCandidate>,
    /// Where the restored current song stopped before the restart, until playback starts.
    pub(in crate::app) restored: Option<LastPosition>,
}

/// A play that moves to the account's saved position if that arrives soon after.
pub(super) struct ResumeCandidate {
    track_id: String,
    at: Instant,
    start: f64,
}

impl ListeningState {
    pub(in crate::app) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Where Play would start `current` without consuming the restored position.
    pub(in crate::app) fn restored_position(&self, current: Option<&Track>) -> Option<f64> {
        self.restored
            .as_ref()
            .filter(|last| current.is_some_and(|track| track.id == last.track_id))
            .map(|last| last.seconds)
    }

    /// Where Play should start `current`: where it stopped before the restart.
    pub(in crate::app) fn take_restored(&mut self, current: Option<&Track>) -> Option<f64> {
        let position = self.restored_position(current);
        self.restored = None;
        position
    }

    fn position_for(
        track: &Track,
        position: f64,
        measured_duration: Option<&(String, f64)>,
    ) -> LastPosition {
        let seconds = if position.is_finite() {
            position.max(0.)
        } else {
            0.
        };
        let duration = transport::track_duration(track, measured_duration);
        LastPosition {
            track_id: track.id.clone(),
            seconds,
            duration: (duration > 0.).then_some(duration),
        }
    }

    pub(super) fn last_position_for(
        track: &Track,
        position: f64,
        measured_duration: Option<&(String, f64)>,
    ) -> Option<LastPosition> {
        let last = Self::position_for(track, position, measured_duration);
        (last.seconds > 0.).then_some(last)
    }

    /// Re-keys and clamps the stopped position after switching to `track`.
    pub(in crate::app) fn switch_stopped(
        &mut self,
        track: &Track,
        position: f64,
        measured_duration: Option<&(String, f64)>,
    ) -> (f64, Option<LastPosition>) {
        let clamped = super::clamped_switch_position(position, track.duration);
        let restored = Self::last_position_for(track, clamped, measured_duration);
        self.restored = restored.clone();
        (clamped, restored)
    }

    /// An explicit rewind overrides an episode bookmark even at 0:00, where we
    /// don't persist a queue checkpoint.
    fn seek_restored_to(
        &mut self,
        track: &Track,
        seconds: f64,
        measured_duration: Option<&(String, f64)>,
    ) -> (f64, Option<LastPosition>) {
        let restored = Self::position_for(track, seconds, measured_duration);
        let position = restored.seconds;
        self.restored = Some(restored.clone());
        (position, (position > 0.).then_some(restored))
    }

    /// Starts or stops listening-time reports once YouTube answers whether it saved the start
    /// of `video_id` for `session`. Without that start it refuses every listening-time report.
    pub(in crate::app) fn playback_start_reported(
        &mut self,
        session: &Arc<Session>,
        video_id: &str,
        saved: bool,
    ) {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.track.id == video_id)
        else {
            return;
        };
        if let Reporting::Starting(starting) = &active.reporting
            && Arc::ptr_eq(starting, session)
        {
            active.reporting = if saved {
                Reporting::On(starting.clone())
            } else {
                Reporting::Off
            };
        }
    }

    fn finish(
        &mut self,
        library: &mut Library,
        measured_duration: Option<&(String, f64)>,
        resume_at: f64,
        completed: bool,
        live: bool,
    ) -> Option<FinishedListening> {
        self.resume_candidate = None;
        let mut active = self.active.take()?;
        let duration = transport::track_duration(&active.track, measured_duration);
        library.last_position = if completed || live {
            None
        } else {
            active.queue_position(resume_at, duration)
        };
        let bookmark_changed = !live
            && library
                .positions
                .set(&active.scope, &active.track, resume_at, duration, completed);
        Some(FinishedListening {
            bookmark_changed,
            report: active.take_report(true),
        })
    }
}

struct FinishedListening {
    bookmark_changed: bool,
    report: Option<(Arc<Session>, Watchtime)>,
}

/// Whether listening time goes to the account. YouTube accepts it only for a playback whose
/// start it saved to history.
enum Reporting {
    Off,
    /// Waiting for YouTube to save the start; listening time is held until then.
    Starting(Arc<Session>),
    On(Arc<Session>),
}

struct ActiveListening {
    track: Track,
    playback_id: u64,
    scope: String,
    reporting: Reporting,
    time: ListeningTime,
    position: f64,
    checkpoint: Instant,
}

impl ActiveListening {
    fn queue_position(&self, position: f64, duration: f64) -> Option<LastPosition> {
        let duration = (duration > 0.).then_some(duration);
        let seconds = crate::listening::normalize(position, duration);
        (seconds > 0.).then(|| LastPosition {
            track_id: self.track.id.clone(),
            seconds,
            duration,
        })
    }

    /// Takes the listening time to send now, discarding it when nothing will accept it.
    fn take_report(&mut self, final_report: bool) -> Option<(Arc<Session>, Watchtime)> {
        if matches!(self.reporting, Reporting::Starting(_)) {
            return None;
        }
        let intervals = self.time.take();
        let Reporting::On(session) = &self.reporting else {
            return None;
        };
        (!intervals.is_empty()).then(|| {
            (
                session.clone(),
                Watchtime {
                    playback_id: self.playback_id,
                    video_id: self.track.id.clone(),
                    intervals,
                    position: self.position,
                    final_report,
                },
            )
        })
    }
}

impl Music {
    pub(in crate::app) fn listening_scope(&self) -> String {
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
        let queue = &mut self.library.queue;
        let mut start = self.listening.take_restored(queue.current());
        if mode == WatchMode::Details
            && let Some(index) = queue.index
        {
            let switched = queue.switch_version(index, self.library.video);
            if switched && let Some(track) = queue.current() {
                start = start.map(|at| super::clamped_switch_position(at, track.duration));
            }
        }
        self.play_current_at(start, paused, mode, cx);
        if self.active_id.is_some() {
            self.listening.resume_candidate =
                self.library.queue.current().map(|track| ResumeCandidate {
                    track_id: track.id.clone(),
                    at: Instant::now(),
                    start: self.position,
                });
        }
    }

    pub(in crate::app) fn resume_account_position(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.library.queue.current().cloned() else {
            return;
        };
        let Some(candidate) = &self.listening.resume_candidate else {
            return;
        };
        if candidate.track_id != track.id || candidate.at.elapsed() > Duration::from_secs(10) {
            return;
        }
        let saved = self.library.positions.get(&self.listening_scope(), &track);
        if saved > 0. && (saved - candidate.start).abs() > 2. {
            self.seek_current(saved, cx);
        }
        if let Some(active) = &mut self.listening.active
            && active.track.id == track.id
        {
            active.track = track.clone();
        }
    }

    /// Tracks this playback's position and listening time. `history` is the account session the
    /// playback's start was sent to, or `None` when YouTube will not take its listening time.
    pub(in crate::app) fn begin_listening(
        &mut self,
        track: &Track,
        playback_id: u64,
        history: Option<Arc<Session>>,
    ) {
        let mut time = ListeningTime::default();
        time.sample(
            self.position,
            self.playback.is_advancing(),
            f64::from(self.playback_speed()),
            Instant::now(),
        );
        self.listening.restored = None;
        self.listening.active = Some(ActiveListening {
            track: track.clone(),
            playback_id,
            scope: self.listening_scope(),
            reporting: history.map_or(Reporting::Off, Reporting::Starting),
            time,
            position: self.position,
            checkpoint: Instant::now(),
        });
    }

    pub(super) fn sample_listening(&mut self, checkpoint: Checkpoint) {
        let live = self.plays_live();
        let speed = self.playback_speed();
        let Some(active) = &mut self.listening.active else {
            return;
        };
        active.position = self.position;
        active.time.sample(
            self.position,
            self.playback.is_advancing(),
            f64::from(speed),
            Instant::now(),
        );
        if !matches!(checkpoint, Checkpoint::Periodic) || active.checkpoint.elapsed() >= CHECKPOINT
        {
            active.checkpoint = Instant::now();
            let duration =
                transport::track_duration(&active.track, self.measured_duration.as_ref());
            let bookmark_changed = !live
                && self.library.positions.set(
                    &active.scope,
                    &active.track,
                    active.position,
                    duration,
                    false,
                );
            // Songs have no episode bookmark. Keep the queue position on
            // pause and seek without writing periodically during a song.
            let save_position = match checkpoint {
                Checkpoint::Periodic => false,
                Checkpoint::Pause => self.playback.is_paused(),
                Checkpoint::Seek => true,
            };
            if bookmark_changed || save_position {
                let position = if live {
                    None
                } else {
                    active.queue_position(active.position, duration)
                };
                let changed = self.library.last_position != position;
                self.library.last_position = position;
                if (bookmark_changed || changed)
                    && let Some(store) = &self.store
                {
                    match checkpoint {
                        Checkpoint::Seek => store.save_positions_after_input(&self.library),
                        Checkpoint::Periodic | Checkpoint::Pause => {
                            store.save_positions(&self.library)
                        }
                    }
                }
            }
        }
        if active.time.due() {
            self.report_listening(false);
        }
    }

    pub(in crate::app) fn listening_discontinuity(&mut self) {
        self.listening.resume_candidate = None;
        if let Some(active) = &mut self.listening.active {
            active.time.discontinuity();
        }
    }

    fn send_watchtime(&mut self, session: &Arc<Session>, report: Watchtime) {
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
                report,
            })
            .is_err()
        {
            self.error =
                Some("Could not queue listening time. Restart the app to reconnect.".into());
        }
    }

    pub(in crate::app) fn report_listening(&mut self, final_report: bool) {
        if let Some((session, report)) = self
            .listening
            .active
            .as_mut()
            .and_then(|active| active.take_report(final_report))
        {
            self.send_watchtime(&session, report);
        }
    }

    pub(in crate::app) fn finish_listening(&mut self, completed: bool) {
        // Resume at the displayed seek target even if mpv hasn't confirmed it yet.
        // Listening reports still use the last position the player actually reached.
        self.finish_listening_at(completed, self.playback_position());
    }

    pub(in crate::app) fn finish_listening_at(&mut self, completed: bool, resume_at: f64) {
        let live = self.plays_live();
        let finished = self.listening.finish(
            &mut self.library,
            self.measured_duration.as_ref(),
            resume_at,
            completed,
            live,
        );
        if live {
            self.library.last_position = None;
        }
        let Some(finished) = finished else {
            return;
        };
        // A new selection replaces the song position. An episode bookmark
        // survives that selection and keeps its earlier checkpoint deadline.
        if let Some(store) = &self.store {
            if finished.bookmark_changed {
                store.save_positions(&self.library);
            } else {
                store.save_positions_after_input(&self.library);
            }
        }
        if let Some((session, report)) = finished.report {
            self.send_watchtime(&session, report);
        }
    }

    /// Stop clears the queue position. Episodes retain their account or guest bookmark.
    pub(in crate::app) fn forget_last_position(&mut self) {
        self.listening.restored = None;
        if self.library.last_position.take().is_some()
            && let Some(store) = &self.store
        {
            store.save_positions(&self.library);
        }
    }

    /// Syncs the stopped position and restored/saved records after a media swap.
    pub(in crate::app) fn sync_stopped_position(&mut self, position: f64) {
        let Some(current) = self.library.queue.current() else {
            self.position = 0.;
            self.listening.restored = None;
            self.library.last_position = None;
            return;
        };
        let (position, last_position) =
            self.listening
                .switch_stopped(current, position, self.measured_duration.as_ref());
        self.position = position;
        self.library.last_position = last_position;
    }

    pub(super) fn can_seek_restored(&self) -> bool {
        self.playback == Playback::Stopped
            && self.pending_advance.is_none()
            && !matches!(
                self.account_operation,
                Some(
                    AccountOperation::Restoring(_)
                        | AccountOperation::Activating { .. }
                        | AccountOperation::Refreshing {
                            resume: Some(_),
                            ..
                        }
                        | AccountOperation::RefreshFailed { resume: Some(_) }
                )
            )
    }

    pub(in crate::app) fn transport_position(&self) -> f64 {
        // Between whole-second updates the last sample trails the sound. Until
        // a seek completes its requested target still takes precedence.
        if self.playback.is_advancing()
            && self.pending_seek.is_none()
            && let Some(track_id) = self.active_id
            && let Some(controls) = &self.media_controls
            && let Some(position) = controls.current_position(track_id)
        {
            return position;
        }
        self.seek_position()
    }

    /// Before Play, the seek bar starts at the episode bookmark unless a queue
    /// position or an explicit rewind to zero takes precedence.
    pub(in crate::app) fn seek_position(&self) -> f64 {
        let position = self.playback_position();
        if position == 0.
            && self.can_seek_restored()
            && let Some(track) = self.library.queue.current()
            && self.listening.restored_position(Some(track)).is_none()
        {
            return self.library.positions.get(&self.listening_scope(), track);
        }
        position
    }

    /// Until the stream starts there's no listening session to save the position on quit.
    pub(super) fn seek_before_start(&mut self, seconds: f64) -> bool {
        let Some(track) = self.library.queue.current() else {
            return false;
        };
        let (position, synced) =
            self.listening
                .seek_restored_to(track, seconds, self.measured_duration.as_ref());
        self.position = position;
        let bookmark_changed = self.library.positions.set(
            &self.listening_scope(),
            track,
            position,
            transport::track_duration(track, self.measured_duration.as_ref()),
            false,
        );
        if bookmark_changed || self.library.last_position != synced {
            self.library.last_position = synced;
            if let Some(store) = &self.store {
                store.save_positions_after_input(&self.library);
            }
        }
        true
    }

    /// Clears a podcast episode's saved resume progress so it starts from 0:00 again.
    pub(in crate::app) fn reset_episode_progress(&mut self, track: &Track, cx: &mut Context<Self>) {
        if track.details.episode.is_none() {
            return;
        }
        let is_current = self
            .library
            .queue
            .current()
            .is_some_and(|current| current.id == track.id);
        if is_current && self.active_id.is_some() && !self.plays_live() {
            self.seek_current(0., cx);
        }
        let duration = transport::track_duration(
            track,
            is_current
                .then_some(self.measured_duration.as_ref())
                .flatten(),
        );
        let scope = self.listening_scope();
        let bookmark_changed = self
            .library
            .positions
            .set(&scope, track, 0., duration, true);
        if self
            .listening
            .restored
            .as_ref()
            .is_some_and(|restored| restored.track_id == track.id)
        {
            self.listening.restored = None;
        }
        let last_cleared = self
            .library
            .last_position
            .as_ref()
            .is_some_and(|saved| saved.track_id == track.id);
        if last_cleared {
            self.library.last_position = None;
        }
        if let Some(active) = &mut self.listening.active
            && active.track.id == track.id
        {
            active.position = 0.;
        }
        if is_current && self.active_id.is_none() {
            self.position = 0.;
        }
        if (bookmark_changed || last_cleared)
            && let Some(store) = &self.store
        {
            store.save_positions_after_input(&self.library);
        }
        if is_current {
            self.notify_playback(cx);
        } else {
            self.prepare_upcoming();
        }
        self.show_toast("Episode progress reset", cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{ActiveListening, ListeningState, Reporting};
    use crate::{
        auth::Session,
        catalog::Track,
        library::{LastPosition, Library},
        listening::ListeningTime,
    };
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    fn track(id: &str, duration: Option<u64>) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            artist: "Artist".into(),
            album: None,
            duration,
            thumbnail: None,
            details: Default::default(),
        }
    }

    fn session() -> Arc<Session> {
        Arc::new(
            serde_json::from_value(serde_json::json!({
                "cookie": "SAPISID=synthetic",
                "playback_cookie": "# Netscape HTTP Cookie File\n",
                "authuser": "0",
                "data_sync_id": "synthetic-user||",
                "client_version": "test"
            }))
            .unwrap(),
        )
    }

    fn starting(song: &Track, session: &Arc<Session>, t0: Instant) -> ListeningState {
        let mut time = ListeningTime::default();
        time.sample(0., true, 1., t0);
        time.sample(1., true, 1., t0 + Duration::from_secs(1));
        ListeningState {
            active: Some(ActiveListening {
                track: song.clone(),
                playback_id: 7,
                scope: "guest".into(),
                reporting: Reporting::Starting(session.clone()),
                time,
                position: 1.,
                checkpoint: t0,
            }),
            ..Default::default()
        }
    }

    fn take(listening: &mut ListeningState) -> Option<Vec<crate::listening::Interval>> {
        let active = listening.active.as_mut()?;
        active
            .take_report(false)
            .map(|(_, report)| report.intervals)
    }

    fn listen(listening: &mut ListeningState, from: f64, to: f64, t0: Instant) {
        let active = listening.active.as_mut().unwrap();
        active.time.discontinuity();
        active.time.sample(from, true, 1., t0);
        active
            .time
            .sample(to, true, 1., t0 + Duration::from_secs(1));
    }

    #[test]
    fn listening_time_waits_for_youtube_to_save_the_start_of_the_playback() {
        let song = track("song0000001", Some(240));
        let account = session();
        let t0 = Instant::now();
        let mut listening = starting(&song, &account, t0);

        // A pause before YouTube answers keeps the time for later.
        assert_eq!(take(&mut listening), None);
        // An answer for another session or song says nothing about this playback.
        listening.playback_start_reported(&session(), &song.id, true);
        listening.playback_start_reported(&account, "other000001", true);
        assert_eq!(take(&mut listening), None);

        listening.playback_start_reported(&account, &song.id, true);
        listen(&mut listening, 50., 51., t0);
        let sent = take(&mut listening).expect("time held while starting must be sent");
        assert_eq!(
            sent.iter().map(|i| (i.start, i.end)).collect::<Vec<_>>(),
            [(0., 1.), (50., 51.)]
        );
    }

    #[test]
    fn a_failed_playback_start_sends_no_listening_time_for_the_rest_of_the_playback() {
        let song = track("song0000001", Some(240));
        let account = session();
        let t0 = Instant::now();
        let mut listening = starting(&song, &account, t0);

        listening.playback_start_reported(&account, &song.id, false);
        // YouTube would refuse each of these, replacing the real error with a misleading one.
        assert_eq!(take(&mut listening), None);
        listen(&mut listening, 50., 51., t0);
        assert_eq!(take(&mut listening), None);
        let finished = listening
            .finish(&mut Library::default(), None, 51., false, false)
            .unwrap();
        assert!(!finished.bookmark_changed);
        assert!(finished.report.is_none());
    }

    #[test]
    fn switching_media_while_stopped_clamps_rekeys_and_syncs_restored_position() {
        let video = track("video000001", Some(240));
        let shorter_song = track("song0000001", Some(180));
        let tiny_song = track("tiny0000001", Some(1));
        let mut listening = ListeningState {
            restored: Some(LastPosition {
                track_id: video.id.clone(),
                seconds: 210.,
                duration: Some(240.),
            }),
            ..Default::default()
        };
        let measured = Some((video.id.clone(), 240.));

        // Switching from a 4:00 video at 3:30 to a 3:00 song clamps to 2:59 and re-keys.
        let (position, last) = listening.switch_stopped(&shorter_song, 210., measured.as_ref());
        assert_eq!(position, 179.);
        let expected = LastPosition {
            track_id: shorter_song.id.clone(),
            seconds: 179.,
            duration: Some(180.),
        };
        assert_eq!(listening.restored, Some(expected.clone()));
        assert_eq!(last, Some(expected));

        // Seeking while stopped works against the new track ID and keeps last_position in sync.
        let (sought, synced) = listening.seek_restored_to(&shorter_song, 90., None);
        assert_eq!(sought, 90.);
        assert_eq!(
            synced,
            Some(LastPosition {
                track_id: shorter_song.id.clone(),
                seconds: 90.,
                duration: Some(180.),
            })
        );
        // Pressing Play consumes the updated restored position for the new track.
        assert_eq!(listening.take_restored(Some(&shorter_song)), Some(90.));
        assert!(listening.restored.is_none());

        // Switching to a track whose clamped position is 0 clears restored and last_position.
        listening.restored = Some(LastPosition {
            track_id: video.id,
            seconds: 5.,
            duration: Some(240.),
        });
        let (position, last) = listening.switch_stopped(&tiny_song, 5., measured.as_ref());
        assert_eq!(position, 0.);
        assert!(listening.restored.is_none());
        assert!(last.is_none());
    }

    #[test]
    fn finishing_on_failure_reports_watchtime_and_lets_post_failure_seeks_survive_quit() {
        let song = track("song0000001", Some(240));
        let mut library = Library::default();
        library.queue.replace(vec![song.clone()], 0);
        let t0 = Instant::now();
        let mut time = ListeningTime::default();
        time.sample(0., true, 1., t0);
        time.sample(4., true, 1., t0 + Duration::from_secs(4));
        time.sample(8., true, 1., t0 + Duration::from_secs(8));

        let mut listening = ListeningState {
            active: Some(ActiveListening {
                track: song.clone(),
                playback_id: 7,
                scope: "guest".into(),
                reporting: Reporting::On(session()),
                time,
                position: 65.,
                checkpoint: t0,
            }),
            resume_candidate: Some(super::ResumeCandidate {
                track_id: song.id.clone(),
                at: t0,
                start: 0.,
            }),
            restored: None,
        };

        // The interrupted stream's final position can be ahead of its last sample.
        let finished = listening
            .finish(&mut library, None, 67., false, false)
            .unwrap();
        let (_, report) = finished
            .report
            .expect("accumulated watchtime must be flushed on playback failure");
        assert!(report.final_report);
        assert_eq!(report.video_id, song.id);
        assert_eq!(report.position, 65.);
        assert_eq!(report.intervals.len(), 1);
        assert!(listening.active.is_none());
        assert!(listening.resume_candidate.is_none());
        assert_eq!(
            library.last_position,
            Some(LastPosition {
                track_id: song.id.clone(),
                seconds: 67.,
                duration: Some(240.),
            })
        );

        listening.restored = ListeningState::last_position_for(&song, 67., None);
        // User seeks while stopped after the failure; library.last_position follows the seek.
        let (position, synced) = listening.seek_restored_to(&song, 20., None);
        assert_eq!(position, 20.);
        library.last_position = synced;
        assert_eq!(
            library.last_position,
            Some(LastPosition {
                track_id: song.id.clone(),
                seconds: 20.,
                duration: Some(240.),
            })
        );

        // Quitting calls finish(false); with active cleared, it must not clobber the seeked spot.
        let on_quit = listening.finish(&mut library, None, 20., false, false);
        assert!(on_quit.is_none());
        assert_eq!(
            library.last_position,
            Some(LastPosition {
                track_id: song.id.clone(),
                seconds: 20.,
                duration: Some(240.),
            })
        );

        // Seeking back to 0 clears library.last_position while keeping restored seekable.
        let (position, synced) = listening.seek_restored_to(&song, 0., None);
        assert_eq!(position, 0.);
        assert!(synced.is_none());
        assert_eq!(listening.restored_position(Some(&song)), Some(0.));
    }

    #[test]
    fn live_podcast_episodes_do_not_save_resume_bookmarks() {
        let mut episode = track("livepod0001", None);
        episode.details.episode = Some(Box::default());
        let mut library = Library::default();
        let mut listening = ListeningState {
            active: Some(ActiveListening {
                track: episode.clone(),
                scope: "guest".into(),
                playback_id: 1,
                position: 600.,
                time: ListeningTime::default(),
                reporting: Reporting::Off,
                checkpoint: Instant::now(),
            }),
            ..ListeningState::default()
        };

        let finished = listening
            .finish(&mut library, None, 600., false, true)
            .unwrap();
        assert!(!finished.bookmark_changed);
        assert_eq!(library.last_position, None);
        assert_eq!(library.positions.get("guest", &episode), 0.);
    }
}
