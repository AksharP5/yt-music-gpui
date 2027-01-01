//! Desktop media controls: the app publishes now-playing state and receives
//! commands from media keys and the desktop. Each platform serves them its own
//! way: Linux uses MPRIS over D-Bus, macOS uses Now Playing, and Windows uses
//! System Media Transport Controls (SMTC). macOS and Windows serve transport
//! controls and seeking, but not volume, repeat or shuffle. Linux also shows a
//! tray icon for a windowless player.
#![cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "macOS and Windows publish only part of this state"
    )
)]

use crate::{catalog::Track, library::Repeat, player::PlaybackSpeed};
use anyhow::{Context, Result};
use std::{
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
mod mpris;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(target_os = "linux")]
pub use mpris::raise_running;
#[cfg(target_os = "linux")]
use mpris::serve;

#[cfg(target_os = "macos")]
mod now_playing;
#[cfg(target_os = "macos")]
use now_playing::serve;

#[cfg(any(windows, test))]
mod smtc;
#[cfg(windows)]
use smtc::serve;

#[derive(Debug, PartialEq)]
pub enum Event {
    Next,
    Previous,
    Play,
    Pause,
    PlayPause,
    Stop,
    Seek {
        track_id: u64,
        offset: f64,
    },
    SetPosition {
        track_id: u64,
        seconds: f64,
    },
    Volume(f64),
    Rate(PlaybackSpeed),
    LoopStatus(Repeat),
    Shuffle(bool),
    /// A YouTube Music link from another launch of the app, or another app.
    #[cfg(target_os = "linux")]
    OpenLink(String),
    /// Another launch of the app asked for this window.
    Raise,
    /// The desktop asked the app to quit.
    Quit,
    Error(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// Playback actions shown in the tray or menu bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayControls {
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
}

impl TrayControls {
    pub fn from_state(state: &State) -> Self {
        let playing = state.playback == PlaybackStatus::Playing;
        Self {
            playing,
            can_play_pause: if playing {
                state.can_pause
            } else {
                state.can_play
            },
            can_go_next: state.can_go_next,
            can_go_previous: state.can_go_previous,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn play_pause_label(self) -> &'static str {
        if self.playing { "Pause" } else { "Play" }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Metadata {
    id: String,
    title: String,
    artist: String,
    album: Option<String>,
    art_url: Option<String>,
    /// Microseconds.
    length: Option<i64>,
}

impl Metadata {
    /// `duration` is in seconds; zero or less means unknown.
    pub fn new(track: &Track, duration: f64) -> Self {
        Self {
            id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            art_url: track.thumbnail.clone(),
            length: (duration.is_finite() && duration > 0.).then(|| microseconds(duration)),
        }
    }
}

/// Displayed app state. Position is seconds, volume is 0..=100.
/// `advancing` is false during loading, seeking, buffering, pause, and stop.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub playback: PlaybackStatus,
    pub metadata: Option<Metadata>,
    pub track_id: Option<u64>,
    /// Identifies the playback across backend reloads of the same queue entry.
    #[cfg(target_os = "linux")]
    pub playback_generation: u64,
    pub position: f64,
    pub seeking: bool,
    pub advancing: bool,
    pub volume: f64,
    pub rate: PlaybackSpeed,
    pub repeat: Repeat,
    /// None when the current queue cannot restore its original order.
    pub shuffle: Option<bool>,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            playback: PlaybackStatus::Stopped,
            metadata: None,
            track_id: None,
            #[cfg(target_os = "linux")]
            playback_generation: 0,
            position: 0.,
            seeking: false,
            advancing: false,
            volume: 60.,
            rate: PlaybackSpeed::default(),
            repeat: Repeat::Off,
            shuffle: None,
            can_play: false,
            can_pause: false,
            can_go_next: false,
            can_go_previous: false,
            can_seek: false,
        }
    }
}

impl State {
    /// Properties published by every desktop backend, excluding MPRIS-only fields
    /// that macOS Now Playing ignores (`playback_generation`, `volume`, `repeat`, `shuffle`).
    fn same_common_properties(&self, other: &Self) -> bool {
        self.playback == other.playback
            && self.metadata == other.metadata
            && self.rate == other.rate
            && self.can_play == other.can_play
            && self.can_pause == other.can_pause
            && self.can_go_next == other.can_go_next
            && self.can_go_previous == other.can_go_previous
            && self.can_seek == other.can_seek
    }

    fn same_track(&self, other: &Self) -> bool {
        #[cfg(target_os = "linux")]
        if self.playback_generation != other.playback_generation {
            return false;
        }
        self.track_id == other.track_id
            && self
                .metadata
                .as_ref()
                .zip(other.metadata.as_ref())
                .is_some_and(|(a, b)| a.id == b.id)
    }

    /// Everything except the position clock, which the desktop reads on demand.
    fn same_properties(&self, other: &Self) -> bool {
        #[cfg(target_os = "linux")]
        if self.playback_generation != other.playback_generation
            || self.volume != other.volume
            || self.repeat != other.repeat
            || self.shuffle != other.shuffle
        {
            return false;
        }
        self.same_common_properties(other)
    }
}

/// What the player's clock has shown since playback last started, resumed or
/// jumped. After a load, mpv reports the start position, then holds it until
/// audio output starts, which can take the output's whole latency.
#[derive(Clone, Copy, PartialEq)]
enum Clock {
    Waiting,
    Sampled,
    Moving {
        // Position at sampled_at, including progress before a speed change.
        position: f64,
        reported: i64,
    },
}

impl Clock {
    fn advance(self, position: f64) -> Self {
        let reported = match self {
            Self::Moving { reported, .. } => reported,
            _ => 0,
        };
        Self::Moving { position, reported }
    }
}

struct Published {
    state: State,
    sampled_at: Instant,
    clock: Clock,
    seeked: Option<i64>,
}

impl Published {
    fn seconds_at(&self, now: Instant) -> f64 {
        if self.state.advancing
            && self.state.playback == PlaybackStatus::Playing
            && let Clock::Moving { position, .. } = self.clock
        {
            position
                + now.saturating_duration_since(self.sampled_at).as_secs_f64()
                    * f64::from(self.state.rate)
        } else {
            self.state.position
        }
    }

    fn position_at(&mut self, now: Instant) -> i64 {
        let mut position = microseconds(self.seconds_at(now));
        // After a speed change the next sample can trail the desktop's estimate.
        // Hold the last reading until the player catches up. A seek resets the clock.
        if let Clock::Moving { reported, .. } = &mut self.clock {
            position = position.max(*reported);
            *reported = position;
        }
        self.state
            .metadata
            .as_ref()
            .and_then(|track| track.length)
            .map_or(position, |length| position.min(length))
    }
}

struct Wake {
    tx: Option<mpsc::SyncSender<()>>,
    #[cfg(windows)]
    event: Option<Arc<crate::os::Waker>>,
}

impl Wake {
    fn new(tx: mpsc::SyncSender<()>) -> Self {
        Self {
            tx: Some(tx),
            #[cfg(windows)]
            event: None,
        }
    }

    fn notify(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(());
        }
        #[cfg(windows)]
        if let Some(event) = &self.event {
            event.wake();
        }
    }
}

#[cfg(windows)]
impl Drop for Wake {
    fn drop(&mut self) {
        // Disconnect the channel before signalling the Win32 event so the SMTC
        // loop always observes TryRecvError::Disconnected on its next wakeup.
        self.tx.take();
        if let Some(event) = &self.event {
            event.wake();
        }
    }
}

/// Owns the desktop service, not playback. Keep it on the app and consume events
/// on the app thread. Dropping it closes the service without blocking the UI.
pub struct MediaControls {
    published: Arc<Mutex<Published>>,
    wake: Wake,
    events: async_channel::Receiver<Event>,
}

impl MediaControls {
    pub fn new() -> Result<Self> {
        #[cfg(windows)]
        let (mut controls, events, updates) = Self::unserved();
        #[cfg(not(windows))]
        let (controls, events, updates) = Self::unserved();
        let published = controls.published.clone();
        #[cfg(windows)]
        let waker = {
            let waker = Arc::new(
                crate::os::Waker::new()
                    .context("Could not create the desktop media controls waker")?,
            );
            controls.wake.event = Some(waker.clone());
            waker
        };
        thread::Builder::new()
            .name("music-media".into())
            .spawn(move || {
                #[cfg(windows)]
                let result = serve(published, events.clone(), updates, waker);
                #[cfg(not(windows))]
                let result = serve(published, events.clone(), updates);
                if let Err(error) = result {
                    let _ = events.send_blocking(Event::Error(format!(
                        "Desktop media controls unavailable: {error:#}"
                    )));
                }
            })
            .context("Could not start desktop media controls")?;
        Ok(controls)
    }

    /// The controls and the ends a desktop backend serves from.
    fn unserved() -> (Self, async_channel::Sender<Event>, mpsc::Receiver<()>) {
        let (wake, updates) = mpsc::sync_channel(1);
        let (events, receiver) = async_channel::bounded(64);
        let controls = Self {
            published: Arc::new(Mutex::new(Published {
                state: State::default(),
                sampled_at: Instant::now(),
                clock: Clock::Waiting,
                seeked: None,
            })),
            wake: Wake::new(wake),
            events: receiver,
        };
        (controls, events, updates)
    }

    pub fn events(&self) -> async_channel::Receiver<Event> {
        self.events.clone()
    }

    /// Relative seeks and resume on quit follow the desktop's moving clock.
    pub fn current_position(&self, track_id: u64) -> Option<f64> {
        let published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (published.state.track_id == Some(track_id) && published.state.advancing)
            .then(|| published.seconds_at(Instant::now()))
    }

    /// Frequent clock samples do not allocate metadata or wake the desktop worker.
    pub fn position_sample(&self, track_id: u64, seconds: f64) {
        if !seconds.is_finite() || seconds < 0. {
            return;
        }
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if published.state.track_id == Some(track_id)
            && (published.clock == Clock::Waiting || published.state.position != seconds)
        {
            published.clock =
                if published.clock != Clock::Waiting && seconds > published.state.position {
                    published.clock.advance(seconds)
                } else {
                    Clock::Sampled
                };
            published.state.position = seconds;
            published.sampled_at = Instant::now();
        }
    }

    /// Volume changes do not rebuild metadata or wake backends that ignore volume.
    pub fn set_volume(&self, volume: f64) {
        let volume = if volume.is_finite() {
            volume.clamp(0., 100.)
        } else {
            0.
        };
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if published.state.volume == volume {
            return;
        }
        published.state.volume = volume;
        drop(published);
        #[cfg(target_os = "linux")]
        self.wake.notify();
    }

    pub fn publish(&self, state: State) {
        self.publish_at(state, Instant::now());
    }

    fn publish_at(&self, mut state: State, now: Instant) {
        state.position = if state.position.is_finite() {
            state.position.max(0.)
        } else {
            0.
        };
        state.volume = if state.volume.is_finite() {
            state.volume.clamp(0., 100.)
        } else {
            0.
        };
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let old = &published.state;
        let properties_changed = !old.same_properties(&state);
        let same_track = old.same_track(&state);
        let moved = old.position != state.position;
        let finished_seek = same_track && old.seeking && !state.seeking;
        let seeked = if !same_track {
            false
        } else if state.seeking {
            !old.seeking || moved
        } else if finished_seek {
            // mpv can land a fraction of a millisecond short. Send a correction
            // for a real change, or if a desktop clock ran on during a stall.
            (old.position - state.position).abs() >= 0.0005
                || (state.advancing
                    && now.saturating_duration_since(published.sampled_at)
                        >= Duration::from_millis(50))
        } else {
            // Before Play there is no seek confirmation.
            state.track_id.is_none() && old.playback == state.playback && moved
        };
        // macOS and Windows extrapolate the position from the last published
        // state, so they must hear when the clock stops or starts.
        let clock_changed =
            cfg!(any(target_os = "macos", windows)) && old.advancing != state.advancing;
        if moved
            || old.seeking != state.seeking
            || old.advancing != state.advancing
            || old.playback != state.playback
            || old.track_id != state.track_id
        {
            published.sampled_at = now;
            published.clock = if finished_seek {
                Clock::Sampled
            } else {
                Clock::Waiting
            };
        } else if old.rate != state.rate && matches!(published.clock, Clock::Moving { .. }) {
            published.clock = published.clock.advance(published.seconds_at(now));
            published.sampled_at = now;
        }
        published.state = state;
        if !same_track {
            published.seeked = None;
        } else if seeked {
            published.seeked = Some(published.position_at(now));
        }
        drop(published);
        if properties_changed || clock_changed || seeked {
            self.wake.notify();
        }
    }
}

fn microseconds(seconds: f64) -> i64 {
    (seconds.max(0.) * 1_000_000.) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn playing() -> State {
        let track = Track {
            id: "abcdefghijk".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            duration: Some(60),
            thumbnail: None,
            details: Default::default(),
        };
        State {
            playback: PlaybackStatus::Playing,
            metadata: Some(Metadata::new(&track, 60.)),
            track_id: Some(7),
            position: 10.,
            advancing: true,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            ..Default::default()
        }
    }

    #[test]
    fn position_projects_at_rate_and_freezes_during_pause_buffering_and_stop() {
        let (mpris, _, updates) = MediaControls::unserved();
        let mut state = playing();
        state.rate = PlaybackSpeed::try_from(1.5).unwrap();
        state.position = 9.95;
        mpris.publish(state.clone());
        updates.try_recv().unwrap();
        mpris.position_sample(7, 9.98);
        mpris.position_sample(7, 10.);
        state.position = 10.;
        let sampled_at = mpris.published.lock().unwrap().sampled_at;
        assert_eq!(
            mpris
                .published
                .lock()
                .unwrap()
                .position_at(sampled_at + Duration::from_secs(2)),
            13_000_000
        );
        mpris.publish(state.clone());
        assert_eq!(mpris.published.lock().unwrap().sampled_at, sampled_at);
        assert!(updates.try_recv().is_err());
        state.position = 11.;
        mpris.publish(state.clone());
        assert!(
            updates.try_recv().is_err(),
            "position samples must not emit PropertiesChanged"
        );
        for playback in [
            PlaybackStatus::Playing,
            PlaybackStatus::Paused,
            PlaybackStatus::Stopped,
        ] {
            state.playback = playback;
            state.advancing = false;
            mpris.publish(state.clone());
            let mut published = mpris.published.lock().unwrap();
            let at = published.sampled_at;
            assert_eq!(
                published.position_at(at + Duration::from_secs(20)),
                11_000_000
            );
        }
        state.playback = PlaybackStatus::Playing;
        state.advancing = true;
        mpris.publish(state);
        mpris.position_sample(7, 11.02);
        mpris.position_sample(7, 11.05);
        let mut published = mpris.published.lock().unwrap();
        let at = published.sampled_at;
        assert_eq!(
            published.position_at(at + Duration::from_secs(60)),
            60_000_000
        );
    }

    #[test]
    fn unloaded_seeks_update_the_desktop_without_starting_the_clock() {
        for playback in [
            PlaybackStatus::Stopped,
            PlaybackStatus::Paused,
            PlaybackStatus::Playing,
        ] {
            let (controls, _, updates) = MediaControls::unserved();
            let mut state = State {
                playback,
                track_id: None,
                position: 30.,
                advancing: false,
                can_seek: false,
                ..playing()
            };
            controls.publish(state.clone());
            updates.try_recv().unwrap();
            assert!(controls.published.lock().unwrap().seeked.is_none());

            state.position = 35.;
            controls.publish(state.clone());
            updates
                .try_recv()
                .expect("desktop missed a seek before Play");
            controls.publish(state.clone());
            assert!(updates.try_recv().is_err());
            let mut published = controls.published.lock().unwrap();
            assert_eq!(
                published.position_at(Instant::now() + Duration::from_secs(1)),
                35_000_000
            );
            assert_eq!(published.seeked, Some(35_000_000));
            drop(published);

            state.track_id = Some(8);
            controls.publish(state);
            assert!(controls.published.lock().unwrap().seeked.is_none());
        }
    }

    #[test]
    fn changing_speed_keeps_the_running_position_between_samples() {
        let (controls, _, _) = MediaControls::unserved();
        let mut state = playing();
        controls.publish(state.clone());
        controls.position_sample(7, 10.5);
        controls.position_sample(7, 11.);
        state.position = 11.;
        let sampled_at = controls.published.lock().unwrap().sampled_at;

        state.rate = PlaybackSpeed::try_from(2.).unwrap();
        controls.publish_at(state.clone(), sampled_at + Duration::from_millis(250));
        state.volume = 40.;
        controls.publish_at(state, sampled_at + Duration::from_millis(500));

        let mut published = controls.published.lock().unwrap();
        assert_eq!(
            published.position_at(sampled_at + Duration::from_millis(750)),
            12_250_000
        );
        drop(published);

        // The output still had audio buffered at the old speed.
        controls.position_sample(7, 11.875);
        let mut published = controls.published.lock().unwrap();
        let at = published.sampled_at;
        assert_eq!(published.position_at(at), 12_250_000);
        assert_eq!(
            published.position_at(at + Duration::from_millis(250)),
            12_375_000
        );
        drop(published);

        // Seeking to the same timestamp as the last sample still moves
        // the desktop back from its estimate.
        let mut seek = controls.published.lock().unwrap().state.clone();
        seek.seeking = true;
        seek.advancing = false;
        controls.publish(seek);
        let mut published = controls.published.lock().unwrap();
        let at = published.sampled_at;
        assert_eq!(published.position_at(at), 11_875_000);
    }

    #[test]
    fn position_holds_until_the_player_clock_moves_after_a_start_or_jump() {
        let (mpris, _, _) = MediaControls::unserved();
        let position = |mpris: &MediaControls, after: f64| {
            let mut published = mpris.published.lock().unwrap();
            let at = published.sampled_at;
            published.position_at(at + Duration::from_secs_f64(after))
        };
        let mut state = playing();
        state.position = 0.;
        mpris.publish(state.clone());
        // mpv reports where the new file starts, then holds it while audio output fills.
        mpris.position_sample(7, 0.001);
        assert_eq!(position(&mpris, 1.5), 1_000);
        mpris.position_sample(7, 0.002);
        assert_eq!(position(&mpris, 1.5), 1_502_000);
        // Metadata, volume and capability updates during playback keep the running clock.
        state.position = 0.002;
        state.volume = 30.;
        mpris.publish(state.clone());
        assert_eq!(position(&mpris, 1.5), 1_502_000);
        // A seek, resume or saved position waits for the clock again.
        state.position = 28.;
        mpris.publish(state.clone());
        // mpv can report the exact saved position before the first advancing sample.
        mpris.position_sample(7, 28.);
        assert_eq!(position(&mpris, 1.), 28_000_000);
        mpris.position_sample(7, 28.06);
        assert_eq!(position(&mpris, 1.), 29_060_000);
    }

    #[test]
    #[cfg(any(target_os = "macos", windows))]
    fn now_playing_hears_when_the_clock_stops_and_starts() {
        let (controls, _, updates) = MediaControls::unserved();
        let mut state = playing();
        controls.publish(state.clone());
        updates.try_recv().unwrap();
        state.advancing = false;
        controls.publish(state.clone());
        assert!(
            updates.try_recv().is_ok(),
            "buffering must stop the system clock"
        );
        state.advancing = true;
        controls.publish(state);
        assert!(
            updates.try_recv().is_ok(),
            "resuming must restart the system clock"
        );
    }

    #[test]
    fn common_properties_ignore_volume_repeat_and_shuffle_for_now_playing() {
        let base = playing();
        let mut dragged = base.clone();
        let mut wakeups_common = 0usize;
        for step in 0..=100 {
            dragged.volume = f64::from(step);
            if !base.same_common_properties(&dragged) {
                wakeups_common += 1;
            }
        }
        dragged.repeat = Repeat::All;
        dragged.shuffle = Some(true);
        assert!(
            base.same_common_properties(&dragged),
            "Now Playing ignores volume, repeat, and shuffle"
        );
        assert_eq!(wakeups_common, 0);

        #[cfg(target_os = "linux")]
        {
            let mut changed_volume = base.clone();
            changed_volume.volume = 10.;
            assert!(!base.same_properties(&changed_volume));

            let mut changed_repeat = base.clone();
            changed_repeat.repeat = Repeat::One;
            assert!(!base.same_properties(&changed_repeat));

            let mut changed_shuffle = base.clone();
            changed_shuffle.shuffle = Some(true);
            assert!(!base.same_properties(&changed_shuffle));
        }

        #[cfg(not(target_os = "linux"))]
        {
            let (controls, _, updates) = MediaControls::unserved();
            controls.publish(base.clone());
            updates.try_recv().unwrap();
            let mut next = base;
            for step in 0..=100 {
                next.volume = f64::from(step);
                controls.publish(next.clone());
                assert!(
                    updates.try_recv().is_err(),
                    "volume drag must not wake macOS Now Playing"
                );
            }
        }
    }

    #[test]
    fn set_volume_updates_state_and_deduplicates_wakes() {
        let (controls, _, updates) = MediaControls::unserved();
        controls.publish(playing());
        updates.try_recv().unwrap();

        controls.set_volume(60.);
        assert!(
            updates.try_recv().is_err(),
            "unchanged volume must not wake"
        );

        controls.set_volume(120.);
        assert_eq!(controls.published.lock().unwrap().state.volume, 100.);
        #[cfg(target_os = "linux")]
        assert!(updates.try_recv().is_ok(), "MPRIS must observe volume");
        #[cfg(not(target_os = "linux"))]
        assert!(
            updates.try_recv().is_err(),
            "non-Linux backends ignore volume"
        );

        controls.set_volume(100.);
        assert!(updates.try_recv().is_err());
    }
}
