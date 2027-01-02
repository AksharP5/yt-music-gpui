use crate::auth::PlaybackCredentials;
use crate::os::Waker;
use crate::video::NativeVideo;
use anyhow::{Context, Result, bail, ensure};
use gpui::{AnyWindowHandle, App, BackgroundExecutor, Bounds, Pixels, Subscription, Window, px};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

mod actor;
mod equalizer;
mod mpv;
#[cfg(windows)]
pub(crate) use mpv::check_libmpv;
pub(crate) use mpv::release_freed_memory;
pub(crate) const NO_AUDIO_OUTPUT: &str =
    "No audio output is available. Check your sound settings, then press Play.";
mod native;
#[cfg(target_os = "linux")]
mod sound_server;
mod stats;
mod stream;
mod volume;
mod ytdlp;

use actor::run;
#[cfg(all(test, unix))]
pub(crate) use actor::tests::check_restored_video_seek;
pub use equalizer::Equalizer;
use mpv::SeekRequest;
pub use stats::PlaybackStats;
pub(crate) use stream::CONNECTION_FAILED;
use stream::{PreparedTarget, ResolverLane, StreamKey};
#[cfg(all(test, unix))]
pub(crate) use tests::{record_mpv_commands, record_play_requests, record_song_requests};
#[cfg(all(test, unix))]
pub(crate) use volume::mpv_volume;
#[cfg(all(test, unix))]
pub(crate) use ytdlp::TEST_YTDLP;
#[cfg(any(target_os = "macos", windows))]
pub(crate) use ytdlp::app_python;
pub(crate) use ytdlp::{find_deno, find_ytdlp};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct PlaybackSpeed(f64);

impl PlaybackSpeed {
    pub const ALL: [Self; 8] = [
        Self(0.25),
        Self(0.5),
        Self(0.75),
        Self(1.),
        Self(1.25),
        Self(1.5),
        Self(1.75),
        Self(2.),
    ];

    pub fn step(self, faster: bool) -> Self {
        if faster {
            Self::ALL
                .into_iter()
                .find(|speed| speed.0 > self.0 + 1e-6)
                .unwrap_or(Self::ALL[Self::ALL.len() - 1])
        } else {
            Self::ALL
                .into_iter()
                .rev()
                .find(|speed| speed.0 < self.0 - 1e-6)
                .unwrap_or(Self::ALL[0])
        }
    }
}

impl Default for PlaybackSpeed {
    fn default() -> Self {
        Self(1.)
    }
}

impl TryFrom<f64> for PlaybackSpeed {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if !value.is_finite() || !(0.25..=2.).contains(&value) {
            return Err("Playback speed must be between 0.25 and 2");
        }
        Ok(Self(value))
    }
}

impl From<PlaybackSpeed> for f64 {
    fn from(value: PlaybackSpeed) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioQuality {
    Low,
    #[default]
    Normal,
    High,
}

impl AudioQuality {
    pub const ALL: [Self; 3] = [Self::Low, Self::Normal, Self::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
        }
    }

    fn selector(self) -> &'static str {
        // yt-dlp exposes YouTube's audioQuality in format_note. Its VBR streams
        // can exceed the nominal bitrate, so prefer the service's quality class.
        match self {
            Self::Low => {
                "bestaudio[format_note~='(^|, )(ultralow|low)(,|$)']/bestaudio[abr<=64]/worstaudio/best"
            }
            Self::Normal => {
                "bestaudio[format_note~='(^|, )(ultralow|low|medium)(,|$)']/bestaudio[abr<=128]/bestaudio/best"
            }
            Self::High => "bestaudio/best",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoQuality {
    #[serde(rename = "144p")]
    P144,
    #[serde(rename = "240p")]
    P240,
    #[serde(rename = "360p")]
    P360,
    #[serde(rename = "480p")]
    P480,
    #[default]
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "2160p")]
    P2160,
}

impl VideoQuality {
    pub const ALL: [Self; 8] = [
        Self::P144,
        Self::P240,
        Self::P360,
        Self::P480,
        Self::P720,
        Self::P1080,
        Self::P1440,
        Self::P2160,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::P144 => "144p",
            Self::P240 => "240p",
            Self::P360 => "360p",
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::P2160 => "2160p",
        }
    }

    fn height(self) -> u16 {
        match self {
            Self::P144 => 144,
            Self::P240 => 240,
            Self::P360 => 360,
            Self::P480 => 480,
            Self::P720 => 720,
            Self::P1080 => 1080,
            Self::P1440 => 1440,
            Self::P2160 => 2160,
        }
    }

    fn selector(self, audio: AudioQuality) -> String {
        let height = self.height();
        let mut branches: Vec<_> = audio
            .selector()
            .split('/')
            // Progressive `best` belongs only in the bounded fallback below.
            .filter(|audio| *audio != "best")
            .map(|audio| format!("bestvideo[height<={height}]+{audio}"))
            .collect();
        branches.push(format!("best[height<={height}]"));
        branches.join("/")
    }

    fn uses_full_resolver(self) -> bool {
        self.height() > 1080
    }
}

fn normalize_start(start: f64) -> f64 {
    if start.is_finite() && start > 0. {
        start
    } else {
        0.
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlayOptions {
    pub quality: AudioQuality,
    pub video: Option<VideoQuality>,
    pub start: f64,
    pub paused: bool,
    /// Skip the fast lookup. The automatic reload after a stream fails to open
    /// sets this, in case YouTube rejected the fast lookup's stream.
    pub full_lookup: bool,
}

/// A caption language available for the playing video.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptionTrack {
    pub language: String,
    pub label: String,
    pub auto: bool,
}

/// Remembered caption choice, distinguishing manual and auto-generated tracks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionPreference {
    pub language: String,
    #[serde(default)]
    pub auto: bool,
}

/// A sound output mpv can play to. mpv finds it again by `name`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub name: String,
    pub description: String,
}

pub struct PlayerOptions {
    pub credentials: Option<PlaybackCredentials>,
    pub check_account_at_startup: bool,
    pub initial_quality: AudioQuality,
    pub initial_video: Option<VideoQuality>,
    pub volume: f64,
    pub speed: PlaybackSpeed,
    pub equalizer: Equalizer,
    pub audio_output: Option<String>,
    pub audio_device: Option<String>,
    pub captions: bool,
    pub caption_language: Option<CaptionPreference>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            credentials: None,
            check_account_at_startup: false,
            initial_quality: AudioQuality::default(),
            initial_video: None,
            volume: 60.,
            speed: PlaybackSpeed::default(),
            equalizer: Equalizer::default(),
            audio_output: None,
            audio_device: None,
            captions: false,
            caption_language: None,
        }
    }
}

#[derive(Debug)]
pub enum PlayerEvent {
    Started {
        track_id: u64,
        paused: bool,
        /// Whether the loaded video has captions to show.
        captions: bool,
        /// Whether it streams live, so it has no length and always plays from now.
        live: bool,
    },
    Position {
        track_id: u64,
        seconds: f64,
    },
    SeekFinished {
        track_id: u64,
        revision: u64,
        result: Result<f64, String>,
    },
    Duration {
        track_id: u64,
        seconds: f64,
    },
    Paused {
        track_id: u64,
        paused: bool,
    },
    Buffering {
        track_id: u64,
        buffering: bool,
    },
    /// How far into the song mpv has downloaded, for the seek bar's buffered range.
    Buffered {
        track_id: u64,
        seconds: f64,
    },
    Ended {
        track_id: u64,
    },
    StreamInterrupted {
        track_id: u64,
        seconds: f64,
        /// mpv lost the audio output rather than the stream.
        no_audio_output: bool,
    },
    /// The paused song's stream URL is about to expire before mpv buffered
    /// the rest of it. Reload it in place before playback resumes.
    StreamExpiring {
        track_id: u64,
    },
    Stopped {
        track_id: u64,
    },
    Seekable {
        track_id: u64,
        seekable: bool,
    },
    CaptionTracks {
        track_id: u64,
        tracks: Vec<CaptionTrack>,
        active: Option<usize>,
    },
    CaptionsFailed {
        track_id: u64,
    },
    Error {
        track_id: Option<u64>,
        message: String,
        /// The stream lookup returned nothing and named no cause, so mpv never got the song.
        lookup_failed: bool,
    },
    /// YouTube asks a guest to sign in to confirm their age.
    AgeRestricted {
        track_id: u64,
    },
    Notice(String),
    #[cfg(test)]
    Prepared {
        video_id: String,
    },
    VideoChanged,
    VideoStreamInterrupted {
        track_id: u64,
    },
    VideoError {
        message: String,
    },
    #[cfg(test)]
    Speed(PlaybackSpeed),
    /// The outputs to choose from, now and whenever one comes or goes.
    AudioDevices(Vec<AudioDevice>),
    /// A reading for Stats for nerds, once a second while it is open.
    Stats(Box<PlaybackStats>),
}

enum PlayerCommand {
    /// Load libmpv now. Any command loads it; this one does nothing else.
    Load,
    Prepare(Option<PreparedTarget>),
    LookUp(StreamKey),
    Play {
        track_id: u64,
        url: String,
        title: String,
        options: PlayOptions,
    },
    Pause(bool),
    Captions(bool),
    CaptionLanguage(Option<CaptionPreference>),
    FollowCue(Option<std::ops::Range<f64>>),
    Stats(bool),
    Seek(SeekRequest),
    Speed(PlaybackSpeed),
    Json(Value),
    Credentials {
        next: Option<PlaybackCredentials>,
        reply: async_channel::Sender<Result<(), String>>,
    },
    AttachVideo {
        video: Arc<NativeVideo>,
    },
    DetachVideo {
        video: Arc<NativeVideo>,
        reply: async_channel::Sender<()>,
    },
    Stop,
    Quit,
}

#[derive(Clone)]
struct CommandSender {
    sender: Sender<PlayerCommand>,
    wake: Arc<Waker>,
}

fn command_channel() -> Result<(CommandSender, Receiver<PlayerCommand>)> {
    let wake = Arc::new(Waker::new().context("Could not create the player command wakeup")?);
    let (sender, receiver) = mpsc::channel();
    Ok((CommandSender { sender, wake }, receiver))
}

impl CommandSender {
    fn send(&self, command: PlayerCommand) -> Result<(), mpsc::SendError<PlayerCommand>> {
        self.sender.send(command)?;
        self.wake.wake();
        Ok(())
    }
}

pub struct Player {
    commands: CommandSender,
    events: async_channel::Receiver<PlayerEvent>,
    next_id: AtomicU64,
    cue: Mutex<Option<std::ops::Range<f64>>>,
    watching_audio_devices: AtomicBool,
    next: Mutex<Option<PreparedTarget>>,
    lookup: Option<native::Lookup>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Player {
    pub fn new(options: PlayerOptions) -> Result<Self> {
        let ytdlp = crate::updates::running_ytdlp(find_ytdlp()?);
        Self::with_lookup(options, ytdlp, native::Lookup::new().ok())
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn with_extractor(options: PlayerOptions, ytdlp: PathBuf) -> Result<Self> {
        Self::with_lookup(options, ytdlp, None)
    }

    fn with_lookup(
        options: PlayerOptions,
        ytdlp: PathBuf,
        lookup: Option<native::Lookup>,
    ) -> Result<Self> {
        let watching_audio_devices = options.audio_device.is_some();
        let (commands, receiver) = command_channel()?;
        let wake = commands.wake.clone();
        let (events, event_receiver) = async_channel::unbounded();
        let warm_up = lookup.clone();
        let worker = thread::Builder::new()
            .name("music-player".into())
            .spawn(move || {
                if let Err(error) = run(
                    options,
                    receiver,
                    &wake,
                    &events,
                    &ytdlp,
                    lookup,
                    #[cfg(test)]
                    None,
                ) {
                    let _ = events.send_blocking(PlayerEvent::Error {
                        track_id: None,
                        message: format!("{error:#}"),
                        lookup_failed: false,
                    });
                }
            })?;
        Ok(Self {
            commands,
            events: event_receiver,
            next_id: AtomicU64::new(1),
            cue: Mutex::new(None),
            watching_audio_devices: AtomicBool::new(watching_audio_devices),
            next: Mutex::new(None),
            lookup: warm_up,
            worker: Some(worker),
        })
    }

    /// Load libmpv in the background once the window has painted its first frame.
    pub fn load(&self) {
        let _ = self.commands.send(PlayerCommand::Load);
    }

    /// Get ready for the first click once the app has started: load libmpv,
    /// which the player defers past launch, and fetch the fast lookup's visitor
    /// ID in the background, so the click skips that page load.
    pub fn warm_up(&self) {
        self.load();
        if let Some(lookup) = self.lookup.clone() {
            let _ = thread::Builder::new()
                .name("lookup-warm-up".into())
                .spawn(move || lookup.warm_up());
        }
    }

    pub fn play(&self, video_id: &str, title: &str, options: PlayOptions) -> Result<u64> {
        if video_id.len() != 11
            || !video_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        {
            bail!("This song has an invalid YouTube video ID.");
        }
        self.play_url(
            format!("https://music.youtube.com/watch?v={video_id}"),
            title,
            options,
        )
    }

    /// Starts finding a song's stream without playing it. If [`Self::play`] follows, it takes
    /// over the lookup or its result. Does nothing while another song is being looked up.
    pub fn look_up(
        &self,
        video_id: &str,
        quality: AudioQuality,
        video: Option<VideoQuality>,
    ) -> Result<()> {
        ensure!(
            crate::catalog::valid_video_id(video_id),
            "Invalid YouTube video ID"
        );
        self.send(PlayerCommand::LookUp(StreamKey {
            url: format!("https://music.youtube.com/watch?v={video_id}"),
            quality,
            video,
        }))
    }

    /// Resolve only the next candidate. Replacing/clearing it cancels old work.
    /// Pass the natural successor, respecting repeat/autoplay. Call after queue edits
    /// and quality changes. mpv can transition to it at EOF without reopening its stream.
    pub fn prepare_next(&self, video_id: Option<&str>, options: PlayOptions) -> Result<()> {
        if let Some(id) = video_id {
            ensure!(
                crate::catalog::valid_video_id(id),
                "Invalid next YouTube video ID"
            );
        }
        ensure!(
            options.start.is_finite() && options.start >= 0.,
            "Invalid next playback start position."
        );
        let start = normalize_start(options.start);
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let unchanged = match (next.as_ref(), video_id) {
            (None, None) => true,
            (Some(next), Some(id)) => {
                next.key
                    .url
                    .strip_prefix("https://music.youtube.com/watch?v=")
                    == Some(id)
                    && next.key.quality == options.quality
                    && next.key.video == options.video
                    && (next.start - start).abs() < 0.01
            }
            _ => false,
        };
        if unchanged {
            return Ok(());
        }
        let key = video_id.map(|id| StreamKey {
            url: format!("https://music.youtube.com/watch?v={id}"),
            quality: options.quality,
            video: options.video,
        });
        *next = key.map(|key| PreparedTarget {
            lane: ResolverLane::Fast,
            key,
            track_id: self.next_id.fetch_add(1, Ordering::Relaxed),
            start,
            preparing: true,
        });
        self.send(PlayerCommand::Prepare(next.clone()))
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn next_preparation(&self) -> Option<String> {
        self.next
            .lock()
            .unwrap()
            .as_ref()
            .map(|next| next.key.url.clone())
    }

    fn play_url(&self, url: String, title: &str, options: PlayOptions) -> Result<u64> {
        ensure!(
            options.start.is_finite() && options.start >= 0.,
            "Invalid playback start position."
        );
        let options = PlayOptions {
            start: normalize_start(options.start),
            ..options
        };
        let next = self
            .next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // A full lookup reload gets a fresh ID, so late events from a prepared
        // occurrence of the same song can never be mistaken for it.
        let track_id = next
            .filter(|next| {
                !options.full_lookup
                    && (options.start - next.start).abs() < 0.01
                    && next.key
                        == StreamKey {
                            url: url.clone(),
                            quality: options.quality,
                            video: options.video,
                        }
            })
            .map_or_else(
                || self.next_id.fetch_add(1, Ordering::Relaxed),
                |next| next.track_id,
            );
        self.send(PlayerCommand::Play {
            track_id,
            url,
            title: title.to_owned(),
            options,
        })?;
        Ok(track_id)
    }

    /// A successful response confirms the old extractor stopped and the new credentials are installed.
    pub fn set_credentials(
        &self,
        credentials: PlaybackCredentials,
    ) -> Result<async_channel::Receiver<Result<(), String>>> {
        self.next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (reply, response) = async_channel::bounded(1);
        self.send(PlayerCommand::Credentials {
            next: Some(credentials),
            reply,
        })?;
        Ok(response)
    }
    /// A successful response confirms extractor termination and credential revocation.
    /// A closed response channel means the player exited without confirming cleanup.
    pub fn clear_credentials(&self) -> Result<async_channel::Receiver<Result<(), String>>> {
        self.next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (reply, response) = async_channel::bounded(1);
        self.send(PlayerCommand::Credentials { next: None, reply })?;
        Ok(response)
    }
    pub fn pause(&self, paused: bool) -> Result<()> {
        self.send(PlayerCommand::Pause(paused))
    }
    pub fn stop(&self) -> Result<()> {
        self.next
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.send(PlayerCommand::Stop)
    }
    pub fn seek(&self, track_id: u64, seconds: f64) -> Result<u64> {
        if !seconds.is_finite() {
            bail!("Invalid seek position.");
        }
        let revision = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(PlayerCommand::Seek(SeekRequest {
            track_id,
            revision,
            seconds: seconds.max(0.),
        }))?;
        Ok(revision)
    }
    pub fn set_volume(&self, percent: f64) -> Result<()> {
        if !percent.is_finite() {
            bail!("Invalid volume.");
        }
        self.command(json!([
            "set_property",
            "volume",
            volume::mpv_volume(percent)
        ]))
    }
    pub fn set_captions(&self, enabled: bool) -> Result<()> {
        self.send(PlayerCommand::Captions(enabled))
    }

    pub fn set_caption_language(&self, language: Option<CaptionPreference>) -> Result<()> {
        self.send(PlayerCommand::CaptionLanguage(language))
    }
    /// Report a position as soon as playback leaves the currently displayed cue.
    pub fn follow_cue(&self, cue: Option<std::ops::Range<f64>>) -> Result<()> {
        let mut previous = self.cue.lock().unwrap_or_else(PoisonError::into_inner);
        if *previous != cue {
            self.send(PlayerCommand::FollowCue(cue.clone()))?;
            *previous = cue;
        }
        Ok(())
    }
    /// Read Stats for nerds from mpv once a second, or stop reading them.
    pub fn set_stats(&self, open: bool) -> Result<()> {
        self.send(PlayerCommand::Stats(open))
    }
    pub fn set_speed(&self, speed: PlaybackSpeed) -> Result<()> {
        self.send(PlayerCommand::Speed(speed))
    }
    pub fn set_equalizer(&self, equalizer: Equalizer) -> Result<()> {
        self.command(json!(["af", "set", equalizer.filter()]))
    }
    /// Report the sound outputs, now and on every change. A player that starts with a
    /// chosen output already does.
    pub fn watch_audio_devices(&self) -> Result<()> {
        if self.watching_audio_devices.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        self.command(mpv::observe_audio_devices())
    }
    /// Play to the output named `name`, or to the system's default.
    pub fn set_audio_device(&self, name: Option<&str>, resync: bool) -> Result<()> {
        // Switching outputs drops queued audio. Seek from mpv's live clock
        // before the switch so it refills from the last sample heard.
        if resync {
            self.command(json!(["seek", 0, "relative+exact"]))?;
        }
        self.command(json!([
            "set_property",
            "audio-device",
            name.unwrap_or("auto")
        ]))
    }
    /// Create with the view, before paint/input callbacks borrow the platform window.
    pub fn video_attachment(&self, window: &mut Window, cx: &mut App) -> VideoAttachment {
        let binding: Rc<RefCell<VideoState>> = Rc::new(RefCell::new(VideoState::Detached));
        let cleanup = Rc::new(RefCell::new(Vec::<async_channel::Receiver<()>>::new()));
        let weak = Rc::downgrade(&binding);
        let pending = cleanup.clone();
        let quit = cx.on_app_quit(move |_| {
            if let Some(binding) = weak.upgrade() {
                *binding.borrow_mut() = VideoState::Detached;
            }
            // GPUI destroys windows before awaiting quit futures. Drain here while
            // the borrowed Wayland parent/display and X11 parent are still live.
            for completion in pending.borrow().iter() {
                let _ = completion.recv_blocking();
            }
            async {}
        });
        VideoAttachment {
            binding,
            commands: self.commands.clone(),
            window: window.window_handle(),
            cleanup,
            executor: cx.background_executor().clone(),
            closing: std::cell::Cell::new(false),
            deferred_update: std::cell::Cell::new(false),
            _quit: quit,
        }
    }

    /// Stops the player without waiting for it. Dropping it still does.
    pub fn quit(&self) {
        let _ = self.commands.send(PlayerCommand::Quit);
    }
    pub fn shutdown(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            self.quit();
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("The player worker panicked during shutdown"))?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn try_recv(&self) -> Option<PlayerEvent> {
        self.events.try_recv().ok()
    }
    pub fn events(&self) -> async_channel::Receiver<PlayerEvent> {
        self.events.clone()
    }
    fn command(&self, command: Value) -> Result<()> {
        self.send(PlayerCommand::Json(command))
    }
    fn send(&self, command: PlayerCommand) -> Result<()> {
        self.commands
            .send(command)
            .map_err(|_| anyhow::anyhow!("The player stopped. Restart the app to reconnect."))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

pub struct VideoAttachment {
    binding: Rc<RefCell<VideoState>>,
    commands: CommandSender,
    window: AnyWindowHandle,
    _quit: Subscription,
    cleanup: Rc<RefCell<Vec<async_channel::Receiver<()>>>>,
    executor: BackgroundExecutor,
    closing: std::cell::Cell<bool>,
    deferred_update: std::cell::Cell<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoStatus {
    Detached,
    Loading,
    Ready,
    Failed,
}

enum VideoState {
    Detached,
    Attached(VideoBinding),
    Failed(String),
}

impl VideoAttachment {
    pub fn set_hidden(&self, hidden: bool) {
        if let VideoState::Attached(binding) = &*self.binding.borrow() {
            binding.video.set_hidden(hidden);
        }
    }

    /// Whether the video draws above the window, with what covers it cut out of it.
    pub fn uses_cutouts(&self) -> bool {
        matches!(&*self.binding.borrow(), VideoState::Attached(binding) if binding.video.uses_cutouts())
    }

    pub fn status(&self) -> VideoStatus {
        match &*self.binding.borrow() {
            VideoState::Detached => VideoStatus::Detached,
            VideoState::Failed(_) => VideoStatus::Failed,
            VideoState::Attached(binding) => match binding.video.ready() {
                Ok(false) => VideoStatus::Loading,
                Ok(true) => VideoStatus::Ready,
                Err(_) => VideoStatus::Failed,
            },
        }
    }

    /// Attach if absent; otherwise update geometry at the window's current scale.
    /// A failure stays latched until detach is called, so paint cannot retry it.
    pub fn attach(&self, bounds: Bounds<Pixels>, window: &Window) -> Result<()> {
        ensure!(
            self.window == window.window_handle(),
            "The video attachment belongs to another window"
        );
        // A window that is minimized on Windows is laid out without any size.
        let laid_out = bounds.size.width >= px(1.) && bounds.size.height >= px(1.);
        if self.closing.get() || !laid_out {
            return Ok(());
        }
        let mut state = self.binding.borrow_mut();
        if let VideoState::Failed(message) = &*state {
            bail!("{message}");
        }
        let key = (
            bounds,
            window.scale_factor(),
            window.viewport_size(),
            window.is_fullscreen(),
        );
        if let VideoState::Attached(binding) = &mut *state {
            let result = binding.video.ready().and_then(|_| {
                if binding.last_bounds == Some(key) {
                    return Ok(());
                }
                if binding.video.set_bounds(bounds, key.1)? {
                    binding.last_bounds = Some(key);
                } else if binding.video.ready().is_ok() {
                    self.deferred_update.set(true);
                }
                Ok(())
            });
            if let Err(error) = &result {
                *state = VideoState::Failed(error.to_string());
            }
            return result;
        }
        let result: Result<VideoBinding> = (|| {
            let video = Arc::new(NativeVideo::new(bounds, window)?);
            self.commands
                .send(PlayerCommand::AttachVideo {
                    video: video.clone(),
                })
                .context("The player stopped")?;
            Ok(VideoBinding {
                video,
                commands: self.commands.clone(),
                cleanup: self.cleanup.clone(),
                executor: self.executor.clone(),
                last_bounds: Some(key),
                last_cutouts: None,
            })
        })();
        match result {
            Ok(binding) => {
                *state = VideoState::Attached(binding);
                Ok(())
            }
            Err(error) => {
                *state = VideoState::Failed(error.to_string());
                Err(error)
            }
        }
    }

    /// Leave the window rectangles of dialogs and menus out of the video, and dim it
    /// under a dialog's backdrop, for the platforms that draw it above the window.
    pub fn set_cutouts(&self, cutouts: &[Bounds<Pixels>], dimmed: bool, window: &Window) {
        if let VideoState::Attached(binding) = &mut *self.binding.borrow_mut() {
            if !binding.video.uses_cutouts() {
                return;
            }
            let scale = window.scale_factor();
            if binding
                .last_cutouts
                .as_ref()
                .is_some_and(|(last, last_dimmed, last_scale)| {
                    last.as_slice() == cutouts && *last_dimmed == dimmed && *last_scale == scale
                })
            {
                return;
            }
            if binding.video.set_cutouts(cutouts, dimmed, scale) {
                binding.last_cutouts = Some((cutouts.to_vec(), dimmed, scale));
            } else if binding.video.ready().is_ok() {
                self.deferred_update.set(true);
            }
        }
    }

    /// Returns whether a recent `attach` or `set_cutouts` call skipped updating
    /// the native surface because its handle lock was busy, clearing the flag.
    pub fn take_deferred_update(&self) -> bool {
        self.deferred_update.replace(false)
    }

    /// The renderer borrows the window's surface. A window switch or close
    /// must wait until the last renderer has let go of it.
    pub fn detach_for_close(&self) -> Option<impl Future<Output = ()> + use<>> {
        self.detach();
        let completions = self.cleanup.borrow().clone();
        if completions.iter().all(async_channel::Receiver::is_closed) {
            return None;
        }
        Some(async move {
            for completion in completions {
                let _ = completion.recv().await;
            }
        })
    }

    /// Whether this window is waiting for video cleanup to finish before closing.
    pub fn is_closing(&self) -> bool {
        self.closing.get()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn defer_close_for_test(&self) -> async_channel::Sender<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.cleanup.borrow_mut().push(rx);
        tx
    }

    /// Returns whether the window can close now; otherwise it closes once cleanup drains.
    pub fn close(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.closing.replace(true) {
            return false;
        }
        let Some(ready) = self.detach_for_close() else {
            return true;
        };
        window
            .spawn(cx, async move |cx| {
                ready.await;
                let _ = cx.update(|window, _| window.remove_window());
            })
            .detach();
        false
    }

    /// Retire the renderer off the UI thread. Window close and app quit drain cleanup.
    /// Also clears a previous failure to allow an explicit user retry.
    pub fn detach(&self) {
        self.deferred_update.set(false);
        *self.binding.borrow_mut() = VideoState::Detached;
    }
}

impl Drop for VideoAttachment {
    fn drop(&mut self) {
        self.detach();
    }
}

struct VideoBinding {
    video: Arc<NativeVideo>,
    commands: CommandSender,
    cleanup: Rc<RefCell<Vec<async_channel::Receiver<()>>>>,
    executor: BackgroundExecutor,
    last_bounds: Option<(Bounds<Pixels>, f32, gpui::Size<Pixels>, bool)>,
    last_cutouts: Option<(Vec<Bounds<Pixels>>, bool, f32)>,
}

impl Drop for VideoBinding {
    fn drop(&mut self) {
        let (reply, received) = async_channel::bounded(1);
        let (done, completion) = async_channel::bounded::<()>(1);
        let mut cleanup = self.cleanup.borrow_mut();
        cleanup.retain(|completion| !completion.is_closed());
        cleanup.push(completion);
        let _ = self.commands.send(PlayerCommand::DetachVideo {
            video: self.video.clone(),
            reply,
        });
        let video = self.video.clone();
        self.executor
            .spawn(async move {
                // A closed channel also fences actor failure: its renderer guard is
                // dropped before the command receiver and before the mpv core.
                let _ = received.recv().await;
                video.destroy();
                drop(done);
            })
            .detach();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::mpv::{MpvConnection, MpvCore, load_command};
    #[cfg(target_os = "linux")]
    use super::stream::tests::synthetic_full_extractor;
    #[cfg(unix)]
    use super::ytdlp::{REVIEWED_YTDLP, tests::alive};
    use super::ytdlp::{
        extractor_arguments,
        tests::{signed_in, synthetic_credentials},
        write_account_extractor,
    };
    use super::*;
    use crate::os::ipc_path;
    #[cfg(unix)]
    use crate::os::write_executable;
    #[cfg(target_os = "linux")]
    use std::io::Read;
    use std::{
        fs::{self, File},
        io::Write,
        path::Path,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    fn silent_options() -> PlayerOptions {
        PlayerOptions {
            volume: 0.,
            audio_output: Some("null".into()),
            ..Default::default()
        }
    }

    fn play_file(player: &Player, path: &Path, title: &str, options: PlayOptions) -> Result<u64> {
        player.play_url(path.to_string_lossy().into_owned(), title, options)
    }

    #[cfg(unix)]
    #[track_caller]
    fn finish_credentials_command(response: Result<async_channel::Receiver<Result<(), String>>>) {
        response.unwrap().recv_blocking().unwrap().unwrap();
    }

    fn events_until(
        player: &Player,
        deadline: Instant,
        poll_interval: Duration,
    ) -> impl Iterator<Item = PlayerEvent> + '_ {
        std::iter::from_fn(move || {
            while Instant::now() < deadline {
                if let Some(event) = player.try_recv() {
                    return Some(event);
                }
                thread::sleep(poll_interval);
            }
            None
        })
    }

    fn player_command_queue(first_id: u64) -> (Player, Receiver<PlayerCommand>) {
        let (commands, received) = command_channel().unwrap();
        let (_, events) = async_channel::unbounded();
        let player = Player {
            commands,
            events,
            next_id: AtomicU64::new(first_id),
            cue: Mutex::new(None),
            watching_audio_devices: AtomicBool::new(false),
            next: Mutex::new(None),
            lookup: None,
            worker: None,
        };
        (player, received)
    }

    #[cfg(unix)]
    fn record_requests<T>(select: fn(PlayerCommand) -> Option<T>) -> (Player, impl Fn() -> Vec<T>) {
        let (player, received) = player_command_queue(1);
        (player, move || {
            received.try_iter().filter_map(select).collect()
        })
    }

    #[cfg(unix)]
    pub(crate) fn record_play_requests() -> (Player, impl Fn() -> Vec<(f64, bool)>) {
        record_requests(|command| match command {
            PlayerCommand::Play { options, .. } => Some((options.start, options.paused)),
            _ => None,
        })
    }

    /// The videos looked up ahead of a play and those played, in order.
    #[cfg(unix)]
    pub(crate) fn record_song_requests() -> (Player, impl Fn() -> Vec<(&'static str, String)>) {
        fn id(url: &str) -> String {
            url.rsplit_once("v=").unwrap().1.to_owned()
        }
        record_requests(|command| match command {
            PlayerCommand::LookUp(key) => Some(("look up", id(&key.url))),
            PlayerCommand::Play { url, .. } => Some(("play", id(&url))),
            _ => None,
        })
    }

    #[cfg(unix)]
    pub(crate) fn record_stops() -> (Player, impl Fn() -> bool) {
        let (player, received) = player_command_queue(1);
        (player, move || {
            received
                .try_iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Stop))
        })
    }

    #[cfg(unix)]
    pub(crate) fn record_mpv_commands() -> (Player, impl Fn() -> Vec<Value>) {
        record_requests(|command| match command {
            PlayerCommand::Speed(speed) => Some(mpv::speed_command(speed)),
            PlayerCommand::Json(command) => Some(command),
            _ => None,
        })
    }

    #[test]
    fn prepared_occurrences_keep_their_reserved_identity_only_for_matching_plays() {
        let (player, received) = player_command_queue(1);
        player
            .prepare_next(Some("abcdefghijk"), PlayOptions::default())
            .unwrap();
        let PlayerCommand::Prepare(Some(target)) = received.try_recv().unwrap() else {
            panic!("missing preparation")
        };
        assert_eq!(
            player
                .play("abcdefghijk", "Next", PlayOptions::default())
                .unwrap(),
            target.track_id
        );
        assert_eq!(
            player
                .play("abcdefghijk", "Replay", PlayOptions::default())
                .unwrap(),
            target.track_id + 1
        );
        received.try_recv().unwrap();
        received.try_recv().unwrap();
        player
            .prepare_next(Some("abcdefghijk"), PlayOptions::default())
            .unwrap();
        let PlayerCommand::Prepare(Some(target)) = received.try_recv().unwrap() else {
            panic!("missing preparation")
        };
        assert_ne!(
            player
                .play(
                    "abcdefghijk",
                    "New quality",
                    PlayOptions {
                        quality: AudioQuality::High,
                        ..Default::default()
                    }
                )
                .unwrap(),
            target.track_id
        );
        // Repeat One prepares the song that just failed to open. The app's reload
        // must not inherit that occurrence's ID, or its late stop would end it.
        received.try_recv().unwrap();
        player
            .prepare_next(Some("abcdefghijk"), PlayOptions::default())
            .unwrap();
        let PlayerCommand::Prepare(Some(target)) = received.try_recv().unwrap() else {
            panic!("missing preparation")
        };
        let reload = player
            .play(
                "abcdefghijk",
                "Reload",
                PlayOptions {
                    full_lookup: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_ne!(reload, target.track_id);
    }

    #[test]
    fn prepare_next_and_play_honor_resume_start_position() {
        let (player, received) = player_command_queue(1);
        for invalid in [f64::NAN, f64::INFINITY, -1.] {
            assert!(
                player
                    .prepare_next(
                        Some("abcdefghijk"),
                        PlayOptions {
                            start: invalid,
                            ..Default::default()
                        }
                    )
                    .is_err()
            );
        }
        player
            .prepare_next(
                Some("abcdefghijk"),
                PlayOptions {
                    start: 42.5,
                    ..Default::default()
                },
            )
            .unwrap();
        let PlayerCommand::Prepare(Some(target)) = received.try_recv().unwrap() else {
            panic!("missing preparation")
        };
        assert_eq!(target.start, 42.5);
        // Same start is deduplicated; a different start updates the preparation.
        player
            .prepare_next(
                Some("abcdefghijk"),
                PlayOptions {
                    start: 42.5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(received.try_recv().is_err());

        // Matching start reuses the prepared track_id.
        assert_eq!(
            player
                .play(
                    "abcdefghijk",
                    "Resumed",
                    PlayOptions {
                        start: 42.5,
                        ..Default::default()
                    }
                )
                .unwrap(),
            target.track_id
        );
        received.try_recv().unwrap();

        // Mismatched start allocates a fresh track_id instead of adopting the prepared entry.
        player
            .prepare_next(
                Some("abcdefghijk"),
                PlayOptions {
                    start: 42.5,
                    ..Default::default()
                },
            )
            .unwrap();
        let PlayerCommand::Prepare(Some(target)) = received.try_recv().unwrap() else {
            panic!("missing preparation")
        };
        assert_ne!(
            player
                .play("abcdefghijk", "From start", PlayOptions::default())
                .unwrap(),
            target.track_id
        );
    }

    #[test]
    #[ignore = "requires libmpv, yt-dlp and network; uses null audio and no account"]
    fn live_prepared_next_latency() {
        fn event(player: &Player, deadline: Instant) -> PlayerEvent {
            loop {
                if let Some(event) = player.try_recv() {
                    return event;
                }
                assert!(Instant::now() < deadline, "player stopped producing events");
                thread::sleep(Duration::from_millis(5));
            }
        }
        fn wait_for_audio(player: &Player, id: u64, start: Instant) -> Duration {
            while start.elapsed() < Duration::from_secs(55) {
                match event(player, start + Duration::from_secs(55)) {
                    PlayerEvent::Position { track_id, seconds }
                        if track_id == id && seconds > 0. =>
                    {
                        return start.elapsed();
                    }
                    PlayerEvent::Error {
                        track_id, message, ..
                    } => {
                        panic!("track {track_id:?}: {message}")
                    }
                    _ => {}
                }
            }
            panic!("audio did not start")
        }
        let player = Player::new(silent_options()).unwrap();
        let start = Instant::now();
        let initial = player
            .play("csILUDfmtqM", "Initial", PlayOptions::default())
            .unwrap();
        wait_for_audio(&player, initial, start);
        let start = Instant::now();
        let id = player
            .play("csILUDfmtqM", "Baseline", PlayOptions::default())
            .unwrap();
        let cold = wait_for_audio(&player, id, start);
        player
            .prepare_next(Some("csILUDfmtqM"), PlayOptions::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(55);
        loop {
            assert!(Instant::now() < deadline, "next stream did not prepare");
            match event(&player, deadline) {
                PlayerEvent::Prepared { video_id } if video_id == "csILUDfmtqM" => break,
                PlayerEvent::Error {
                    track_id, message, ..
                } => panic!("track {track_id:?}: {message}"),
                _ => {}
            }
        }
        thread::sleep(Duration::from_secs(1));
        while player.events.try_recv().is_ok() {}
        let start = Instant::now();
        let id = player
            .play("csILUDfmtqM", "Prepared", PlayOptions::default())
            .unwrap();
        // Music prepares the following entry when the current selection changes.
        player
            .prepare_next(Some("dQw4w9WgXcQ"), PlayOptions::default())
            .unwrap();
        let warm = wait_for_audio(&player, id, start);
        println!(
            "cold_next_ms={:.1} prepared_next_ms={:.1}",
            cold.as_secs_f64() * 1000.,
            warm.as_secs_f64() * 1000.
        );
        player
            .prepare_next(Some("csILUDfmtqM"), PlayOptions::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(55);
        loop {
            if matches!(event(&player, deadline), PlayerEvent::Prepared { video_id } if video_id == "csILUDfmtqM")
            {
                break;
            }
        }
        // Exercise the real EOF handoff quickly, after the queued URL can prebuffer.
        thread::sleep(Duration::from_secs(1));
        player.seek(id, 225.).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ended = None;
        let mut next_id = None;
        let mut started = false;
        let mut seekable = false;
        let mut positioned = false;
        loop {
            assert!(
                Instant::now() < deadline,
                "natural transition did not finish"
            );
            match event(&player, deadline) {
                PlayerEvent::Ended { track_id } if track_id == id => {
                    ended = Some(Instant::now());
                    next_id = Some(
                        player
                            .play("csILUDfmtqM", "Natural", PlayOptions::default())
                            .unwrap(),
                    );
                    player
                        .prepare_next(Some("dQw4w9WgXcQ"), PlayOptions::default())
                        .unwrap();
                }
                PlayerEvent::Started { track_id, .. } if Some(track_id) == next_id => {
                    println!(
                        "natural_eof_to_started_ms={:.3}",
                        ended.unwrap().elapsed().as_secs_f64() * 1000.
                    );
                    started = true;
                }
                PlayerEvent::Seekable {
                    track_id,
                    seekable: true,
                } if Some(track_id) == next_id => seekable = true,
                PlayerEvent::Position { track_id, seconds }
                    if Some(track_id) == next_id && seconds > 0. =>
                {
                    positioned = true
                }
                PlayerEvent::Error {
                    track_id, message, ..
                } => panic!("track {track_id:?}: {message}"),
                _ => {}
            }
            if started && seekable && positioned {
                break;
            }
        }
    }

    #[test]
    fn following_a_cue_only_sends_when_the_range_changes() {
        let (player, received) = player_command_queue(1);
        player.follow_cue(None).unwrap();
        for cue in [Some(0.0..0.8), Some(0.8..1.3), None] {
            player.follow_cue(cue.clone()).unwrap();
            player.follow_cue(cue.clone()).unwrap();
            assert!(matches!(
                received.try_recv(),
                Ok(PlayerCommand::FollowCue(range)) if range == cue
            ));
            assert!(received.try_recv().is_err());
        }
    }

    #[test]
    fn seek_has_a_validated_track_bound_revision() {
        let (player, received) = player_command_queue(2);
        for seconds in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(player.seek(1, seconds).is_err());
        }
        assert!(received.try_recv().is_err());
        let revision = player.seek(1, -10.).unwrap();
        assert_eq!(revision, 2);
        assert!(matches!(
            received.try_recv(),
            Ok(PlayerCommand::Seek(SeekRequest {
                track_id: 1,
                revision: 2,
                seconds: 0.
            }))
        ));
    }

    #[test]
    fn every_play_has_its_own_validated_options_and_track_id() {
        let (player, received) = player_command_queue(1);
        for start in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.] {
            assert!(
                player
                    .play(
                        "csILUDfmtqM",
                        "Track",
                        PlayOptions {
                            start,
                            ..Default::default()
                        }
                    )
                    .is_err()
            );
        }
        assert!(received.try_recv().is_err());
        let options = PlayOptions {
            video: None,
            quality: AudioQuality::Low,
            start: 32.5,
            paused: true,
            full_lookup: false,
        };
        let first = player.play("csILUDfmtqM", "Track", options).unwrap();
        let second = player.play("csILUDfmtqM", "Track", options).unwrap();
        assert_ne!(first, second);
        let PlayerCommand::Play {
            track_id,
            url,
            title,
            options,
        } = received.try_recv().unwrap()
        else {
            panic!("play must enqueue a single load with its options");
        };
        assert_eq!(track_id, first);
        let command = load_command(&url, &title, -2.29, options);
        assert_eq!(command["name"], "loadfile");
        assert_eq!(
            command["url"],
            "https://music.youtube.com/watch?v=csILUDfmtqM"
        );
        assert_eq!(command["flags"], "replace");
        assert_eq!(command["options"]["start"], "32.5");
        assert_eq!(command["options"]["pause"], "yes");
        assert_eq!(command["options"]["volume-gain"], "-2.29");
        let defaults = load_command("unused", "Track", 0., PlayOptions::default());
        assert_eq!(defaults["options"]["start"], "0");
        assert_eq!(defaults["options"]["pause"], "no");
        let video = load_command(
            "unused",
            "Track",
            0.,
            PlayOptions {
                video: Some(VideoQuality::P720),
                ..options
            },
        );
        assert_eq!(video["options"]["start"], "32.5");
        assert_eq!(video["options"]["pause"], "yes");
    }

    #[test]
    #[ignore = "requires Python with yt-dlp; set YT_DLP_TEST_PYTHON if needed; no network"]
    fn quality_selectors_respect_audio_classes_and_video_caps() {
        let python = std::env::var_os("YT_DLP_TEST_PYTHON").unwrap_or_else(|| "python3".into());
        let selectors = AudioQuality::ALL.map(AudioQuality::selector);
        let output = Command::new(python)
            .args(["-B", "-c", r#"
import json, os, sys
if zipapp := os.environ.get('YT_DLP_TEST_ZIPAPP'):
    sys.path.insert(0, zipapp)
from yt_dlp import YoutubeDL

selectors = json.loads(sys.argv[1])
def select(selector, formats):
    with YoutubeDL({'quiet': True, 'no_warnings': True}) as ydl:
        formats = [dict(url='https://example.invalid/audio', ext='webm', acodec='opus', vcodec='none', **f) for f in formats]
        result = list(ydl.build_format_selector(selector)({'formats': formats, 'has_merged_format': False, 'incomplete_formats': False}))
        return result[0]['format_id']

# Guest service metadata observed on csILUDfmtqM, plus a synthetic high format.
formats = [
    dict(format_id='249', format_note='low', quality=2, abr=50.193),
    dict(format_id='250', format_note='low', quality=2, abr=66.012),
    dict(format_id='251', format_note='medium', quality=3, abr=131.297),
    dict(format_id='high', format_note='high', quality=4, abr=256),
]
assert [select(s, formats) for s in selectors] == ['250', '251', 'high']
assert select(selectors[0], [dict(format_id='fallback', abr=48), dict(format_id='larger', abr=192)]) == 'fallback'
assert select(selectors[1], [dict(format_id='fallback', abr=96), dict(format_id='larger', abr=192)]) == 'fallback'
assert all(select(s, [dict(format_id='only')]) == 'only' for s in selectors)

video_selectors = json.loads(sys.argv[2])
cap_selectors = json.loads(sys.argv[3])
def media(kind, id, **values):
    base = dict(url='https://example.invalid/media', ext='mp4', format_id=id)
    base.update(acodec='mp4a' if kind != 'video' else 'none',
                vcodec='h264' if kind != 'audio' else 'none')
    return dict(base, **values)
def choose(selector, formats):
    with YoutubeDL({'quiet': True, 'no_warnings': True}) as ydl:
        result = list(ydl.build_format_selector(selector)({'formats': formats,
            'has_merged_format': False, 'incomplete_formats': False}))
        return result[0]['format_id'] if result else None

heights = [144, 240, 360, 480, 720, 1080, 1440, 2160]
videos = [media('video', 'v'+str(h), height=h) for h in heights]
audio = [media('audio', f.pop('format_id'), **f) for f in formats]
assert [choose(s, audio + videos) for s in video_selectors] == ['v720+250', 'v720+251', 'v720+high']
assert [choose(s, audio + videos) for s in cap_selectors] == ['v'+str(h)+'+high' for h in heights]
assert choose(video_selectors[0], [media('audio', 'fallback', abr=48), media('audio', 'larger', abr=192)] + videos) == 'v720+fallback'
assert choose(video_selectors[1], [media('audio', 'fallback', abr=96), media('audio', 'larger', abr=192)] + videos) == 'v720+fallback'
progressive = [media('both', 'p720', height=720), media('both', 'p1080', height=1080)]
assert all(choose(s, progressive) == 'p720' for s in video_selectors)
assert all(choose(s, [videos[4], progressive[1]]) is None for s in video_selectors)
assert all(choose(s, audio) is None for s in video_selectors)
assert all(choose(s, [progressive[1]]) is None for s in video_selectors)
"#])
            .arg(serde_json::to_string(&selectors).unwrap())
            .arg(serde_json::to_string(&AudioQuality::ALL.map(|audio| VideoQuality::P720.selector(audio))).unwrap())
            .arg(serde_json::to_string(&VideoQuality::ALL.map(|video| video.selector(AudioQuality::High))).unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        native::tests::compare_ytdlp(&native::tests::fixture());
    }

    #[test]
    fn credential_responses_close_if_the_worker_cannot_handle_them() {
        let (player, received) = player_command_queue(1);
        let cleared = player.clear_credentials().unwrap();
        let installed = player
            .set_credentials(synthetic_credentials("INVENTED_UNHANDLED"))
            .unwrap();
        assert!(cleared.is_empty() && installed.is_empty());
        drop(received);
        assert!(cleared.recv_blocking().is_err());
        assert!(installed.recv_blocking().is_err());
        assert!(player.clear_credentials().is_err());
        assert!(
            player
                .set_credentials(synthetic_credentials("INVENTED_UNHANDLED"))
                .is_err()
        );
    }

    #[cfg(unix)]
    fn local_extractor_player(directory: &Path) -> Player {
        let extractor = directory.join("extractor");
        write_executable(
            &extractor,
            r#"#!/bin/sh
if [ "$3" = --version ]; then echo 2026.12.12; exit; fi
exec python3 -c '
import json, os, signal, sys
from pathlib import Path

assert "^ytmusicaccount$" in sys.argv
assert b"INVENTED_" in sys.stdin.buffer.read()
ready = Path("READY_PATH")
ready.with_suffix(".tmp").write_text(json.dumps({"pid": os.getpid()}))
ready.with_suffix(".tmp").replace(ready)
os.kill(os.getpid(), signal.SIGSTOP)
' "$@"
"#
            .replace("READY_PATH", directory.join("ready").to_str().unwrap()),
        );
        Player::with_extractor(
            PlayerOptions {
                credentials: Some(synthetic_credentials("INVENTED_FIRST")),
                audio_output: Some("null".into()),
                ..Default::default()
            },
            extractor,
        )
        .unwrap()
    }

    #[cfg(unix)]
    struct ExtractorProcess {
        pid: u64,
    }

    #[cfg(unix)]
    impl ExtractorProcess {
        fn start(player: &Player, directory: &Path) -> Self {
            let ready = directory.join("ready");
            if ready.exists() {
                fs::remove_file(&ready).unwrap();
            }
            player
                .play_url(
                    "https://music.youtube.com/watch?v=abcdefghijk".into(),
                    "Synthetic local extractor",
                    PlayOptions::default(),
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready.exists() {
                assert!(Instant::now() < deadline, "local extractor did not start");
                if let Some(PlayerEvent::Error { message, .. }) = player.try_recv() {
                    panic!("{message}");
                }
                thread::sleep(Duration::from_millis(5));
            }
            let data: Value = serde_json::from_slice(&fs::read(ready).unwrap()).unwrap();
            let pid = data["pid"].as_u64().unwrap();
            assert!(alive(pid));
            Self { pid }
        }

        fn assert_revoked(&self) {
            assert!(
                !alive(self.pid),
                "extractor must be reaped before cleanup completes"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv, yt-dlp and python3; synthetic local extractor, no network or audio"]
    fn live_credential_replacement_and_clear_reap_extractors_before_completion() {
        let directory = tempfile::tempdir().unwrap();
        let player = local_extractor_player(directory.path());
        let first = ExtractorProcess::start(&player, directory.path());
        finish_credentials_command(
            player.set_credentials(synthetic_credentials("INVENTED_SECOND")),
        );
        first.assert_revoked();
        let second = ExtractorProcess::start(&player, directory.path());
        finish_credentials_command(player.clear_credentials());
        second.assert_revoked();
        finish_credentials_command(player.clear_credentials());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv, yt-dlp and python3; synthetic local extractor, no network or audio"]
    fn live_immediate_play_then_clear_credentials_does_not_leave_an_extractor() {
        let directory = tempfile::tempdir().unwrap();
        let player = local_extractor_player(directory.path());
        let ready = directory.path().join("ready");
        #[cfg(target_os = "linux")]
        let extractor = directory.path().join("extractor");
        #[cfg(target_os = "linux")]
        let extractor = extractor.to_str().unwrap();
        let mut started = 0;
        for _ in 0..100 {
            finish_credentials_command(
                player.set_credentials(synthetic_credentials("INVENTED_IMMEDIATE")),
            );
            player
                .play_url(
                    "https://music.youtube.com/watch?v=abcdefghijk".into(),
                    "Synthetic immediate clear",
                    PlayOptions::default(),
                )
                .unwrap();
            // Deliberately no readiness wait or event read between Play and clear.
            finish_credentials_command(player.clear_credentials());
            if ready.exists() {
                let data: Value = serde_json::from_slice(&fs::read(&ready).unwrap()).unwrap();
                let pid = data["pid"].as_u64().unwrap();
                assert!(!alive(pid), "extractor survived immediate credential clear");
                started += 1;
                fs::remove_file(&ready).unwrap();
            }
            // A process may be running before Python writes its ready marker.
            // Only inspect this test process's children, identified by our script.
            #[cfg(target_os = "linux")]
            for task in fs::read_dir("/proc/self/task").unwrap() {
                let task = task.unwrap();
                let children = fs::read_to_string(task.path().join("children")).unwrap_or_default();
                for pid in children.split_whitespace() {
                    let args = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                    assert!(
                        !args
                            .split(|byte| *byte == 0)
                            .any(|arg| arg == extractor.as_bytes()),
                        "extractor {pid} survived before writing its ready marker"
                    );
                }
            }
        }
        eprintln!(
            "100 immediate Play/clear cycles passed; {started} extractors reached the ready marker"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv, yt-dlp and python3; synthetic local extractor, no network or audio"]
    fn live_player_drop_and_fatal_exit_revoke_extractor_credentials() {
        for fatal in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let player = local_extractor_player(directory.path());
            let extractor = ExtractorProcess::start(&player, directory.path());
            if fatal {
                player.command(json!(["quit"])).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(PlayerEvent::Error { track_id: None, .. }) = player.try_recv() {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "player did not report its fatal exit"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(player.clear_credentials().is_err());
                extractor.assert_revoked();
            }
            drop(player);
            extractor.assert_revoked();
        }
    }

    #[test]
    #[ignore = "requires Python with yt-dlp 2026.12.12; set YT_DLP_TEST_PYTHON if needed; no network"]
    fn embedded_extractor_binds_the_selected_account() {
        let runtime = tempfile::tempdir().unwrap();
        let plugin_dir = write_account_extractor(runtime.path()).unwrap();
        let python = std::env::var_os("YT_DLP_TEST_PYTHON").unwrap_or_else(|| "python3".into());
        let server_script = runtime.path().join("ytdlp_resolver.py");
        fs::write(&server_script, include_str!("ytdlp_resolver.py")).unwrap();
        let account = signed_in(synthetic_credentials("INVENTED_COOKIE"), &plugin_dir);
        let app_arguments = [None, Some(&account)].map(|credentials| {
            let mut app = Command::new("yt-dlp");
            extractor_arguments(&mut app, credentials);
            app.get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
        let mut child = Command::new(python)
            .args(["-B", "-"])
            .arg(plugin_dir)
            .arg(server_script)
            .arg(serde_json::to_string(&app_arguments).unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(include_bytes!("ytdlp_account_tests.py"))
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "measures actor wakeups on Linux and playback/seek latency with libmpv, null audio and synthetic silence"]
    fn local_actor_wakeups_and_latency() {
        let directory = tempfile::tempdir().unwrap();
        let path = silent_audio(directory.path(), 120);
        let player = Player::new(silent_options()).unwrap();
        player.commands.send(PlayerCommand::Load).unwrap();
        let wait_for = |predicate: &dyn Fn(&PlayerEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            assert!(
                events_until(&player, deadline, Duration::from_millis(1)).any(
                    |event| match event {
                        PlayerEvent::Error { message, .. } => panic!("{message}"),
                        event => predicate(&event),
                    }
                ),
                "player did not produce the expected event"
            );
        };
        wait_for(&|event| matches!(event, PlayerEvent::Speed(_)));
        #[cfg(target_os = "linux")]
        let measure = {
            let events = player.events();
            let status = fs::read_dir("/proc/self/task")
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    fs::read_to_string(path.join("comm"))
                        .is_ok_and(|name| name.trim() == "music-player")
                })
                .unwrap()
                .join("status");
            let switches = move || -> u64 {
                fs::read_to_string(&status)
                    .unwrap()
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("voluntary_ctxt_switches:")
                            .map(|n| n.trim().parse().unwrap())
                    })
                    .unwrap()
            };
            move |mode: &str| {
                thread::sleep(Duration::from_secs(2));
                for sample in 1..=3 {
                    while events.try_recv().is_ok() {}
                    let before = switches();
                    let start = Instant::now();
                    thread::sleep(Duration::from_secs(5));
                    let elapsed = start.elapsed().as_secs_f64();
                    let mut emitted = 0u64;
                    while events.try_recv().is_ok() {
                        emitted += 1;
                    }
                    println!(
                        "mode={mode} sample={sample} wakeups_per_s={:.2} events_per_s={:.2}",
                        (switches() - before) as f64 / elapsed,
                        emitted as f64 / elapsed
                    );
                }
            }
        };
        #[cfg(not(target_os = "linux"))]
        let measure = |mode: &str| {
            println!("mode={mode} wakeups_per_s=unsupported");
        };
        measure("idle");
        for trial in 1..=3 {
            while player.try_recv().is_some() {}
            let start = Instant::now();
            let id =
                play_file(&player, &path, "Synthetic silence", PlayOptions::default()).unwrap();
            wait_for(
                &|event| matches!(event, PlayerEvent::Position { track_id, seconds } if *track_id == id && *seconds > 0.),
            );
            println!(
                "trial={trial} play_to_audio_ms={:.3}",
                start.elapsed().as_secs_f64() * 1000.
            );
            player.pause(true).unwrap();
            wait_for(
                &|event| matches!(event, PlayerEvent::Paused { track_id, paused: true } if *track_id == id),
            );
            if trial == 1 {
                measure("paused");
            }
            for seconds in [10., 30., 50.] {
                let start = Instant::now();
                let revision = player.seek(id, seconds).unwrap();
                wait_for(
                    &|event| matches!(event, PlayerEvent::SeekFinished { revision: current, result: Ok(actual), .. } if *current == revision && (*actual - seconds).abs() < 0.5),
                );
                println!(
                    "trial={trial} seek_to={seconds} seek_ms={:.3}",
                    start.elapsed().as_secs_f64() * 1000.
                );
            }
            player.pause(false).unwrap();
            wait_for(
                &|event| matches!(event, PlayerEvent::Paused { track_id, paused: false } if *track_id == id),
            );
            if trial == 1 {
                measure("playing");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv and a synthetic local extractor, no network or audio output"]
    fn playback_checks_the_account_version_once_when_needed() {
        for check_account_at_startup in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let extractor = directory.path().join("extractor");
            let probes = directory.path().join("version-probes");
            let script = format!(
                concat!(
                    "#!/bin/sh\n",
                    "[ \"$3\" = --version ] || exit 1\n",
                    "echo probe >> \"$(dirname \"$0\")/version-probes\"\n",
                    "echo {}\n",
                ),
                REVIEWED_YTDLP,
            );
            write_executable(&extractor, script);
            let path = silent_audio(directory.path(), 10);
            let player = Player::with_extractor(
                PlayerOptions {
                    check_account_at_startup,
                    ..silent_options()
                },
                extractor,
            )
            .unwrap();
            let id = play_file(&player, &path, "Synthetic guest", PlayOptions::default()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            assert!(
                events_until(&player, deadline, Duration::from_millis(1)).any(
                    |event| match event {
                        PlayerEvent::Error { message, .. } => panic!("{message}"),
                        PlayerEvent::Position { track_id, seconds } =>
                            track_id == id && seconds > 0.,
                        _ => false,
                    }
                ),
                "Guest playback did not advance"
            );
            assert_eq!(probes.exists(), check_account_at_startup);
            for value in ["INVENTED_FIRST", "INVENTED_SECOND"] {
                finish_credentials_command(player.set_credentials(synthetic_credentials(value)));
                finish_credentials_command(player.clear_credentials());
            }
            assert_eq!(fs::read_to_string(probes).unwrap(), "probe\n");
        }
    }

    fn silent_audio(directory: &Path, seconds: u32) -> PathBuf {
        silent_audio_at_rate(directory, seconds, 8_000)
    }

    fn silent_audio_at_rate(directory: &Path, seconds: u32, sample_rate: u32) -> PathBuf {
        let path = directory.join("silence.wav");
        let byte_rate = sample_rate * 2;
        let sample_bytes = seconds * byte_rate;
        let mut file = File::create(&path).unwrap();
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + sample_bytes).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&sample_rate.to_le_bytes()).unwrap();
        file.write_all(&byte_rate.to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&sample_bytes.to_le_bytes()).unwrap();
        file.write_all(&vec![0; sample_bytes as usize]).unwrap();
        drop(file);
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "timing sample with libmpv, yt-dlp, local silent audio and no network"]
    fn measure_local_guest_playback() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let tracks = [
            silent_audio(first.path(), 10),
            silent_audio(second.path(), 10),
        ];
        let mut first_play = Vec::new();
        let mut switches = Vec::new();
        let mut playing_pss = Vec::new();
        for _ in 0..5 {
            let player = Player::new(silent_options()).unwrap();
            for trial in 0..=40 {
                let file = &tracks[trial % tracks.len()];
                let start = Instant::now();
                let id =
                    play_file(&player, file, "Synthetic silence", PlayOptions::default()).unwrap();
                let elapsed = events_until(
                    &player,
                    start + Duration::from_secs(5),
                    Duration::from_millis(1),
                )
                .find_map(|event| match event {
                    PlayerEvent::Position { track_id, seconds }
                        if track_id == id && seconds > 0. =>
                    {
                        Some(start.elapsed().as_secs_f64() * 1000.)
                    }
                    PlayerEvent::Error { message, .. } => panic!("{message}"),
                    _ => None,
                })
                .expect("Track never advanced");
                if trial == 0 {
                    first_play.push(elapsed);
                } else {
                    switches.push(elapsed);
                }
            }
            // Memory once the last track has played for a second.
            thread::sleep(Duration::from_secs(1));
            let rollup = fs::read_to_string("/proc/self/smaps_rollup").unwrap();
            let pss_kib: f64 = rollup
                .lines()
                .find_map(|line| line.strip_prefix("Pss:"))
                .and_then(|value| value.trim().strip_suffix("kB")?.trim().parse().ok())
                .unwrap();
            playing_pss.push(pss_kib / 1024.);
        }
        println!(
            "playback_samples {}",
            json!({
                "first_position_ms": first_play,
                "warm_switch_ms": switches,
                "playing_pss_mib": playing_pss,
            })
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires libmpv and a private XDG_RUNTIME_DIR; no network or display"]
    fn quitting_the_player_reaps_the_warm_resolver() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), false);
        let player = Player::with_extractor(silent_options(), extractor).unwrap();
        player.commands.send(PlayerCommand::Load).unwrap();
        let pid_file = directory.path().join("warm.pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ipc_ready = false;
        let pid = loop {
            match player.try_recv() {
                Some(PlayerEvent::Speed(_)) => ipc_ready = true,
                Some(PlayerEvent::Error { message, .. }) => panic!("player startup: {message}"),
                _ => {}
            }
            match fs::read_to_string(&pid_file) {
                Ok(pid) if ipc_ready && !pid.is_empty() => break pid.trim().parse().unwrap(),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("read warm resolver PID: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "player or warm resolver did not start"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert!(pid > 0);
        let wait_for_resolver = || {
            let waited = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            if waited < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(waited)
            }
        };
        assert_eq!(
            wait_for_resolver().unwrap(),
            0,
            "warm resolver {pid} exited before Quit"
        );

        let events = player.events();
        let (quit, finished) = mpsc::channel();
        thread::spawn(move || {
            drop(player);
            let _ = quit.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("player did not quit");

        // If Quit forgot to reap the child, Linux still kills it when the actor
        // thread exits. Reap it here before failing so the test leaves no zombie.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match wait_for_resolver() {
                Err(error) if error.raw_os_error() == Some(libc::ECHILD) => break,
                Ok(0) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Ok(0) => panic!("warm resolver {pid} was still running after Quit"),
                Ok(_) => panic!("Quit left warm resolver {pid} for the test to reap"),
                Err(error) => panic!("wait for warm resolver {pid}: {error}"),
            }
        }
        while let Ok(event) = events.try_recv() {
            if let PlayerEvent::Error { message, .. } = event {
                panic!("player shutdown: {message}");
            }
        }
    }

    /// A lookup server that answers every request: the page with visitor data,
    /// and a player response for the requested video.
    #[cfg(target_os = "linux")]
    fn counting_lookup() -> (native::Lookup, Arc<AtomicU64>) {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup =
            native::tests::lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let requests = Arc::new(AtomicU64::new(0));
        let served = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                served.fetch_add(1, Ordering::SeqCst);
                let mut input = BufReader::new(&stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    input.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                input.read_exact(&mut body).unwrap();
                let response = if line.starts_with("GET ") {
                    native::tests::homepage()
                } else {
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    let mut player = native::tests::fixture();
                    player["videoDetails"]["videoId"] = request["videoId"].clone();
                    player.to_string()
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        (lookup, requests)
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "count sample with libmpv and a local lookup server; streams fail to open without network"]
    fn measure_play_requests() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), false);
        let (lookup, requests) = counting_lookup();
        let player = Player::with_lookup(silent_options(), extractor, Some(lookup)).unwrap();
        // mpv refuses every stream URL at once, so no request leaves the machine.
        player
            .command(json!([
                "set_property",
                "stream-lavf-o",
                "protocol_whitelist=file"
            ]))
            .unwrap();
        let wait_for = |step: &str, predicate: &dyn Fn(&PlayerEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            assert!(
                events_until(&player, deadline, Duration::from_millis(5))
                    .any(|event| predicate(&event)),
                "{step}: the player never got there"
            );
        };
        // Requests from Play until mpv was asked to open the stream and failed.
        let count_play = |video_id: &str| {
            let before = requests.load(Ordering::SeqCst);
            let id = player
                .play(video_id, "Requests", PlayOptions::default())
                .unwrap();
            wait_for(
                video_id,
                &|event| matches!(event, PlayerEvent::Error { track_id: Some(track), .. } if *track == id),
            );
            requests.load(Ordering::SeqCst) - before
        };
        let unprepared_cold = count_play("aaaaaaaaaaa");
        let unprepared_warm = count_play("bbbbbbbbbbb");
        // As for Next: the following song is prepared while one plays.
        let path = silent_audio(directory.path(), 30);
        let playing = play_file(&player, &path, "Silence", PlayOptions::default()).unwrap();
        wait_for(
            "local file",
            &|event| matches!(event, PlayerEvent::Started { track_id, .. } if *track_id == playing),
        );
        player
            .prepare_next(Some("ccccccccccc"), PlayOptions::default())
            .unwrap();
        wait_for(
            "preparation",
            &|event| matches!(event, PlayerEvent::Prepared { video_id } if video_id == "ccccccccccc"),
        );
        let prepared = count_play("ccccccccccc");
        println!(
            "play_requests {}",
            json!({
                "prepared_play_requests": prepared,
                "cold_play_requests": unprepared_cold,
                "warm_play_requests": unprepared_warm,
            })
        );
    }

    fn silent_mpv(directory: &Path) -> Result<(MpvCore, MpvConnection)> {
        let path = ipc_path(directory)?;
        let options = silent_options();
        let core = MpvCore::new(&options, &path)?;
        let socket = core.connect(&path, false)?;
        Ok((core, socket))
    }

    #[test]
    #[ignore = "requires libmpv; no network, display or audio"]
    fn mpv_shutdown_wakes_the_player_without_socket_readiness() -> Result<()> {
        use crate::os::{AsWaitable, wait_readable};

        let directory = tempfile::tempdir()?;
        let (mut core, mut connection) = silent_mpv(directory.path())?;
        let wake = Arc::new(Waker::new()?);
        core.wake_on_events(&wake);
        wake.drain()?;
        core.poll_events()?;

        connection.command(json!(["quit"]), None)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let [ready] = wait_readable([Some(wake.as_waitable())], Some(deadline))?;
            assert!(ready, "mpv did not wake the player on shutdown");
            wake.drain()?;
            if core.poll_events().is_err() {
                return Ok(());
            }
        }
    }

    #[test]
    #[ignore = "requires libmpv with a PNG encoder; offline with null video and audio outputs"]
    fn high_resolution_video_shows_captions_only_during_the_cue() -> Result<()> {
        use super::mpv::PlaybackState;

        let dir = tempfile::tempdir()?;
        let (_core, mut socket) = silent_mpv(dir.path())?;
        for (name, value) in [("vo", "null"), ("vid", "auto")] {
            socket.request(json!(["set_property", name, value]), |_| {})?;
        }
        // Read the first frame after a load or exact seek. A command reply alone
        // can arrive before the requested frame is ready to capture.
        let present = |socket: &mut MpvConnection, command, capture: Option<&Path>| -> Result<()> {
            socket.command(command, None)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while socket.read_message(deadline)?["event"] != "playback-restart" {}
            if let Some(path) = capture {
                socket.request(json!(["screenshot-to-file", path, "subtitles"]), |_| {})?;
            }
            Ok(())
        };
        let captions = dir.path().join("english.vtt");
        fs::write(
            &captions,
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHIGH RESOLUTION\n",
        )?;
        let image = dir.path().join("frame.png");
        for height in [720, 1080, 1440] {
            let width = height * 16 / 9;
            let video = dir.path().join(format!("clip-{height}.y4m"));
            let mut file = File::create(&video)?;
            writeln!(file, "YUV4MPEG2 W{width} H{height} F1:1 Ip A1:1 C420jpeg")?;
            for luma in [40, 72, 104] {
                file.write_all(b"FRAME\n")?;
                file.write_all(&vec![luma; width * height])?;
                file.write_all(&vec![128; width * height / 2])?;
            }
            drop(file);
            let options = PlayOptions {
                paused: true,
                ..Default::default()
            };
            let load = load_command(video.to_str().unwrap(), "Cue test", 0., options);
            present(&mut socket, load, None)?;
            let mut state = PlaybackState {
                loaded: true,
                current: Some(1),
                desired: Some(1),
                captions: [(
                    1,
                    native::ResolvedCaptions::single(captions.to_str().unwrap()),
                )]
                .into(),
                ..Default::default()
            };
            for (second, enabled) in [(0, true), (1, false), (1, true), (1, false), (2, true)] {
                state.captions_enabled = enabled;
                state.apply_captions(&mut socket)?;
                if second == 0 {
                    // The first seek can finish before mpv has opened the VTT.
                    let (id, _) = state
                        .caption_request
                        .as_ref()
                        .expect("CC must start a subtitle load")
                        .clone();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        let reply = socket.read_message(deadline)?;
                        if reply["request_id"] == id {
                            assert_eq!(reply["error"], "success", "{reply}");
                            break;
                        }
                    }
                }
                present(
                    &mut socket,
                    json!(["seek", second, "absolute+exact"]),
                    Some(&image),
                )?;
                let pixels = image::open(&image)?.to_rgb8();
                assert_eq!(pixels.dimensions(), (width as u32, height as u32));
                // Three grey frames, with white lettering only on the middle frame.
                let grey = [28i16, 65, 102][second];
                assert!((i16::from(pixels.get_pixel(4, 4)[0]) - grey).abs() <= 4);
                let letters = pixels
                    .rows()
                    .skip(height * 3 / 4)
                    .flatten()
                    .filter(|p| p[0] > 200)
                    .count();
                if enabled && second == 1 {
                    assert!(
                        letters > 100,
                        "{height}p cue is missing ({letters} white pixels)"
                    );
                } else {
                    assert_eq!(letters, 0, "{height}p unexpected caption at {second}s");
                }
            }
        }
        Ok(())
    }

    fn red_video(path: &Path, fps: u32, seconds: u32) -> Result<()> {
        let mut file = File::create(path)?;
        writeln!(file, "YUV4MPEG2 W64 H64 F{fps}:1 Ip A1:1 C444")?;
        for _ in 0..fps * seconds {
            file.write_all(b"FRAME\n")?;
            for level in [81, 90, 240] {
                file.write_all(&[level; 64 * 64])?;
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires libmpv; offline, drawn off screen"]
    fn draws_video_with_the_installed_libmpv() -> Result<()> {
        // A libmpv without the Direct3D 11 renderer still plays audio, so without this a
        // new DLL could take every music video away.
        let directory = tempfile::tempdir()?;
        let clip = directory.path().join("red.y4m");
        red_video(&clip, 1, 1)?;

        let (core, mut socket) = silent_mpv(directory.path())?;
        let [blue, green, red, _] = crate::video::draw_first_frame(core.handle.as_ptr(), || {
            for (name, value) in [("vo", "libmpv"), ("vid", "auto")] {
                socket.request(json!(["set_property", name, value]), |_| {})?;
            }
            let options = PlayOptions {
                paused: true,
                ..Default::default()
            };
            let path = clip.to_str().context("the test path is not Unicode")?;
            socket.command(load_command(path, "Red", 0., options), None)
        })?;
        assert!(
            red > 200 && green < 60 && blue < 60,
            "drew {red}, {green}, {blue}"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires libmpv; uses local silent audio, null audio and no network"]
    fn plays_with_the_installed_libmpv() {
        // Release builds run this in each distribution the packages target,
        // against its own libmpv, so options and commands from newer mpv
        // releases cannot break playback there. It uses the player's own
        // startup options and load commands, then reads back what mpv applied.
        let directory = tempfile::tempdir().unwrap();
        // The 8 kHz clips used for timing cannot exercise the 8 and 16 kHz equalizer bands.
        let path = silent_audio_at_rate(directory.path(), 5, 48_000)
            .to_string_lossy()
            .into_owned();
        let (_core, mut socket) = silent_mpv(directory.path()).unwrap();
        let mut next_id = 0;
        let mut request = |command: Value| {
            next_id += 1;
            socket.command(command, Some(next_id)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let reply = socket.read_message(deadline).unwrap();
                if reply["request_id"] == next_id {
                    break reply;
                }
            }
        };
        let options = PlayOptions {
            start: 2.5,
            paused: true,
            ..Default::default()
        };
        let reply = request(load_command(&path, "Synthetic silence", -2.29, options));
        assert_eq!(reply["error"], "success", "{reply}");
        let mut next = load_command(&path, "Prepared silence", 0., PlayOptions::default());
        next["flags"] = json!("append");
        let reply = request(next);
        assert_eq!(reply["error"], "success", "{reply}");

        let deadline = Instant::now() + Duration::from_secs(10);
        let position = loop {
            let reply = request(json!(["get_property", "time-pos"]));
            if let Some(seconds) = reply["data"].as_f64() {
                break seconds;
            }
            assert!(Instant::now() < deadline, "the local file never loaded");
            thread::sleep(Duration::from_millis(20));
        };
        let version = request(json!(["get_property", "mpv-version"]))["data"].clone();
        assert!(
            (position - 2.5).abs() < 0.1,
            "{version}: started at {position}"
        );
        assert_eq!(
            request(json!(["get_property", "pause"]))["data"],
            true,
            "{version}"
        );
        for equalizer in Equalizer::ALL {
            let reply = request(json!(["af", "set", equalizer.filter()]));
            assert_eq!(reply["error"], "success", "{version}: {equalizer:?}");
        }
        assert_eq!(
            request(json!(["get_property", "media-title"]))["data"],
            "Synthetic silence",
            "{version}"
        );
        assert_eq!(
            request(json!(["get_property", "playlist-count"]))["data"],
            2,
            "{version}"
        );
        // mpv 0.37 has no volume-gain and plays unlevelled; any release that
        // has it must apply the per-file value.
        let levelled =
            request(json!(["get_property", "option-info/volume-gain/name"]))["error"] == "success";
        if levelled {
            let gain = request(json!(["get_property", "volume-gain"]))["data"].clone();
            assert!(
                gain.as_f64().is_some_and(|gain| (gain + 2.29).abs() < 1e-6),
                "{version}: volume-gain {gain}"
            );
        }
        // Each built-in script runs its own Lua VM, and the player has no use
        // for any of them. Releases name their switches differently, so ask
        // this player's mpv: it refuses a message to a script it didn't start.
        for script in [
            "osc",
            "ytdl_hook",
            "stats",
            "console",
            "auto_profiles",
            "select",
            "positioning",
            "commands",
            "context_menu",
        ] {
            let reply = request(json!(["script-message-to", script, "ping"]));
            assert_ne!(reply["error"], "success", "{version} started {script}");
        }
        let loudness = if levelled { "applied" } else { "unsupported" };
        eprintln!("{version}: start, pause, title and append applied; loudness {loudness}");
    }

    #[test]
    #[ignore = "requires libmpv 0.42 or FFmpeg 8.1; loopback HTTP, silent audio and null audio output"]
    fn reads_long_streams_in_parts_with_the_installed_libmpv() -> Result<()> {
        use std::{
            io::{BufRead, BufReader},
            net::{Ipv4Addr, TcpListener, TcpStream},
            sync::mpsc,
        };

        const PART: usize = 10_000_000;
        let directory = tempfile::tempdir()?;
        let media: Arc<[u8]> =
            fs::read(silent_audio_at_rate(directory.path(), 130, 48_000))?.into();
        assert!(media.len() > PART);
        // mpv 0.42 downloads with curl, and FFmpeg when that is off or missing.
        for curl in ["yes", "no"] {
            let (_core, mut socket) = silent_mpv(directory.path())?;
            socket.command(json!(["set_property", "curl-enabled", curl]), None)?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let url = format!("http://{}/silence.wav", listener.local_addr()?);
            let (sender, ranges) = mpsc::channel();
            let served = media.clone();
            let serve = move |stream: TcpStream| -> Result<()> {
                let last = served.len() - 1;
                let mut requests = BufReader::new(stream.try_clone()?);
                let mut stream = stream;
                let mut line = String::new();
                while requests.read_line(&mut line)? > 0 {
                    line.make_ascii_lowercase();
                    if let Some((start, end)) = line
                        .strip_prefix("range: bytes=")
                        .and_then(|range| range.trim_end().split_once('-'))
                    {
                        let start: usize = start.parse()?;
                        let end = end.parse().unwrap_or(last).min(last);
                        sender.send((start, end))?;
                        write!(
                            stream,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                            served.len(),
                            end - start + 1
                        )?;
                        stream.write_all(&served[start..=end])?;
                    }
                    line.clear();
                }
                Ok(())
            };
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let serve = serve.clone();
                    // mpv drops a connection to start reading elsewhere.
                    thread::spawn(move || serve(stream.unwrap()).ok());
                }
            });
            socket.command(
                load_command(&url, "Long silence", 0., PlayOptions::default()),
                None,
            )?;
            loop {
                let (start, end) = ranges
                    .recv_timeout(Duration::from_secs(10))
                    .context("mpv stopped before the end of the stream")?;
                assert!(end - start < PART, "curl {curl}: asked for {start}-{end}");
                if end == media.len() - 1 {
                    break;
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires libmpv, loopback TLS and a public Google audio sample; null audio output"]
    fn verifies_https_with_the_installed_libmpv() -> Result<()> {
        use rustls::{
            ServerConfig, ServerConnection, StreamOwned,
            pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        };
        use std::{
            io::{BufRead, BufReader, ErrorKind, Read},
            net::{Ipv4Addr, TcpListener},
            sync::Arc,
        };

        let directory = tempfile::tempdir()?;
        let media = fs::read(silent_audio(directory.path(), 5))?;
        let (_core, mut socket) = silent_mpv(directory.path())?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        // This public fixture key is only for the self-signed loopback server.
        let cert =
            CertificateDer::from_pem_slice(include_bytes!("player/fixtures/loopback-cert.pem"))?;
        let key =
            PrivateKeyDer::from_pem_slice(include_bytes!("player/fixtures/loopback-key.pem"))?;
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?;
        let url = format!("https://{}/silence.wav", listener.local_addr()?);
        socket.command(
            load_command(&url, "Untrusted TLS", 0., PlayOptions::default()),
            None,
        )?;

        let deadline = Instant::now() + Duration::from_secs(10);
        let tcp = loop {
            match listener.accept() {
                Ok((tcp, _)) => break tcp,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error).context("mpv did not connect to the TLS fixture"),
            }
        };
        // Winsock inherits nonblocking mode from the listener.
        tcp.set_nonblocking(false)?;
        tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
        let tls = ServerConnection::new(Arc::new(config))?;
        let mut stream = BufReader::new(StreamOwned::new(tls, tcp));
        let mut request = String::new();
        // Some backends verify after the handshake and close before sending
        // HTTP. An alert or a disconnect are both valid ways to reject TLS.
        let sent_request = match stream.read_line(&mut request) {
            Ok(bytes) => bytes > 0,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::InvalidData
                        | ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                        | ErrorKind::BrokenPipe
                ) =>
            {
                false
            }
            Err(error) => return Err(error).context("Could not read from the loopback TLS peer"),
        };
        if sent_request {
            assert!(request.starts_with("GET /silence.wav "), "{request:?}");
            // Serve playable audio so a regression can reach file-loaded.
            for line in stream.by_ref().lines() {
                if line?.is_empty() {
                    break;
                }
            }
            let stream = stream.get_mut();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                media.len()
            )?;
            stream.write_all(&media)?;
            stream.flush()?;
        }
        drop(stream);
        drop(listener);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let event = socket.read_message(deadline)?;
            match event["event"].as_str() {
                Some("file-loaded") => panic!("mpv opened audio from an untrusted TLS peer"),
                Some("end-file") => {
                    assert_eq!(event["reason"], "error", "{event}");
                    break;
                }
                _ => {}
            }
        }
        assert!(!sent_request, "mpv sent HTTP to an untrusted TLS peer");
        eprintln!("mpv refused the self-signed HTTPS stream");

        // Signed googlevideo URLs expire and YouTube blocks guest extraction
        // on GitHub runners. This public sample checks the system trust store.
        let url = "https://actions.google.com/sounds/v1/alarms/alarm_clock.ogg";
        socket.command(
            load_command(url, "Trusted TLS", 0., PlayOptions::default()),
            None,
        )?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let event = socket.read_message(deadline)?;
            match event["event"].as_str() {
                Some("property-change") if event["name"] == "time-pos" => {
                    if event["data"].as_f64().is_some_and(|position| position > 0.) {
                        break;
                    }
                }
                Some("end-file") => {
                    panic!("mpv did not play publicly trusted HTTPS audio: {event}")
                }
                _ => {}
            }
        }
        eprintln!("mpv played publicly trusted HTTPS audio");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv; uses local silent audio, null audio and no network"]
    fn pausing_an_expired_stream_asks_for_a_reload_unless_mpv_buffered_it_to_the_end() {
        let directory = tempfile::tempdir().unwrap();
        // mpv reports the path it opened, so a local name can carry a lapsed expiry.
        let path = directory.path().join("silence?expire=1.wav");
        fs::rename(silent_audio(directory.path(), 120), &path).unwrap();
        let extractor = directory.path().join("extractor");
        write_executable(&extractor, "#!/bin/sh\necho 2026.12.12\n");
        let player = Player::with_extractor(silent_options(), extractor).unwrap();
        // The 1.9 MB file fits the default buffer but not a 64 KiB one.
        for (buffer, reload) in [("32MiB", false), ("64KiB", true)] {
            player
                .command(json!(["set_property", "demuxer-max-bytes", buffer]))
                .unwrap();
            let track_id =
                play_file(&player, &path, "Synthetic silence", PlayOptions::default()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !matches!(player.try_recv(), Some(PlayerEvent::Started { track_id: id, .. }) if id == track_id)
            {
                assert!(Instant::now() < deadline, "the local file did not start");
                thread::sleep(Duration::from_millis(5));
            }
            // Let mpv read ahead as far as its buffer allows before pausing.
            thread::sleep(Duration::from_millis(500));
            player.pause(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut requested = false;
            for event in events_until(&player, deadline, Duration::from_millis(5)) {
                match event {
                    PlayerEvent::StreamExpiring { track_id: id } if id == track_id => {
                        requested = true
                    }
                    PlayerEvent::Error { message, .. } => panic!("{message}"),
                    _ => {}
                }
            }
            assert_eq!(requested, reload, "buffer {buffer}");
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv; uses a synthetic extractor, local silent audio, null audio and no network"]
    fn streams_open_only_once_youtube_serves_them() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("song.test-stream.wav");
        fs::rename(silent_audio(directory.path(), 60), &path).unwrap();
        let calls = directory.path().join("calls");
        // As yt-dlp reports a pre-roll ad: "delayed…" streams open 4 s after
        // extraction, "served…" ones already have, the rest report nothing.
        let extractor = directory.path().join("extractor");
        write_executable(
            &extractor,
            format!(
                r#"#!/bin/sh
if [ "$3" = --version ]; then echo 2026.12.12; exit; fi
eval "url=\${{$#}}"
echo "$url" >> '{}'
case "$url" in
*v=delayed*) echo "available_at [] $(($(date +%s) + 4))" ;;
*v=served*) echo "available_at [$(($(date +%s) - 30))] NA" ;;
esac
printf 'file://%s\n' '{}'
"#,
                calls.display(),
                path.display()
            ),
        );
        let resolutions = || fs::read_to_string(&calls).map_or(0, |calls| calls.lines().count());
        let player = Player::with_extractor(silent_options(), extractor.clone()).unwrap();
        // Seconds from `since` until `id` plays, failing on any other track starting.
        let plays = |id: u64, since: Instant| {
            let deadline = since + Duration::from_secs(15);
            for event in events_until(&player, deadline, Duration::from_millis(5)) {
                match event {
                    PlayerEvent::Error { message, .. } => panic!("{message}"),
                    PlayerEvent::Started { track_id, .. } => {
                        assert_eq!(track_id, id, "a superseded stream opened")
                    }
                    PlayerEvent::Position { track_id, seconds }
                        if track_id == id && seconds > 0. =>
                    {
                        return since.elapsed().as_secs_f64();
                    }
                    _ => {}
                }
            }
            panic!("track {id} never played");
        };

        for video_id in ["servedaaaaa", "unreportedx"] {
            let clicked = Instant::now();
            let id = player
                .play(video_id, video_id, PlayOptions::default())
                .unwrap();
            assert!(plays(id, clicked) < 3., "{video_id} waited");
        }

        let clicked = Instant::now();
        let id = player
            .play("delayedaaaa", "Delayed", PlayOptions::default())
            .unwrap();
        assert!(plays(id, clicked) >= 2.9, "opened before YouTube serves it");

        // Skipping away during the wait must never open the earlier stream.
        let clicked = Instant::now();
        player
            .play("delayedbbbb", "Delayed", PlayOptions::default())
            .unwrap();
        while resolutions() < 4 {
            assert!(clicked.elapsed() < Duration::from_secs(5), "never resolved");
            thread::sleep(Duration::from_millis(5));
        }
        let skipped_to = player
            .play("unreportedy", "Next", PlayOptions::default())
            .unwrap();
        plays(skipped_to, Instant::now());
        let past_the_wait = clicked + Duration::from_secs(6);
        while Instant::now() < past_the_wait {
            plays(skipped_to, Instant::now());
        }

        // A prepared stream waits out what is left of its time too.
        player
            .prepare_next(Some("delayedcccc"), PlayOptions::default())
            .unwrap();
        let prepared_at = Instant::now();
        while resolutions() < 6 {
            assert!(
                prepared_at.elapsed() < Duration::from_secs(5),
                "never prepared"
            );
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(500));
        let id = player
            .play("delayedcccc", "Prepared", PlayOptions::default())
            .unwrap();
        assert!(
            plays(id, prepared_at) >= 2.9,
            "opened before YouTube serves it"
        );
        assert_eq!(resolutions(), 6, "Play resolved the prepared song again");
    }

    #[cfg(unix)]
    pub(crate) fn local_video_extractor(dir: &Path, id: &str) -> Result<PathBuf> {
        let seconds = 20;
        red_video(&dir.join(format!("{id}.test-stream.y4m")), 24, seconds)?;
        Ok(local_song_extractor(dir, &[(id, seconds)]))
    }

    #[cfg(unix)]
    pub(crate) fn local_song_extractor(dir: &Path, songs: &[(&str, u32)]) -> PathBuf {
        for (id, seconds) in songs {
            let path = dir.join(format!("{id}.test-stream.wav"));
            fs::rename(silent_audio(dir, *seconds), path).unwrap();
        }
        let extractor = dir.join("extractor");
        write_executable(
            &extractor,
            r#"#!/bin/sh
for url do :; done
id=${url##*=}
file="${0%/*}/$id.test-stream.wav"
[ -f "$file" ] || exit 1
echo "$id" >> "${0%/*}/calls"
video="${file%.wav}.y4m"
if [ -f "$video" ]; then printf 'file://%s\n' "$video"; fi
printf 'file://%s\n' "$file"
"#,
        );
        extractor
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv; uses a synthetic extractor, local silent audio, null audio and no network"]
    fn natural_eof_does_not_reappend_the_prepared_song() -> Result<()> {
        use std::os::fd::AsRawFd;

        let directory = tempfile::tempdir()?;
        // mpv quits when this IPC client closes. Keep both ends alive through Player::drop.
        let (query, peer) = crate::os::IpcStream::pair()?;
        query.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut query = MpvConnection::new(query);
        let (a, b, c) = ("aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc");
        let extractor = local_song_extractor(directory.path(), &[(a, 1), (b, 4), (c, 4)]);
        let player = Player::with_extractor(silent_options(), extractor)?;
        let wait_for = |stage: &str, predicate: &dyn Fn(&PlayerEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            events_until(&player, deadline, Duration::from_millis(5))
                .find(|event| match event {
                    PlayerEvent::Error { message, .. } => panic!("{stage}: {message}"),
                    event => predicate(event),
                })
                .unwrap_or_else(|| panic!("timed out waiting for {stage}"))
        };
        let a_id = player.play(
            a,
            "A",
            PlayOptions {
                paused: true,
                ..Default::default()
            },
        )?;
        player.prepare_next(Some(b), PlayOptions::default())?;
        wait_for(
            "B to be queued",
            &|event| matches!(event, PlayerEvent::Prepared { video_id } if video_id == b),
        );
        player.pause(false)?;
        wait_for(
            "A's EOF",
            &|event| matches!(event, PlayerEvent::Ended { track_id } if *track_id == a_id),
        );
        let PlayerEvent::Started { track_id: b_id, .. } = wait_for(
            "B's natural start",
            &|event| matches!(event, PlayerEvent::Started { track_id, .. } if *track_id != a_id),
        ) else {
            panic!("expected B to start");
        };
        wait_for(
            "B's initial duration",
            &|event| matches!(event, PlayerEvent::Duration { track_id, seconds } if *track_id == b_id && (seconds - 4.).abs() < 0.01),
        );
        player.pause(true)?;
        wait_for(
            "B to pause",
            &|event| matches!(event, PlayerEvent::Paused { track_id, paused: true } if *track_id == b_id),
        );

        // Attach the query client after the pause round trip so mpv processes
        // any earlier append from the actor before it can answer the query.
        player.command(json!([
            "set_property",
            "input-ipc-client",
            format!("fd://{}", peer.as_raw_fd())
        ]))?;
        let playlist = query.request(json!(["get_property", "playlist"]), |_| {})?;
        let filename = format!("/{b}.test-stream.wav");
        let copies = playlist
            .as_array()
            .context("mpv did not return a playlist")?
            .iter()
            .filter_map(|entry| entry["filename"].as_str())
            .filter(|path| path.ends_with(&filename))
            .count();
        assert_eq!(copies, 1, "mpv playlist before adopting B: {playlist}");

        assert_eq!(player.play(b, "B", PlayOptions::default())?, b_id);
        player.prepare_next(Some(c), PlayOptions::default())?;
        // The caller could miss metadata emitted before it adopted B.
        wait_for(
            "B's seekability after adoption",
            &|event| matches!(event, PlayerEvent::Seekable { track_id, seekable: true } if *track_id == b_id),
        );
        wait_for(
            "B's duration after adoption",
            &|event| matches!(event, PlayerEvent::Duration { track_id, seconds } if *track_id == b_id && (seconds - 4.).abs() < 0.01),
        );
        wait_for(
            "B to advance after adoption",
            &|event| matches!(event, PlayerEvent::Position { track_id, seconds } if *track_id == b_id && *seconds > 0.2),
        );
        wait_for(
            "B's EOF",
            &|event| matches!(event, PlayerEvent::Ended { track_id } if *track_id == b_id),
        );
        let c_id = player.play(c, "C", PlayOptions::default())?;
        wait_for(
            "C to advance",
            &|event| matches!(event, PlayerEvent::Position { track_id, seconds } if *track_id == c_id && *seconds > 0.2),
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv; uses a synthetic extractor, local silent audio, null audio and no network"]
    fn idle_player_plays_the_restored_song_from_its_preparation() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = local_song_extractor(directory.path(), &[("abcdefghijk", 60)]);
        let calls = directory.path().join("calls");
        let resolutions = || fs::read_to_string(&calls).map_or(0, |calls| calls.lines().count());
        // A new player each time, idle as at launch: the restored song from the
        // start, then one restored partway in.
        for (start, step) in [(0., "from the start"), (20., "resumed at 0:20")] {
            let player = Player::with_extractor(silent_options(), extractor.clone()).unwrap();
            let wait_for = |stage: &str, predicate: &dyn Fn(&PlayerEvent) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                assert!(
                    events_until(&player, deadline, Duration::from_millis(5)).any(|event| {
                        match event {
                            PlayerEvent::Error { message, .. } => {
                                panic!("{step}, {stage}: {message}")
                            }
                            event => predicate(&event),
                        }
                    }),
                    "{step}, {stage}: the player never got there"
                );
            };
            player
                .prepare_next(Some("abcdefghijk"), PlayOptions::default())
                .unwrap();
            wait_for("preparing", &|event| {
                matches!(event, PlayerEvent::Prepared { .. })
            });
            let prepared = resolutions();
            let id = player
                .play(
                    "abcdefghijk",
                    "Restored",
                    PlayOptions {
                        start,
                        ..Default::default()
                    },
                )
                .unwrap();
            wait_for("playing", &|event| {
                matches!(event, PlayerEvent::Position { track_id, seconds }
                    if *track_id == id && *seconds > start + 0.2)
            });
            assert_eq!(
                resolutions(),
                prepared,
                "{step}: Play resolved the song again"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires libmpv; uses a synthetic extractor, null audio and no network"]
    fn paused_actor_refreshes_expired_preparation_and_writes_pending_seek() {
        let directory = tempfile::tempdir().unwrap();
        let path = silent_audio(directory.path(), 120);
        let extractor = directory.path().join("extractor");
        write_executable(
            &extractor,
            "#!/bin/sh\nif [ \"$3\" = --version ]; then echo 2026.12.12; exit; fi\nprintf 'https://rr1.googlevideo.com/audio?expire=%s\\n' \"$(($(date +%s) + 62))\"\n",
        );
        let player = Player::with_extractor(silent_options(), extractor).unwrap();
        player
            .command(json!(["set_property", "prefetch-playlist", false]))
            .unwrap();
        let track_id = play_file(
            &player,
            &path,
            "Synthetic silence",
            PlayOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
        let wait_for = |predicate: &dyn Fn(&PlayerEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            assert!(
                events_until(&player, deadline, Duration::from_millis(5)).any(
                    |event| match event {
                        PlayerEvent::Error { message, .. } => panic!("{message}"),
                        event => predicate(&event),
                    }
                ),
                "paused actor did not finish pending work"
            );
        };
        wait_for(
            &|event| matches!(event, PlayerEvent::Started { track_id: id, paused: true, .. } if *id == track_id),
        );
        player
            .prepare_next(Some("abcdefghijk"), PlayOptions::default())
            .unwrap();
        wait_for(&|event| matches!(event, PlayerEvent::Prepared { .. }));
        let start = Instant::now();
        wait_for(&|event| matches!(event, PlayerEvent::Prepared { .. }));
        assert!(
            start.elapsed() > Duration::from_millis(800),
            "unexpired streams must stay prepared"
        );
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "expiry must trigger re-preparation"
        );
        let revision = player.seek(track_id, 30.).unwrap();
        wait_for(&|event| {
            matches!(event, PlayerEvent::SeekFinished { revision: current, result: Ok(seconds), .. }
            if *current == revision && (29.9..30.1).contains(seconds))
        });
    }

    #[test]
    #[ignore = "requires installed mpv and yt-dlp; uses only private synthetic local audio"]
    fn local_seek_completion_handles_rapid_no_op_and_end_of_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = silent_audio(directory.path(), 120);
        let player = Player::new(PlayerOptions {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        let track_id = play_file(
            &player,
            &path,
            "Synthetic silence",
            PlayOptions {
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
        let opening = player.seek(track_id, 5.).unwrap();
        let wait_for = |predicate: &dyn Fn(&PlayerEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            events_until(&player, deadline, Duration::from_millis(10))
                .find(|event| match event {
                    event if predicate(event) => true,
                    PlayerEvent::Error { message, .. } => panic!("{message}"),
                    _ => false,
                })
                .expect("mpv did not complete the synthetic seek boundary")
        };
        wait_for(
            &|event| matches!(event,PlayerEvent::Started{track_id:id,paused:true,..} if *id == track_id),
        );
        let event = wait_for(
            &|event| matches!(event,PlayerEvent::SeekFinished{revision:id,..} if *id == opening),
        );
        assert!(
            matches!(event,PlayerEvent::SeekFinished{result:Ok(seconds),..} if (4.9..5.1).contains(&seconds))
        );
        player.seek(track_id, 10.).unwrap();
        let revision = player.seek(track_id, 50.).unwrap();
        let event = wait_for(
            &|event| matches!(event,PlayerEvent::SeekFinished{revision:id,..} if *id == revision),
        );
        assert!(
            matches!(event,PlayerEvent::SeekFinished{result:Ok(seconds),..} if (49.9..50.1).contains(&seconds))
        );
        let revision = player.seek(track_id, 50.).unwrap();
        let event = wait_for(
            &|event| matches!(event,PlayerEvent::SeekFinished{revision:id,..} if *id == revision),
        );
        assert!(
            matches!(event,PlayerEvent::SeekFinished{result:Ok(seconds),..} if (49.9..50.1).contains(&seconds))
        );
        let revision = player.seek(track_id, 500.).unwrap();
        wait_for(
            &|event| matches!(event,PlayerEvent::SeekFinished{revision:id,..} if *id == revision),
        );
        wait_for(&|event| matches!(event,PlayerEvent::Ended{track_id:id} if *id == track_id));
        let revision = player.seek(track_id, 10.).unwrap();
        let event = wait_for(
            &|event| matches!(event,PlayerEvent::SeekFinished{revision:id,..} if *id == revision),
        );
        assert!(matches!(
            event,
            PlayerEvent::SeekFinished { result: Err(_), .. }
        ));
    }

    #[test]
    #[ignore = "requires mpv, yt-dlp, and network access"]
    fn live_playback() {
        let player = Player::new(PlayerOptions {
            audio_output: Some("null".into()),
            ..Default::default()
        })
        .unwrap();
        let id = player
            .play(
                "csILUDfmtqM",
                "Khruangbin - Hold Me Up",
                PlayOptions::default(),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(55);
        let mut started = false;
        let mut progressed = false;
        for event in events_until(&player, deadline, Duration::from_millis(50)) {
            println!("{event:?}");
            match event {
                PlayerEvent::Started {
                    track_id,
                    paused: false,
                    ..
                } if track_id == id => started = true,
                PlayerEvent::Position { track_id, seconds } if track_id == id && seconds > 1. => {
                    progressed = true;
                    break;
                }
                PlayerEvent::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
        assert!(started && progressed, "stream must begin and progress");
        let speed = PlaybackSpeed::try_from(1.5).unwrap();
        player.set_speed(speed).unwrap();
        player.pause(true).unwrap();
        let seek_revision = player.seek(id, 30.).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut paused = false;
        let mut sought = false;
        let mut sped_up = false;
        while Instant::now() < deadline && !(paused && sought && sped_up) {
            match player.try_recv() {
                Some(PlayerEvent::Paused { paused: true, .. }) => paused = true,
                Some(PlayerEvent::SeekFinished {
                    track_id,
                    revision,
                    result,
                }) if track_id == id && revision == seek_revision => {
                    assert!(result.unwrap() >= 29.);
                    sought = true;
                }
                Some(PlayerEvent::Speed(value)) if value == speed => sped_up = true,
                _ => thread::sleep(Duration::from_millis(50)),
            }
        }
        assert!(
            paused && sought && sped_up,
            "pause, seek and playback speed must reach mpv"
        );

        let replacement = player
            .play(
                "csILUDfmtqM",
                "Khruangbin - Hold Me Up",
                PlayOptions {
                    video: None,
                    quality: AudioQuality::Low,
                    start: 30.,
                    paused: true,
                    full_lookup: false,
                },
            )
            .unwrap();
        assert_ne!(replacement, id);
        let deadline = Instant::now() + Duration::from_secs(55);
        let mut resumed_paused = false;
        let mut resumed_position = false;
        while Instant::now() < deadline && !(resumed_paused && resumed_position) {
            match player.try_recv() {
                Some(event) => {
                    println!("{event:?}");
                    match event {
                        PlayerEvent::Started {
                            track_id, paused, ..
                        } if track_id == replacement => {
                            assert!(paused, "quality reload must retain pause");
                            resumed_paused = true;
                        }
                        PlayerEvent::Position { track_id, seconds } if track_id == replacement => {
                            assert!(
                                (29.5..30.5).contains(&seconds),
                                "reload must resume at 30 seconds"
                            );
                            resumed_position = true;
                        }
                        PlayerEvent::Ended { track_id } if track_id == replacement => {
                            panic!("quality reload ended prematurely")
                        }
                        PlayerEvent::Error { message, .. } => panic!("{message}"),
                        _ => {}
                    }
                }
                None => thread::sleep(Duration::from_millis(50)),
            }
        }
        assert!(
            resumed_paused && resumed_position,
            "quality reload must start paused at its saved position"
        );
        thread::sleep(Duration::from_millis(600));
        while let Some(event) = player.try_recv() {
            match event {
                PlayerEvent::Position { track_id, seconds } if track_id == replacement => {
                    assert!(
                        (29.5..30.5).contains(&seconds),
                        "paused reload must not advance"
                    );
                }
                PlayerEvent::Paused { track_id, paused } if track_id == replacement => {
                    assert!(paused)
                }
                PlayerEvent::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
        // A no-op pause still confirms, then external media controls can unpause.
        player.pause(true).unwrap();
        player
            .command(json!(["set_property", "pause", false]))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut unpaused = false;
        let mut resumed_progress = false;
        while Instant::now() < deadline && !(unpaused && resumed_progress) {
            match player.try_recv() {
                Some(PlayerEvent::Paused {
                    track_id,
                    paused: false,
                }) if track_id == replacement => unpaused = true,
                Some(PlayerEvent::Position { track_id, seconds })
                    if track_id == replacement && seconds > 31. =>
                {
                    resumed_progress = true
                }
                Some(PlayerEvent::Error { message, .. }) => panic!("{message}"),
                _ => thread::sleep(Duration::from_millis(50)),
            }
        }
        assert!(
            unpaused && resumed_progress,
            "quality reload must continue after unpausing"
        );
    }
}
