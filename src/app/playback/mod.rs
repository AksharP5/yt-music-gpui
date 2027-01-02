//! Playback state, libmpv commands/events, seeking, and media quality.

pub(in crate::app) mod desktop;
pub(in crate::app) mod listening;
mod outage;
pub(in crate::app) mod queue;
pub(in crate::app) mod sleep;
pub(in crate::app) mod transport;

use super::*;
use listening::Checkpoint;
pub(in crate::app) use outage::Outage;
pub(in crate::app) use queue::{PlaybackChannels, PlaybackJobs};
use std::time::SystemTime;

#[derive(Clone)]
pub(in crate::app) enum PlaybackQuery {
    Watch { track: Box<Track>, mode: WatchMode },
    Playlist(Arc<PlaylistTarget>),
    Collection(queue_source::CollectionPlayback),
    More(WatchContinuation),
}

/// Playback a reopened stream must make before another drop is retried.
const RETRY_PROGRESS_SECONDS: f64 = 30.;

impl PlaybackQuery {
    pub(in crate::app) fn replaces_queue(&self) -> bool {
        matches!(self, Self::Playlist(_) | Self::Collection(_))
    }

    pub(in crate::app) fn starts_same_queue(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Playlist(target), Self::Playlist(other)) => target == other,
            (Self::Collection(collection), Self::Collection(other)) => collection == other,
            _ => false,
        }
    }

    /// The song this queue starts with, when its action names one.
    fn first_song(&self) -> Option<&str> {
        match self {
            Self::Playlist(target) => target.video_id(),
            Self::Collection(collection) => collection.first_song(),
            Self::Watch { .. } | Self::More(_) => None,
        }
    }

    pub(in crate::app) fn mix(collection: &Collection) -> Option<Self> {
        let target = collection.details.mix.clone()?;
        Some(
            queue_source::CollectionPlayback::mix(&collection.id, &collection.details)
                .map_or(Self::Playlist(target), Self::Collection),
        )
    }

    pub(in crate::app) fn collection(
        collection: &Collection,
        order: queue_source::PlaybackOrder,
    ) -> Option<Self> {
        let target = match order {
            queue_source::PlaybackOrder::Original => &collection.details.play,
            queue_source::PlaybackOrder::Shuffled => &collection.details.shuffle,
        }
        .clone()?;
        Some(
            queue_source::CollectionPlayback::new(&collection.id, &collection.details, order)
                .map_or(Self::Playlist(target), Self::Collection),
        )
    }
}
/// Where a mix's filters sit in Up next and which songs they replace: above a
/// mix's queue, or above the autoplay songs of a song played on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum ChipSection {
    Queue,
    Autoplay,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum QueueUpdate {
    Preserve,
    Adopt,
    Replace,
}
impl From<WatchMode> for QueueUpdate {
    fn from(mode: WatchMode) -> Self {
        match mode {
            WatchMode::Details => Self::Preserve,
            WatchMode::Issued => Self::Adopt,
        }
    }
}
pub(in crate::app) struct PlaybackJob {
    pub(in crate::app) id: u64,
    pub(in crate::app) account_revision: u64,
    pub(in crate::app) query: PlaybackQuery,
    pub(in crate::app) session: Option<Arc<Session>>,
}

impl PlaybackJob {
    pub(in crate::app) fn watch_result(self, result: anyhow::Result<Watch>) -> PlaybackResult {
        let (update, collection) = match self.query {
            PlaybackQuery::Watch { mode, .. } => (mode.into(), None),
            PlaybackQuery::Playlist(_) => (QueueUpdate::Replace, None),
            PlaybackQuery::Collection(mut collection) => {
                let retained = result
                    .as_ref()
                    .is_ok_and(|watch| collection.apply_watch(watch));
                (QueueUpdate::Replace, retained.then_some(collection))
            }
            #[expect(
                clippy::unreachable,
                reason = "fetch_playback completes radio continuations with a WatchPage before calling this constructor"
            )]
            PlaybackQuery::More(_) => unreachable!("A radio continuation returns a WatchPage"),
        };
        PlaybackResult::Watch {
            id: self.id,
            account_revision: self.account_revision,
            update,
            collection,
            session_rejected: result.as_ref().is_err_and(auth::session_was_rejected),
            result: result.map(Box::new).map_err(|error| format!("{error:#}")),
        }
    }
}

pub(in crate::app) enum PlaybackResult {
    Watch {
        id: u64,
        account_revision: u64,
        update: QueueUpdate,
        collection: Option<queue_source::CollectionPlayback>,
        result: Result<Box<Watch>, String>,
        session_rejected: bool,
    },
    More {
        id: u64,
        result: Result<WatchPage, String>,
        session_rejected: bool,
    },
}

impl PlaybackResult {
    fn first_song(&self) -> Option<&str> {
        match self {
            Self::Watch {
                result: Ok(watch), ..
            } => Some(&watch.current.as_ref()?.id),
            _ => None,
        }
    }

    fn numbered(mut self, number: u64) -> Self {
        let (Self::Watch { id, .. } | Self::More { id, .. }) = &mut self;
        *id = number;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Playback {
    Stopped,
    Loading {
        paused: bool,
        retried: bool,
        // Set once a stream failed to open. Every reload of this song then skips
        // the fast lookup, while quality changes still earn their own retry.
        full_lookup: bool,
    },
    Loaded {
        paused: bool,
        buffering: bool,
    },
}
#[derive(Clone, Copy)]
pub(in crate::app) struct SeekIntent {
    pub(in crate::app) track_id: u64,
    pub(in crate::app) revision: u64,
    pub(in crate::app) seconds: f64,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::app) struct QueueAdvance {
    pub(in crate::app) natural: bool,
    pub(in crate::app) playback: Playback,
}

impl QueueAdvance {
    pub(in crate::app) fn waiting_playback(self) -> Playback {
        match self.playback {
            Playback::Stopped => Playback::Stopped,
            playback => Playback::loading(playback.is_paused()),
        }
    }
}

/// An advance waiting for more songs from either the queue source or autoplay.
#[derive(Clone, Copy, Debug)]
pub(in crate::app) enum PendingAdvance {
    Queue {
        intent: QueueAdvance,
        failed_at: Option<SystemTime>,
    },
    Autoplay(QueueAdvance),
}

impl PendingAdvance {
    pub(in crate::app) fn intent(self) -> QueueAdvance {
        match self {
            Self::Queue { intent, .. } | Self::Autoplay(intent) => intent,
        }
    }

    pub(in crate::app) fn intent_mut(&mut self) -> &mut QueueAdvance {
        match self {
            Self::Queue { intent, .. } | Self::Autoplay(intent) => intent,
        }
    }

    pub(in crate::app) fn is_autoplay(self) -> bool {
        matches!(self, Self::Autoplay(_))
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn is_queue(self) -> bool {
        matches!(self, Self::Queue { .. })
    }
}

/// An in-flight radio request, keyed by its generation so discarding a queued
/// continuation never clears an active chip reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum RadioRequest {
    More(u64),
    Chip(u64, ChipSection),
}

/// Explicit state machine for video fullscreen transitions and WM reply tracking.
/// X11 records the window manager's reply without a redraw, which a window already
/// the screen's size never gets, so `Entering` and `Exiting` keep requesting frames
/// until the window manager responds or the timeout expires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum VideoFullscreen {
    Off,
    Entering { reply_by: Instant },
    Active,
    Exiting { reply_by: Instant, toggled: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct FullscreenSync {
    pub(in crate::app) toggle_window: bool,
    pub(in crate::app) request_frame: bool,
}

impl VideoFullscreen {
    pub(in crate::app) const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

    pub(in crate::app) fn is_active(self) -> bool {
        matches!(self, Self::Entering { .. } | Self::Active)
    }

    pub(in crate::app) fn toggle(
        self,
        allowed: bool,
        window_fullscreen: bool,
        now: Instant,
    ) -> (Self, bool) {
        if !allowed {
            return (self, false);
        }
        let reply_by = now + Self::REPLY_TIMEOUT;
        match self {
            Self::Entering { .. } if !window_fullscreen => (
                Self::Exiting {
                    reply_by,
                    toggled: false,
                },
                false,
            ),
            Self::Exiting { toggled: false, .. } if !window_fullscreen => {
                (Self::Entering { reply_by }, false)
            }
            _ if window_fullscreen => (
                Self::Exiting {
                    reply_by,
                    toggled: true,
                },
                true,
            ),
            _ => (Self::Entering { reply_by }, true),
        }
    }

    pub(in crate::app) fn sync(
        self,
        allowed: bool,
        window_fullscreen: bool,
        now: Instant,
    ) -> (Self, FullscreenSync) {
        let idle = FullscreenSync {
            toggle_window: false,
            request_frame: false,
        };
        match self {
            Self::Off => (Self::Off, idle),
            Self::Entering { reply_by } => {
                if !allowed {
                    if window_fullscreen {
                        (
                            Self::Exiting {
                                reply_by: now + Self::REPLY_TIMEOUT,
                                toggled: true,
                            },
                            FullscreenSync {
                                toggle_window: true,
                                request_frame: true,
                            },
                        )
                    } else if now >= reply_by {
                        (Self::Off, idle)
                    } else {
                        (
                            Self::Exiting {
                                reply_by,
                                toggled: false,
                            },
                            FullscreenSync {
                                toggle_window: false,
                                request_frame: true,
                            },
                        )
                    }
                } else if window_fullscreen {
                    (Self::Active, idle)
                } else if now >= reply_by {
                    (Self::Off, idle)
                } else {
                    (
                        self,
                        FullscreenSync {
                            toggle_window: false,
                            request_frame: true,
                        },
                    )
                }
            }
            Self::Active => {
                if !allowed {
                    if window_fullscreen {
                        (
                            Self::Exiting {
                                reply_by: now + Self::REPLY_TIMEOUT,
                                toggled: true,
                            },
                            FullscreenSync {
                                toggle_window: true,
                                request_frame: true,
                            },
                        )
                    } else {
                        (Self::Off, idle)
                    }
                } else if !window_fullscreen {
                    (Self::Off, idle)
                } else {
                    (Self::Active, idle)
                }
            }
            Self::Exiting { reply_by, toggled } => {
                if !toggled {
                    if window_fullscreen {
                        (
                            Self::Exiting {
                                reply_by: now + Self::REPLY_TIMEOUT,
                                toggled: true,
                            },
                            FullscreenSync {
                                toggle_window: true,
                                request_frame: true,
                            },
                        )
                    } else if now >= reply_by {
                        (Self::Off, idle)
                    } else {
                        (
                            self,
                            FullscreenSync {
                                toggle_window: false,
                                request_frame: true,
                            },
                        )
                    }
                } else if !window_fullscreen || now >= reply_by {
                    (Self::Off, idle)
                } else {
                    (
                        self,
                        FullscreenSync {
                            toggle_window: false,
                            request_frame: true,
                        },
                    )
                }
            }
        }
    }
}

impl Playback {
    pub(in crate::app) fn loading(paused: bool) -> Self {
        Self::Loading {
            paused,
            retried: false,
            full_lookup: false,
        }
    }

    pub(in crate::app) fn is_paused(self) -> bool {
        matches!(
            self,
            Self::Loaded { paused: true, .. } | Self::Loading { paused: true, .. }
        )
    }

    pub(in crate::app) fn with_pause(self, paused: bool) -> Self {
        match self {
            Self::Loading {
                retried,
                full_lookup,
                ..
            } => Self::Loading {
                paused,
                retried,
                full_lookup,
            },
            Self::Loaded { buffering, .. } => Self::Loaded { paused, buffering },
            Self::Stopped if paused => Self::Stopped,
            Self::Stopped => Self::Loaded {
                paused,
                buffering: false,
            },
        }
    }

    pub(in crate::app) fn with_buffering(self, buffering: bool) -> Self {
        match self {
            Self::Loaded { paused, .. } => Self::Loaded { paused, buffering },
            _ => self,
        }
    }

    pub(in crate::app) fn is_advancing(self) -> bool {
        matches!(
            self,
            Self::Loaded {
                paused: false,
                buffering: false
            }
        )
    }

    pub(in crate::app) fn toggled(self) -> Self {
        self.with_pause(self != Self::Stopped && !self.is_paused())
    }

    pub(in crate::app) fn retry(&mut self) -> bool {
        let Self::Loading {
            retried,
            full_lookup,
            ..
        } = self
        else {
            return false;
        };
        if *retried {
            return false;
        }
        *retried = true;
        *full_lookup = true;
        true
    }
}
pub(in crate::app) enum PlaybackIntent {
    Track(PlaybackResume),
    Advance(QueueAdvance),
    Queue {
        query: PlaybackQuery,
        paused: bool,
        advance: Option<QueueAdvance>,
    },
}
impl PlaybackIntent {
    pub(in crate::app) fn waiting_playback(&self) -> Playback {
        match self {
            Self::Advance(intent) => intent.waiting_playback(),
            Self::Track(PlaybackResume {
                paused, advance, ..
            })
            | Self::Queue {
                paused, advance, ..
            } => advance.map_or_else(
                || Playback::loading(*paused),
                QueueAdvance::waiting_playback,
            ),
        }
    }

    pub(in crate::app) fn set_paused(&mut self, paused: bool) {
        let advance = match self {
            Self::Advance(intent) => Some(intent),
            Self::Track(PlaybackResume {
                paused: start,
                advance,
                ..
            })
            | Self::Queue {
                paused: start,
                advance,
                ..
            } => {
                *start = paused;
                advance.as_mut()
            }
        };
        if let Some(intent) = advance {
            intent.playback = intent.playback.with_pause(paused);
        }
    }
}

pub(in crate::app) struct PlaybackResume {
    pub(in crate::app) video_id: String,
    pub(in crate::app) position: Option<f64>,
    pub(in crate::app) paused: bool,
    pub(in crate::app) mode: WatchMode,
    pub(in crate::app) watch: Option<Arc<WatchTarget>>,
    pub(in crate::app) record_history: bool,
    pub(in crate::app) advance: Option<QueueAdvance>,
}

impl Music {
    pub(in crate::app) fn player_command(
        &mut self,
        command: impl FnOnce(&Player) -> anyhow::Result<()>,
    ) {
        if let Some(player) = &self.player
            && let Err(error) = command(player)
        {
            self.error = Some(error.to_string());
        }
    }

    /// A moving pointer may be about to click. Idle connections close after about 30 seconds,
    /// so reopen them now rather than have the click wait for it.
    pub(in crate::app) fn reconnect(&mut self, cx: &App) {
        const KEPT_OPEN: Duration = Duration::from_secs(30);
        if !self.startup_settled || self.reconnected.is_some_and(|at| at.elapsed() < KEPT_OPEN) {
            return;
        }
        self.reconnected = Some(Instant::now());
        if let Some(player) = &self.player {
            player.warm_up();
        }
        cx.background_executor()
            .spawn(async { crate::catalog::warm_up() })
            .detach();
    }

    pub(in crate::app) fn press_song(&self, id: &str) {
        if let Some(player) = &self.player {
            // The click that follows reports what goes wrong.
            let _ = player.look_up(
                id,
                self.library.quality,
                self.library.video.then_some(self.library.video_quality),
            );
        }
    }

    pub(in crate::app) fn retire_stream(&mut self) {
        self.active_id = None;
        self.outage = None;
        self.seekable = false;
        self.pending_seek = None;
    }

    pub(in crate::app) fn stop_stream(&mut self) {
        self.player_command(Player::stop);
        self.retire_stream();
    }

    fn finish_deferred_playback_input(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.account_operation,
            Some(AccountOperation::RefreshFailed { .. })
        ) {
            self.next_session_refresh = None;
            self.refresh_session(false, cx);
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn playback_position(&self) -> f64 {
        self.pending_seek
            .filter(|seek| Some(seek.track_id) == self.active_id)
            .map_or(self.position, |seek| seek.seconds)
    }

    pub(in crate::app) fn plays_live(&self) -> bool {
        self.live_track.is_some() && self.live_track == self.active_id
    }

    pub(in crate::app) fn playing_episode(&self) -> bool {
        self.library
            .queue
            .current()
            .is_some_and(|track| track.details.episode.is_some())
    }

    /// A live stream can't be played faster than it is broadcast.
    pub(super) fn playback_speed(&self) -> PlaybackSpeed {
        if self.plays_live() {
            PlaybackSpeed::default()
        } else {
            self.library.speed_for(self.library.queue.current())
        }
    }

    fn sync_playback_speed(&mut self) {
        let speed = self.playback_speed();
        if self.applied_speed == speed {
            return;
        }
        if let Some(player) = &self.player {
            match player.set_speed(speed) {
                Ok(()) => self.applied_speed = speed,
                Err(error) => self.error = Some(error.to_string()),
            }
        } else {
            self.applied_speed = speed;
        }
    }

    pub(in crate::app) fn deferred_track(&mut self) -> Option<&mut PlaybackResume> {
        match self.account_operation.as_mut()?.pending_playback()? {
            Some(PlaybackIntent::Track(resume)) => Some(resume),
            _ => None,
        }
    }

    pub(in crate::app) fn seek_current(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if self.plays_live() {
            return;
        }
        self.report_listening(false);
        self.listening_discontinuity();
        if let Some(resume) = self.deferred_track() {
            let position = seconds.max(0.);
            resume.position = Some(position);
            if let Some(advance) = resume.advance.take() {
                resume.paused = advance.playback.is_paused();
            }
            self.position = position;
            self.notify_playback(cx);
            return;
        }
        let displayed = self.seek_position();
        let Some(track_id) = self.active_id else {
            if self.can_seek_restored() && self.seek_before_start(seconds) {
                self.notify_seek(displayed, cx);
            }
            return;
        };
        let loading = matches!(self.playback, Playback::Loading { .. });
        if loading && seconds == displayed {
            return;
        }
        if let Some(player) = &self.player {
            match player.seek(track_id, seconds) {
                Ok(revision) => {
                    if loading {
                        self.set_seek_position(track_id, seconds);
                        if !self.listening.is_active() {
                            self.seek_before_start(seconds);
                        }
                    }
                    self.pending_seek = Some(SeekIntent {
                        track_id,
                        revision,
                        seconds,
                    });
                    return self.notify_seek(displayed, cx);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        self.notify_playback(cx);
    }

    fn set_seek_position(&mut self, track_id: u64, seconds: f64) {
        if let Some((id, retry_start)) = &mut self.interruption_retry
            && *id == track_id
        {
            // A seek changes the position without playing that interval.
            *retry_start += seconds - self.position;
        }
        self.position = seconds;
    }

    pub(in crate::app) fn play_current(&mut self, cx: &mut Context<Self>) {
        self.play_current_resuming(false, WatchMode::Details, cx);
    }

    /// A missing start resumes the selected track under the account that plays it.
    pub(in crate::app) fn play_current_at(
        &mut self,
        start: Option<f64>,
        paused: bool,
        watch_mode: WatchMode,
        cx: &mut Context<Self>,
    ) {
        self.finish_listening(false);
        self.listening.restored = None;
        if start.is_none() {
            // A new row can have the same song ID as the one that just finished.
            self.library.last_position = None;
        }
        if let Some(resume) = self
            .account_operation
            .as_mut()
            .and_then(AccountOperation::pending_playback)
        {
            *resume = self.library.queue.current().map(|track| {
                PlaybackIntent::Track(PlaybackResume {
                    video_id: track.id.clone(),
                    position: start,
                    paused,
                    mode: watch_mode,
                    watch: track.details.watch.clone(),
                    record_history: true,
                    advance: None,
                })
            });
            self.position = start.unwrap_or(0.);
            self.playback = Playback::loading(paused);
            self.stop_stream();
            self.cancel_playback_lookup();
            self.finish_deferred_playback_input(cx);
            return;
        }
        self.pending_advance = None;
        let Some(track) = self.library.queue.current().cloned() else {
            return;
        };
        let start =
            start.unwrap_or_else(|| self.library.positions.get(&self.listening_scope(), &track));
        self.track_state.cancel();
        self.track_state_pending = None;
        if !self
            .media_pair
            .as_ref()
            .is_some_and(|pair| pair.target(&track.id, self.library.video).is_some())
        {
            self.media_pair = None;
        }
        if track.details.episode.is_some() {
            self.reset_radio();
        }
        self.notice = None;
        // The restored queue can already be fetching this recording. A second
        // request would wait behind the first and discard its response.
        let keep_details = self.account.is_none()
            && watch_mode == WatchMode::Details
            && matches!(
                self.watch_pending.as_ref().map(|pending| &pending.request),
                Some(PlaybackQuery::Watch { track: pending, mode: WatchMode::Details })
                    if pending.as_ref() == &track
            );
        if keep_details {
            self.drop_song_link();
        } else {
            self.cancel_playback_lookup();
        }
        // The queue may already name a different recording. Retire the old load
        // before enqueueing, including when the player has stopped accepting work.
        self.retire_stream();
        self.playback = Playback::Stopped;
        self.position = start;
        let Some(player) = &self.player else {
            self.error = Some(self.player_startup_error.clone().unwrap_or_else(|| {
                "The audio player is unavailable. Restart the app to try again.".into()
            }));
            self.notify_playback(cx);
            return;
        };
        match player.play(
            &track.id,
            &format!("{} - {}", track.artist, track.title),
            PlayOptions {
                quality: self.library.quality,
                video: self.library.video.then_some(self.library.video_quality),
                start,
                paused,
                ..Default::default()
            },
        ) {
            Ok(id) => {
                self.active_id = Some(id);
                self.playback = Playback::loading(paused);
                self.position = start;
                self.error = None;
                let same_song = watch_mode == WatchMode::Details && self.current_watch().is_some();
                if !same_song {
                    self.now_playing = None;
                    self.autoplay_seeded = false;
                    if matches!(self.overlay_kind(), Some(Overlay::SongText { .. })) {
                        self.song_text.cancel();
                        self.drop_overlay(cx);
                    }
                }
                // An account's rating and saved position can change between plays.
                if !keep_details && (!same_song || self.account.is_some()) {
                    self.playback_request(
                        PlaybackQuery::Watch {
                            track: Box::new(track),
                            mode: watch_mode,
                        },
                        cx,
                    );
                }
            }
            Err(error) => self.error = Some(error.to_string()),
        }
        self.extend_autoplay(cx);
        self.prefetch_queue(cx);
        // Selection and guest history settle together, even when each skip starts playing.
        if self.active_id.is_some() {
            self.save_after_input();
        } else {
            self.save();
        }
        self.notify_playback(cx);
    }

    /// Seek the playing track or start playback at the timestamp.
    /// Returns whether it started a load.
    pub(in crate::app) fn play_from_timestamp(
        &mut self,
        track: Option<Track>,
        seconds: f64,
        cx: &mut Context<Self>,
    ) -> bool {
        self.drop_overlay(cx);
        if let Some(track) = track.filter(|track| {
            self.library
                .queue
                .current()
                .is_none_or(|current| current.id != track.id)
        }) {
            self.cancel_queue_drag();
            self.queue_source.cancel();
            self.pending_advance = None;
            self.reset_radio();
            self.now_playing = None;
            self.library.queue.replace(vec![track], 0);
        } else if self.active_id.is_some() && self.playback != Playback::Stopped {
            self.seek_current(seconds, cx);
            return false;
        }
        self.play_current_at(Some(seconds), false, WatchMode::Details, cx);
        true
    }

    pub(in crate::app) fn notify_playback(&mut self, cx: &mut Context<Self>) {
        if matches!(self.video_error, Some(video::VideoError::Stream(id)) if Some(id) != self.active_id)
        {
            self.video_error = None;
        }
        if let Some(ToastAction::RetryCaptions { track_id }) =
            self.toast.as_ref().and_then(|toast| toast.action.as_ref())
            && !self.wants_captions(*track_id)
        {
            self.dismiss_toast(cx);
        }
        self.sync_playback(cx);
        cx.notify();
    }

    fn notify_seek(&mut self, displayed: f64, cx: &mut Context<Self>) {
        self.sync_playback(cx);
        if self.error.is_some() || (!self.player_bar_shown && !self.player_open) {
            cx.notify();
        } else if self.seek_position() != displayed {
            // The player can confirm a target we already drew, or correct it.
            self.redraw_position(true, cx);
        }
    }

    /// A seek moves the time and the progress bar immediately. Between whole seconds,
    /// only a change of the highlighted lyric needs a frame.
    pub(in crate::app) fn redraw_position(
        &mut self,
        progress_changed: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.window_visible {
            self.buffered_redraw = None;
            return;
        }
        if progress_changed {
            // This redraw shows the latest buffering too.
            self.buffered_redraw = None;
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
        if (progress_changed && self.mobile_page_shows_progress())
            || (self.player_open
                && self
                    .player_page
                    .lyric_range(self.current_watch())
                    .is_some_and(|range| !range.contains(&self.playback_position())))
        {
            self.content_view.update(cx, |_, cx| cx.notify());
        }
    }

    /// Keep player preparation and desktop controls current even when no frame is drawn.
    fn sync_playback(&mut self, cx: &mut Context<Self>) {
        if let Some(Overlay::Track {
            track,
            queue_entry: Some(entry),
            ..
        }) = self.overlay_kind()
            && !entry.is_current(self, track)
        {
            self.drop_overlay(cx);
        }
        self.prepare_upcoming();
        self.watch_for_stall(cx);
        self.sync_lyric_range();
        self.publish_desktop();
        self.update_background_lifetime(cx);
    }

    pub(in crate::app) fn visible_lyric_range(&self) -> Option<std::ops::Range<f64>> {
        if !self.window_visible
            || !self.player_open
            || self.active_id.is_none()
            || self.playback == Playback::Stopped
        {
            return None;
        }
        self.player_page.lyric_range(self.current_watch())
    }

    pub(in crate::app) fn sync_lyric_range(&mut self) {
        let range = self.visible_lyric_range();
        background_player_command(self.player.as_ref(), &mut self.error, |player| {
            player.follow_cue(range)
        });
    }

    /// The song that plays when the current one ends.
    pub(in crate::app) fn next_track(&self) -> Option<&Track> {
        upcoming_preparation(
            &self.library,
            PreparationState::Playing,
            &self.autoplay_tracks,
            &self.ratings,
            &self.listening,
            &self.listening_scope(),
        )
        .map(|(track, _)| track)
    }

    /// Lists the next track as the song or video that will play, before its stream is found.
    fn switch_next_version(&mut self) {
        let video = self.library.video;
        let Some(next) = self
            .next_track()
            .filter(|next| next.version(video).id != next.id)
        else {
            return;
        };
        let id = next.id.clone();
        let queue = &mut self.library.queue;
        let index = queue.next_index(self.library.repeat, true, |track| {
            is_disliked(&self.ratings, track)
        });
        match index {
            Some(index) if Some(index) != queue.index => {
                queue.switch_version(index, video);
            }
            Some(_) => {}
            None => {
                if let Some(track) = self.autoplay_tracks.iter_mut().find(|track| track.id == id) {
                    track.switch_version(video);
                }
            }
        }
    }

    pub(super) fn prepare_upcoming(&mut self) {
        if self.player.is_none() {
            return;
        }
        self.switch_next_version();
        let scope = self.listening_scope();
        let state = if self.active_id.is_some() && self.playback != Playback::Stopped {
            PreparationState::Playing
        } else if self.playback == Playback::Stopped && self.startup_settled {
            PreparationState::StoppedReady
        } else {
            PreparationState::Idle
        };
        let prepared = upcoming_preparation(
            &self.library,
            state,
            &self.autoplay_tracks,
            &self.ratings,
            &self.listening,
            &scope,
        )
        .filter(|_| {
            state != PreparationState::Playing
                || self.sleep_choice() != sleep::SleepChoice::EndOfTrack
        });
        background_player_command(self.player.as_ref(), &mut self.error, |player| {
            player.prepare_next(
                prepared.map(|(track, _)| track.id.as_str()),
                PlayOptions {
                    quality: self.library.quality,
                    video: self.library.video.then_some(self.library.video_quality),
                    start: prepared.map_or(0., |(_, start)| start),
                    ..Default::default()
                },
            )
        });
    }

    pub(in crate::app) fn set_audio_quality(
        &mut self,
        quality: AudioQuality,
        cx: &mut Context<Self>,
    ) {
        if self.library.quality == quality {
            return;
        }
        self.library.quality = quality;
        self.reload_after_stream_change();
        self.save_preferences();
        self.notify_playback(cx);
    }

    /// Off, all, one, as the repeat button cycles on the web.
    pub(in crate::app) fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.set_repeat(self.library.repeat.next(), cx);
    }

    fn set_repeat(&mut self, repeat: Repeat, cx: &mut Context<Self>) {
        if self.library.repeat == repeat {
            return;
        }
        // The folded bar hides Repeat but still shows Next. Repeat All can enable it at the end.
        let folded_next = (self.player_bar_shown && self.volume_bounds.get().is_empty())
            .then(|| self.transport().can_go_next);
        self.library.repeat = repeat;
        self.save_controls_after_input();
        self.sync_playback(cx);
        if self.error.is_some() {
            cx.notify();
            return;
        }
        if self.player_bar_shown
            && folded_next.is_none_or(|before| before != self.transport().can_go_next)
        {
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
        // The expanded player shows mobile controls or the queue, where
        // preparing a different next track can switch its song/video version.
        if self.player_open {
            self.content_view.update(cx, |_, cx| cx.notify());
        }
    }

    fn finish_speed_change(&mut self, cx: &mut Context<Self>) {
        self.sync_playback_speed();
        self.save_controls_after_input();
        self.publish_desktop();
        if self.player_bar_shown {
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
        if self.error.is_some()
            || matches!(
                self.overlay_kind(),
                Some(Overlay::Settings | Overlay::SettingChoices(..))
            )
        {
            cx.notify();
        }
    }

    pub(in crate::app) fn reset_playback_speed(&mut self, cx: &mut Context<Self>) {
        if self.plays_live() {
            return;
        }
        let normal = PlaybackSpeed::default();
        if self.playing_episode() {
            let next = (self.library.speed != normal).then_some(normal);
            self.set_podcast_speed(next, cx);
            self.show_toast("Podcast speed 1×", cx);
        } else {
            self.set_playback_speed(normal, cx);
            self.show_toast("Playback speed 1×", cx);
        }
    }

    pub(in crate::app) fn set_playback_speed(
        &mut self,
        speed: PlaybackSpeed,
        cx: &mut Context<Self>,
    ) {
        if self.library.speed == speed {
            return;
        }
        self.library.speed = speed;
        self.finish_speed_change(cx);
    }

    pub(in crate::app) fn set_podcast_speed(
        &mut self,
        speed: Option<PlaybackSpeed>,
        cx: &mut Context<Self>,
    ) {
        if self.library.podcast_speed == speed {
            return;
        }
        self.library.podcast_speed = speed;
        self.finish_speed_change(cx);
    }

    pub(in crate::app) fn step_playback_speed(&mut self, faster: bool, cx: &mut Context<Self>) {
        self.set_current_speed(self.playback_speed().step(faster), cx);
    }

    pub(in crate::app) fn set_current_speed(
        &mut self,
        next: PlaybackSpeed,
        cx: &mut Context<Self>,
    ) {
        if self.plays_live() {
            return;
        }
        if self.playing_episode() {
            self.set_podcast_speed(Some(next), cx);
            self.show_toast(format!("Podcast speed {}×", f64::from(next)), cx);
        } else {
            self.set_playback_speed(next, cx);
            self.show_toast(format!("Playback speed {}×", f64::from(next)), cx);
        }
    }

    pub(in crate::app) fn set_audio_device(
        &mut self,
        device: Option<AudioDevice>,
        cx: &mut Context<Self>,
    ) {
        if self.library.audio_device == device {
            return;
        }
        self.library.audio_device = device;
        self.sync_audio_device();
        self.save_preferences();
        cx.notify();
    }

    pub(in crate::app) fn set_equalizer(&mut self, equalizer: Equalizer, cx: &mut Context<Self>) {
        if self.library.equalizer == equalizer {
            return;
        }
        self.library.equalizer = equalizer;
        self.player_command(|player| player.set_equalizer(equalizer));
        self.save_preferences();
        cx.notify();
    }

    pub(in crate::app) fn audio_device_connected(&self, device: &AudioDevice) -> bool {
        self.audio_devices
            .iter()
            .any(|found| found.name == device.name)
    }

    /// Follow the chosen output, falling back to the default while it is disconnected:
    /// mpv would play nothing to an output that is gone.
    fn sync_audio_device(&mut self) {
        let wanted = self
            .library
            .audio_device
            .as_ref()
            .filter(|device| self.audio_device_connected(device))
            .map(|device| device.name.clone());
        if wanted != self.active_audio_device {
            let keep_position = self.seekable
                && self.pending_seek.is_none()
                && matches!(
                    self.playback,
                    Playback::Loaded {
                        buffering: false,
                        ..
                    }
                );
            self.player_command(|player| player.set_audio_device(wanted.as_deref(), keep_position));
            self.active_audio_device = wanted;
        }
    }

    pub(in crate::app) fn set_video_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.apply_video_mode(enabled, enabled, cx);
    }

    pub(in crate::app) fn set_video_preference(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.apply_video_mode(enabled, false, cx);
    }

    fn switch_current_media_alternative(&mut self) -> Option<f64> {
        let position = self.transport_position();
        let position = switch_media_alternative(
            &mut self.library.queue,
            self.media_pair.as_deref(),
            self.library.video,
            position,
        )?;
        // Finish the old recording first. Until the new stream starts, its
        // queue entry and resume point must already refer to the same track.
        self.finish_listening(false);
        self.sync_stopped_position(position);
        self.reset_radio();
        self.now_playing = None;
        Some(position)
    }

    fn apply_video_mode(&mut self, enabled: bool, open_player: bool, cx: &mut Context<Self>) {
        if self.library.queue.current().is_some() {
            self.player_open |= open_player;
        }
        self.video_error = None;
        let changed = self.library.video != enabled;
        let paused = self.playback.is_paused();
        self.library.video = enabled;
        let pending = self
            .account_operation
            .as_mut()
            .and_then(AccountOperation::pending_playback)
            .and_then(|resume| resume.as_ref());
        let deferred_source = matches!(
            pending,
            Some(PlaybackIntent::Queue { .. } | PlaybackIntent::Advance(_))
                | Some(PlaybackIntent::Track(PlaybackResume {
                    mode: WatchMode::Issued,
                    ..
                }))
        );
        let pending_track = matches!(pending, Some(PlaybackIntent::Track(_)));
        if deferred_source {
            self.save();
            self.notify_playback(cx);
            return;
        }
        // Swapping now would cancel the lookup for the song's own playlist. Its reply
        // switches to the counterpart once the playlist is adopted.
        let loading_issued = matches!(
            self.watch_pending.as_ref().map(|pending| &pending.request),
            Some(PlaybackQuery::Watch {
                mode: WatchMode::Issued,
                ..
            })
        );
        let waiting = self.pending_advance;
        if !loading_issued && let Some(position) = self.switch_current_media_alternative() {
            if self.active_id.is_some() || pending_track {
                self.play_current_at(Some(position), paused, WatchMode::Details, cx);
            } else {
                // A finished song still waits for autoplay's next one, which now comes with
                // the other version's details.
                self.pending_advance = waiting;
                self.load_current_details(cx);
            }
        } else if changed {
            self.reload_after_stream_change();
        }
        self.save();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn set_video_quality(
        &mut self,
        quality: VideoQuality,
        cx: &mut Context<Self>,
    ) {
        if self.library.video_quality == quality {
            return;
        }
        self.library.video_quality = quality;
        if self.library.video {
            self.reload_after_stream_change();
        }
        self.save_preferences();
        self.notify_playback(cx);
    }

    pub(in crate::app) fn toggle_video_fullscreen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let allowed = self.player_open && self.library.queue.current().is_some();
        let (next, toggle) =
            self.video_fullscreen
                .toggle(allowed, window.is_fullscreen(), Instant::now());
        if next == self.video_fullscreen && !toggle {
            return;
        }
        // Mouse-up can arrive before the window manager answers.
        self.cancel_queue_drag();
        self.video_fullscreen = next;
        if toggle {
            window.toggle_fullscreen();
        }
        self.notify_playback(cx);
    }

    fn reload_after_stream_change(&mut self) {
        if self.active_id.is_none() || self.playback == Playback::Stopped {
            return;
        }
        if let Playback::Loading { retried, .. } = &mut self.playback {
            *retried = false;
        }
        self.error = self
            .reload_stream_at(self.transport_position())
            .err()
            .map(|error| error.to_string());
    }

    pub(in crate::app) fn reload_stream(&mut self) -> anyhow::Result<()> {
        // After a stream failure only the last confirmed position is reliable.
        self.reload_stream_at(self.playback_position())
    }

    fn reload_stream_at(&mut self, start: f64) -> anyhow::Result<()> {
        let track = self
            .library
            .queue
            .current()
            .ok_or_else(|| anyhow::anyhow!("There is no current song to reload."))?;
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("The audio player is unavailable. Restart the app."))?;
        let paused = self.playback.is_paused();
        let (retried, full_lookup) = match self.playback {
            Playback::Loading {
                retried,
                full_lookup,
                ..
            } => (retried, full_lookup),
            _ => (false, false),
        };
        let id = player.play(
            &track.id,
            &format!("{} - {}", track.artist, track.title),
            PlayOptions {
                quality: self.library.quality,
                video: self.library.video.then_some(self.library.video_quality),
                start,
                paused,
                full_lookup,
            },
        )?;
        if self.active_id.is_some() && self.history_track == self.active_id {
            self.history_track = Some(id);
        }
        // A reload continues the same song, so it keeps the interruption checkpoint.
        if let Some((retry_id, _)) = &mut self.interruption_retry
            && Some(*retry_id) == self.active_id
        {
            *retry_id = id;
        }
        self.outage = match self.outage {
            Some(Outage::Resumed(resumed)) if Some(resumed) == self.active_id => {
                Some(Outage::Resumed(id))
            }
            _ => None,
        };
        if self.plays_live() {
            self.live_track = Some(id);
        }
        self.active_id = Some(id);
        self.seekable = false;
        // Reopening at a pending target replaces the old stream's seek reply.
        if self.pending_seek.take().is_some() {
            self.set_seek_position(id, start);
        } else {
            self.position = start;
        }
        self.captions_track = None;
        self.caption_tracks.clear();
        self.active_caption = None;
        self.buffered = None;
        self.buffered_redraw = None;
        self.audio_output_reopen = None;
        self.playback = Playback::Loading {
            paused,
            retried,
            full_lookup,
        };
        self.error = None;
        Ok(())
    }

    pub(in crate::app) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        let pending = match &self.account_operation {
            Some(AccountOperation::Activating { .. }) => true,
            Some(AccountOperation::RefreshFailed { resume }) => {
                resume.is_some() || self.active_id.is_none()
            }
            Some(AccountOperation::Refreshing { resume, .. }) => resume.is_some(),
            _ => false,
        };
        if pending
            && let Some(resume) = self
                .account_operation
                .as_mut()
                .and_then(AccountOperation::pending_playback)
        {
            if let Some(intent) = resume {
                // Reconnecting failed, so the player shows Play.
                intent.set_paused(self.playback.toggled().is_paused());
            } else if self.library.queue.current().is_some() {
                self.play_current(cx);
                return;
            }
            self.playback = resume
                .as_ref()
                .map_or(Playback::Stopped, PlaybackIntent::waiting_playback);
            self.finish_deferred_playback_input(cx);
            return;
        }

        if let Some(PendingAdvance::Queue {
            intent,
            failed_at: Some(_),
        }) = &mut self.pending_advance
        {
            intent.playback = intent.playback.with_pause(false);
            self.retry_queue(cx);
            return;
        }
        if let Some(pending) = &mut self.pending_advance {
            let intent = pending.intent_mut();
            intent.playback = intent.playback.toggled();
            self.playback = intent.waiting_playback();
            self.notify_playback(cx);
            return;
        }
        if self.waiting_for_watch() {
            self.playback = self.playback.toggled();
            self.notify_playback(cx);
            return;
        }
        if let Some(id) = self.active_id
            && self.playback != Playback::Stopped
        {
            let playback = self.playback.toggled();
            if let Some(player) = &self.player {
                match player.pause(playback.is_paused()) {
                    Ok(()) => {
                        self.playback = playback;
                        // Play while still offline starts a new wait, even if the
                        // previous one already timed out and paused the stream.
                        if !playback.is_paused() && self.waiting_since(id).is_some() {
                            return self.wait_for_connection(id, SystemTime::now(), cx);
                        }
                    }
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            self.notify_playback(cx);
        } else {
            if self.library.queue.index.is_none() {
                self.library.queue.select(0);
            }
            if self.library.queue.current().is_some() {
                self.player_open |= self.library.video;
            }
            self.play_current(cx);
        }
    }

    pub(in crate::app) fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.finish_listening(false);
        self.forget_last_position();
        if let Some(resume) = self
            .account_operation
            .as_mut()
            .and_then(AccountOperation::pending_playback)
        {
            *resume = None;
        }

        self.stop_stream();
        self.playback = Playback::Stopped;
        self.position = 0.;
        self.notice = None;
        self.pending_advance = None;
        self.open_player_on_queue = false;
        if self.library.queue.current().is_none() {
            self.close_player_page();
        }
        self.reset_radio();
        self.cancel_playback_lookup();
        self.now_playing = None;
        self.notify_playback(cx);
    }

    fn playback_failed(&mut self, message: Option<String>) {
        let live = self.plays_live();
        self.pending_seek = None;
        self.finish_listening(false);
        // mpv may already have started the appended entry.
        self.stop_stream();
        self.error = message;
        self.pending_advance = None;
        self.playback = Playback::Stopped;
        if live {
            self.listening.restored = None;
            self.position = 0.;
        } else {
            self.keep_stopped_position();
        }
    }

    /// Play and the seek bar pick up where the stream stopped, as after a restart.
    pub(in crate::app) fn keep_stopped_position(&mut self) {
        self.listening.restored = self.library.queue.current().and_then(|track| {
            listening::ListeningState::last_position_for(
                track,
                self.position,
                self.measured_duration.as_ref(),
            )
        });
    }

    pub(in crate::app) fn player_event(&mut self, event: PlayerEvent, cx: &mut Context<Self>) {
        let mut changed = true;
        match event {
            PlayerEvent::Stopped { track_id } if Some(track_id) == self.active_id => {
                self.stop_playback(cx);
            }
            PlayerEvent::Seekable { track_id, seekable } if Some(track_id) == self.active_id => {
                if self.seekable != seekable {
                    self.seekable = seekable;
                    self.sync_playback(cx);
                }
                return;
            }
            PlayerEvent::CaptionTracks {
                track_id,
                tracks,
                active,
            } if Some(track_id) == self.active_id => {
                self.caption_tracks = tracks;
                self.active_caption = active;
                if matches!(self.overlay_kind(), Some(Overlay::CaptionTracks)) {
                    cx.notify();
                }
                return;
            }
            PlayerEvent::CaptionsFailed { track_id }
                if self.wants_captions(track_id)
                    && self
                        .toast
                        .as_ref()
                        .is_none_or(|toast| toast.action.is_none()) =>
            {
                self.show_action_toast(
                    "Couldn't load captions",
                    ToastAction::RetryCaptions { track_id },
                    cx,
                );
                return;
            }
            PlayerEvent::Notice(message) => self.notice = Some(message),
            PlayerEvent::VideoChanged => {}
            PlayerEvent::VideoStreamInterrupted { track_id }
                if Some(track_id) == self.active_id =>
            {
                self.video_error = Some(video::VideoError::Stream(track_id));
            }
            PlayerEvent::VideoError { message } => {
                if self
                    .video
                    .as_ref()
                    .is_some_and(|video| video.status() == VideoStatus::Failed)
                {
                    self.video_error = Some(video::VideoError::Surface(message));
                } else {
                    changed = false;
                }
            }
            PlayerEvent::AudioDevices(devices) => {
                self.audio_devices = devices;
                // The system can rename an output, so the saved choice takes its new label.
                if let Some(chosen) = &mut self.library.audio_device
                    && let Some(listed) = self
                        .audio_devices
                        .iter()
                        .find(|device| device.name == chosen.name && *device != chosen)
                {
                    *chosen = listed.clone();
                    self.save_preferences();
                }
                let had_error = self.error.clone();
                self.sync_audio_device();
                if self.error == had_error
                    && !matches!(
                        self.overlay_kind(),
                        Some(
                            Overlay::Settings
                                | Overlay::SettingChoices(SettingMenu::AudioDevice, ..)
                        )
                    )
                {
                    return;
                }
            }
            PlayerEvent::Stats(stats) => {
                self.show_stats(stats, cx);
                return;
            }
            PlayerEvent::Error {
                track_id,
                mut message,
                lookup_failed,
            } if track_id.is_none() || track_id == self.active_id => {
                if track_id.is_some() && self.playback.retry() {
                    match self.reload_stream() {
                        Ok(()) => {
                            self.notify_playback(cx);
                            return;
                        }
                        Err(error) => message = format!("{message} Retry failed: {error}"),
                    }
                }
                if let Some(id) = track_id
                    && message == crate::player::CONNECTION_FAILED
                    && !matches!(self.outage, Some(Outage::Resumed(resumed)) if resumed == id)
                {
                    let since = self.waiting_since(id).unwrap_or_else(SystemTime::now);
                    self.wait_for_connection(id, since, cx);
                    return;
                }
                // A failed lookup for that reopen says nothing about the output, which
                // still has to come back before anything plays.
                if lookup_failed && track_id.is_some() && track_id == self.audio_output_reopen {
                    message = crate::player::NO_AUDIO_OUTPUT.into();
                }
                self.playback_failed(Some(message));
            }
            // Like the web player, stay on the song and ask the guest to sign in. A retry
            // gets the same answer.
            PlayerEvent::AgeRestricted { track_id } if Some(track_id) == self.active_id => {
                self.age_restricted = self.library.queue.current().map(|track| track.id.clone());
                self.playback_failed(None);
            }
            PlayerEvent::Started {
                track_id,
                paused,
                captions,
                live,
            } if Some(track_id) == self.active_id => {
                if self.plays_live() && !live {
                    // The broadcast ended, and YouTube already serves its recording.
                    self.player_event(PlayerEvent::Ended { track_id }, cx);
                    return;
                }
                self.captions_track = captions.then_some(track_id);
                self.caption_tracks.clear();
                self.active_caption = None;
                self.live_track = live.then_some(track_id);
                self.sync_playback_speed();
                self.age_restricted = None;
                let buffering = match self.playback {
                    Playback::Loaded { buffering, .. } => buffering,
                    _ => false,
                };
                if !buffering {
                    self.outage = None;
                }
                self.playback = Playback::Loaded { paused, buffering };
                // A reload or a renewed session continues a play already in history. Keep
                // tracking it without a second history entry.
                let current = self.library.queue.current().cloned();
                if self.history_track == Some(track_id) {
                    if let Some(track) = current
                        && !self.listening.is_active()
                    {
                        self.begin_listening(&track, track_id, None);
                    }
                } else if let Some(track) = current {
                    self.history_track = Some(track_id);
                    let history = if self.library.pause_history {
                        None
                    } else if let Some(connection) = &self.account {
                        let session = connection.session.clone();
                        if self
                            .account_commands
                            .try_send(account::Command::ReportPlayback {
                                session: session.clone(),
                                video_id: track.id.clone(),
                                playback_id: track_id,
                            })
                            .is_ok()
                        {
                            Some(session)
                        } else {
                            self.error = Some(
                                "Could not queue playback history. Restart the app to reconnect."
                                    .into(),
                            );
                            None
                        }
                    } else {
                        if self.library.record_play(&track) {
                            self.save_after_input();
                            if self.route == Route::Recent {
                                self.reload_current_page(cx);
                            }
                        }
                        None
                    };
                    self.begin_listening(&track, track_id, history);
                }
            }
            PlayerEvent::Position { track_id, seconds }
                if Some(track_id) == self.active_id
                    && !self
                        .pending_seek
                        .is_some_and(|seek| seek.track_id == track_id) =>
            {
                let previous_changed = self.player.is_some()
                    && self.library.queue.index.is_none_or(|index| index == 0)
                    && (self.position > transport::PREVIOUS_RESTART_SECONDS)
                        != (seconds > transport::PREVIOUS_RESTART_SECONDS);
                changed = elapsed_seconds(self.position) != elapsed_seconds(seconds);
                self.position = seconds;
                if self.playback.is_advancing() {
                    self.outage = None;
                }
                self.sample_listening(Checkpoint::Periodic);
                if let Some(service) = &self.media_controls {
                    service.position_sample(track_id, seconds);
                }
                if previous_changed {
                    self.publish_desktop();
                } else if changed && self.library.discord_presence {
                    self.publish_discord();
                }
                self.redraw_position(changed || previous_changed, cx);
                self.sync_lyric_range();
                return;
            }
            PlayerEvent::SeekFinished {
                track_id,
                revision,
                result,
            } if Some(track_id) == self.active_id => {
                let displayed = self.playback_position();
                let latest = self
                    .pending_seek
                    .is_some_and(|seek| seek.track_id == track_id && seek.revision == revision);
                if latest {
                    self.pending_seek = None;
                }
                match result {
                    Ok(seconds) => {
                        // mpv confirms the seek after playback restarts. A paused
                        // stream won't send a moving position to cancel the retry.
                        if latest
                            && matches!(
                                self.playback,
                                Playback::Loaded {
                                    buffering: false,
                                    ..
                                }
                            )
                        {
                            self.outage = None;
                        }
                        self.set_seek_position(track_id, seconds);
                        self.sample_listening(Checkpoint::Seek);
                        return self.notify_seek(displayed, cx);
                    }
                    Err(error) if latest => self.error = Some(error),
                    Err(_) => changed = false,
                }
            }
            PlayerEvent::Duration { track_id, seconds } if Some(track_id) == self.active_id => {
                self.measured_duration = self
                    .library
                    .queue
                    .current()
                    .map(|track| (track.id.clone(), seconds));
            }
            PlayerEvent::Paused { track_id, paused } if Some(track_id) == self.active_id => {
                self.playback = self.playback.with_pause(paused);
                self.sample_listening(Checkpoint::Pause);
                if paused {
                    self.report_listening(false);
                }
            }
            PlayerEvent::Buffering {
                track_id,
                buffering,
            } if Some(track_id) == self.active_id => {
                self.playback = self.playback.with_buffering(buffering);
                self.sample_listening(Checkpoint::Periodic);
                if !buffering && self.pending_seek.is_none() {
                    self.outage = None;
                }
            }
            PlayerEvent::Buffered { track_id, seconds } if Some(track_id) == self.active_id => {
                // mpv buffers about two seconds of audio a second, playing or paused, so
                // redraw for it at most once a second. While playing, the position's
                // redraw each second shows it first and cancels this one.
                if self.buffered == Some((track_id, seconds)) {
                    return;
                }
                self.buffered = Some((track_id, seconds));
                if self.window_visible && self.buffered_redraw.is_none() {
                    self.buffered_redraw = Some(cx.spawn(async move |view, cx| {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        let _ = view.update(cx, |view, cx| view.redraw_position(true, cx));
                    }));
                }
                return;
            }
            PlayerEvent::StreamExpiring { track_id }
                if Some(track_id) == self.active_id
                    && matches!(self.playback, Playback::Loaded { paused: true, .. }) =>
            {
                if let Err(error) = self.reload_stream() {
                    self.error = Some(error.to_string());
                }
            }
            PlayerEvent::StreamInterrupted {
                track_id,
                seconds,
                no_audio_output,
            } if Some(track_id) == self.active_id => {
                self.pending_seek = None;
                self.position = seconds;
                // Each retry needs real progress since the last one, so a stream that
                // keeps failing at the same spot stops instead of looping.
                if self.waiting_since(track_id).is_some() {
                    self.playback = Playback::loading(self.playback.is_paused());
                } else if !self.progressed_since_retry(seconds) {
                    self.playback_failed(Some(
                        if no_audio_output {
                            crate::player::NO_AUDIO_OUTPUT
                        } else {
                            "The stream stopped early. Press Play to try again."
                        }
                        .into(),
                    ));
                } else {
                    self.playback = Playback::Loading {
                        paused: self.playback.is_paused(),
                        retried: true,
                        full_lookup: true,
                    };
                    match self.reload_stream() {
                        Ok(()) => {
                            self.interruption_retry = self.active_id.map(|id| (id, seconds));
                            self.audio_output_reopen = self.active_id.filter(|_| no_audio_output);
                        }
                        Err(error) => self.playback_failed(Some(error.to_string())),
                    }
                }
            }
            PlayerEvent::Ended { track_id } if Some(track_id) == self.active_id => {
                if !self.sleep_at_track_end(cx) {
                    self.next(true, cx);
                }
                return;
            }
            _ => changed = false,
        }
        if changed {
            self.notify_playback(cx);
        }
    }

    pub(in crate::app) fn apply_volume_change(&mut self, previous: f64, cx: &mut Context<Self>) {
        let volume = self.library.effective_volume();
        let failed = if let Some(player) = &self.player
            && let Err(error) = player.set_volume(volume)
        {
            self.error = Some(error.to_string());
            true
        } else {
            false
        };
        if let Some(service) = &self.media_controls {
            service.set_volume(volume);
        }
        let needs_bar =
            !self.player_open && !self.player_bar_shown && self.library.queue.current().is_some();
        if failed || needs_bar {
            cx.notify();
        } else if self.player_bar_shown
            && !self.volume_bounds.get().is_empty()
            && ((previous == 0.) != (volume == 0.)
                || self.drag == Some(Drag::Volume)
                || self.player_bar.read(cx).volume_level_visible)
        {
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
    }

    pub(in crate::app) fn set_volume(&mut self, volume: f64, cx: &mut Context<Self>) {
        let volume = volume.clamp(0., 100.).round();
        if self.library.volume == volume && !self.library.muted {
            return;
        }
        let previous = self.library.effective_volume();
        self.library.volume = volume;
        self.library.muted = false;
        self.apply_volume_change(previous, cx);
        self.save_controls_after_input();
    }

    pub(in crate::app) fn step_volume(&mut self, step: f64, cx: &mut Context<Self>) {
        self.set_volume(self.library.volume + step, cx);
    }
}

fn background_player_command(
    player: Option<&Player>,
    error: &mut Option<String>,
    command: impl FnOnce(&Player) -> anyhow::Result<()>,
) {
    if let Some(player) = player
        && let Err(failure) = command(player)
    {
        error.get_or_insert_with(|| failure.to_string());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparationState {
    Playing,
    StoppedReady,
    Idle,
}

fn upcoming_preparation<'a>(
    library: &'a Library,
    state: PreparationState,
    autoplay_tracks: &'a VecDeque<Track>,
    ratings: &HashMap<String, Rating>,
    listening: &listening::ListeningState,
    scope: &str,
) -> Option<(&'a Track, f64)> {
    let queue = &library.queue;
    let skip = |track: &Track| is_disliked(ratings, track);
    match state {
        PreparationState::Playing => {
            let next =
                queue
                    .index
                    .and_then(|_| match queue.next_index(library.repeat, true, skip) {
                        Some(index) => queue.track(index),
                        None => library
                            .music_autoplay()
                            .then(|| autoplay_tracks.iter().find(|track| !skip(track)))
                            .flatten(),
                    })?;
            // A natural replay of the current track completes it first, resetting its resume point.
            let replaying_current = queue.current().is_some_and(|current| current.id == next.id);
            let start = if replaying_current {
                0.
            } else {
                library.positions.get(scope, next)
            };
            Some((next, start))
        }
        PreparationState::StoppedReady => {
            // Play starts the current song, such as the one restored at launch.
            let current = queue.current()?;
            let start = listening
                .restored_position(Some(current))
                .unwrap_or_else(|| library.positions.get(scope, current));
            Some((current, start))
        }
        PreparationState::Idle => None,
    }
}

fn switch_media_alternative(
    queue: &mut Queue,
    media_pair: Option<&crate::watch::MediaPair>,
    enabled: bool,
    position: f64,
) -> Option<f64> {
    let mut alternative = media_pair
        .and_then(|pair| {
            let current = queue.current()?;
            pair.target(&current.id, enabled)
                .filter(|target| target.id != current.id)
        })
        .cloned()?;
    let clamped = clamped_switch_position(position, alternative.duration);
    let current = queue
        .index
        .and_then(|index| queue.tracks_mut().get_mut(index))?;
    alternative.details.playlist_row = current.details.playlist_row.clone();
    alternative.details.set_video_id = current.details.set_video_id.clone();
    alternative.details.pair = current
        .details
        .pair
        .clone()
        .or_else(|| media_pair.map(|pair| Arc::new(pair.clone())));
    *current = Arc::new(alternative);
    Some(clamped)
}

/// Keep a carried-over Song/Video position inside the target's length so switching from a
/// longer music video to a shorter song does not immediately hit EOF and skip ahead.
fn clamped_switch_position(position: f64, duration: Option<u64>) -> f64 {
    let position = position.max(0.);
    match duration.filter(|&seconds| seconds > 0) {
        Some(seconds) => position.min((seconds as f64 - 1.).max(0.)),
        None => position,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FullscreenSync, PreparationState, VideoFullscreen, clamped_switch_position,
        listening::ListeningState, switch_media_alternative, upcoming_preparation,
    };
    use crate::{
        catalog::{EpisodeContext, Rating, Track},
        library::{LastPosition, Library, Repeat},
        watch::MediaPair,
    };
    use std::{
        collections::{HashMap, VecDeque},
        time::{Duration, Instant},
    };

    fn track(id: &str, duration: Option<u64>, episode: bool) -> Track {
        let mut track = Track {
            id: id.into(),
            title: id.into(),
            artist: "Artist".into(),
            album: None,
            duration,
            thumbnail: None,
            details: Default::default(),
        };
        if episode {
            track.details.episode = Some(Box::new(EpisodeContext::default()));
        }
        track
    }

    #[test]
    fn prepare_upcoming_resolves_restored_and_saved_resume_positions() {
        let song = track("song0000001", Some(200), false);
        let episode = track("episode0001", Some(1800), true);
        let autoplay = track("autoplay001", Some(1800), true);
        let mut library = Library::default();
        library.positions.set("guest", &episode, 420., 1800., false);
        library
            .positions
            .set("guest", &autoplay, 150., 1800., false);
        let ratings: HashMap<String, Rating> = HashMap::new();
        let autoplay_tracks = VecDeque::from([autoplay.clone()]);

        // Stopped before startup settles prepares nothing.
        library
            .queue
            .replace(vec![song.clone(), episode.clone()], 0);
        let mut listening = ListeningState::default();
        listening.restored = Some(LastPosition {
            track_id: song.id.clone(),
            seconds: 75.,
            duration: Some(200.),
        });
        assert!(
            upcoming_preparation(
                &library,
                PreparationState::Idle,
                &autoplay_tracks,
                &ratings,
                &listening,
                "guest",
            )
            .is_none()
        );

        // Stopped at a restored song prepares the current song at its restored position.
        let prepared = upcoming_preparation(
            &library,
            PreparationState::StoppedReady,
            &autoplay_tracks,
            &ratings,
            &listening,
            "guest",
        )
        .unwrap();
        assert_eq!(prepared.0.id, song.id);
        assert_eq!(prepared.1, 75.);

        // Stopped on an episode with a stale restored ID falls back to saved resume positions.
        library.queue.select(1);
        let prepared = upcoming_preparation(
            &library,
            PreparationState::StoppedReady,
            &autoplay_tracks,
            &ratings,
            &listening,
            "guest",
        )
        .unwrap();
        assert_eq!(prepared.0.id, episode.id);
        assert_eq!(prepared.1, 420.);

        // Playing song 0 prepares the upcoming episode with its saved resume position.
        library.queue.select(0);
        listening.restored = None;
        let prepared = upcoming_preparation(
            &library,
            PreparationState::Playing,
            &autoplay_tracks,
            &ratings,
            &listening,
            "guest",
        )
        .unwrap();
        assert_eq!(prepared.0.id, episode.id);
        assert_eq!(prepared.1, 420.);

        // Repeat One replays the current episode from 0 because natural end completes it first.
        library.queue.select(1);
        library.repeat = Repeat::One;
        let prepared = upcoming_preparation(
            &library,
            PreparationState::Playing,
            &autoplay_tracks,
            &ratings,
            &listening,
            "guest",
        )
        .unwrap();
        assert_eq!(prepared.0.id, episode.id);
        assert_eq!(prepared.1, 0.);

        // Playing the last song with Autoplay prepares the next recommendation's saved position.
        library.repeat = Repeat::Off;
        library.autoplay = true;
        library.queue.replace(vec![song.clone()], 0);
        let prepared = upcoming_preparation(
            &library,
            PreparationState::Playing,
            &autoplay_tracks,
            &ratings,
            &listening,
            "guest",
        )
        .unwrap();
        assert_eq!(prepared.0.id, autoplay.id);
        assert_eq!(prepared.1, 150.);
    }

    #[test]
    fn switching_media_alternative_replaces_current_and_clamps_position() {
        let song = track("song0000001", Some(180), false);
        let mut video = track("video000001", Some(240), false);
        let pair = MediaPair {
            song: song.clone(),
            video: video.clone(),
        };
        video.details.playlist_row = Some(("VLPLtest".into(), 2));
        video.details.set_video_id = Some("set-id-1".into());
        let mut library = Library::default();
        library.queue.replace(vec![video], 0);
        assert_eq!(
            switch_media_alternative(&mut library.queue, Some(&pair), false, 210.),
            Some(179.)
        );
        let current = library.queue.current().unwrap();
        assert_eq!(current.id, song.id);
        assert_eq!(current.details.playlist_row, Some(("VLPLtest".into(), 2)));
        assert_eq!(current.details.set_video_id.as_deref(), Some("set-id-1"));
        assert_eq!(current.details.pair.as_deref(), Some(&pair));
        // Switching via Track::switch_version later still works and keeps playlist identity.
        library.queue.switch_version(0, true);
        let switched_back = library.queue.current().unwrap();
        assert_eq!(switched_back.id, "video000001");
        assert_eq!(
            switched_back.details.playlist_row,
            Some(("VLPLtest".into(), 2))
        );
        assert_eq!(
            switched_back.details.set_video_id.as_deref(),
            Some("set-id-1")
        );
        assert_eq!(switched_back.details.pair.as_deref(), Some(&pair));
        // Switching back to Song, then repeating Song returns None without changing the queue.
        assert_eq!(
            switch_media_alternative(&mut library.queue, Some(&pair), false, 90.),
            Some(90.)
        );
        assert_eq!(
            switch_media_alternative(&mut library.queue, Some(&pair), false, 90.),
            None
        );
    }

    #[test]
    fn switching_to_a_shorter_media_clamps_the_carried_position() {
        assert_eq!(clamped_switch_position(245., Some(180)), 179.);
        assert_eq!(clamped_switch_position(180., Some(180)), 179.);
        assert_eq!(clamped_switch_position(90., Some(180)), 90.);
        assert_eq!(clamped_switch_position(5., Some(1)), 0.);
        assert_eq!(clamped_switch_position(245., None), 245.);
        assert_eq!(clamped_switch_position(245., Some(0)), 245.);
        assert_eq!(clamped_switch_position(-3., Some(180)), 0.);
    }

    #[test]
    fn closing_player_while_entering_fullscreen_exits_once_wm_replies() {
        let t0 = Instant::now();
        let (state, toggle) = VideoFullscreen::Off.toggle(true, false, t0);
        assert!(toggle);
        assert!(matches!(state, VideoFullscreen::Entering { .. }));
        assert!(state.is_active());

        // Player page closes before the window manager applies fullscreen.
        let (state, sync) = state.sync(false, false, t0 + Duration::from_millis(100));
        assert!(matches!(
            state,
            VideoFullscreen::Exiting { toggled: false, .. }
        ));
        assert!(!state.is_active());
        assert_eq!(
            sync,
            FullscreenSync {
                toggle_window: false,
                request_frame: true,
            }
        );

        // Window manager responds by entering fullscreen; state machine toggles back out once.
        let (state, sync) = state.sync(false, true, t0 + Duration::from_millis(200));
        assert!(matches!(
            state,
            VideoFullscreen::Exiting { toggled: true, .. }
        ));
        assert_eq!(
            sync,
            FullscreenSync {
                toggle_window: true,
                request_frame: true,
            }
        );

        // While waiting for the exit reply, do not send a second toggle.
        let (state, sync) = state.sync(false, true, t0 + Duration::from_millis(300));
        assert!(matches!(
            state,
            VideoFullscreen::Exiting { toggled: true, .. }
        ));
        assert_eq!(
            sync,
            FullscreenSync {
                toggle_window: false,
                request_frame: true,
            }
        );

        // Window manager exits fullscreen and the machine settles cleanly to Off.
        let (state, sync) = state.sync(false, false, t0 + Duration::from_millis(400));
        assert_eq!(state, VideoFullscreen::Off);
        assert_eq!(
            sync,
            FullscreenSync {
                toggle_window: false,
                request_frame: false,
            }
        );

        // Normal enter -> Active -> external WM exit -> Off.
        let (state, toggle) = VideoFullscreen::Off.toggle(true, false, t0);
        assert!(toggle);
        let (state, sync) = state.sync(true, true, t0 + Duration::from_millis(50));
        assert_eq!(state, VideoFullscreen::Active);
        assert!(!sync.toggle_window && !sync.request_frame);
        let (state, sync) = state.sync(true, false, t0 + Duration::from_millis(100));
        assert_eq!(state, VideoFullscreen::Off);
        assert!(!sync.toggle_window && !sync.request_frame);
    }

    #[cfg(unix)]
    #[test]
    fn sync_lyric_range_preserves_existing_error_when_player_stops() {
        use super::background_player_command;

        let (player, receiver) = crate::player::tests::record_stops();
        drop(receiver);

        let mut error = Some("Primary playback error".to_owned());
        background_player_command(Some(&player), &mut error, |player| {
            player.follow_cue(Some(1.0..5.0))
        });
        assert_eq!(error.as_deref(), Some("Primary playback error"));

        let mut empty = None;
        background_player_command(Some(&player), &mut empty, |player| {
            player.follow_cue(Some(1.0..5.0))
        });
        assert!(empty.is_some());
    }
}
