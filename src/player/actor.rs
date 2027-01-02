use super::mpv::{MpvConnection, MpvCore, PlaybackState, ReplyTag, VideoRecovery};
use super::native;
use super::stats::PlaybackStats;
use super::stream::{
    AgeRestricted, BotCheck, ConnectionFailed, NativeResolver, PreparedTarget, RecentStreams,
    ResolvedStream, ResolverLane, StreamKey, StreamResolver, stream_refresh_time,
};
use super::ytdlp::{
    ExtractorCredentials, account_credentials, account_playback_supported, write_account_extractor,
};
use super::{AudioQuality, PlayOptions, PlayerCommand, PlayerEvent, PlayerOptions, VideoQuality};
use crate::auth::PlaybackCredentials;
#[cfg(not(target_os = "macos"))]
use crate::auth::private_runtime;
#[cfg(target_os = "macos")]
use crate::auth::validate_private_runtime;
#[cfg(test)]
use crate::os::IpcStream;
use crate::os::{AsWaitable, Waitable, Waker, ipc_path, wait_readable};
use crate::video::NativeVideo;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant, SystemTime},
};

fn wait_for_player_events(
    socket: &impl AsWaitable,
    wake: &Waker,
    resolver: Option<Waitable>,
    deadline: Option<Instant>,
) -> Result<(bool, bool)> {
    let [socket_ready, woken, _] = wait_readable(
        [
            Some(socket.as_waitable()),
            Some(wake.as_waitable()),
            resolver,
        ],
        deadline,
    )
    .context("Could not wait for the player")?;
    if woken {
        wake.drain()
            .context("Could not read the player command wakeup")?;
    }
    Ok((socket_ready, woken))
}

#[cfg(test)]
pub(super) fn wait_for_player_input(
    socket: &impl AsWaitable,
    wake: &Waker,
    resolver: Option<Waitable>,
    deadline: Option<Instant>,
) -> Result<bool> {
    wait_for_player_events(socket, wake, resolver, deadline).map(|(socket_ready, _)| socket_ready)
}

struct AttachedVideo {
    /// An error stays put until the listener explicitly requests another surface.
    retried: bool,
    video: Arc<NativeVideo>,
    ready: bool,
    #[cfg(target_os = "macos")]
    source_size: Option<(i32, i32)>,
}

impl Drop for AttachedVideo {
    fn drop(&mut self) {
        self.video.stop();
    }
}

fn replace_playback_credentials(
    connection: &mut MpvConnection,
    current: &mut Option<ExtractorCredentials>,
    source: Option<PlaybackCredentials>,
    plugin_dir: &Path,
    state: &mut PlaybackState,
    events: &async_channel::Sender<PlayerEvent>,
) -> Result<()> {
    let next = source.map(|source| ExtractorCredentials {
        plugin_dir: plugin_dir.to_owned(),
        source,
    });
    connection.request(json!(["stop"]), |value| state.message(value, events))?;
    let client =
        connection.request(json!(["client_name"]), |value| state.message(value, events))?;
    let client = client
        .as_str()
        .context("mpv did not identify its IPC client")?;
    let marker = json!(["yt-music-credentials-stopped"]);
    let mut marker_seen = false;
    // mpv's stop clears the playlist on the core thread. A targeted message then
    // joins the same FIFO as start-file/end-file (mpv player/client.c), unlike IPC
    // replies. Consume it before trusting file_active: a start may still be queued.
    connection.request(json!(["script-message-to", client, marker[0]]), |value| {
        marker_seen |= value["event"] == "client-message" && value["args"] == marker;
        state.message(value, events);
    })?;
    // Drain the old file's events before accepting loads under the new identity.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker_seen || state.file_active {
        let value = connection.read_message(deadline)?;
        marker_seen |= value["event"] == "client-message" && value["args"] == marker;
        state.message(value, events);
    }
    *current = next;
    Ok(())
}

struct PendingPlay {
    target: PreparedTarget,
    title: String,
    options: PlayOptions,
    /// Resolved, and waiting until YouTube serves it.
    stream: Option<ResolvedStream>,
}

enum NextTrack {
    None,
    Resolving(PreparedTarget),
    Resolved {
        target: PreparedTarget,
        stream: ResolvedStream,
    },
    Appended {
        target: PreparedTarget,
        stream: ResolvedStream,
    },
    /// The connection dropped during its lookup, which runs again at `retry`.
    Unreachable {
        target: PreparedTarget,
        retry: Instant,
    },
}

const PREPARE_RETRY: Duration = Duration::from_secs(10);

impl NextTrack {
    fn resolving(&self) -> Option<&PreparedTarget> {
        match self {
            Self::Resolving(target) => Some(target),
            _ => None,
        }
    }

    fn resolved(&self) -> Option<(&PreparedTarget, &ResolvedStream)> {
        match self {
            Self::Resolved { target, stream } | Self::Appended { target, stream } => {
                Some((target, stream))
            }
            _ => None,
        }
    }

    fn matches_resolved(&self, track_id: u64, key: &StreamKey) -> bool {
        self.resolved()
            .is_some_and(|(target, stream)| target.track_id == track_id && stream.matches(key))
    }
}

enum AccountSupport {
    Unknown,
    Probing(std::thread::JoinHandle<Option<bool>>),
    Known(bool),
}

impl AccountSupport {
    fn start_probe(ytdlp: &Path) -> Self {
        let ytdlp = ytdlp.to_owned();
        match std::thread::Builder::new()
            .name("ytdlp-version".into())
            .spawn(move || account_playback_supported(&ytdlp))
        {
            Ok(handle) => Self::Probing(handle),
            Err(_) => Self::Unknown,
        }
    }

    /// The check made during launch may not finish while the computer is still busy, and the
    /// next one finds yt-dlp already in memory.
    fn supported(&mut self, ytdlp: &Path) -> bool {
        let supported = match std::mem::replace(self, Self::Unknown) {
            Self::Known(supported) => Some(supported),
            Self::Probing(handle) => handle
                .join()
                .unwrap_or(None)
                .or_else(|| account_playback_supported(ytdlp)),
            Self::Unknown => account_playback_supported(ytdlp),
        };
        if let Some(supported) = supported {
            *self = Self::Known(supported);
        }
        supported.unwrap_or(false)
    }
}

fn needs_eager_warm(signed_in: bool, quality: AudioQuality, video: Option<VideoQuality>) -> bool {
    video.is_some_and(VideoQuality::uses_full_resolver)
        || (signed_in && quality == AudioQuality::High)
}

fn playback_runtime(parent: &Path) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("yt-music-gpui-");
    // On Windows the folder inherits the private runtime's access instead.
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o700));
    builder
        .tempdir_in(parent)
        .context("Could not create the private playback directory")
}

pub(super) fn run(
    mut options: PlayerOptions,
    commands: Receiver<PlayerCommand>,
    wake: &Arc<Waker>,
    events: &async_channel::Sender<PlayerEvent>,
    ytdlp: &Path,
    lookup: Option<native::Lookup>,
    #[cfg(test)] test_socket: Option<IpcStream>,
) -> Result<()> {
    // mpv cannot bind a control socket path longer than 102 bytes on macOS,
    // and $TMPDIR can be far longer. /tmp is short and shared, so the folder
    // created there is checked to be ours alone before anything goes in it.
    #[cfg(target_os = "macos")]
    let runtime = {
        let runtime = playback_runtime(Path::new("/tmp"))?;
        validate_private_runtime(runtime.path())
            .context("Could not create a private playback directory in /tmp")?;
        runtime
    };
    #[cfg(not(target_os = "macos"))]
    let runtime = playback_runtime(&private_runtime()?)?;
    let socket_path = ipc_path(runtime.path())?;
    let plugin_dir = write_account_extractor(runtime.path())?;
    let mut account_supported = if options.check_account_at_startup && options.credentials.is_none()
    {
        AccountSupport::start_probe(ytdlp)
    } else {
        AccountSupport::Unknown
    };
    let mut account_notice = None;
    let credentials = account_credentials(
        options.credentials.take(),
        || account_supported.supported(ytdlp),
        false,
        &mut account_notice,
    )
    .map(|source| ExtractorCredentials {
        plugin_dir: plugin_dir.clone(),
        source,
    });
    let native = lookup.map(|lookup| NativeResolver::new(lookup, wake.clone()));
    let mut resolver = StreamResolver::new(ytdlp, credentials.as_ref(), native);
    if needs_eager_warm(
        credentials.is_some(),
        options.initial_quality,
        options.initial_video,
    ) {
        resolver.warm_up(credentials.as_ref());
    }
    // libmpv brings in its whole dependency tree, and loading it at launch
    // holds the dynamic loader while the window loads its GPU driver. The app
    // sends Load once startup settles, or its first play or preparation.
    let mut first = match commands.recv() {
        Ok(PlayerCommand::Quit) | Err(_) => {
            resolver.stop();
            return Ok(());
        }
        Ok(command) => Some(command),
    };
    // Destroy the core before removing the private runtime.
    let mut core = MpvCore::new(&options, &socket_path)?;
    core.wake_on_events(wake);
    #[cfg(test)]
    let connection = match test_socket {
        Some(socket) => MpvConnection::new(socket),
        None => core.connect(&socket_path, options.audio_device.is_some())?,
    };
    #[cfg(not(test))]
    let connection = core.connect(&socket_path, options.audio_device.is_some())?;
    let mut actor = Actor {
        state: PlaybackState {
            captions_enabled: options.captions,
            caption_language: options.caption_language,
            ..PlaybackState::default()
        },
        connection,
        video: None,
        paused_stream: None,
        current_stream: None,
        recent: RecentStreams::default(),
        stats: None,
        next: NextTrack::None,
        pending_play: None,
        looking_up: None,
        resolver,
        credentials,
        account_supported,
        account_warned: false,
        account_notice,
        quality: options.initial_quality,
        video_quality: options.initial_video,
        plugin_dir,
        wake,
        events,
        ytdlp,
    };
    let mut check_video_status = true;
    loop {
        loop {
            match first.take().map_or_else(|| commands.try_recv(), Ok) {
                Ok(PlayerCommand::Load) => {}
                Ok(PlayerCommand::Prepare(target)) => actor.prepare(target)?,
                Ok(PlayerCommand::LookUp(key)) => actor.look_up(key),
                Ok(PlayerCommand::Play {
                    track_id,
                    url,
                    title,
                    options,
                }) => actor.play(track_id, url, title, options)?,
                Ok(PlayerCommand::Pause(paused)) => {
                    actor.state.set_paused(paused, &mut actor.connection)?;
                }
                Ok(PlayerCommand::Captions(enabled)) => {
                    actor.state.captions_enabled = enabled;
                    actor.state.apply_captions(&mut actor.connection)?;
                }
                Ok(PlayerCommand::CaptionLanguage(language)) => {
                    actor.state.caption_language = language;
                    actor.state.apply_captions(&mut actor.connection)?;
                    if let Some(track_id) = actor.state.loaded_track() {
                        actor.state.emit_caption_tracks(track_id, actor.events);
                    }
                }
                Ok(PlayerCommand::FollowCue(cue)) => {
                    actor.state.cue = cue;
                }
                Ok(PlayerCommand::Stats(open)) => {
                    actor.stats = open.then(|| StatsPoll {
                        due: Instant::now(),
                        track: None,
                    });
                }
                Ok(PlayerCommand::Seek(request)) => actor.state.queue_seek(request, events),
                Ok(PlayerCommand::Speed(speed)) => {
                    actor.state.set_speed(speed, &mut actor.connection)?;
                }
                Ok(PlayerCommand::Json(command)) => actor.connection.command(command, None)?,
                Ok(PlayerCommand::Credentials { next, reply }) => {
                    actor.replace_credentials(next, reply)?
                }
                Ok(PlayerCommand::AttachVideo { video }) => actor.attach_video(&core, video),
                Ok(PlayerCommand::DetachVideo { video, reply }) => {
                    actor.detach_video(&video, reply)
                }
                Ok(PlayerCommand::Stop) => actor.stop()?,
                Ok(PlayerCommand::Quit) | Err(mpsc::TryRecvError::Disconnected) => {
                    actor.resolver.stop();
                    let _ = actor.connection.command(json!(["quit"]), None);
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        actor.load_resolved()?;
        actor.load_opened()?;
        actor.stop_after_failure()?;
        actor.append_prepared()?;
        actor.refresh_expired_preparation()?;
        actor.retry_preparation();
        actor.enable_video(check_video_status)?;
        check_video_status = false;
        actor.deliver_account_notice();
        let tick = core.poll_events()?;
        actor
            .state
            .sync_position_clock(&mut actor.connection, tick)?;
        actor.watch_paused_stream();
        actor.state.write_seek(&mut actor.connection)?;
        actor.stop_after_failure()?;
        actor.state.sync_loaded_file(&mut actor.connection)?;
        let stats_due = actor.read_stats()?;
        let trim_due = actor.release_video_memory();
        let video_due = actor.check_video()?;
        let sound_due = actor.reconnect_sound()?;
        let deadline = actor
            .resolver
            .deadline()
            .into_iter()
            .chain(actor.expiry())
            .chain(actor.opens_at())
            .chain(actor.preparation_retry())
            .chain(stats_due)
            .chain(trim_due)
            .chain(video_due)
            .chain(sound_due)
            .min();
        if actor.connection.has_message() {
            if actor.state.read_messages(&mut actor.connection, events)? {
                actor.clear_failed_playback();
            }
        } else {
            let (socket_ready, woken) =
                wait_for_player_events(&actor.connection, wake, actor.resolver.fd(), deadline)?;
            check_video_status |= woken;
            if socket_ready && actor.state.read_messages(&mut actor.connection, events)? {
                actor.clear_failed_playback();
            }
        }
    }
}

/// When Stats for nerds next reads mpv, and which track it last read.
struct StatsPoll {
    due: Instant,
    track: Option<u64>,
}

const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// What the actor loop keeps between iterations. Fields drop in declaration
/// order: the renderer before the resolver, and the resolver, which may hold
/// the account in a running extractor, before the credentials. `run` owns
/// `MpvCore` outside `Actor`, so `Actor` always drops before `core`.
struct Actor<'a> {
    state: PlaybackState,
    connection: MpvConnection,
    // Every actor exit frees the renderer before destroying the core.
    video: Option<AttachedVideo>,
    // The paused song and when its stream must be refreshed, once per pause.
    paused_stream: Option<(u64, Option<SystemTime>)>,
    // Keep the active stream for replays and expiry checks.
    current_stream: Option<ResolvedStream>,
    // For going back to a song without looking it up again.
    recent: RecentStreams,
    // Only while Stats for nerds is open.
    stats: Option<StatsPoll>,
    next: NextTrack,
    pending_play: Option<PendingPlay>,
    // A song being looked up before anything asks to play it. Playing or preparing ends it.
    looking_up: Option<PreparedTarget>,
    // Cancel/reap the resolver before credentials or the core can drop.
    resolver: StreamResolver,
    credentials: Option<ExtractorCredentials>,
    account_supported: AccountSupport,
    account_warned: bool,
    account_notice: Option<String>,
    quality: AudioQuality,
    video_quality: Option<VideoQuality>,
    plugin_dir: PathBuf,
    wake: &'a Arc<Waker>,
    events: &'a async_channel::Sender<PlayerEvent>,
    ytdlp: &'a Path,
}

impl Actor<'_> {
    fn clear_failed_playback(&mut self) {
        self.next = NextTrack::None;
        self.current_stream = None;
        // What failed one link, such as a new network address, can fail them all.
        self.recent.clear();
    }

    fn stop_after_failure(&mut self) -> Result<()> {
        if self.state.stop_after_failure(&mut self.connection)? {
            self.clear_failed_playback();
        }
        Ok(())
    }

    fn prepare(&mut self, mut target: Option<PreparedTarget>) -> Result<()> {
        if target
            .as_ref()
            .is_some_and(|target| self.next.matches_resolved(target.track_id, &target.key))
        {
            return Ok(());
        }
        if let Some(target) = &mut target {
            self.quality = target.key.quality;
            self.video_quality = target.key.video;
            target.lane = target.key.lane(true, self.credentials.is_some());
            target.preparing = true;
        }
        self.looking_up = None;
        let previous = std::mem::replace(&mut self.next, NextTrack::None);
        self.next = match (target, previous) {
            (
                Some(target),
                NextTrack::Resolved { stream, .. } | NextTrack::Appended { stream, .. },
            ) if stream.matches(&target.key) => NextTrack::Resolved { target, stream },
            (target, previous) => {
                self.keep_prepared(previous);
                target.map_or(NextTrack::None, NextTrack::Resolving)
            }
        };
        self.state.discard_upcoming();
        self.connection.command(json!(["playlist-clear"]), None)?;
        // A queue render can prepare the following song while Play is
        // resolving. Interactive playback keeps the single request slot.
        if self.pending_play.is_none() {
            if let Some(target) = self.next.resolving().cloned() {
                self.start_preparation(target);
            } else {
                self.resolver.cancel();
            }
        }
        Ok(())
    }

    /// Check after the current play resolves, including when Repeat One was on before Play.
    fn start_preparation(&mut self, target: PreparedTarget) {
        // A preparation can find better formats than a click.
        let key = &target.key;
        if target.lane == key.lane(false, self.credentials.is_some())
            && let Some(stream) = self.recent.take(key).or_else(|| {
                self.current_stream
                    .as_ref()
                    .filter(|stream| stream.can_repeat(key))
                    .cloned()
            })
        {
            self.resolver.cancel();
            self.next = NextTrack::Resolved { target, stream };
        } else {
            let _ = self.resolver.start(target, self.credentials.as_ref());
        }
    }

    fn look_up(&mut self, key: StreamKey) {
        let resolving = self.pending_play.is_some() || self.next.resolving().is_some();
        let known = [
            self.current_stream.as_ref(),
            self.next.resolved().map(|(_, stream)| stream),
        ]
        .into_iter()
        .flatten()
        .any(|stream| stream.plays_again(&key))
            || self.recent.contains(&key)
            || self
                .looking_up
                .as_ref()
                .is_some_and(|target| target.key == key);
        let lane = key.lane(false, self.credentials.is_some());
        if resolving || known || lane == ResolverLane::Full {
            return;
        }
        let target = PreparedTarget {
            lane,
            key,
            track_id: 0,
            start: 0.,
            preparing: false,
        };
        self.looking_up = self
            .resolver
            .start(target.clone(), self.credentials.as_ref())
            .is_ok()
            .then_some(target);
    }

    /// Whether YouTube holds a prepared stream for an ad so long that a click's own lookup,
    /// whose streams have no hold, plays the song sooner.
    fn lookup_beats_hold(&self, stream: &ResolvedStream) -> bool {
        stream
            .opens_at()
            .is_some_and(|opens| opens > Instant::now() + Duration::from_secs(1))
            && stream.key.lane(false, self.credentials.is_some()) == ResolverLane::Fast
            && self
                .resolver
                .native
                .as_ref()
                .is_some_and(|native| !native.lookup.is_paused())
    }

    fn keep_prepared(&mut self, next: NextTrack) {
        if let NextTrack::Resolved { stream, .. } | NextTrack::Appended { stream, .. } = next {
            self.recent.keep(stream);
        }
    }

    fn play(
        &mut self,
        track_id: u64,
        url: String,
        title: String,
        options: PlayOptions,
    ) -> Result<()> {
        // The next paint detaches the renderer. Stop requesting frames before
        // loadfile so mpv doesn't wait for a final frame during teardown.
        if options.video.is_none() && self.video.as_ref().is_some_and(|video| video.ready) {
            self.disable_video_track()?;
        }
        self.quality = options.quality;
        self.video_quality = options.video;
        let key = StreamKey {
            url: url.clone(),
            quality: options.quality,
            video: options.video,
        };
        self.looking_up = None;
        let pending_play = self.pending_play.take();
        let same_url = pending_play
            .as_ref()
            .is_some_and(|play| play.target.key.url == key.url)
            || self
                .current_stream
                .as_ref()
                .is_some_and(|stream| stream.key.url == key.url);
        let pending_stream = pending_play.and_then(|play| play.stream);
        let current_stream = self.current_stream.take();
        // A reload that skips the fast lookup must not get its stream back.
        // Any other play of the prepared song, such as resuming the restored
        // song partway in, loads the prepared stream under its own ID.
        let (resolved, was_appended) = match std::mem::replace(&mut self.next, NextTrack::None) {
            NextTrack::Resolved { target, stream }
                if stream.matches(&key)
                    && (target.track_id == track_id || !options.full_lookup) =>
            {
                (Some((target, stream)), false)
            }
            NextTrack::Appended { target, stream }
                if stream.matches(&key)
                    && (target.track_id == track_id || !options.full_lookup) =>
            {
                (Some((target, stream)), true)
            }
            NextTrack::Resolved { target, stream } | NextTrack::Appended { target, stream }
                if same_url
                    && target.key.quality == options.quality
                    && target.key.video == options.video =>
            {
                // Reloading the current song keeps the already-resolved next song.
                // Demote Appended -> Resolved because loadfile replace clears mpv's playlist.
                self.next = NextTrack::Resolved { target, stream };
                (None, false)
            }
            next => {
                self.keep_prepared(next);
                (None, false)
            }
        };
        // Between end-file and start-file mpv is already switching tracks. Replacing
        // the queued entry here drops the previous song's buffered ending.
        let state = &mut self.state;
        let prefetched = was_appended
            && resolved.as_ref().is_some_and(|(target, _)| {
                target.track_id == track_id && (options.start - target.start).abs() < 0.01
            })
            && (state.advancing_to == Some(track_id)
                || (state.file_active && state.entries.values().any(|entry| *entry == track_id)));
        let already_restarted = prefetched && state.restarted && state.current == Some(track_id);
        state.invalidate_seeks();
        state.restarted = already_restarted;
        state.start = options.start;
        state.set_desired(Some(track_id));
        state.discard_upcoming();
        if prefetched {
            if let Some(stream) = current_stream {
                self.recent.keep(stream);
            }
            if let Some((_, stream)) = resolved {
                self.current_stream = Some(stream);
            }
            self.resolver.cancel();
            if state.file_active && state.current != Some(track_id) {
                // mpv may have reached this last prepared entry before
                // its start-file event reaches us. Weak leaves it playing.
                self.connection
                    .command(json!(["playlist-next", "weak"]), None)?;
            } else if state.loaded_track() == Some(track_id) {
                // Adoption must refresh metadata even if file-loaded preceded Play,
                // without re-adding captions to the already-loaded file.
                state.metadata_requested = false;
                // EOF may have transitioned before the UI consumed Ended.
                let _ = self.events.send_blocking(PlayerEvent::Started {
                    track_id,
                    paused: options.paused,
                    captions: state.captions.contains_key(&track_id),
                    live: state.live.contains(&track_id),
                });
                state.emit_caption_tracks(track_id, self.events);
                if state.buffering {
                    let _ = self.events.send_blocking(PlayerEvent::Buffering {
                        track_id,
                        buffering: true,
                    });
                }
            }
            return state.set_paused(options.paused, &mut self.connection);
        }
        state.pause_after_load(options.paused);
        state.replace_entry(track_id);
        #[cfg(test)]
        if Path::new(&url).is_absolute() {
            self.resolver.cancel();
            return self.connection.command(
                super::mpv::load_command(&url, &title, 0., options),
                Some(track_id.try_into()?),
            );
        }
        if options.full_lookup
            && let Some(native) = &self.resolver.native
        {
            native.lookup.replace_visitor();
        }
        let target = PreparedTarget {
            lane: if options.full_lookup {
                ResolverLane::Retry
            } else {
                key.lane(false, self.credentials.is_some())
            },
            key: key.clone(),
            track_id,
            start: options.start,
            preparing: false,
        };
        // Reuse an already-resolved stream: from next preparation (e.g. append
        // ack still queued on Next), or from the current or pending play.
        let mut reusable = resolved
            .map(|(_, stream)| stream)
            .filter(|stream| !self.lookup_beats_hold(stream));
        for stream in [pending_stream, current_stream].into_iter().flatten() {
            if reusable.is_none() && !options.full_lookup && stream.plays_again(&key) {
                reusable = Some(stream);
            } else {
                self.recent.keep(stream);
            }
        }
        if options.full_lookup {
            self.recent.forget(&key);
        } else if reusable.is_none() {
            reusable = self
                .recent
                .take(&key)
                .filter(|stream| !self.lookup_beats_hold(stream));
        }
        // Skip ["stop"] when loadfile replace will run immediately so mpv does not
        // tear down and reopen the audio output between tracks.
        if !reusable
            .as_ref()
            .is_some_and(|stream| stream.opens_at().is_none())
        {
            self.connection.command(json!(["stop"]), None)?;
        }
        if let Some(stream) = reusable {
            self.resolver.cancel();
            self.pending_play = Some(PendingPlay {
                target,
                title,
                options,
                stream: Some(stream),
            });
            return self.load_opened();
        }
        self.pending_play = Some(PendingPlay {
            target: target.clone(),
            title,
            options,
            stream: None,
        });
        if let Err(error) = self.resolver.start(target, self.credentials.as_ref()) {
            self.pending_play = None;
            stream_error(track_id, &error, self.events);
        }
        Ok(())
    }

    fn replace_credentials(
        &mut self,
        next: Option<PlaybackCredentials>,
        reply: async_channel::Sender<Result<(), String>>,
    ) -> Result<()> {
        // Reap even an idle resolver: it holds the old account in memory.
        self.resolver.stop();
        self.looking_up = None;
        self.pending_play = None;
        self.current_stream = None;
        self.recent.clear();
        self.next = NextTrack::None;
        self.state.discard_upcoming();
        let ytdlp = self.ytdlp;
        let next = account_credentials(
            next,
            || self.account_supported.supported(ytdlp),
            self.account_warned,
            &mut self.account_notice,
        );
        self.state.invalidate_seeks();
        self.state.set_desired(None);
        let result = replace_playback_credentials(
            &mut self.connection,
            &mut self.credentials,
            next,
            &self.plugin_dir,
            &mut self.state,
            self.events,
        );
        if result.is_ok() {
            let native = self.resolver.native.take();
            if let Some(native) = &native {
                native.lookup.reset();
            }
            self.resolver = StreamResolver::new(self.ytdlp, self.credentials.as_ref(), native);
            if needs_eager_warm(self.credentials.is_some(), self.quality, self.video_quality) {
                self.resolver.warm_up(self.credentials.as_ref());
            }
        }
        let _ = reply.send_blocking(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|error| format!("{error:#}")),
        );
        result
    }

    fn attach_video(&mut self, core: &MpvCore, next: Arc<NativeVideo>) {
        let result: Result<()> = (|| {
            ensure!(self.video.is_none(), "A video surface is already attached");
            next.start(core.handle.as_ptr(), self.wake)?;
            #[cfg(target_os = "macos")]
            let source_size = {
                let size = self.state.video_source_size;
                if let Some((width, height)) = size {
                    next.set_source_size(width, height);
                }
                size
            };
            let attached = AttachedVideo {
                retried: false,
                video: next,
                ready: false,
                #[cfg(target_os = "macos")]
                source_size,
            };
            self.video = Some(attached);
            Ok(())
        })();
        if let Err(error) = result {
            let _ = self.events.send_blocking(PlayerEvent::VideoError {
                message: format!("{error:#}"),
            });
        }
        let _ = self.events.send_blocking(PlayerEvent::VideoChanged);
    }

    fn detach_video(&mut self, current: &Arc<NativeVideo>, reply: async_channel::Sender<()>) {
        if self
            .video
            .as_ref()
            .is_some_and(|video| Arc::ptr_eq(&video.video, current))
        {
            self.state.video_recovery.cancel_check();
            // An external video's EOF isn't visible in the main demuxer.
            // Retire the selected replacement with its renderer so a later
            // open can report another failed download.
            if self.state.video_recovery == VideoRecovery::External
                && self
                    .connection
                    .request(json!(["video-remove"]), |value| {
                        self.state.message(value, self.events)
                    })
                    .is_ok()
                && self.state.video_recovery == VideoRecovery::External
            {
                self.state.video_recovery = VideoRecovery::Interrupted;
            }
            let result = self
                .connection
                .request(json!(["set_property", "vid", "no"]), |value| {
                    self.state.message(value, self.events)
                });
            self.video.take();
            #[cfg(target_os = "macos")]
            super::mpv::release_freed_memory();
            self.state.video_detached_at = Some(Instant::now());
            if result.is_err() {
                let _ = self.events.send_blocking(PlayerEvent::VideoError {
                    message: "Could not disable the video track".into(),
                });
            }
        }
        let _ = reply.send_blocking(());
    }

    fn release_video_memory(&mut self) -> Option<Instant> {
        if !cfg!(all(target_os = "linux", target_env = "gnu")) || self.video.is_some() {
            return None;
        }
        // A paused track may never load another file. Allow a quick reopen
        // to reuse the buffers before returning them to the OS.
        let due = self.state.video_detached_at? + Duration::from_secs(2);
        if Instant::now() < due {
            return Some(due);
        }
        self.state.video_detached_at = None;
        super::mpv::release_freed_memory();
        None
    }

    fn stop(&mut self) -> Result<()> {
        // A click that starts a queue stops the old song first, and still wants the stream
        // its press asked for.
        self.resolver.retain(self.looking_up.as_ref(), None);
        self.pending_play = None;
        if let Some(stream) = self.current_stream.take() {
            self.recent.keep(stream);
        }
        let next = std::mem::replace(&mut self.next, NextTrack::None);
        self.keep_prepared(next);
        self.state.discard_upcoming();
        self.state.invalidate_seeks();
        self.state.set_desired(None);
        self.connection.command(json!(["stop"]), None)
    }

    /// Load a resolved click, or keep a resolved preparation for appending.
    fn load_resolved(&mut self) -> Result<()> {
        self.resolver.retain(
            self.pending_play
                .as_ref()
                .map(|play| &play.target)
                .or(self.looking_up.as_ref()),
            self.next.resolving(),
        );
        let Some((target, result)) = self.resolver.finish(
            self.pending_play.as_ref().map(|play| &play.target),
            self.credentials.as_ref(),
        ) else {
            return Ok(());
        };
        if self
            .looking_up
            .take_if(|pressed| pressed.key == target.key)
            .is_some()
        {
            if let Ok(stream) = result {
                self.recent.keep(stream);
            }
            return Ok(());
        }
        if let Some(play) = self.pending_play.as_mut().filter(|play| {
            play.stream.is_none()
                && play.target.track_id == target.track_id
                && play.target.key == target.key
        }) {
            match result {
                Ok(stream) => {
                    play.stream = Some(stream);
                    self.load_opened()?;
                }
                Err(error) => {
                    self.pending_play = None;
                    self.next = NextTrack::None;
                    self.state.discard_upcoming();
                    stream_error(target.track_id, &error, self.events);
                }
            }
        } else if self
            .next
            .resolving()
            .is_some_and(|next| next.track_id == target.track_id && next.key == target.key)
        {
            match result {
                Ok(stream) => self.next = NextTrack::Resolved { target, stream },
                Err(error) => self.preparation_failed(target, &error),
            }
        }
        Ok(())
    }

    /// The song in progress plays on, so only a dropped connection is worth another lookup.
    fn preparation_failed(&mut self, target: PreparedTarget, error: &anyhow::Error) {
        self.next = if error.is::<ConnectionFailed>() {
            NextTrack::Unreachable {
                target,
                retry: Instant::now() + PREPARE_RETRY,
            }
        } else {
            NextTrack::None
        };
    }

    /// When an unreachable next song is looked up again. It can wait until a song plays, and
    /// a lookup for a click comes first.
    fn preparation_retry(&self) -> Option<Instant> {
        let playing = self.state.loaded_track().is_some() && !self.state.paused;
        match &self.next {
            NextTrack::Unreachable { retry, .. }
                if playing && self.pending_play.is_none() && self.looking_up.is_none() =>
            {
                Some(*retry)
            }
            _ => None,
        }
    }

    fn retry_preparation(&mut self) {
        if self
            .preparation_retry()
            .is_none_or(|retry| Instant::now() < retry)
        {
            return;
        }
        if let NextTrack::Unreachable { target, .. } =
            std::mem::replace(&mut self.next, NextTrack::None)
        {
            let _ = self
                .resolver
                .start(target.clone(), self.credentials.as_ref());
            self.next = NextTrack::Resolving(target);
        }
    }

    /// Load the resolved click once YouTube serves its stream. Any other play,
    /// stop or account change replaces `pending_play`, so a stale wait never loads.
    fn load_opened(&mut self) -> Result<()> {
        let Some(PendingPlay {
            target,
            title,
            options,
            stream: Some(stream),
        }) = self.pending_play.take_if(|play| {
            play.stream
                .as_ref()
                .is_some_and(|stream| stream.opens_at().is_none())
        })
        else {
            return Ok(());
        };
        let options = PlayOptions {
            paused: self.state.paused,
            ..options
        };
        self.state.remember_stream(target.track_id, &stream);
        self.connection.command(
            stream.load_command(&title, options),
            Some(target.track_id.try_into()?),
        )?;
        self.current_stream = Some(stream);
        if let Some(target) = self.next.resolving().cloned() {
            self.start_preparation(target);
        }
        Ok(())
    }

    /// When a resolved click or the prepared song's stream opens.
    fn opens_at(&self) -> Option<Instant> {
        let play = self
            .pending_play
            .as_ref()
            .and_then(|play| play.stream.as_ref());
        let prepared = match &self.next {
            NextTrack::Resolved { stream, .. } => Some(stream),
            _ => None,
        };
        play.into_iter()
            .chain(prepared)
            .filter_map(ResolvedStream::opens_at)
            .min()
    }

    /// Append the prepared song to mpv's playlist, so it can play on at the end.
    fn append_prepared(&mut self) -> Result<()> {
        // A full preparation can finish while a native click is resolving. Hold
        // it until that click loads, so append cannot replace its pending load.
        if self.pending_play.is_some() {
            return Ok(());
        }
        let ready = matches!(
            &self.next,
            NextTrack::Resolved { target, stream }
                if self.state.current != Some(target.track_id) && stream.opens_at().is_none()
        );
        if !ready {
            return Ok(());
        }
        let NextTrack::Resolved { target, stream } =
            std::mem::replace(&mut self.next, NextTrack::None)
        else {
            return Ok(());
        };
        let mut command = stream.load_command(
            "",
            PlayOptions {
                quality: target.key.quality,
                video: target.key.video,
                start: target.start,
                ..Default::default()
            },
        );
        command["flags"] = json!("append");
        if let Some(options) = command["options"].as_object_mut() {
            // An appended entry inherits mpv's current pause state and avoids
            // overwriting media-title with an empty string before Play sets it.
            options.remove("pause");
            options.remove("force-media-title");
            // Even start=0 asks mpv to seek, dropping audio buffered for the end of this song.
            if target.start == 0. {
                options.remove("start");
            }
        }
        let track_id = target.track_id;
        #[cfg(test)]
        let video_id = stream.key.url.rsplit_once("v=").unwrap().1.to_owned();
        self.state.upcoming = Some(track_id);
        self.state.upcoming_start = target.start;
        self.state.remember_stream(track_id, &stream);
        self.next = NextTrack::Appended { target, stream };
        self.connection
            .command(command, Some(ReplyTag::PREPARE.id(track_id)?))?;
        #[cfg(test)]
        let _ = self
            .events
            .send_blocking(PlayerEvent::Prepared { video_id });
        Ok(())
    }

    fn refresh_expired_preparation(&mut self) -> Result<()> {
        let expired = self.next.resolved().is_some_and(|(target, stream)| {
            self.state.current != Some(target.track_id) && SystemTime::now() >= stream.expires
        });
        if !expired {
            return Ok(());
        }
        let (NextTrack::Resolved { target, .. } | NextTrack::Appended { target, .. }) =
            std::mem::replace(&mut self.next, NextTrack::None)
        else {
            return Ok(());
        };
        self.state.discard_upcoming();
        self.connection.command(json!(["playlist-clear"]), None)?;
        if self.pending_play.is_none() {
            let _ = self
                .resolver
                .start(target.clone(), self.credentials.as_ref());
        }
        self.next = NextTrack::Resolving(target);
        Ok(())
    }

    fn disable_video_track(&mut self) -> Result<()> {
        self.connection
            .command(json!(["set_property", "vid", "no"]), None)?;
        if let Some(attached) = &mut self.video {
            // A quick switch back to Video can reuse this same renderer.
            attached.ready = false;
        }
        Ok(())
    }

    /// Enable mpv's video track once the attached renderer is ready, or
    /// detach a renderer that failed.
    fn enable_video(&mut self, check_status: bool) -> Result<()> {
        if self.state.video_recovery == VideoRecovery::NeedsSync {
            // video-add starts decoding at zero. Reselecting the track below
            // seeks only the video to the audio clock, even when paused. The
            // surface may also have closed during the download.
            self.disable_video_track()?;
            self.state.video_recovery = VideoRecovery::External;
        }
        if self.video_quality.is_none() {
            return Ok(());
        }
        let Some(attached) = &mut self.video else {
            return Ok(());
        };
        #[cfg(target_os = "macos")]
        if attached.source_size != self.state.video_source_size {
            let (width, height) = self.state.video_source_size.unwrap_or((0, 0));
            attached.video.set_source_size(width, height);
            attached.source_size = self.state.video_source_size;
        }
        if attached.ready && !check_status {
            return Ok(());
        }
        let result = attached.video.ready_for_player().and_then(|ready| {
            if !ready || attached.ready {
                return Ok(());
            }
            if matches!(self.state.video_recovery, VideoRecovery::Adding(_)) {
                return Ok(());
            }
            if self.state.video_recovery == VideoRecovery::Interrupted {
                if attached.retried {
                    return Ok(());
                }
                if let Some(url) = self
                    .current_stream
                    .as_ref()
                    .and_then(ResolvedStream::separate_video)
                {
                    let request =
                        self.connection
                            .async_command(json!(["video-add", url, "select"]))?;
                    self.state.video_recovery = VideoRecovery::Adding(request);
                    attached.retried = true;
                    let _ = self.events.send_blocking(PlayerEvent::VideoChanged);
                    return Ok(());
                }
            }
            // A retry that finished with the renderer closed couldn't select
            // the new track. Wait for mpv to select it before resyncing.
            if self.state.video_recovery == VideoRecovery::External && !attached.retried {
                attached.retried = true;
                self.state.video_recovery = VideoRecovery::Selecting;
            }
            self.state.video_recovery.expect_picture(Instant::now());
            // A native lookup can load video before EGL/libmpv finishes
            // starting. Enabling it sooner leaves mpv with no renderer.
            self.connection
                .request(json!(["set_property", "vid", "auto"]), |value| {
                    self.state.message(value, self.events)
                })
                .map_err(|_| anyhow::anyhow!("Could not enable the video track"))?;
            attached.ready = true;
            let _ = self.events.send_blocking(PlayerEvent::VideoChanged);
            // Play on a restored video loads it before the renderer is
            // ready, so the track can turn on mid-seek.
            if self.state.should_resync_opening_seek() {
                self.connection
                    .resync_opening_seek(|value| self.state.message(value, self.events))?;
            }
            Ok(())
        });
        if let Err(error) = result {
            let _ = self
                .connection
                .request(json!(["set_property", "vid", "no"]), |value| {
                    self.state.message(value, self.events)
                });
            self.video.take();
            let _ = self.events.send_blocking(PlayerEvent::VideoError {
                message: error.to_string(),
            });
            let _ = self.events.send_blocking(PlayerEvent::VideoChanged);
        }
        Ok(())
    }

    fn check_video(&mut self) -> Result<Option<Instant>> {
        if !matches!(self.state.video_recovery, VideoRecovery::CheckAt(_)) {
            return Ok(None);
        }
        if self.video.as_ref().is_some_and(|video| video.ready)
            && self
                .current_stream
                .as_ref()
                .and_then(ResolvedStream::separate_video)
                .is_some()
            && self.state.loaded_track().is_some()
        {
            return self
                .state
                .request_video_cache(&mut self.connection, Instant::now());
        }
        self.state.video_recovery.cancel_check();
        Ok(None)
    }

    fn deliver_account_notice(&mut self) {
        if self.state.loaded_track().is_some()
            && let Some(message) = self.account_notice.take()
        {
            // Activation and stream replacement clear transient UI notices.
            // Deliver this after Started, once guest playback is actually ready.
            self.account_warned = true;
            let _ = self.events.send_blocking(PlayerEvent::Notice(message));
        }
    }

    /// mpv reconnects a dropped stream with the same URL, which fails once
    /// the URL expires, and the song then ends where its buffer runs out.
    /// A paused song can outlive its URL, so before that ask the app to
    /// reload it, still paused, at the same position.
    fn watch_paused_stream(&mut self) {
        let state = &self.state;
        let paused_track = state
            .loaded_track()
            .filter(|_| state.paused && self.pending_play.is_none());
        if paused_track != self.paused_stream.map(|(id, _)| id) {
            self.paused_stream = paused_track.map(|id| {
                let refresh = self
                    .current_stream
                    .as_ref()
                    .map(ResolvedStream::refresh_time)
                    .unwrap_or_else(|| {
                        self.connection
                            .request(json!(["get_property", "path"]), |value| {
                                self.state.message(value, self.events)
                            })
                            .ok()
                            .as_ref()
                            .and_then(Value::as_str)
                            .and_then(stream_refresh_time)
                    });
                (id, refresh)
            });
        }
        if let Some((track_id, Some(refresh))) = self.paused_stream
            && SystemTime::now() >= refresh
        {
            self.paused_stream = Some((track_id, None));
            let buffered_to_end = self
                .connection
                .request(json!(["get_property", "demuxer-cache-state"]), |value| {
                    self.state.message(value, self.events)
                })
                .is_ok_and(|cache| cache["eof"] == true);
            if !buffered_to_end {
                let _ = self
                    .events
                    .send_blocking(PlayerEvent::StreamExpiring { track_id });
            }
        }
    }

    /// Reads Stats for nerds once a second, and at once when another track loads, so
    /// the panel never shows the last song's values for long.
    fn read_stats(&mut self) -> Result<Option<Instant>> {
        let Some(poll) = self.stats.as_mut() else {
            return Ok(None);
        };
        let track = self.state.loaded_track();
        let changed = track != poll.track;
        poll.track = track;
        // A new load wakes the actor. There's nothing to poll while stopped.
        let Some(track_id) = track else {
            return Ok(None);
        };
        let now = Instant::now();
        if !changed && now < poll.due {
            return Ok(Some(poll.due));
        }
        poll.due = now + STATS_INTERVAL;
        let due = poll.due;
        let stats = PlaybackStats::read(track_id, |name| {
            if self.state.stop_on_failure || self.state.loaded_track() != Some(track_id) {
                return None;
            }
            self.connection
                .request(json!(["get_property", name]), |value| {
                    self.state.message(value, self.events)
                })
                .ok()
        });
        if self.state.stop_on_failure {
            self.stop_after_failure()?;
            return Ok(None);
        }
        if self.state.loaded_track() == Some(track_id) {
            let _ = self
                .events
                .send_blocking(PlayerEvent::Stats(Box::new(stats)));
        }
        Ok(Some(due))
    }

    #[cfg(target_os = "linux")]
    fn reconnect_sound(&mut self) -> Result<Option<Instant>> {
        self.state
            .sound_server
            .reconnect(Instant::now(), |command| {
                self.connection.command(command, None)
            })
    }

    #[cfg(not(target_os = "linux"))]
    fn reconnect_sound(&mut self) -> Result<Option<Instant>> {
        Ok(None)
    }

    /// When a prepared or paused stream next needs a fresh URL. Expiry is
    /// wall-clock time, which a monotonic wait doesn't follow across clock
    /// changes or suspend, so recheck it at least once a minute.
    fn expiry(&self) -> Option<Instant> {
        self.next
            .resolved()
            .filter(|(target, _)| self.state.current != Some(target.track_id))
            .map(|(_, stream)| stream.expires)
            .into_iter()
            .chain(self.paused_stream.and_then(|(_, refresh)| refresh))
            .min()
            .map(|expires| {
                Instant::now()
                    + expires
                        .duration_since(SystemTime::now())
                        .unwrap_or_default()
                        .min(Duration::from_secs(60))
            })
    }
}

fn stream_error(track_id: u64, error: &anyhow::Error, events: &async_channel::Sender<PlayerEvent>) {
    if error.is::<AgeRestricted>() {
        let _ = events.send_blocking(PlayerEvent::AgeRestricted { track_id });
        return;
    }
    let (message, lookup_failed) = if error.is::<ConnectionFailed>() || error.is::<BotCheck>() {
        (error.to_string(), false)
    } else {
        (
            "YouTube could not provide this stream. Try another track or update yt-dlp.".into(),
            true,
        )
    };
    let _ = events.send_blocking(PlayerEvent::Error {
        track_id: Some(track_id),
        message,
        lookup_failed,
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::os::write_executable;
    #[cfg(unix)]
    use crate::player::stream::tests::resolver_target;
    use crate::player::{
        PlaybackSpeed, command_channel, find_ytdlp,
        mpv::tests::socket_message,
        ytdlp::tests::{signed_in, synthetic_credentials},
    };
    #[cfg(unix)]
    use std::os::fd::{AsFd, AsRawFd};
    use std::{
        io::{Read, Write},
        thread,
    };

    #[test]
    fn only_a_lookup_without_a_cause_is_reported_as_a_failed_lookup() {
        let (events, received) = async_channel::unbounded();
        for (error, failed_lookup) in [
            (anyhow::Error::new(ConnectionFailed), false),
            (anyhow::Error::new(BotCheck), false),
            (anyhow::anyhow!("Could not resolve the stream"), true),
        ] {
            stream_error(7, &error, &events);
            match received.try_recv().unwrap() {
                PlayerEvent::Error {
                    track_id: Some(7),
                    lookup_failed,
                    ..
                } => assert_eq!(lookup_failed, failed_lookup, "{error}"),
                event => panic!("unexpected event for {error}: {event:?}"),
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn check_restored_video_seek(video: NativeVideo, seeking: bool) {
        fn reply(mpv: &mut IpcStream, message: &Value, data: Value) {
            let response =
                json!({"request_id": message["request_id"], "error": "success", "data": data});
            writeln!(mpv, "{response}").unwrap();
        }

        let video = Arc::new(video);
        let (commands, received) = command_channel().unwrap();
        let (events, _events) = async_channel::unbounded();
        let (client, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        thread::scope(move |scope| {
            let wake = commands.wake.clone();
            let worker = scope.spawn(move || {
                run(
                    PlayerOptions {
                        volume: 0.,
                        audio_output: Some("null".into()),
                        ..Default::default()
                    },
                    received,
                    &wake,
                    &events,
                    Path::new("unused"),
                    None,
                    Some(client),
                )
            });
            commands
                .send(PlayerCommand::Play {
                    track_id: 1,
                    url: "/restored.mkv".into(),
                    title: "Restored".into(),
                    options: PlayOptions {
                        start: 12.5,
                        video: Some(VideoQuality::P720),
                        ..Default::default()
                    },
                })
                .unwrap();
            let load = socket_message(&mut mpv);
            assert_eq!(load["command"]["name"], "loadfile");
            assert_eq!(load["command"]["options"]["start"], "12.5");
            commands
                .send(PlayerCommand::AttachVideo {
                    video: video.clone(),
                })
                .unwrap();
            // Send the load reply once the real renderer is ready. The peer
            // controls whether the opening seek has settled.
            let deadline = Instant::now() + Duration::from_secs(10);
            while !video.ready_for_player().unwrap() {
                assert!(Instant::now() < deadline, "renderer did not start");
                thread::sleep(Duration::from_millis(5));
            }
            reply(&mut mpv, &load, json!({"playlist_entry_id": 1}));
            let enable = socket_message(&mut mpv);
            assert_eq!(enable["command"], json!(["set_property", "vid", "auto"]));
            // Quit runs on the next iteration, after all commands from enabling
            // video. That gives the no-seek case a definite end on the same socket.
            commands.send(PlayerCommand::Quit).unwrap();
            reply(&mut mpv, &enable, Value::Null);
            let mut seeks = Vec::new();
            loop {
                let message = socket_message(&mut mpv);
                let command = &message["command"];
                match command[0].as_str().unwrap() {
                    "quit" => break,
                    "seek" => seeks.push(command.clone()),
                    "get_property" => {
                        let data = match command[1].as_str().unwrap() {
                            "seeking" => json!(seeking),
                            "time-pos" => json!(12.5),
                            other => panic!("unexpected property {other}"),
                        };
                        reply(&mut mpv, &message, data);
                    }
                    _ => panic!("unexpected command {command}"),
                }
            }
            worker.join().unwrap().unwrap();
            let expected = seeking.then(|| json!(["seek", 12.5, "absolute+exact"]));
            assert_eq!(
                seeks,
                expected.as_slice(),
                "opening seek pending = {seeking}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn playback_runtime_stays_private_under_the_desktop_runtime_and_cleans_up() {
        use std::os::unix::fs::MetadataExt;
        let parent = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let runtime = playback_runtime(parent.path()).unwrap();
        let path = runtime.path().to_owned();
        assert_eq!(path.parent(), Some(parent.path()));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        write_account_extractor(&path).unwrap();
        drop(runtime);
        assert!(!path.exists());
    }

    #[test]
    fn resolver_output_wakes_the_actor_without_mpv_or_commands() {
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (resolver, mut output) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        output.write_all(b"{\"ready\":true}\n").unwrap();
        let start = Instant::now();
        assert!(
            !wait_for_player_input(&socket, &commands.wake, Some(resolver.as_waitable()), None)
                .unwrap()
        );
        assert!(
            start.elapsed() < Duration::from_millis(60),
            "resolver output waited for the actor's timer"
        );
    }

    #[cfg(unix)]
    #[test]
    fn one_shot_exit_wakes_the_actor_without_mpv_or_commands() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = directory.path().join("extractor");
        write_executable(
            &extractor,
            "#!/bin/sh\nsleep 0.15\nprintf '%s\\n' 'https://rr1.googlevideo.com/audio'\n",
        );
        let mut resolver = StreamResolver::new(&extractor, None, None);
        resolver
            .start(resolver_target("abcdefghijk", 1), None)
            .unwrap();
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let start = Instant::now();
        assert!(
            !wait_for_player_input(
                &socket,
                &commands.wake,
                resolver.fd(),
                Some(start + Duration::from_secs(2))
            )
            .unwrap()
        );
        let (_, stream) = resolver
            .finish(None, None)
            .expect("child exit must wake the actor");
        assert!(stream.is_ok());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(resolver.fd().is_none() && resolver.deadline().is_none());
    }

    #[test]
    fn idle_wait_blocks_until_a_command_and_deadline_wait_expires() {
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        thread::scope(|scope| {
            let (completed, result) = mpsc::channel();
            let wake = &commands.wake;
            let socket = &socket;
            scope.spawn(move || {
                completed
                    .send(wait_for_player_input(socket, wake, None, None))
                    .unwrap();
            });
            let premature = result.recv_timeout(Duration::from_millis(200));
            commands.send(PlayerCommand::Stop).unwrap();
            assert!(premature.is_err(), "an idle actor must not wake on a timer");
            assert!(
                !result
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap()
                    .unwrap()
            );
        });
        let start = Instant::now();
        assert!(
            !wait_for_player_input(
                &socket,
                &commands.wake,
                None,
                Some(start + Duration::from_millis(25))
            )
            .unwrap()
        );
        assert!(start.elapsed() >= Duration::from_millis(25));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[cfg(unix)]
    #[test]
    fn command_wakeups_coalesce_without_losing_commands_or_socket_readiness() {
        let (commands, received) = command_channel().unwrap();
        let (mut mpv, socket) = IpcStream::pair().unwrap();
        commands.send(PlayerCommand::Stop).unwrap();
        commands.clone().send(PlayerCommand::Pause(true)).unwrap();
        assert!(!wait_for_player_input(&socket, &commands.wake, None, None).unwrap());
        assert!(matches!(received.try_recv(), Ok(PlayerCommand::Stop)));
        assert!(matches!(
            received.try_recv(),
            Ok(PlayerCommand::Pause(true))
        ));
        let mut wake = libc::pollfd {
            fd: commands.wake.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut wake, 1, 0) }, 0);
        assert_ne!(
            unsafe { libc::fcntl(wake.fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );

        mpv.write_all(b"mpv reply\n").unwrap();
        commands.send(PlayerCommand::Quit).unwrap();
        assert!(wait_for_player_input(&socket, &commands.wake, None, None).unwrap());
        let mut reply = [0; 10];
        (&socket).read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"mpv reply\n");
        assert!(matches!(received.try_recv(), Ok(PlayerCommand::Quit)));
        drop(received);
        assert!(commands.send(PlayerCommand::Stop).is_err());
        assert_eq!(unsafe { libc::poll(&mut wake, 1, 0) }, 0);
    }

    #[test]
    #[ignore = "requires libmpv and yt-dlp; no network or display"]
    fn headless_worker_shuts_down_after_ipc_controls() {
        let (commands, receiver) = command_channel().unwrap();
        let wake = commands.wake.clone();
        let (events, received) = async_channel::unbounded();
        let (finished, completion) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = run(
                PlayerOptions::default(),
                receiver,
                &wake,
                &events,
                &find_ytdlp().unwrap(),
                None,
                None,
            );
            finished.send(result).unwrap();
        });
        commands.send(PlayerCommand::Load).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while Instant::now() < deadline && !ready {
            match received.try_recv() {
                Ok(PlayerEvent::Speed(value)) if value == PlaybackSpeed::default() => ready = true,
                _ => thread::sleep(Duration::from_millis(10)),
            }
        }
        commands.send(PlayerCommand::Quit).unwrap();
        completion
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        assert!(ready, "headless IPC must initialize before clean shutdown");
    }

    fn credential_barrier_command(server: &mut IpcStream) -> Value {
        let name = socket_message(server);
        assert_eq!(name["command"], json!(["client_name"]));
        writeln!(
            server,
            "{}",
            json!({
                "request_id":name["request_id"], "error":"success", "data":"test-ipc",
            })
        )
        .unwrap();
        let marker = socket_message(server);
        assert_eq!(marker["command"][0], "script-message-to");
        assert_eq!(marker["command"][1], "test-ipc");
        marker
    }

    fn reply_to_credential_barrier(server: &mut IpcStream) {
        let marker = credential_barrier_command(server);
        // Also cover the event arriving before its command reply.
        writeln!(
            server,
            "{}",
            json!({
                "event":"client-message", "args":[marker["command"][2]],
            })
        )
        .unwrap();
        writeln!(
            server,
            "{}",
            json!({
                "request_id":marker["request_id"], "error":"success",
            })
        )
        .unwrap();
    }

    #[test]
    fn credential_changes_wait_for_old_file_events() {
        let (client, mut server) = IpcStream::pair().unwrap();
        let mut client = MpvConnection::new(client);
        server
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let plugin_dir = Path::new("/private/synthetic-plugin-root");
        let mut current = Some(signed_in(
            synthetic_credentials("INVENTED_FIRST"),
            plugin_dir,
        ));
        let worker = thread::spawn(move || {
            for start_after_marker_reply in [true, false] {
                let stop = socket_message(&mut server);
                assert_eq!(stop["command"], json!(["stop"]));
                writeln!(
                    server,
                    "{}",
                    json!({"request_id":stop["request_id"], "error":"success"})
                )
                .unwrap();
                if start_after_marker_reply {
                    let marker = credential_barrier_command(&mut server);
                    writeln!(
                        server,
                        "{}",
                        json!({"request_id":marker["request_id"], "error":"success"})
                    )
                    .unwrap();
                    writeln!(server, "{}", json!({"event":"start-file"})).unwrap();
                    writeln!(
                        server,
                        "{}",
                        json!({"event":"client-message", "args":[marker["command"][2]]})
                    )
                    .unwrap();
                } else {
                    writeln!(server, "{}", json!({"event":"start-file"})).unwrap();
                    reply_to_credential_barrier(&mut server);
                }
                server
                    .set_read_timeout(Some(Duration::from_millis(25)))
                    .unwrap();
                assert!(server.read(&mut [0]).is_err());
                server
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                writeln!(server, "{}", json!({"event":"end-file"})).unwrap();
            }
            server
        });
        let mut state = PlaybackState::default();
        let (events, _) = async_channel::unbounded();
        replace_playback_credentials(
            &mut client,
            &mut current,
            Some(synthetic_credentials("INVENTED_SECOND")),
            plugin_dir,
            &mut state,
            &events,
        )
        .unwrap();
        let installed = &current.as_ref().unwrap().source.message;
        assert!(String::from_utf8_lossy(installed).contains("INVENTED_SECOND"));
        replace_playback_credentials(
            &mut client,
            &mut current,
            None,
            plugin_dir,
            &mut state,
            &events,
        )
        .unwrap();
        assert!(current.is_none());
        worker.join().unwrap();
    }

    #[test]
    fn credential_clear_handles_idle_or_already_ended_files() {
        for queued in [
            vec![],
            vec![json!({"event":"start-file"}), json!({"event":"end-file"})],
        ] {
            let (client, mut server) = IpcStream::pair().unwrap();
            let mut client = MpvConnection::new(client);
            let worker = thread::spawn(move || {
                let stop = socket_message(&mut server);
                writeln!(
                    server,
                    "{}",
                    json!({"request_id":stop["request_id"], "error":"success"})
                )
                .unwrap();
                for message in queued {
                    writeln!(server, "{message}").unwrap();
                }
                reply_to_credential_barrier(&mut server);
                server
            });
            let (events, _) = async_channel::unbounded();
            replace_playback_credentials(
                &mut client,
                &mut None,
                None,
                Path::new("/private/plugins"),
                &mut PlaybackState::default(),
                &events,
            )
            .unwrap();
            worker.join().unwrap();
        }
    }

    #[test]
    fn failed_credential_cleanup_does_not_report_success() {
        for failure in ["stop", "marker", "end-file"] {
            let (client, mut server) = IpcStream::pair().unwrap();
            let mut client = MpvConnection::new(client);
            server
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let plugin_dir = Path::new("/private/synthetic-plugin-root");
            let mut current = Some(signed_in(
                synthetic_credentials("INVENTED_FIRST"),
                plugin_dir,
            ));
            let worker = thread::spawn(move || {
                let stop = socket_message(&mut server);
                assert_eq!(stop["command"], json!(["stop"]));
                if failure == "end-file" {
                    writeln!(server, "{}", json!({"event":"start-file"})).unwrap();
                }
                writeln!(server, "{}", json!({
                    "request_id":stop["request_id"],
                    "error":if failure == "stop" { "INVENTED_PRIVATE_DIAGNOSTIC" } else { "success" },
                })).unwrap();
                if failure == "marker" {
                    let marker = credential_barrier_command(&mut server);
                    writeln!(
                        server,
                        "{}",
                        json!({
                            "request_id":marker["request_id"], "error":"success",
                        })
                    )
                    .unwrap();
                }
                if failure == "end-file" {
                    reply_to_credential_barrier(&mut server);
                }
            });
            let (events, _) = async_channel::unbounded();
            let result = replace_playback_credentials(
                &mut client,
                &mut current,
                None,
                plugin_dir,
                &mut PlaybackState::default(),
                &events,
            );
            assert!(
                !result
                    .unwrap_err()
                    .to_string()
                    .contains("INVENTED_PRIVATE_DIAGNOSTIC")
            );
            // The actor keeps the old account until core teardown on this fatal error.
            assert!(current.is_some());
            worker.join().unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_version_probe_does_not_block_and_caches_once() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = directory.path().join("extractor");
        let probes = directory.path().join("probes");
        let script = format!(
            concat!(
                "#!/bin/sh\n",
                "sleep 0.15\n",
                "echo probe >> \"$(dirname \"$0\")/probes\"\n",
                "echo {}\n",
            ),
            crate::player::ytdlp::REVIEWED_YTDLP,
        );
        write_executable(&extractor, script);

        let start = Instant::now();
        let mut support = AccountSupport::start_probe(&extractor);
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "starting the version probe must not block actor startup"
        );
        assert!(support.supported(&extractor));
        assert!(support.supported(&extractor));
        assert_eq!(fs::read_to_string(probes).unwrap(), "probe\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_version_check_that_fails_during_launch_runs_again() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = directory.path().join("extractor");
        write_executable(
            &extractor,
            format!(
                "#!/bin/sh\n[ -e \"$0.busy\" ] || {{ : > \"$0.busy\"; exit 1; }}\necho {}\n",
                crate::player::ytdlp::REVIEWED_YTDLP,
            ),
        );
        assert!(AccountSupport::start_probe(&extractor).supported(&extractor));
    }

    #[test]
    fn eager_warm_resolver_skips_normal_and_low_audio_quality() {
        assert!(!needs_eager_warm(true, AudioQuality::Normal, None));
        assert!(!needs_eager_warm(
            true,
            AudioQuality::Normal,
            Some(VideoQuality::P1080)
        ));
        assert!(!needs_eager_warm(true, AudioQuality::Low, None));
        assert!(!needs_eager_warm(false, AudioQuality::High, None));
        assert!(needs_eager_warm(true, AudioQuality::High, None));
        assert!(needs_eager_warm(
            false,
            AudioQuality::Normal,
            Some(VideoQuality::P1440)
        ));
        assert!(needs_eager_warm(
            true,
            AudioQuality::Normal,
            Some(VideoQuality::P2160)
        ));
    }

    fn drain_socket_commands(mpv: &mut IpcStream) -> Vec<Value> {
        mpv.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let (mut bytes, mut chunk) = (Vec::new(), [0; 4096]);
        while let Ok(count @ 1..) = mpv.read(&mut chunk) {
            bytes.extend_from_slice(&chunk[..count]);
        }
        bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice::<Value>(line).unwrap())
            .collect()
    }

    fn test_actor<'a>(
        connection: MpvConnection,
        resolver: StreamResolver,
        wake: &'a Arc<Waker>,
        events: &'a async_channel::Sender<PlayerEvent>,
        ytdlp: &'a Path,
    ) -> Actor<'a> {
        Actor {
            state: PlaybackState::default(),
            connection,
            video: None,
            paused_stream: None,
            current_stream: None,
            recent: RecentStreams::default(),
            stats: None,
            next: NextTrack::None,
            pending_play: None,
            looking_up: None,
            resolver,
            credentials: None,
            account_supported: AccountSupport::Unknown,
            account_warned: false,
            account_notice: None,
            quality: AudioQuality::Normal,
            video_quality: None,
            plugin_dir: PathBuf::new(),
            wake,
            events,
            ytdlp,
        }
    }

    #[test]
    fn stats_read_mpv_only_while_open_and_again_as_soon_as_the_track_changes() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, received) = async_channel::unbounded();
        let resolver = StreamResolver::new(Path::new("unused"), None, None);
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        let load = |actor: &mut Actor, track| {
            actor.state.current = Some(track);
            actor.state.desired = Some(track);
            actor.state.loaded = true;
        };
        load(&mut actor, 1);
        assert!(actor.read_stats().unwrap().is_none());
        assert!(drain_socket_commands(&mut mpv).is_empty());

        actor.stats = Some(StatsPoll {
            due: Instant::now(),
            track: None,
        });
        thread::scope(|scope| {
            let responder = scope.spawn(|| {
                for codec in ["opus", "aac"] {
                    for _ in 0..11 {
                        let message = socket_message(&mut mpv);
                        let response = if message["command"] == json!(["get_property", "audio-codec-name"]) {
                            json!({"request_id": message["request_id"], "error": "success", "data": codec})
                        } else {
                            json!({"request_id": message["request_id"], "error": "property unavailable"})
                        };
                        writeln!(mpv, "{response}").unwrap();
                    }
                }
            });
            let due = actor
                .read_stats()
                .unwrap()
                .expect("keep sampling the loaded track");
            assert_eq!(actor.read_stats().unwrap(), Some(due));
            load(&mut actor, 2);
            assert!(actor.read_stats().unwrap().is_some());
            responder.join().unwrap();
            actor.state.loaded = false;
            assert!(actor.read_stats().unwrap().is_none(), "no timer after Stop");
        });
        assert!(drain_socket_commands(&mut mpv).is_empty());
        let readings: Vec<_> = std::iter::from_fn(|| received.try_recv().ok())
            .map(|event| match event {
                PlayerEvent::Stats(stats) => (stats.track_id, stats.rows()),
                event => panic!("unexpected event {event:?}"),
            })
            .collect();
        assert_eq!(
            readings,
            [
                (1, vec![("Audio codec", "opus".to_owned())]),
                (2, vec![("Audio codec", "aac".to_owned())]),
            ]
        );
    }

    #[test]
    fn a_next_song_that_could_not_be_reached_is_looked_up_again_while_music_plays() {
        let (client, _mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, _received) = async_channel::unbounded();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            native::tests::fixture().to_string(),
        ]);
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(lookup, commands.wake.clone())),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        let next = PreparedTarget {
            lane: ResolverLane::Fast,
            key: StreamKey {
                url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
                quality: AudioQuality::Normal,
                video: None,
            },
            track_id: 2,
            start: 0.,
            preparing: true,
        };

        actor.state.current = Some(1);
        actor.state.loaded = true;
        actor.state.set_desired(Some(1));
        actor.preparation_failed(next.clone(), &AgeRestricted.into());
        assert!(actor.preparation_retry().is_none());

        actor.preparation_failed(next, &ConnectionFailed.into());
        actor.retry_preparation();
        assert!(
            actor.next.resolving().is_none(),
            "an outage is not retried at once"
        );
        let NextTrack::Unreachable { retry, .. } = &mut actor.next else {
            panic!("the unreachable song was given up");
        };
        *retry = Instant::now();
        actor.state.paused = true;
        assert!(actor.preparation_retry().is_none());
        actor.retry_preparation();
        assert!(actor.next.resolving().is_none(), "a paused song can wait");

        actor.state.paused = false;
        actor.retry_preparation();
        let deadline = Instant::now() + Duration::from_secs(5);
        while actor.next.resolved().is_none() {
            actor.load_resolved().unwrap();
            assert!(Instant::now() < deadline, "The next song did not resolve");
            thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();
    }

    #[test]
    fn failed_pending_play_clears_resolved_next_track_and_never_appends() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, received) = async_channel::unbounded();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            include_str!("fixtures/age_restricted_player.json").into(),
        ]);
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(lookup, commands.wake.clone())),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );

        actor
            .play(
                1,
                "https://music.youtube.com/watch?v=dqRZDebPIGs".into(),
                "Track 1".into(),
                PlayOptions::default(),
            )
            .unwrap();
        // Drain the initial stop command from play().
        assert_eq!(socket_message(&mut mpv)["command"], json!(["stop"]));

        // Simulate Track 2 already resolved while Track 1 is still pending.
        let track_2_key = StreamKey {
            url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        let track_2 = PreparedTarget {
            lane: ResolverLane::Full,
            key: track_2_key.clone(),
            track_id: 2,
            start: 0.,
            preparing: true,
        };
        let stream_2 = ResolvedStream {
            key: track_2_key,
            url: "https://rr1.googlevideo.com/track2".into(),
            gain_db: 0.,
            expires: SystemTime::now() + Duration::from_secs(600),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::default(),
        };
        actor.next = NextTrack::Resolved {
            target: track_2,
            stream: stream_2,
        };

        // Wait for Track 1's lookup to fail.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            actor.load_resolved().unwrap();
            if let Ok(event) = received.try_recv() {
                assert!(matches!(event, PlayerEvent::AgeRestricted { track_id: 1 }));
                break;
            }
            assert!(Instant::now() < deadline, "Track 1 lookup did not fail");
            thread::sleep(Duration::from_millis(5));
        }

        assert!(matches!(actor.next, NextTrack::None));
        actor.append_prepared().unwrap();
        assert!(
            drain_socket_commands(&mut mpv).is_empty(),
            "failed pending_play must never append Track 2 into a stopped mpv"
        );
        server.join().unwrap();
    }

    #[test]
    fn adopting_already_loaded_prefetched_track_does_not_duplicate_sub_add() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, received) = async_channel::unbounded();
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(
                native::Lookup::new().unwrap(),
                commands.wake.clone(),
            )),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        actor.state.captions_enabled = true;

        let captions = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=vtt";
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            quality: AudioQuality::Normal,
            video: Some(VideoQuality::P720),
        };
        let target = PreparedTarget {
            lane: ResolverLane::Fast,
            key: key.clone(),
            track_id: 2,
            start: 0.,
            preparing: true,
        };
        let stream = ResolvedStream {
            key,
            url: "https://rr1.googlevideo.com/video".into(),
            gain_db: 0.,
            expires: SystemTime::now() + Duration::from_secs(600),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::single(captions),
        };
        actor.next = NextTrack::Resolved { target, stream };
        actor.append_prepared().unwrap();
        let sent = drain_socket_commands(&mut mpv);
        assert_eq!(sent[0]["command"]["flags"], "append");
        assert!(
            sent[0]["command"]["options"].get("start").is_none(),
            "an explicit seek drops buffered audio from the previous song"
        );

        // mpv acknowledges the appended entry and transitions to it naturally.
        actor.state.message(
            json!({"request_id": sent[0]["request_id"].as_i64().unwrap(), "error": "success", "data": {"playlist_entry_id": 11}}),
            &events,
        );
        actor.state.message(
            json!({"event": "start-file", "playlist_entry_id": 11}),
            &events,
        );
        actor
            .state
            .message(json!({"event": "file-loaded"}), &events);
        actor.state.sync_loaded_file(&mut actor.connection).unwrap();
        let initial = drain_socket_commands(&mut mpv);
        assert_eq!(
            initial
                .iter()
                .filter(|msg| msg["command"][0] == "sub-add")
                .count(),
            1,
            "initial load should send sub-add once: {initial:?}"
        );
        while received.try_recv().is_ok() {}

        // UI adopts the already-loaded prefetched track.
        actor
            .play(
                2,
                "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                "Track 2".into(),
                PlayOptions {
                    quality: AudioQuality::Normal,
                    video: Some(VideoQuality::P720),
                    ..Default::default()
                },
            )
            .unwrap();
        actor.state.sync_loaded_file(&mut actor.connection).unwrap();
        let adopted = drain_socket_commands(&mut mpv);
        assert!(
            !adopted.iter().any(|msg| msg["command"][0] == "sub-add"),
            "adopting an already-loaded prefetched track must not duplicate sub-add: {adopted:?}"
        );
        assert!(
            adopted
                .iter()
                .any(|msg| msg["command"] == json!(["get_property", "seekable"])),
            "adoption must still refresh seekable: {adopted:?}"
        );
        assert!(
            adopted
                .iter()
                .any(|msg| msg["command"] == json!(["get_property", "duration"])),
            "adoption must still refresh duration: {adopted:?}"
        );
        assert_eq!(
            adopted
                .iter()
                .filter(|msg| msg["command"] == json!(["set_property", "pause", false]))
                .count(),
            1,
            "adoption must send pause once: {adopted:?}"
        );
        assert!(matches!(
            received.try_recv(),
            Ok(PlayerEvent::Started {
                track_id: 2,
                paused: false,
                captions: true,
                live: false,
            })
        ));
    }

    #[test]
    fn wait_for_player_events_distinguishes_socket_ticks_from_waker_signals() {
        let (mut mpv, mut socket) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();

        mpv.write_all(b"{\"event\":\"property-change\"}\n").unwrap();
        let (socket_ready, woken) =
            wait_for_player_events(&socket, &commands.wake, None, None).unwrap();
        assert!(socket_ready && !woken);
        let mut drained = [0u8; 64];
        let _ = socket.read(&mut drained).unwrap();

        commands.wake.wake();
        let (socket_ready, woken) =
            wait_for_player_events(&socket, &commands.wake, None, None).unwrap();
        assert!(!socket_ready && woken);
    }

    #[test]
    fn append_prepared_passes_resume_start_and_play_checks_matching_start() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, _received) = async_channel::unbounded();
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(
                native::Lookup::new().unwrap(),
                commands.wake.clone(),
            )),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        actor.state.file_active = true;
        actor.state.current = Some(1);
        actor.state.desired = Some(1);

        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        let target = PreparedTarget {
            lane: ResolverLane::Fast,
            key: key.clone(),
            track_id: 2,
            start: 42.5,
            preparing: true,
        };
        let stream = ResolvedStream {
            key,
            url: "https://rr1.googlevideo.com/audio".into(),
            gain_db: -1.5,
            expires: SystemTime::now() + Duration::from_secs(600),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::default(),
        };
        actor.next = NextTrack::Resolved { target, stream };
        actor.append_prepared().unwrap();
        let commands_sent = drain_socket_commands(&mut mpv);
        assert_eq!(commands_sent.len(), 1);
        assert_eq!(commands_sent[0]["command"]["flags"], "append");
        assert_eq!(commands_sent[0]["command"]["options"]["start"], "42.5");
        assert!(
            commands_sent[0]["command"]["options"]
                .get("pause")
                .is_none()
        );
        assert!(
            commands_sent[0]["command"]["options"]
                .get("force-media-title")
                .is_none()
        );
        assert_eq!(actor.state.upcoming_start, 42.5);

        // Acknowledge entry 11 and verify mismatched start reloads the resolved stream
        // at 0 directly via loadfile replace without a redundant stop command.
        actor.state.message(
            json!({"request_id": commands_sent[0]["request_id"].as_i64().unwrap(), "error": "success", "data": {"playlist_entry_id": 11}}),
            &events,
        );
        actor
            .play(
                3,
                "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                "Track 2".into(),
                PlayOptions {
                    start: 0.,
                    ..Default::default()
                },
            )
            .unwrap();
        let reload = drain_socket_commands(&mut mpv);
        assert_eq!(reload.len(), 1);
        assert_eq!(reload[0]["command"]["name"], "loadfile");
        assert_eq!(reload[0]["command"]["flags"], "replace");
        assert_eq!(
            reload[0]["command"]["url"],
            "https://rr1.googlevideo.com/audio"
        );
        assert_eq!(reload[0]["command"]["options"]["start"], "0");
    }

    #[test]
    fn replaying_the_same_track_reuses_the_stream_and_keeps_the_next_song() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, _received) = async_channel::unbounded();
        // Server only serves ONE lookup (homepage + 1 player response). A second extraction
        // would fail because the listener closes after those 2 responses.
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            native::tests::fixture().to_string(),
        ]);
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(lookup, commands.wake.clone())),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );

        let url = "https://music.youtube.com/watch?v=abcdefghijk";
        actor
            .play(1, url.into(), "Track 1".into(), PlayOptions::default())
            .unwrap();
        let _ = drain_socket_commands(&mut mpv);

        let deadline = Instant::now() + Duration::from_secs(5);
        while actor.pending_play.is_some() {
            actor.load_resolved().unwrap();
            actor.load_opened().unwrap();
            assert!(Instant::now() < deadline, "Track 1 did not resolve");
            thread::sleep(Duration::from_millis(5));
        }
        let first_load = drain_socket_commands(&mut mpv);
        assert_eq!(first_load.len(), 1);
        assert_eq!(first_load[0]["command"]["name"], "loadfile");
        let resolved_url = first_load[0]["command"]["url"].as_str().unwrap().to_owned();
        assert!(actor.current_stream.is_some());

        // Play the same track again before file-loaded, with the next song prepared.
        let next_key = StreamKey {
            url: "https://music.youtube.com/watch?v=12345678901".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        actor.next = NextTrack::Appended {
            target: PreparedTarget {
                lane: ResolverLane::Fast,
                key: next_key.clone(),
                track_id: 99,
                start: 0.,
                preparing: true,
            },
            stream: ResolvedStream {
                key: next_key.clone(),
                url: "https://rr1.googlevideo.com/next-audio".into(),
                gain_db: 0.,
                expires: SystemTime::now() + Duration::from_secs(600),
                available: None,
                live_audio: None,
                captions: crate::player::native::ResolvedCaptions::default(),
            },
        };
        actor
            .play(
                2,
                url.into(),
                "Track 1".into(),
                PlayOptions {
                    start: 33.5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(actor.pending_play.is_none());
        assert!(matches!(
            &actor.next,
            NextTrack::Resolved { target, stream }
                if target.key == next_key && stream.url == "https://rr1.googlevideo.com/next-audio"
        ));
        let reload = drain_socket_commands(&mut mpv);
        assert_eq!(reload.len(), 1);
        assert_eq!(reload[0]["command"]["name"], "loadfile");
        assert_eq!(reload[0]["command"]["flags"], "replace");
        assert_eq!(reload[0]["command"]["url"], resolved_url);
        assert_eq!(reload[0]["command"]["options"]["start"], "33.5");
        assert_eq!(actor.state.start, 33.5);

        // Pausing a loaded current_stream reads expiry directly without an IPC round-trip.
        actor.state.current = Some(2);
        actor.state.loaded = true;
        actor.state.file_active = true;
        actor.state.paused = true;
        actor.watch_paused_stream();
        assert_eq!(
            drain_socket_commands(&mut mpv).len(),
            0,
            "watch_paused_stream must not send get_property path when current_stream is known"
        );
        assert_eq!(actor.paused_stream.map(|(id, _)| id), Some(2));

        // Also reuse pending_play.stream when waiting for available_at.
        let delayed_key = StreamKey {
            url: url.into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        actor.current_stream = None;
        actor.pending_play = Some(PendingPlay {
            target: PreparedTarget {
                lane: ResolverLane::Fast,
                key: delayed_key.clone(),
                track_id: 2,
                start: 33.5,
                preparing: false,
            },
            title: "Track 1".into(),
            options: PlayOptions {
                start: 33.5,
                ..Default::default()
            },
            stream: Some(ResolvedStream {
                key: delayed_key,
                url: "https://rr1.googlevideo.com/delayed".into(),
                gain_db: 0.,
                expires: SystemTime::now() + Duration::from_secs(600),
                available: Some(SystemTime::now() + Duration::from_secs(5)),
                live_audio: None,
                captions: crate::player::native::ResolvedCaptions::default(),
            }),
        });
        actor
            .play(
                3,
                url.into(),
                "Track 1".into(),
                PlayOptions {
                    start: 75.,
                    ..Default::default()
                },
            )
            .unwrap();
        let pending = actor.pending_play.as_ref().expect("still waiting for open");
        assert_eq!(pending.options.start, 75.);
        assert_eq!(
            pending.stream.as_ref().unwrap().url,
            "https://rr1.googlevideo.com/delayed"
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "replaying a pending song must not trigger another extraction"
        );
    }

    #[test]
    fn a_paused_song_gets_a_new_link_when_its_own_is_about_to_expire() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, _received) = async_channel::unbounded();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            native::tests::fixture().to_string(),
        ]);
        let resolver = StreamResolver::new(
            Path::new("unused"),
            None,
            Some(NativeResolver::new(lookup, commands.wake.clone())),
        );
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        let url = "https://music.youtube.com/watch?v=abcdefghijk";
        // Four minutes left: a paused song has already asked for its refresh.
        let expire = SystemTime::now() + Duration::from_secs(4 * 60);
        let seconds = expire
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expiring = format!("https://rr1.googlevideo.com/audio?expire={seconds}");
        actor.current_stream = Some(ResolvedStream {
            key: StreamKey {
                url: url.into(),
                quality: AudioQuality::Normal,
                video: None,
            },
            url: expiring.clone(),
            gain_db: 0.,
            expires: expire - Duration::from_secs(60),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::default(),
        });
        actor
            .play(
                2,
                url.into(),
                "Track 1".into(),
                PlayOptions {
                    paused: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while actor.pending_play.is_some() {
            actor.load_resolved().unwrap();
            assert!(Instant::now() < deadline, "the song did not resolve again");
            thread::sleep(Duration::from_millis(5));
        }
        let loads: Vec<_> = drain_socket_commands(&mut mpv)
            .into_iter()
            .filter(|message| message["command"]["name"] == "loadfile")
            .collect();
        assert_eq!(loads.len(), 1);
        assert_ne!(loads[0]["command"]["url"], expiring);
        server.join().unwrap();
    }

    #[test]
    fn repeat_and_previous_play_without_another_lookup() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        let (events, received) = async_channel::unbounded();
        // Without a native lookup or an extractor, any lookup fails.
        let resolver = StreamResolver::new(Path::new("unused"), None, None);
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        let song = |id: &str| StreamKey {
            url: format!("https://music.youtube.com/watch?v={id}"),
            quality: AudioQuality::Normal,
            video: None,
        };
        let link = |id: &str| format!("https://rr1.googlevideo.com/{id}");
        let stream = |id: &str, hours: u64| ResolvedStream {
            key: song(id),
            url: link(id),
            gain_db: 0.,
            expires: SystemTime::now() + Duration::from_secs(hours * 60 * 60),
            available: None,
            live_audio: None,
            captions: crate::player::native::ResolvedCaptions::default(),
        };
        let target = |id: &str, track_id| PreparedTarget {
            lane: ResolverLane::Fast,
            key: song(id),
            track_id,
            start: 0.,
            preparing: true,
        };
        let loaded = |mpv: &mut IpcStream| -> Vec<String> {
            drain_socket_commands(mpv)
                .iter()
                .filter(|message| message["command"]["name"] == "loadfile")
                .map(|message| message["command"]["url"].as_str().unwrap().to_owned())
                .collect()
        };

        // The first song finishes. Play for the second reaches us before its start-file.
        actor.current_stream = Some(stream("firstsong00", 5));
        actor.state.file_active = true;
        actor.state.current = Some(1);
        actor.state.desired = Some(1);
        actor.next = NextTrack::Resolved {
            target: target("secondsong0", 2),
            stream: stream("secondsong0", 5),
        };
        actor.append_prepared().unwrap();
        actor.state.message(
            json!({"request_id": ReplyTag::PREPARE.id(2).unwrap(), "error": "success", "data": {"playlist_entry_id": 11}}),
            &events,
        );
        let play = |actor: &mut Actor, track_id, id: &str| {
            actor
                .play(track_id, song(id).url, id.into(), PlayOptions::default())
                .unwrap()
        };
        actor.state.entries.insert(10, 1);
        actor.state.message(
            json!({"event":"end-file","playlist_entry_id":10,"reason":"eof"}),
            &events,
        );
        play(&mut actor, 2, "secondsong0");
        assert_eq!(
            loaded(&mut mpv),
            [link("secondsong0")],
            "EOF must not reload the prepared song"
        );
        actor.state.message(
            json!({"event":"start-file","playlist_entry_id":11}),
            &events,
        );
        assert_eq!(actor.state.current, Some(2));

        play(&mut actor, 3, "firstsong00");
        assert_eq!(loaded(&mut mpv), [link("firstsong00")]);
        actor.prepare(Some(target("secondsong0", 4))).unwrap();
        assert!(actor.next.matches_resolved(4, &song("secondsong0")));

        // Stop keeps them too, but a link that could run out mid-song is looked up again.
        actor.stop().unwrap();
        play(&mut actor, 5, "secondsong0");
        assert_eq!(loaded(&mut mpv), [link("secondsong0")]);

        // Repeat One needs a separate playlist entry for the same recording.
        actor.prepare(Some(target("secondsong0", 6))).unwrap();
        actor.append_prepared().unwrap();
        assert_eq!(
            loaded(&mut mpv),
            [link("secondsong0")],
            "repeat should reuse the playing stream"
        );
        assert_eq!(actor.state.upcoming, Some(6));
        actor.prepare(None).unwrap();

        while let Ok(event) = received.try_recv() {
            assert!(!matches!(event, PlayerEvent::Error { .. }), "{event:?}");
        }
        actor.recent.keep(stream("oldsong0000", 1));
        play(&mut actor, 7, "oldsong0000");
        assert!(loaded(&mut mpv).is_empty());

        // A link that failed says nothing good about the others.
        actor.clear_failed_playback();
        play(&mut actor, 8, "firstsong00");
        assert!(loaded(&mut mpv).is_empty());
    }

    #[test]
    fn next_does_not_wait_for_an_ad_that_a_new_lookup_avoids() {
        let url = "https://music.youtube.com/watch?v=abcdefghijk";
        let held = "https://rr1.googlevideo.com/held";
        for (hold, waits, skipped) in [
            (Duration::from_millis(500), true, false),
            (Duration::from_secs(12), false, false),
            // Back to a prepared song the listener had passed over.
            (Duration::from_secs(12), false, true),
        ] {
            let (client, mut mpv) = IpcStream::pair().unwrap();
            let (commands, _received) = command_channel().unwrap();
            let (events, _received) = async_channel::unbounded();
            let (lookup, server) = native::tests::server(if waits {
                vec![]
            } else {
                vec![
                    native::tests::homepage(),
                    native::tests::fixture().to_string(),
                ]
            });
            let resolver = StreamResolver::new(
                Path::new("unused"),
                None,
                Some(NativeResolver::new(lookup, commands.wake.clone())),
            );
            let mut actor = test_actor(
                MpvConnection::new(client),
                resolver,
                &commands.wake,
                &events,
                Path::new("unused"),
            );
            let key = StreamKey {
                url: url.into(),
                quality: AudioQuality::High,
                video: None,
            };
            actor.next = NextTrack::Resolved {
                target: PreparedTarget {
                    lane: ResolverLane::Full,
                    key: key.clone(),
                    track_id: 2,
                    start: 0.,
                    preparing: true,
                },
                stream: ResolvedStream {
                    key,
                    url: held.into(),
                    gain_db: 0.,
                    expires: SystemTime::now() + Duration::from_secs(6 * 60 * 60),
                    available: Some(SystemTime::now() + hold),
                    live_audio: None,
                    captions: crate::player::native::ResolvedCaptions::default(),
                },
            };
            if skipped {
                let next = std::mem::replace(&mut actor.next, NextTrack::None);
                actor.keep_prepared(next);
            }
            actor
                .play(
                    2,
                    url.into(),
                    "Held".into(),
                    PlayOptions {
                        quality: AudioQuality::High,
                        ..Default::default()
                    },
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while actor.pending_play.is_some() {
                actor.load_resolved().unwrap();
                actor.load_opened().unwrap();
                assert!(Instant::now() < deadline, "waited out the ad");
                thread::sleep(Duration::from_millis(5));
            }
            let loads: Vec<_> = drain_socket_commands(&mut mpv)
                .into_iter()
                .filter(|message| message["command"]["name"] == "loadfile")
                .collect();
            assert_eq!(loads.len(), 1);
            assert_eq!(loads[0]["command"]["url"] == held, waits);
            server.join().unwrap();
        }
    }

    #[test]
    fn a_play_takes_over_the_lookup_its_press_started() {
        let id = "abcdefghijk";
        let url = format!("https://music.youtube.com/watch?v={id}");
        for (found_before_play, stopped_before_play) in
            [(false, false), (true, false), (false, true)]
        {
            let (client, mut mpv) = IpcStream::pair().unwrap();
            let (commands, _received) = command_channel().unwrap();
            let (events, _received) = async_channel::unbounded();
            let expire = SystemTime::now() + Duration::from_secs(6 * 60 * 60);
            let expire = expire
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let streams = native::tests::fixture().to_string();
            let streams = streams.replace("?itag=", &format!("?expire={expire}&itag="));
            // The server answers one lookup, so a second one would fail.
            let (lookup, server) = native::tests::server(vec![native::tests::homepage(), streams]);
            let resolver = StreamResolver::new(
                Path::new("unused"),
                None,
                Some(NativeResolver::new(lookup, commands.wake.clone())),
            );
            let mut actor = test_actor(
                MpvConnection::new(client),
                resolver,
                &commands.wake,
                &events,
                Path::new("unused"),
            );
            let key = StreamKey {
                url: url.clone(),
                quality: AudioQuality::Normal,
                video: None,
            };
            let upcoming = StreamKey {
                url: "https://music.youtube.com/watch?v=upcoming000".into(),
                ..key.clone()
            };
            actor.next = NextTrack::Resolved {
                target: PreparedTarget {
                    lane: ResolverLane::Fast,
                    key: upcoming.clone(),
                    track_id: 1,
                    start: 0.,
                    preparing: true,
                },
                stream: ResolvedStream {
                    key: upcoming.clone(),
                    url: "https://rr1.googlevideo.com/upcoming".into(),
                    gain_db: 0.,
                    expires: SystemTime::now() + Duration::from_secs(6 * 60 * 60),
                    available: None,
                    live_audio: None,
                    captions: crate::player::native::ResolvedCaptions::default(),
                },
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            let settle = |actor: &mut Actor, waiting: fn(&Actor) -> bool| {
                while waiting(actor) {
                    actor.load_resolved().unwrap();
                    assert!(Instant::now() < deadline, "the lookup never finished");
                    thread::sleep(Duration::from_millis(5));
                }
            };

            actor.look_up(key.clone());
            if found_before_play {
                settle(&mut actor, |actor| actor.looking_up.is_some());
                // Pressing the same song again finds it already known.
                actor.look_up(key.clone());
                assert!(actor.looking_up.is_none());
            }
            assert!(
                actor.next.matches_resolved(1, &upcoming),
                "a press leaves the upcoming song ready"
            );
            assert!(
                drain_socket_commands(&mut mpv).is_empty(),
                "a press leaves the playing song alone"
            );
            if stopped_before_play {
                actor.stop().unwrap();
                actor.look_up(key.clone());
            }
            actor
                .play(2, url.clone(), "Pressed".into(), PlayOptions::default())
                .unwrap();
            settle(&mut actor, |actor| actor.pending_play.is_some());
            let loads = drain_socket_commands(&mut mpv)
                .into_iter()
                .filter(|message| message["command"]["name"] == "loadfile")
                .count();
            assert_eq!(loads, 1);
            assert_eq!(actor.state.desired, Some(2));
            server.join().unwrap();
        }
    }

    #[test]
    fn stats_poll_stops_mpv_and_clears_failed_playback_when_track_errors_mid_read() {
        let (client, mut mpv) = IpcStream::pair().unwrap();
        mpv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (commands, _) = command_channel().unwrap();
        let (events, received) = async_channel::unbounded();
        let resolver = StreamResolver::new(Path::new("unused"), None, None);
        let mut actor = test_actor(
            MpvConnection::new(client),
            resolver,
            &commands.wake,
            &events,
            Path::new("unused"),
        );
        actor.state.desired = Some(1);
        actor.state.current = Some(1);
        actor.state.loaded = true;
        actor.state.file_active = true;
        actor.state.entries.insert(10, 1);
        actor.state.entries.insert(11, 2);
        actor.state.upcoming = Some(2);
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=upcoming000".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        actor.next = NextTrack::Appended {
            target: PreparedTarget {
                lane: ResolverLane::Fast,
                key: key.clone(),
                track_id: 2,
                start: 0.,
                preparing: true,
            },
            stream: ResolvedStream {
                key,
                url: "https://rr1.googlevideo.com/upcoming".into(),
                gain_db: 0.,
                expires: SystemTime::now() + Duration::from_secs(600),
                available: None,
                live_audio: None,
                captions: crate::player::native::ResolvedCaptions::default(),
            },
        };
        actor.stats = Some(StatsPoll {
            due: Instant::now(),
            track: None,
        });

        let server = thread::spawn(move || {
            // Answer property 1 normally, then deliver an end-file error before replying to property 2.
            let first = socket_message(&mut mpv);
            writeln!(
                mpv,
                "{}",
                json!({"request_id": first["request_id"], "error": "success", "data": "opus"})
            )
            .unwrap();
            let second = socket_message(&mut mpv);
            writeln!(
                mpv,
                "{}",
                json!({"event": "end-file", "playlist_entry_id": 10, "reason": "error"})
            )
            .unwrap();
            writeln!(
                mpv,
                "{}",
                json!({"request_id": second["request_id"], "error": "property unavailable"})
            )
            .unwrap();
            // Actor must clear the playlist and stop mpv immediately instead of polling remaining properties.
            let clear = socket_message(&mut mpv);
            let stop = socket_message(&mut mpv);
            (clear["command"].clone(), stop["command"].clone(), mpv)
        });

        let due = actor.read_stats().unwrap();
        let (clear, stop, mut mpv) = server.join().unwrap();
        assert_eq!(due, None);
        assert_eq!(clear, json!(["playlist-clear"]));
        assert_eq!(stop, json!(["stop"]));
        assert!(matches!(actor.next, NextTrack::None));
        assert!(drain_socket_commands(&mut mpv).is_empty());
        let mut saw_failure = false;
        while let Ok(event) = received.try_recv() {
            assert!(
                !matches!(event, PlayerEvent::Stats(_)),
                "aborted stats poll must not emit partial stats"
            );
            saw_failure |= matches!(
                event,
                PlayerEvent::StreamInterrupted { track_id: 1, .. }
                    | PlayerEvent::Error {
                        track_id: Some(1),
                        ..
                    }
            );
        }
        assert!(saw_failure);
    }
}
