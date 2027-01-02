use super::native;
use super::ytdlp::{ExtractorCredentials, RESOLVER_TIMEOUT, StreamPreparation, WarmResolver};
use super::{AudioQuality, VideoQuality};
use crate::os::{AsWaitable, Waitable, Waker};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const CONNECTION_FAILED: &str =
    "Could not reach YouTube. Check your connection and try again.";

#[derive(Debug)]
pub(super) struct ConnectionFailed;

impl std::fmt::Display for ConnectionFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(CONNECTION_FAILED)
    }
}

impl std::error::Error for ConnectionFailed {}

/// YouTube serves this video only to signed-in adults.
#[derive(Debug)]
pub(super) struct AgeRestricted;

impl std::fmt::Display for AgeRestricted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sign in to confirm your age")
    }
}

impl std::error::Error for AgeRestricted {}

/// YouTube serves this network, often a VPN, only to signed-in people.
#[derive(Debug)]
pub(super) struct BotCheck;

impl std::fmt::Display for BotCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "YouTube won't play music for guests on this network. Sign in, or turn off your VPN if you use one.",
        )
    }
}

impl std::error::Error for BotCheck {}

/// YouTube Music's loudness normalization, as its web player computes it
/// (base.js for youtube.player.web_20261110): a track louder than the target
/// is turned down to it, a quieter one is never boosted. The selected format's
/// values take precedence over the response's audioConfig. Stateful
/// normalization (applyStatefulNormalization) is off in the responses we get,
/// so it is not modelled. Returns the gain in dB, never above 0.
pub(super) fn normalization_gain(audio_config: &Value, format: &Value) -> f64 {
    let number = |value: &Value| value.as_f64().filter(|value| value.is_finite());
    let field = |name| number(&format[name]).or_else(|| number(&audio_config[name]));
    let gain = match field("trackAbsoluteLoudnessLkfs") {
        Some(lkfs) => {
            number(&audio_config["loudnessTargetLkfs"]).map_or(0., |target| target - lkfs)
        }
        None => field("loudnessDb").map_or(0., |loudness| -loudness),
    };
    // mpv rejects a volume-gain below its default minimum.
    gain.clamp(-96., 0.)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct StreamKey {
    pub(super) url: String,
    pub(super) quality: AudioQuality,
    pub(super) video: Option<VideoQuality>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResolverLane {
    Fast,
    Full,
    /// Full lookup after a playback failure. Recheck even a verified guest session.
    Retry,
}

#[derive(Clone)]
pub(super) struct PreparedTarget {
    pub(super) lane: ResolverLane,
    pub(super) key: StreamKey,
    pub(super) track_id: u64,
    pub(super) start: f64,
    pub(super) preparing: bool,
}

/// The line yt-dlp prints beside the URLs: when its selected formats open.
/// YouTube holds a TV client's streams until its pre-roll ad would have ended,
/// and returns 403 before then (yt-dlp #17389). yt-dlp's own downloader waits
/// for this time; the app opens URLs itself, so it waits instead of mpv.
/// A merged video lists both formats, a single format reports its own.
pub(super) const AVAILABLE_AT_PRINT: &str =
    "available_at %(requested_formats.:.available_at)j %(available_at)j";

/// The longest the player holds a stream for. Pre-roll ads last seconds; past
/// this, opening anyway shows a failure instead of an endless loading track.
const LONGEST_AD: Duration = Duration::from_secs(60);

/// How long YouTube's links last.
const LINK_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);

/// Part of the path of every live stream's playlist.
const LIVE_SOURCE: &str = "/source/yt_live_broadcast/";

#[derive(Clone)]
pub(super) struct ResolvedStream {
    pub(super) key: StreamKey,
    pub(super) url: String,
    pub(super) gain_db: f64,
    pub(super) expires: SystemTime,
    /// When YouTube serves the stream, if that is still ahead. See AVAILABLE_AT_PRINT.
    pub(super) available: Option<SystemTime>,
    /// A live video's sound. mpv can't join two streams it can't seek in one EDL.
    pub(super) live_audio: Option<String>,
    /// Validated timedtext caption tracks. Only video streams keep them: captions draw over video.
    pub(super) captions: native::ResolvedCaptions,
}

impl ResolvedStream {
    pub(super) fn parse(
        key: StreamKey,
        bytes: &[u8],
        gain_db: f64,
        now: SystemTime,
    ) -> Result<Self> {
        let text = std::str::from_utf8(bytes)?;
        let mut available = None;
        let mut urls = Vec::new();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let Some(times) = line.strip_prefix("available_at ") else {
                urls.push(line);
                continue;
            };
            // JSON numbers, lists of them, or NA: take the latest timestamp.
            available = times
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|digits| digits.parse::<u64>().ok())
                .filter_map(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
                .max()
                .filter(|available| *available > now)
                .map(|available| available.min(now + LONGEST_AD));
        }
        ensure!(
            !urls.is_empty() && urls.len() <= 2,
            "Invalid prepared stream"
        );
        let mut expires: Option<SystemTime> = None;
        for url in &urls {
            let parsed = reqwest::Url::parse(url)?;
            ensure!(
                parsed.scheme() == "https"
                    && parsed
                        .host_str()
                        .is_some_and(|host| host.ends_with(".googlevideo.com"))
                    // Tests play prepared audio and video from local files.
                    || cfg!(test)
                        && parsed.scheme() == "file"
                        && (parsed.path().ends_with(".test-stream.wav")
                            || parsed.path().ends_with(".test-stream.y4m")),
                "Unsupported prepared stream host"
            );
            if let Some(expiry) = parsed.query_pairs().find_map(|(name, value)| {
                (name == "expire")
                    .then(|| value.parse::<u64>().ok())
                    .flatten()
            }) {
                let expiry = UNIX_EPOCH
                    .checked_add(Duration::from_secs(expiry.saturating_sub(60)))
                    .context("Invalid prepared stream expiration")?;
                expires = Some(expires.map_or(expiry, |earlier| earlier.min(expiry)));
            }
        }
        // A link without an expiry is only trusted briefly.
        let expires = expires.unwrap_or(now + Duration::from_secs(5 * 60));
        // YouTube issued the links just now, so one that already expired means this
        // computer's clock is ahead.
        let expires = if expires > now {
            expires
        } else {
            now + LINK_LIFETIME
        };
        let mut live_audio = None;
        let url = match urls[..] {
            [video, audio] if video.contains(LIVE_SOURCE) => {
                live_audio = Some(audio.to_owned());
                video.to_owned()
            }
            [video, audio] => format!(
                "edl://%{}%{video};!new_stream;%{}%{audio}",
                video.len(),
                audio.len(),
            ),
            _ => urls[0].to_owned(),
        };
        Ok(Self {
            key,
            url,
            gain_db,
            expires,
            available,
            live_audio,
            captions: native::ResolvedCaptions::default(),
        })
    }

    /// The first length-prefixed URL in the two-stream EDL built by parse.
    pub(super) fn separate_video(&self) -> Option<&str> {
        let (length, streams) = self.url.strip_prefix("edl://%")?.split_once('%')?;
        streams.get(..length.parse::<usize>().ok()?)
    }

    /// Whether the video is streaming live now, rather than a recording.
    pub(super) fn is_live(&self) -> bool {
        self.url.contains(LIVE_SOURCE)
    }

    pub(super) fn select(key: StreamKey, selection: native::Selection) -> Result<Self> {
        let captions = if key.video.is_some() {
            selection.captions
        } else {
            native::ResolvedCaptions::default()
        };
        let stream = Self::parse(
            key,
            selection.urls.join("\n").as_bytes(),
            selection.gain_db,
            SystemTime::now(),
        )?;
        Ok(Self { captions, ..stream })
    }

    pub(super) fn matches(&self, key: &StreamKey) -> bool {
        self.key == *key && SystemTime::now() < self.expires
    }

    pub(super) fn can_repeat(&self, key: &StreamKey) -> bool {
        self.key == *key && !self.is_live() && RecentStreams::lasts(self)
    }

    /// Whether playing `key` again can use this stream. One a paused song would already ask
    /// to refresh can't, or the refresh would get the same links back.
    pub(super) fn plays_again(&self, key: &StreamKey) -> bool {
        self.matches(key)
            && self
                .refresh_time()
                .is_none_or(|refresh| SystemTime::now() < refresh)
    }

    /// When a paused song needs new links, unless these name no expiry.
    pub(super) fn refresh_time(&self) -> Option<SystemTime> {
        stream_refresh_time(&self.url).map(|_| self.expires - Duration::from_secs(4 * 60))
    }

    /// When YouTube starts serving the stream, if it still holds it.
    pub(super) fn opens_at(&self) -> Option<Instant> {
        let wait = self.available?.duration_since(SystemTime::now()).ok()?;
        (!wait.is_zero()).then(|| Instant::now() + wait)
    }
}

/// The streams of the last songs played or prepared, newest last, so Previous and switching
/// between song and video don't look them up again.
#[derive(Default)]
pub(super) struct RecentStreams(VecDeque<ResolvedStream>);

impl RecentStreams {
    const KEPT: usize = 10;
    /// Links last about six hours. With less than this left, a long mix could outlive them.
    const TIME_LEFT: Duration = Duration::from_secs(2 * 60 * 60);

    pub(super) fn keep(&mut self, stream: ResolvedStream) {
        self.forget(&stream.key);
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back(stream);
    }

    pub(super) fn forget(&mut self, key: &StreamKey) {
        self.0.retain(|stream| stream.key != *key);
    }

    pub(super) fn contains(&self, key: &StreamKey) -> bool {
        self.0
            .iter()
            .any(|stream| stream.key == *key && Self::lasts(stream))
    }

    pub(super) fn take(&mut self, key: &StreamKey) -> Option<ResolvedStream> {
        let index = self.0.iter().position(|stream| stream.key == *key)?;
        self.0.remove(index).filter(Self::lasts)
    }

    fn lasts(stream: &ResolvedStream) -> bool {
        SystemTime::now() + Self::TIME_LEFT < stream.expires
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// When a paused stream needs a fresh URL: five minutes before the earliest
/// `expire` of its googlevideo URLs. Video plays an EDL of two URLs.
pub(super) fn stream_refresh_time(path: &str) -> Option<SystemTime> {
    path.split(['?', '&'])
        .skip(1)
        .filter_map(|parameter| parameter.strip_prefix("expire="))
        .filter_map(|value| {
            value
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse::<u64>()
                .ok()
        })
        .min()
        .and_then(|expiry| {
            UNIX_EPOCH.checked_add(Duration::from_secs(expiry.saturating_sub(5 * 60)))
        })
}

impl StreamKey {
    pub(super) fn lane(&self, preparing: bool, signed_in: bool) -> ResolverLane {
        if self.video.is_some_and(VideoQuality::uses_full_resolver)
            || (preparing && signed_in && self.quality == AudioQuality::High)
        {
            ResolverLane::Full
        } else {
            ResolverLane::Fast
        }
    }

    pub(super) fn selector(&self) -> String {
        self.video
            .map(|video| video.selector(self.quality))
            .unwrap_or_else(|| self.quality.selector().to_owned())
    }
}

fn resolve_native_stream(lookup: &native::Lookup, key: StreamKey) -> Result<ResolvedStream> {
    let url = reqwest::Url::parse(&key.url)?;
    let id = url
        .query_pairs()
        .find_map(|(name, value)| (name == "v").then(|| value.into_owned()))
        .context("Missing video ID")?;
    let selection = lookup.lookup(&id, key.quality, key.video)?;
    ResolvedStream::select(key, selection)
}

/// When the lookup a worker is running began.
#[derive(Clone, Default)]
struct BusySince(Arc<Mutex<Option<Instant>>>);

impl BusySince {
    fn get(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, since: Option<Instant>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = since;
    }
}

struct NativeWorker {
    requests: Sender<(u64, StreamKey)>,
    /// A request can wait behind superseded lookups, so its own timer says nothing about
    /// whether the network stalled.
    busy_since: BusySince,
    #[cfg(test)]
    thread: thread::JoinHandle<()>,
}

pub(super) struct NativeResolver {
    pub(super) lookup: native::Lookup,
    wake: Arc<Waker>,
    play_worker: Option<NativeWorker>,
    prepare_worker: Option<NativeWorker>,
    /// The worker left to finish a superseded lookup so that the next one could start at once.
    superseded: BusySince,
    sender: Sender<(u64, Result<ResolvedStream>)>,
    receiver: Receiver<(u64, Result<ResolvedStream>)>,
    target: Option<PreparedTarget>,
    dispatched_to_prepare: bool,
    generation: Arc<AtomicU64>,
    started: Instant,
}

impl NativeResolver {
    pub(super) fn new(lookup: native::Lookup, wake: Arc<Waker>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            lookup,
            wake,
            play_worker: None,
            prepare_worker: None,
            superseded: BusySince::default(),
            sender,
            receiver,
            target: None,
            dispatched_to_prepare: false,
            generation: Arc::new(AtomicU64::new(0)),
            started: Instant::now(),
        }
    }

    fn cancel(&mut self) {
        if self.target.take().is_some() {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn spawn_worker(&mut self, preparing: bool) -> Result<&NativeWorker> {
        let (requests, jobs) = mpsc::channel::<(u64, StreamKey)>();
        let lookup = self.lookup.clone();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        let latest = self.generation.clone();
        let busy_since = BusySince::default();
        let busy = busy_since.clone();
        let name = if preparing {
            "stream-prepare"
        } else {
            "stream-lookup"
        };
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                // Drain superseded requests queued while the previous lookup ran.
                while let Ok(newer) = jobs.try_recv() {
                    job = newer;
                }
                let (generation, key) = job;
                if generation != latest.load(Ordering::Acquire) {
                    continue;
                }
                busy.set(Some(Instant::now()));
                let result = resolve_native_stream(&lookup, key);
                busy.set(None);
                if generation == latest.load(Ordering::Acquire)
                    && sender.send((generation, result)).is_ok()
                {
                    wake.wake();
                }
            }
        })?;
        #[cfg(not(test))]
        drop(thread);
        let slot = if preparing {
            &mut self.prepare_worker
        } else {
            &mut self.play_worker
        };
        Ok(slot.insert(NativeWorker {
            requests,
            busy_since,
            #[cfg(test)]
            thread,
        }))
    }

    fn start(&mut self, target: PreparedTarget) -> Result<()> {
        if self
            .target
            .as_ref()
            .is_some_and(|current| current.key == target.key)
        {
            self.target = Some(target);
            return Ok(());
        }
        self.target = None;
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let key = target.key.clone();
        let preparing = target.preparing;
        let worker = if preparing {
            &mut self.prepare_worker
        } else {
            &mut self.play_worker
        };
        // One at a time, so skipping quickly through songs does not look all of them up.
        if self.superseded.get().is_none()
            && let Some(busy) = worker.take_if(|worker| worker.busy_since.get().is_some())
        {
            self.superseded = busy.busy_since;
        }
        let sent = worker
            .as_ref()
            .is_some_and(|worker| worker.requests.send((generation, key.clone())).is_ok());
        if !sent {
            *worker = None;
            self.spawn_worker(preparing)?
                .requests
                .send((generation, key))
                .map_err(|_| anyhow::anyhow!("Native lookup worker stopped"))?;
        }
        self.started = Instant::now();
        self.dispatched_to_prepare = preparing;
        self.target = Some(target);
        Ok(())
    }

    fn finish(&mut self) -> Option<(PreparedTarget, Result<ResolvedStream>, Instant)> {
        let current_generation = self.generation.load(Ordering::Acquire);
        while let Ok((generation, result)) = self.receiver.try_recv() {
            if generation == current_generation
                && let Some(target) = self.target.take()
            {
                return Some((target, result, self.started));
            }
        }
        if self.started.elapsed() >= native::BUDGET
            && let Some(target) = self.target.take()
        {
            self.generation.fetch_add(1, Ordering::AcqRel);
            let worker = if self.dispatched_to_prepare {
                &self.prepare_worker
            } else {
                &self.play_worker
            };
            // Pause native lookups only when one has run past its budget, not when this request
            // spent its budget queued behind a slow lookup that was then superseded.
            if worker.as_ref().is_some_and(|worker| {
                worker
                    .busy_since
                    .get()
                    .is_some_and(|since| since.elapsed() >= native::BUDGET)
            }) {
                self.lookup.stalled();
            }
            return Some((
                target,
                Err(anyhow::anyhow!("Native lookup timed out")),
                self.started,
            ));
        }
        None
    }
}

impl Drop for NativeResolver {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.play_worker.take();
        self.prepare_worker.take();
    }
}

/// How long a new request waits for an abandoned warm lookup to finish before
/// respawning the process. Keeps the warm EJS cache across skips without
/// stalling behind a hung lookup.
const DRAIN_TIMEOUT_PLAY: Duration = Duration::from_secs(2);
const DRAIN_TIMEOUT_PREPARE: Duration = Duration::from_secs(5);
/// Reap an idle Python/yt-dlp warm resolver after five minutes of inactivity
/// so its memory returns to the OS when full-lane extraction is no longer used.
const WARM_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(super) struct StreamResolver {
    ytdlp: PathBuf,
    warm: Option<WarmResolver>,
    warm_enabled: bool,
    warm_idle_timeout: Duration,
    one_shot: Option<StreamPreparation>,
    target: Option<PreparedTarget>,
    started: Instant,
    pub(super) native: Option<NativeResolver>,
}

impl StreamResolver {
    pub(super) fn new(
        ytdlp: &Path,
        credentials: Option<&ExtractorCredentials>,
        native: Option<NativeResolver>,
    ) -> Self {
        let eager = native.is_none();
        let mut resolver = Self {
            ytdlp: ytdlp.to_owned(),
            warm_enabled: true,
            warm_idle_timeout: WARM_IDLE_TIMEOUT,
            warm: None,
            one_shot: None,
            target: None,
            started: Instant::now(),
            native,
        };
        if eager {
            resolver.warm_up(credentials);
        }
        resolver
    }

    pub(super) fn warm_up(&mut self, credentials: Option<&ExtractorCredentials>) {
        if self.warm.is_none() && self.warm_enabled {
            self.warm = WarmResolver::start(&self.ytdlp, credentials).ok();
            self.warm_enabled = self.warm.is_some();
        }
    }

    pub(super) fn fd(&self) -> Option<Waitable<'_>> {
        self.warm
            .as_ref()
            .map(|warm| warm.output.as_waitable())
            .or_else(|| self.one_shot.as_ref().map(|job| job.exited.as_waitable()))
    }

    fn drain_timeout(&self) -> Duration {
        match &self.target {
            Some(target) if !target.preparing => DRAIN_TIMEOUT_PLAY,
            Some(_) => DRAIN_TIMEOUT_PREPARE,
            None => RESOLVER_TIMEOUT,
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let startup = self
            .warm
            .as_ref()
            .filter(|warm| !warm.ready)
            .map(|warm| warm.started + RESOLVER_TIMEOUT);
        let draining = self
            .warm
            .as_ref()
            .filter(|warm| warm.discarding)
            .and_then(|warm| warm.in_flight)
            .map(|started| started + self.drain_timeout());
        let idle = self
            .warm
            .as_ref()
            .filter(|warm| self.target.is_none() && warm.is_idle())
            .map(|warm| warm.last_used + self.warm_idle_timeout);
        let request = self
            .target
            .as_ref()
            .map(|_| self.started + RESOLVER_TIMEOUT);
        let native = self
            .native
            .as_ref()
            .filter(|native| native.target.is_some())
            .map(|native| native.started + native::BUDGET);
        startup
            .into_iter()
            .chain(draining)
            .chain(idle)
            .chain(request)
            .chain(native)
            .min()
    }

    pub(super) fn stop(&mut self) {
        if let Some(native) = &mut self.native {
            native.cancel();
        }
        self.warm.take();
        self.one_shot.take();
        self.target = None;
    }

    pub(super) fn cancel(&mut self) {
        if let Some(native) = &mut self.native {
            native.cancel();
        }
        self.one_shot.take();
        if self.target.take().is_some()
            && let Some(warm) = &mut self.warm
        {
            warm.discard();
        }
    }

    pub(super) fn start(
        &mut self,
        mut target: PreparedTarget,
        credentials: Option<&ExtractorCredentials>,
    ) -> Result<()> {
        if target.lane == ResolverLane::Fast
            && let Some(native) = &mut self.native
        {
            if native.start(target.clone()).is_ok() {
                return Ok(());
            }
            target.lane = ResolverLane::Full;
        }
        if let Some(native) = &mut self.native
            && native
                .target
                .as_ref()
                .is_some_and(|current| current.key == target.key)
        {
            native.cancel();
        }
        // A guest retry on a warm resolver needs its own probe even if Python is
        // already looking up this song without `verify`.
        let needs_guest_verify =
            target.lane == ResolverLane::Retry && credentials.is_none() && self.warm.is_some();
        if self.target.as_ref().is_some_and(|current| {
            current.key == target.key
                && (!needs_guest_verify || current.lane == ResolverLane::Retry)
        }) {
            self.target = Some(target);
            return Ok(());
        }
        // Only supersede the full extractor here. Native clicks are independent.
        self.one_shot.take();
        let previous = self.target.take();
        if let Some(warm) = &mut self.warm {
            let superseding_play = previous.as_ref().is_some_and(|prev| !prev.preparing);
            if superseding_play {
                self.warm.take();
            } else {
                if previous.is_some() {
                    warm.discard();
                }
                let limit = if target.preparing {
                    DRAIN_TIMEOUT_PREPARE
                } else {
                    DRAIN_TIMEOUT_PLAY
                };
                if warm.discarding
                    && warm
                        .in_flight
                        .is_some_and(|started| started.elapsed() >= limit)
                {
                    self.warm.take();
                }
            }
        }
        self.warm_up(credentials);
        self.started = Instant::now();
        let target = self.target.insert(target);
        if let Some(warm) = &mut self.warm {
            if warm.send(target).is_ok() {
                return Ok(());
            }
            self.warm_enabled = warm.ready;
            self.warm.take();
        }
        match StreamPreparation::start(target.clone(), &self.ytdlp, credentials) {
            Ok(job) => self.one_shot = Some(job),
            Err(error) => {
                self.target = None;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn retain(&mut self, play: Option<&PreparedTarget>, next: Option<&PreparedTarget>) {
        let wanted = [play, next];
        if let Some(current) = &mut self.target {
            if let Some(target) = wanted
                .into_iter()
                .flatten()
                .find(|target| target.key == current.key)
            {
                current.track_id = target.track_id;
                current.start = target.start;
                current.preparing &= target.preparing;
            } else {
                self.one_shot.take();
                self.target = None;
                if let Some(warm) = &mut self.warm {
                    warm.discard();
                }
            }
        }
        if let Some(native) = &mut self.native
            && let Some(current) = &mut native.target
        {
            if let Some(target) = wanted
                .into_iter()
                .flatten()
                .find(|target| target.lane == ResolverLane::Fast && target.key == current.key)
            {
                current.track_id = target.track_id;
                current.start = target.start;
                current.preparing &= target.preparing;
            } else {
                native.cancel();
            }
        }
    }

    /// `play` is the song waiting to load. A failed native preparation must not
    /// take the full extractor from it; preparation restarts once it loads.
    pub(super) fn finish(
        &mut self,
        play: Option<&PreparedTarget>,
        credentials: Option<&ExtractorCredentials>,
    ) -> Option<(PreparedTarget, Result<ResolvedStream>)> {
        if let Some((mut target, result, started)) =
            self.native.as_mut().and_then(NativeResolver::finish)
        {
            // yt-dlp can't pass a guest through YouTube's age check either.
            // A signed-in adult can, so their full lookup still runs.
            if result.is_ok()
                || credentials.is_none()
                    && result
                        .as_ref()
                        .is_err_and(|error| error.is::<AgeRestricted>())
            {
                return Some((target, result));
            }
            let serving_play = play.is_some_and(|play| {
                play.track_id != target.track_id
                    && self
                        .target
                        .as_ref()
                        .is_some_and(|current| current.key == play.key)
            });
            if !serving_play {
                target.lane = ResolverLane::Full;
                if let Err(error) = self.start(target.clone(), credentials) {
                    return Some((target, Err(error)));
                }
                self.started = started;
            }
        }
        let drain_timeout = self.drain_timeout();
        let mut result = None;
        if self.warm.as_ref().is_some_and(|warm| {
            warm.discarding
                && warm
                    .in_flight
                    .is_some_and(|started| started.elapsed() >= drain_timeout)
        }) {
            self.warm.take();
            if let Some(target) = self.target.clone() {
                self.warm_up(credentials);
                self.started = Instant::now();
                let sent = self
                    .warm
                    .as_mut()
                    .is_some_and(|warm| warm.send(&target).is_ok());
                if !sent {
                    if let Some(warm) = self.warm.take() {
                        self.warm_enabled = warm.ready;
                    }
                    match StreamPreparation::start(target, &self.ytdlp, credentials) {
                        Ok(job) => self.one_shot = Some(job),
                        Err(error) => result = Some(Err(error)),
                    }
                }
            }
        }
        if self.target.is_none()
            && self.warm.as_ref().is_some_and(|warm| {
                warm.is_idle() && warm.last_used.elapsed() >= self.warm_idle_timeout
            })
        {
            self.warm.take();
        }
        if let Some(warm) = &mut self.warm {
            let response = if !warm.ready && warm.started.elapsed() >= RESOLVER_TIMEOUT {
                Err(anyhow::anyhow!("Resolver did not start"))
            } else {
                warm.read()
            };
            match response {
                Ok(Some(selection)) => {
                    if let Some(target) = &self.target {
                        result = Some(selection.and_then(|selection| {
                            ResolvedStream::select(target.key.clone(), selection)
                        }));
                    }
                }
                Err(_) => {
                    // Unsupported installs and servers that never start keep the CLI
                    // path, with the very same account/plugin/cookie arguments. A
                    // server that crashed after starting is respawned on the next request.
                    self.warm_enabled = warm.ready;
                    self.warm.take();
                    if let Some(target) = &self.target {
                        match StreamPreparation::start(target.clone(), &self.ytdlp, credentials) {
                            Ok(job) => {
                                self.started = Instant::now();
                                self.one_shot = Some(job);
                            }
                            Err(error) => result = Some(Err(error)),
                        }
                    }
                }
                Ok(None) => {}
            }
        }
        if result.is_none()
            && let Some(job) = &mut self.one_shot
        {
            match job.finish() {
                Ok(Some(stream)) => result = Some(Ok(stream)),
                Err(error) => result = Some(Err(error)),
                Ok(None) => {}
            }
        }
        if result.is_none() && self.target.is_some() && self.started.elapsed() >= RESOLVER_TIMEOUT {
            self.warm.take();
            result = Some(Err(anyhow::anyhow!("Stream resolution timed out")));
        }
        let result = result?;
        self.one_shot.take();
        Some((self.target.take()?, result))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::auth::PlaybackCredentials;
    #[cfg(unix)]
    use crate::os::IpcStream;
    #[cfg(unix)]
    use crate::os::write_executable;
    use crate::player::PlayOptions;
    use crate::player::command_channel;
    #[cfg(unix)]
    use crate::player::{
        actor::wait_for_player_input,
        find_ytdlp,
        ytdlp::{
            tests::{alive, signed_in, synthetic_account, synthetic_credentials},
            write_account_extractor,
        },
    };
    use serde_json::json;
    #[cfg(unix)]
    use std::{fs, io::Write};

    pub(crate) fn resolver_target(id: &str, track_id: u64) -> PreparedTarget {
        PreparedTarget {
            lane: ResolverLane::Full,
            key: StreamKey {
                url: format!("https://music.youtube.com/watch?v={id}"),
                quality: AudioQuality::Normal,
                video: None,
            },
            track_id,
            start: 0.,
            preparing: false,
        }
    }

    #[test]
    fn resolver_lanes_keep_clicks_fast_and_prepare_premium_audio() {
        for quality in AudioQuality::ALL {
            for video in [None].into_iter().chain(VideoQuality::ALL.map(Some)) {
                let key = StreamKey {
                    quality,
                    video,
                    ..resolver_target("abcdefghijk", 1).key
                };
                let above_1080 = matches!(video, Some(VideoQuality::P1440 | VideoQuality::P2160));
                for signed_in in [false, true] {
                    assert_eq!(
                        key.lane(false, signed_in),
                        if above_1080 {
                            ResolverLane::Full
                        } else {
                            ResolverLane::Fast
                        }
                    );
                    assert_eq!(
                        key.lane(true, signed_in),
                        if above_1080 || (signed_in && quality == AudioQuality::High) {
                            ResolverLane::Full
                        } else {
                            ResolverLane::Fast
                        }
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    fn synthetic_resolver_plugin(directory: &Path) -> PathBuf {
        let plugin = write_account_extractor(directory).unwrap();
        let path = plugin.join("account/yt_dlp_plugins/extractor/account.py");
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        // The actual account plugin is discovered normally. Replace only remote
        // extraction for these process-lifetime tests; Python tests cover identity checks.
        writeln!(file, r#"
import json, os, signal, subprocess, sys
from pathlib import Path

def initialize(self):
    self._account

def extract(self, url):
    self.calls = getattr(self, 'calls', 0) + 1
    if url.endswith('blocked0000'):
        child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])
        Path({ready:?}).write_text(json.dumps({{'pid': os.getpid(), 'child': child.pid}}))
        os.kill(os.getpid(), signal.SIGSTOP)
    return {{'id': 'abcdefghijk', 'title': 'Synthetic', 'formats': [{{
        'format_id': 'audio', 'ext': 'webm', 'vcodec': 'none', 'acodec': 'opus',
        'url': 'https://rr1.googlevideo.com/audio?call=' + str(self.calls) + '&identity=' + self._account['data_sync_id']}}]}}

YtMusicAccountIE._real_initialize = initialize
YtMusicAccountIE._real_extract = extract
"#, ready=directory.join("ready").to_str().unwrap()).unwrap();
        plugin
    }

    #[cfg(unix)]
    fn resolved(
        resolver: &mut StreamResolver,
        credentials: Option<&ExtractorCredentials>,
    ) -> ResolvedStream {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some((_, result)) = resolver.finish(None, credentials) {
                return result.unwrap();
            }
            assert!(Instant::now() < deadline, "resolver did not answer");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    fn resolver_test_ytdlp() -> PathBuf {
        std::env::var_os("YT_DLP_TEST_ZIPAPP")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| find_ytdlp().unwrap())
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires the reviewed yt-dlp (synthetic account and process group, no network)"]
    fn warm_resolver_reuses_requests_and_supersession_kills_the_process_group() {
        let directory = tempfile::tempdir().unwrap();
        let plugin = synthetic_resolver_plugin(directory.path());
        let credentials = signed_in(synthetic_credentials("INVENTED_FIRST"), &plugin);
        let ytdlp = resolver_test_ytdlp();
        let mut resolver = StreamResolver::new(&ytdlp, Some(&credentials), None);
        let pid = resolver.warm.as_ref().unwrap().child.id();
        let blocked = resolver_target("blocked0000", 1);
        resolver.start(blocked.clone(), Some(&credentials)).unwrap();
        let ready = directory.path().join("ready");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "synthetic extractor did not start"
            );
            // Like the actor: the signed-in request goes out once the resolver is ready.
            assert!(resolver.finish(None, Some(&credentials)).is_none());
            thread::sleep(Duration::from_millis(5));
        }
        let child = serde_json::from_slice::<Value>(&fs::read(ready).unwrap()).unwrap()["child"]
            .as_u64()
            .unwrap();
        resolver
            .start(
                PreparedTarget {
                    track_id: 2,
                    ..blocked
                },
                Some(&credentials),
            )
            .unwrap();
        assert_eq!(
            resolver.warm.as_ref().unwrap().child.id(),
            pid,
            "Play of the preparing track must keep its request"
        );
        resolver
            .start(resolver_target("abcdefghijk", 3), Some(&credentials))
            .unwrap();
        assert!(
            !alive(pid),
            "superseded resolver must be reaped synchronously"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let stat = fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default();
            if stat.is_empty() || stat.split_once(") ").unwrap().1.starts_with('Z') {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "JS runtime survived process-group cancellation"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let new_pid = resolver.warm.as_ref().unwrap().child.id();
        assert_ne!(pid, new_pid);
        assert!(
            resolved(&mut resolver, Some(&credentials))
                .url
                .contains("call=1")
        );
        resolver
            .start(resolver_target("dQw4w9WgXcQ", 4), Some(&credentials))
            .unwrap();
        assert!(
            resolved(&mut resolver, Some(&credentials))
                .url
                .contains("call=2")
        );
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), new_pid);
        // A crash after startup falls back once, then the next request is warm again.
        unsafe { libc::kill(new_pid as i32, libc::SIGKILL) };
        resolver
            .start(resolver_target("abcdefghijk", 5), Some(&credentials))
            .unwrap();
        assert!(
            resolved(&mut resolver, Some(&credentials))
                .url
                .contains("call=1")
        );
        resolver
            .start(resolver_target("dQw4w9WgXcQ", 6), Some(&credentials))
            .unwrap();
        let respawned = resolver
            .warm
            .as_ref()
            .expect("warm resolver respawned")
            .child
            .id();
        assert_ne!(respawned, new_pid);
        resolved(&mut resolver, Some(&credentials));
        drop(resolver);
        assert!(!alive(respawned));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires the reviewed yt-dlp (synthetic accounts, no network)"]
    fn warm_credential_change_respawns_with_the_new_account() {
        let directory = tempfile::tempdir().unwrap();
        let plugin = synthetic_resolver_plugin(directory.path());
        let credentials = signed_in(synthetic_credentials("INVENTED_FIRST"), &plugin);
        let ytdlp = resolver_test_ytdlp();
        let mut resolver = StreamResolver::new(&ytdlp, Some(&credentials), None);
        resolver
            .start(resolver_target("abcdefghijk", 1), Some(&credentials))
            .unwrap();
        assert!(
            resolved(&mut resolver, Some(&credentials))
                .url
                .contains("identity=brand||user")
        );
        let pid = resolver.warm.as_ref().unwrap().child.id();
        resolver.stop();
        assert!(!alive(pid));
        let credentials = signed_in(
            synthetic_account("INVENTED_SECOND", "3", "other", "second"),
            &plugin,
        );
        resolver = StreamResolver::new(&ytdlp, Some(&credentials), None);
        resolver
            .start(resolver_target("abcdefghijk", 2), Some(&credentials))
            .unwrap();
        assert!(
            resolved(&mut resolver, Some(&credentials))
                .url
                .contains("identity=other||second")
        );
    }

    #[cfg(unix)]
    pub(crate) fn synthetic_full_extractor(directory: &Path, blocked: bool) -> PathBuf {
        let interpreter = directory.join("python3");
        let response = if blocked {
            format!(
                "echo started > {}; exec sleep 60",
                directory.join("started").display()
            )
        } else {
            // The loudness shape ytdlp_resolver.py reported for fJ9rUzIMcZQ.
            "printf '%s\\n' '{\"urls\":[\"https://rr1.googlevideo.com/full\"],\"loudness\":{\"audioConfig\":{\"trackAbsoluteLoudnessLkfs\":-11.71,\"loudnessTargetLkfs\":-14},\"format\":{\"loudnessDb\":2.29,\"trackAbsoluteLoudnessLkfs\":-11.71}}}'".into()
        };
        write_executable(
            &interpreter,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"ready\":true}}'\nprintf '%s\\n' \"$$\" > \"${{0%/*}}/warm.pid\"\nwhile IFS= read -r request; do {response}; done\n"
            ),
        );
        let extractor = directory.join("extractor");
        fs::write(&extractor, format!("#!{}\n", interpreter.display())).unwrap();
        extractor
    }

    #[cfg(unix)]
    #[test]
    fn guest_native_lookup_starts_the_full_resolver_only_on_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), false);
        let (commands, _received) = command_channel().unwrap();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            native::tests::fixture().to_string(),
            "invalid json".into(),
        ]);
        let native = NativeResolver::new(lookup, commands.wake);
        let mut resolver = StreamResolver::new(&extractor, None, Some(native));
        assert!(resolver.fd().is_none());

        let mut track = resolver_target("abcdefghijk", 1);
        track.lane = ResolverLane::Fast;
        resolver.start(track.clone(), None).unwrap();
        let native_stream = resolved(&mut resolver, None);
        assert!(!native_stream.url.ends_with("/full"));
        assert!(resolver.fd().is_none());

        track.track_id = 2;
        resolver.start(track, None).unwrap();
        let full_stream = resolved(&mut resolver, None);
        assert!(full_stream.url.ends_with("/full"));
        assert!(resolver.fd().is_some());
        server.join().unwrap();
    }

    /// YouTube's age check (VISIONOS response for dqRZDebPIGs, 2026-12-07)
    /// fails a guest at once, without the full lookup, which can't pass it either.
    #[cfg(unix)]
    #[test]
    fn guest_age_check_fails_without_the_full_resolver() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), false);
        let (commands, _received) = command_channel().unwrap();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            include_str!("fixtures/age_restricted_player.json").into(),
        ]);
        let mut resolver = StreamResolver::new(
            &extractor,
            None,
            Some(NativeResolver::new(lookup, commands.wake)),
        );
        let mut track = resolver_target("dqRZDebPIGs", 1);
        track.lane = ResolverLane::Fast;
        resolver.start(track, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = loop {
            if let Some((_, Err(error))) = resolver.finish(None, None) {
                break error;
            }
            assert!(Instant::now() < deadline, "resolver did not answer");
            thread::sleep(Duration::from_millis(5));
        };
        assert!(error.is::<AgeRestricted>(), "{error:#}");
        assert!(resolver.fd().is_none() && resolver.target.is_none());
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn native_click_during_full_preparation_does_not_wait_or_restart_python() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), true);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let (commands, _received) = command_channel().unwrap();
        let (lookup, server) = native::tests::server(vec![
            native::tests::homepage(),
            native::tests::fixture().to_string(),
        ]);
        resolver.native = Some(NativeResolver::new(lookup, commands.wake.clone()));
        let preparation = resolver_target("blocked0000", 1);
        resolver.start(preparation.clone(), None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !directory.path().join("started").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let pid = resolver.warm.as_ref().unwrap().child.id();
        let mut click = resolver_target("abcdefghijk", 2);
        click.lane = ResolverLane::Fast;
        let start = Instant::now();
        resolver.start(click.clone(), None).unwrap();
        resolver.retain(Some(&click), Some(&preparation));
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (target, stream) = loop {
            if let Some(result) = resolver.finish(None, None) {
                break result;
            }
            assert!(start.elapsed() < Duration::from_secs(2));
            wait_for_player_input(
                &socket,
                &commands.wake,
                resolver.fd(),
                Some(start + Duration::from_secs(2)),
            )
            .unwrap();
        };
        assert_eq!(target.track_id, 2);
        assert!(stream.unwrap().url.contains("itag=251"));
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);
        assert_eq!(resolver.target.as_ref().unwrap().track_id, 1);
        assert!(alive(pid));
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_native_preparation_leaves_the_full_reload_running() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), true);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let (commands, _received) = command_channel().unwrap();
        let (lookup, server) =
            native::tests::server(vec![native::tests::homepage(), "invalid json".into()]);
        resolver.native = Some(NativeResolver::new(lookup, commands.wake.clone()));
        // The next song starts natively, then the current song's automatic
        // reload takes the full extractor while that preparation is in flight.
        let mut preparation = resolver_target("abcdefghijk", 2);
        preparation.lane = ResolverLane::Fast;
        resolver.start(preparation.clone(), None).unwrap();
        let reload = resolver_target("blocked0000", 1);
        resolver.start(reload.clone(), None).unwrap();
        let pid = resolver.warm.as_ref().unwrap().child.id();
        resolver.retain(Some(&reload), Some(&preparation));
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let start = Instant::now();
        loop {
            assert!(resolver.finish(Some(&reload), None).is_none());
            if resolver.native.as_ref().unwrap().target.is_none() {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2));
            wait_for_player_input(
                &socket,
                &commands.wake,
                resolver.fd(),
                Some(start + Duration::from_secs(2)),
            )
            .unwrap();
        }
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);
        assert_eq!(resolver.target.as_ref().unwrap().track_id, 1);
        assert!(resolver.deadline().is_some());
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn native_failures_fall_back_to_the_same_full_resolver() {
        let mut cipher = native::tests::fixture();
        for field in ["formats", "adaptiveFormats"] {
            for format in cipher["streamingData"][field].as_array_mut().unwrap() {
                format.as_object_mut().unwrap().remove("url");
                format["signatureCipher"] = json!("s=encrypted");
            }
        }
        for response in ["invalid json".into(),json!({"videoDetails":{"videoId":"abcdefghijk"},"playabilityStatus":{"status":"UNPLAYABLE"}}).to_string(),cipher.to_string()] {
            let directory = tempfile::tempdir().unwrap();
            let extractor = synthetic_full_extractor(directory.path(), false);
            let mut resolver = StreamResolver::new(&extractor, None, None);
            let pid = resolver.warm.as_ref().unwrap().child.id();
            let (commands,_received) = command_channel().unwrap();
            let (lookup,server) = native::tests::server(vec![native::tests::homepage(),response]);
            resolver.native = Some(NativeResolver::new(lookup,commands.wake.clone()));
            let mut target = resolver_target("abcdefghijk",7);
            target.lane = ResolverLane::Fast;
            resolver.start(target,None).unwrap();
            let stream = resolved(&mut resolver,None);
            assert!(stream.url.ends_with("/full"));
            assert!((stream.gain_db + 2.29).abs() < 1e-9, "{}", stream.gain_db);
            assert_eq!(resolver.warm.as_ref().unwrap().child.id(),pid);
            server.join().unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn retry_rechecks_the_guest_session_even_when_preparing_the_same_song() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = counting_full_extractor(directory.path(), 0);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let mut target = resolver_target("abcdefghijk", 1);
        target.preparing = true;
        resolver.start(target.clone(), None).unwrap();

        target.preparing = false;
        target.lane = ResolverLane::Retry;
        resolver.start(target, None).unwrap();
        let pending = resolver.warm.as_ref().unwrap().request.as_ref().unwrap();
        let request: Value = serde_json::from_slice(pending).unwrap();
        assert_eq!(request["verify"], true);
        assert!(resolved(&mut resolver, None).url.ends_with("call=2"));
    }

    #[cfg(unix)]
    #[test]
    fn a_fast_lookup_in_flight_never_answers_a_full_request() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), true);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let (commands, _received) = command_channel().unwrap();
        let mut native = NativeResolver::new(native::Lookup::new().unwrap(), commands.wake);
        let mut target = resolver_target("abcdefghijk", 1);
        target.lane = ResolverLane::Fast;
        native.target = Some(target.clone());
        let stream = ResolvedStream::parse(
            target.key.clone(),
            b"https://rr1.googlevideo.com/obsolete",
            0.,
            SystemTime::now(),
        )
        .unwrap();
        native
            .sender
            .send((native.generation.load(Ordering::Acquire), Ok(stream)))
            .unwrap();
        resolver.native = Some(native);
        target.lane = ResolverLane::Full;
        resolver.start(target, None).unwrap();
        assert!(resolver.finish(None, None).is_none());
        assert!(resolver.native.as_ref().unwrap().target.is_none());
        assert_eq!(resolver.target.as_ref().unwrap().lane, ResolverLane::Full);
    }

    #[cfg(unix)]
    #[test]
    fn resolver_startup_and_request_deadlines_wake_without_output() {
        let directory = tempfile::tempdir().unwrap();
        let interpreter = directory.path().join("python3");
        write_executable(&interpreter, "#!/bin/sh\nexec sleep 60\n");
        let extractor = directory.path().join("extractor");
        fs::write(&extractor, format!("#!{}\n", interpreter.display())).unwrap();
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        for ready in [false, true] {
            let mut resolver = StreamResolver::new(&extractor, None, None);
            assert!(resolver.warm.is_some());
            let started = Instant::now().checked_sub(Duration::from_secs(30)).unwrap();
            let warm = resolver.warm.as_mut().unwrap();
            warm.ready = ready;
            warm.started = started;
            if ready {
                resolver.started = started;
                resolver.target = Some(resolver_target("abcdefghijk", 1));
            }
            let deadline = resolver.deadline().unwrap();
            assert!(deadline <= Instant::now());
            assert!(
                !wait_for_player_input(&socket, &commands.wake, resolver.fd(), Some(deadline))
                    .unwrap()
            );
            let result = resolver.finish(None, None);
            if ready {
                assert!(
                    result
                        .unwrap()
                        .1
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("timed out")
                );
            } else {
                assert!(result.is_none());
            }
            assert!(resolver.warm.is_none());
            assert!(resolver.deadline().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn unsupported_interpreters_and_failed_warm_start_use_one_shot_resolution() {
        for fails_start in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let ytdlp = directory.path().join("yt-dlp");
            let interpreter = if fails_start {
                let path = directory.path().join("python3");
                write_executable(
                    &path,
                    "#!/bin/sh\nif [ \"$1\" = -I ]; then exit 23; fi\nexec /bin/sh \"$@\"\n",
                );
                path
            } else {
                PathBuf::from("/bin/sh")
            };
            write_executable(
                &ytdlp,
                format!(
                    "#!{}\nprintf '%s\\n' 'https://rr1.googlevideo.com/audio?mode=oneshot'\n",
                    interpreter.display()
                ),
            );
            let mut resolver = StreamResolver::new(&ytdlp, None, None);
            resolver
                .start(resolver_target("abcdefghijk", 1), None)
                .unwrap();
            assert!(resolved(&mut resolver, None).url.ends_with("mode=oneshot"));
            assert!(resolver.warm.is_none() && !resolver.warm_enabled);
            resolver
                .start(resolver_target("dQw4w9WgXcQ", 2), None)
                .unwrap();
            assert!(resolved(&mut resolver, None).url.ends_with("mode=oneshot"));
        }
    }

    #[cfg(unix)]
    /// What a stub extractor saw of its own process: descriptors, argv,
    /// environment and the credentials it read from stdin.
    struct HandOff {
        fds: Vec<String>,
        visible: String,
        received: Vec<u8>,
    }

    #[cfg(unix)]
    fn hand_off(warm: bool, credentials: Option<&ExtractorCredentials>) -> HandOff {
        let directory = tempfile::tempdir().unwrap();
        let report = directory.path().join("report");
        // The stub lists its descriptors and copies its argv and environment,
        // then keeps the first line it reads: credentials, or a guest's request.
        let record = format!(
            "ls /dev/fd > {report}.fds\n{{ printf '%s\\n' \"$0\" \"$@\"; env; }} > {report}.visible\n",
            report = report.display()
        );
        let script = if warm {
            let interpreter = directory.path().join("python3");
            write_executable(
                &interpreter,
                format!(
                    "#!/bin/sh\n{record}case \"$*\" in *--use-extractors*) IFS= read -r line; printf '%s\\n' \"$line\" > {report}.stdin;; esac\nprintf '%s\\n' '{{\"ready\":true}}'\nwhile IFS= read -r request; do [ -e {report}.stdin ] || printf '%s\\n' \"$request\" > {report}.stdin; printf '%s\\n' '{{\"urls\":[\"https://rr1.googlevideo.com/warm\"]}}'; done\n",
                    report = report.display()
                ),
            );
            format!("#!{}\n", interpreter.display())
        } else {
            format!(
                "#!/bin/sh\n{record}cat > {report}.stdin\nprintf '%s\\n' 'https://rr1.googlevideo.com/oneshot'\n",
                report = report.display()
            )
        };
        let extractor = directory.path().join("extractor");
        write_executable(&extractor, script);
        let mut resolver = StreamResolver::new(&extractor, credentials, None);
        assert_eq!(resolver.warm.is_some(), warm);
        resolver
            .start(resolver_target("abcdefghijk", 1), credentials)
            .unwrap();
        let url = resolved(&mut resolver, credentials).url;
        assert!(url.ends_with(if warm { "warm" } else { "oneshot" }));
        drop(resolver);
        let read = |suffix: &str| fs::read(report.with_extension(suffix)).unwrap_or_default();
        HandOff {
            fds: String::from_utf8(read("fds"))
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect(),
            visible: String::from_utf8_lossy(&read("visible")).into_owned(),
            received: read("stdin"),
        }
    }

    #[cfg(target_os = "linux")]
    fn credential_writers() -> usize {
        fs::read_dir("/proc/self/task")
            .unwrap()
            .filter(|task| {
                fs::read_to_string(task.as_ref().unwrap().path().join("comm"))
                    .is_ok_and(|name| name.trim() == "credentials")
            })
            .count()
    }

    #[cfg(unix)]
    #[test]
    fn an_unread_oversized_account_never_blocks_the_player_thread() {
        let directory = tempfile::tempdir().unwrap();
        // Far beyond any pipe buffer.
        let credentials = ExtractorCredentials {
            plugin_dir: directory.path().to_owned(),
            source: PlaybackCredentials {
                message: vec![b'x'; 1 << 20],
            },
        };
        for (warm, behaviour) in [
            (true, "exec sleep 60"),
            (false, "exec sleep 60"),
            (false, "exit 0"),
        ] {
            let extractor = directory.path().join("extractor");
            let script = if warm {
                let interpreter = directory.path().join("python3");
                write_executable(&interpreter, format!("#!/bin/sh\n{behaviour}\n"));
                format!("#!{}\n", interpreter.display())
            } else {
                format!("#!/bin/sh\n{behaviour}\n")
            };
            write_executable(&extractor, script);
            let start = Instant::now();
            let mut resolver = StreamResolver::new(&extractor, Some(&credentials), None);
            assert_eq!(resolver.warm.is_some(), warm);
            resolver
                .start(resolver_target("abcdefghijk", 1), Some(&credentials))
                .unwrap();
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "the player thread waited for the extractor to read its account"
            );
            let pid = match &resolver.warm {
                Some(warm) => warm.child.id(),
                None => resolver.one_shot.as_ref().unwrap().child.id(),
            };
            let expired = Instant::now().checked_sub(RESOLVER_TIMEOUT).unwrap();
            resolver.started = expired;
            if let Some(warm) = &mut resolver.warm {
                warm.started = expired;
            }
            // The deadline still runs on this thread and reaps the stalled extractor.
            resolver.finish(None, Some(&credentials));
            assert!(!alive(pid), "{behaviour}: extractor survived its deadline");
            drop(resolver);
        }
        // Each writer ends once its extractor is gone. Only Linux lists thread names.
        #[cfg(target_os = "linux")]
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            while credential_writers() > 0 {
                assert!(Instant::now() < deadline, "a credential writer is stuck");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn credentials_reach_the_extractor_only_through_its_stdin() {
        let directory = tempfile::tempdir().unwrap();
        let credentials = signed_in(
            synthetic_credentials("INVENTED_HANDOFF_SECRET"),
            directory.path(),
        );
        for warm in [false, true] {
            let guest = hand_off(warm, None);
            let account = hand_off(warm, Some(&credentials));
            assert_eq!(account.received, credentials.source.message, "warm: {warm}");
            if warm {
                let request: Value = serde_json::from_slice(&guest.received).unwrap();
                assert_eq!(
                    request["url"],
                    "https://music.youtube.com/watch?v=abcdefghijk"
                );
            } else {
                assert!(guest.received.is_empty());
            }
            for handoff in [&guest, &account] {
                assert!(!handoff.visible.contains("INVENTED_HANDOFF_SECRET"));
                assert!(!handoff.visible.contains("brand||user"));
            }
            assert!(account.visible.contains("--use-extractors"));
            // stdin replaces /dev/null or carries requests; no other descriptor appears.
            assert_eq!(account.fds, guest.fds, "warm: {warm}");
        }
    }

    #[test]
    fn paused_streams_refresh_five_minutes_before_their_earliest_url_expires() {
        let at = |seconds| Some(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(
            stream_refresh_time(
                "https://rr1.googlevideo.com/videoplayback?expire=1800000000&sparams=expire%2Cei&id=x"
            ),
            at(1_800_000_000 - 300)
        );
        // Video plays separate audio and video URLs; the first to lapse decides.
        let video = "https://rr1.googlevideo.com/v?id=x&expire=1800000600";
        let audio = "https://rr1.googlevideo.com/a?expire=1800000000&id=y";
        assert_eq!(
            stream_refresh_time(&format!(
                "edl://%{}%{video};!new_stream;%{}%{audio}",
                video.len(),
                audio.len()
            )),
            at(1_800_000_000 - 300)
        );
        for path in [
            "/tmp/silence.wav",
            "https://rr1.googlevideo.com/videoplayback?sparams=expire%2Cei&noexpire=1",
            // Past the end of SystemTime.
            "https://rr1.googlevideo.com/videoplayback?expire=18446744073709551615",
        ] {
            assert_eq!(stream_refresh_time(path), None);
        }
    }

    #[test]
    fn a_clock_hours_ahead_does_not_expire_new_links() {
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        let now = SystemTime::now();
        let expiry = now.duration_since(UNIX_EPOCH).unwrap().as_secs() - 2 * 60 * 60;
        let stream = ResolvedStream::parse(
            key.clone(),
            format!("https://rr1.googlevideo.com/videoplayback?expire={expiry}&id=x\n").as_bytes(),
            0.,
            now,
        )
        .unwrap();
        assert!(stream.plays_again(&key));
        assert!(stream.can_repeat(&key));
        // A paused song would otherwise load again and again.
        assert!(stream.refresh_time().unwrap() > now + Duration::from_secs(5 * 60 * 60));
    }

    #[test]
    fn a_live_video_plays_from_now_with_its_sound() {
        let playlist = |itag: u16| {
            format!(
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1/ei/x\
                 /itag/{itag}/source/yt_live_broadcast/live/1/playlist/index.m3u8"
            )
        };
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
            quality: AudioQuality::Normal,
            video: Some(VideoQuality::P720),
        };
        let (video, audio) = (playlist(232), playlist(234));
        let stream = ResolvedStream::parse(
            key,
            format!("{video}\n{audio}\n").as_bytes(),
            0.,
            SystemTime::now(),
        )
        .unwrap();
        let command = stream.load_command(
            "Radio",
            PlayOptions {
                start: 42.5,
                ..Default::default()
            },
        );
        assert_eq!(command["url"], video);
        assert_eq!(command["options"]["audio-file"], audio);
        assert!(command["options"]["start"].is_null());
    }

    #[test]
    fn prepared_streams_expire_and_are_bound_to_the_recording_and_quality() {
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        let now = SystemTime::now();
        let expiry = now.duration_since(UNIX_EPOCH).unwrap().as_secs() + 120;
        let stream = ResolvedStream::parse(
            key.clone(),
            format!("https://rr1.googlevideo.com/videoplayback?expire={expiry}&id=x\n").as_bytes(),
            0.,
            now,
        )
        .unwrap();
        assert!(stream.matches(&key));
        assert!(!stream.can_repeat(&key));
        // A queued song keeps its link for as long as YouTube says it lasts, so a paused app
        // does not look the next song up again every few minutes.
        let hours = now.duration_since(UNIX_EPOCH).unwrap().as_secs() + 6 * 60 * 60;
        let lasting = ResolvedStream::parse(
            key.clone(),
            format!("https://rr1.googlevideo.com/videoplayback?expire={hours}&id=x\n").as_bytes(),
            0.,
            now,
        )
        .unwrap();
        assert_eq!(
            lasting.expires,
            UNIX_EPOCH + Duration::from_secs(hours - 60)
        );
        assert!(!stream.matches(&StreamKey {
            quality: AudioQuality::High,
            ..key.clone()
        }));
        assert!(!stream.matches(&StreamKey {
            url: "other".into(),
            ..key.clone()
        }));
        for url in [
            "https://rr1.googlevideo.com/videoplayback?expire=18446744073709551615",
            "http://rr1.googlevideo.com/x",
            "https://example.com/x",
            "file:///tmp/private",
        ] {
            assert!(ResolvedStream::parse(key.clone(), url.as_bytes(), 0., now).is_err());
        }
        let video = ResolvedStream::parse(
            key,
            b"https://rr1.googlevideo.com/video\nhttps://rr1.googlevideo.com/audio\n",
            0.,
            now,
        )
        .unwrap();
        assert!(video.url.contains(";!new_stream;"));
        assert_eq!(
            video.separate_video(),
            Some("https://rr1.googlevideo.com/video")
        );
        assert_eq!(stream.separate_video(), None);
    }

    #[test]
    fn streams_wait_for_the_time_youtube_serves_them_capped_at_a_minute() {
        let key = StreamKey {
            url: "https://music.youtube.com/watch?v=abcdefghijk".into(),
            quality: AudioQuality::Normal,
            video: None,
        };
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let urls = "https://rr1.googlevideo.com/video?expire=1800009999\nhttps://rr1.googlevideo.com/audio?expire=1800009999\n";
        let available = |printed: &str| {
            let stream =
                ResolvedStream::parse(key.clone(), format!("{printed}{urls}").as_bytes(), 0., now)
                    .unwrap();
            // The availability line never becomes part of what mpv opens.
            assert!(stream.url.starts_with("edl://") && !stream.url.contains("available_at"));
            stream.available
        };
        let at = |seconds| Some(UNIX_EPOCH + Duration::from_secs(seconds));
        // As yt-dlp prints it: a merged video lists both formats, the latest wins.
        assert_eq!(
            available("available_at [1800000009, 1800000014] NA\n"),
            at(1_800_000_014)
        );
        assert_eq!(available("available_at [] 1800000005\n"), at(1_800_000_005));
        // Already served, not reported, or from an older yt-dlp: open at once.
        assert_eq!(
            available("available_at [1799999990, 1800000000] NA\n"),
            None
        );
        assert_eq!(available("available_at [] NA\n"), None);
        assert_eq!(available(&format!("available_at [] {}\n", u64::MAX)), None);
        assert_eq!(available(""), None);
        // An implausibly late time waits no longer than a minute.
        assert_eq!(available("available_at [] 1800003600\n"), at(1_800_000_060));
    }

    #[test]
    fn loudness_normalization_matches_the_youtube_music_web_player() {
        // audioConfig as a cookie-free player response sends it (fJ9rUzIMcZQ).
        let config = json!({
            "perceptualLoudnessDb": -11.71,
            "enablePerFormatLoudness": true,
            "trackAbsoluteLoudnessLkfs": -11.71,
            "loudnessTargetLkfs": -14,
            "loudnessNormalizationConfig": {
                "applyStatefulNormalization": false,
                "preserveStatefulLoudnessTarget": true,
                "maxStatefulTimeThresholdSec": 300,
                "minimumLoudnessTargetLkfs": -31
            }
        });
        for (config, format, expected) in [
            // A loud track is turned down to the -14 LKFS target.
            (
                &config,
                json!({"itag": 251, "loudnessDb": 2.29, "trackAbsoluteLoudnessLkfs": -11.71}),
                -2.29,
            ),
            // The selected format's measurement wins over the track's.
            (
                &config,
                json!({"itag": 251, "loudnessDb": 3.4, "trackAbsoluteLoudnessLkfs": -10.6}),
                -3.4,
            ),
            // Muxed formats carry no loudness, so the track's applies.
            (&config, json!({"itag": 18}), -2.29),
            // A quiet track is never boosted.
            (
                &config,
                json!({"loudnessDb": -6.5, "trackAbsoluteLoudnessLkfs": -20.5}),
                0.,
            ),
            // Older responses carry only loudnessDb, relative to the target.
            (&json!({"loudnessDb": 5.}), json!({}), -5.),
            (&json!({"loudnessDb": -3.}), json!({}), 0.),
            // An absolute loudness without a target leaves the track alone.
            (&json!({"trackAbsoluteLoudnessLkfs": -8.}), json!({}), 0.),
            (&Value::Null, Value::Null, 0.),
        ] {
            let gain = normalization_gain(config, &format);
            assert!((gain - expected).abs() < 1e-9, "{format}: {gain}");
        }
    }

    #[cfg(unix)]
    fn counting_full_extractor(directory: &Path, delay_ms: u64) -> PathBuf {
        let interpreter = directory.join("python3");
        let sleep = if delay_ms > 0 {
            format!("sleep 0.{delay_ms:03}; ")
        } else {
            String::new()
        };
        write_executable(
            &interpreter,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"ready\":true}}'\ncall=0\nwhile IFS= read -r request; do call=$((call + 1)); {sleep}printf '%s\\n' \"{{\\\"urls\\\":[\\\"https://rr1.googlevideo.com/full?call=$call\\\"]}}\"; done\n"
            ),
        );
        let extractor = directory.join("extractor");
        fs::write(&extractor, format!("#!{}\n", interpreter.display())).unwrap();
        extractor
    }

    #[cfg(unix)]
    #[test]
    fn signed_in_resolver_keeps_warm_process_lazy_when_native_is_active() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = synthetic_full_extractor(directory.path(), false);
        let credentials = signed_in(synthetic_credentials("INVENTED"), directory.path());
        let (commands, _received) = command_channel().unwrap();
        let native = NativeResolver::new(native::Lookup::new().unwrap(), commands.wake);
        let resolver = StreamResolver::new(&extractor, Some(&credentials), Some(native));
        assert!(
            resolver.warm.is_none(),
            "signed-in startup with NativeResolver must not spawn WarmResolver eagerly"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_or_unretaining_a_prefetch_keeps_warm_resolver_alive() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = counting_full_extractor(directory.path(), 40);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let pid = resolver.warm.as_ref().unwrap().child.id();

        let mut prefetch = resolver_target("abcdefghijk", 1);
        prefetch.preparing = true;
        resolver.start(prefetch, None).unwrap();
        resolver.cancel();
        assert!(alive(pid), "cancel must not kill the warm resolver");
        assert!(resolver.warm.as_ref().unwrap().discarding);

        // Drain the discarded response, then resolve a new request on the same process.
        let deadline = Instant::now() + Duration::from_secs(2);
        while resolver.warm.as_ref().unwrap().discarding {
            assert!(resolver.finish(None, None).is_none());
            assert!(
                Instant::now() < deadline,
                "discarded prefetch did not drain"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);

        resolver
            .start(resolver_target("dQw4w9WgXcQ", 2), None)
            .unwrap();
        assert!(resolved(&mut resolver, None).url.ends_with("call=2"));
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);

        // Dropping an unwanted prefetch via retain() also preserves the warm process.
        let mut second = resolver_target("fJ9rUzIMcZQ", 3);
        second.preparing = true;
        resolver.start(second, None).unwrap();
        resolver.retain(None, None);
        assert!(alive(pid), "retain must not kill the warm resolver");
        let mut third = resolver_target("9bZkp7q19f0", 4);
        third.preparing = true;
        resolver.start(third, None).unwrap();
        assert!(resolved(&mut resolver, None).url.ends_with("call=4"));
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);
    }

    #[cfg(unix)]
    #[test]
    fn superseding_a_background_prefetch_reuses_warm_resolver_and_reaps_stalls() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = counting_full_extractor(directory.path(), 40);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        let pid = resolver.warm.as_ref().unwrap().child.id();

        let mut first = resolver_target("abcdefghijk", 1);
        first.preparing = true;
        resolver.start(first, None).unwrap();
        let mut second = resolver_target("dQw4w9WgXcQ", 2);
        second.preparing = true;
        resolver.start(second, None).unwrap();
        assert!(
            alive(pid),
            "superseding a prefetch must not kill warm resolver"
        );
        assert!(resolved(&mut resolver, None).url.ends_with("call=2"));
        assert_eq!(resolver.warm.as_ref().unwrap().child.id(), pid);

        // A stalled abandoned prefetch is reaped once the drain timeout elapses.
        let blocked_dir = tempfile::tempdir().unwrap();
        let blocked_extractor = synthetic_full_extractor(blocked_dir.path(), true);
        let mut stalled = StreamResolver::new(&blocked_extractor, None, None);
        let stalled_pid = stalled.warm.as_ref().unwrap().child.id();
        let mut hung = resolver_target("blocked0000", 1);
        hung.preparing = true;
        stalled.start(hung, None).unwrap();
        let mut next = resolver_target("abcdefghijk", 2);
        next.preparing = true;
        stalled.start(next, None).unwrap();
        let warm = stalled.warm.as_mut().unwrap();
        warm.ready = true;
        warm.in_flight = Some(Instant::now().checked_sub(DRAIN_TIMEOUT_PREPARE).unwrap());
        assert!(stalled.deadline().unwrap() <= Instant::now());
        assert!(stalled.finish(None, None).is_none());
        assert!(
            !alive(stalled_pid),
            "stalled draining resolver must be reaped"
        );
        assert!(stalled.warm.is_some());
        assert_ne!(stalled.warm.as_ref().unwrap().child.id(), stalled_pid);
    }

    #[test]
    fn native_lookups_share_a_worker_and_never_wait_for_a_superseded_one() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup =
            native::tests::lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let (in_flight_tx, in_flight_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let mut unanswered = None;
            for step in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut input = BufReader::new(&stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let mut content_length = 0usize;
                loop {
                    let mut header = String::new();
                    input.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.trim().split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; content_length];
                input.read_exact(&mut body).unwrap();
                let video_id = serde_json::from_slice::<Value>(&body)
                    .ok()
                    .and_then(|json| json["videoId"].as_str().map(str::to_owned));
                let response = if line.starts_with("GET / ") {
                    native::tests::homepage()
                } else {
                    if step == 2 {
                        in_flight_tx.send(()).unwrap();
                        unanswered = Some(stream);
                        continue;
                    }
                    let mut player = native::tests::fixture();
                    player["videoDetails"]["videoId"] = json!(video_id.unwrap());
                    player.to_string()
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
            unanswered
        });

        let (commands, _received) = command_channel().unwrap();
        let mut native = NativeResolver::new(lookup, commands.wake);
        let wait_result = |native: &mut NativeResolver| -> (PreparedTarget, ResolvedStream) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some((target, result, _)) = native.finish() {
                    return (target, result.unwrap());
                }
                assert!(Instant::now() < deadline, "native resolver did not answer");
                thread::sleep(Duration::from_millis(5));
            }
        };

        let first = resolver_target("track111111", 1);
        native.start(first).unwrap();
        let (target, stream) = wait_result(&mut native);
        assert_eq!(target.track_id, 1);
        assert!(stream.url.contains("itag=251"));
        assert!(
            native.prepare_worker.is_none(),
            "prepare worker must stay lazy when only interactive lookups run"
        );
        let worker_id = native.play_worker.as_ref().unwrap().thread.thread().id();

        native.start(resolver_target("track222222", 2)).unwrap();
        in_flight_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            native.play_worker.as_ref().unwrap().thread.thread().id(),
            worker_id,
            "sequential lookups must reuse the same worker thread"
        );

        // YouTube has not answered for the last song yet.
        native.start(resolver_target("track333333", 3)).unwrap();
        let (target, stream) = wait_result(&mut native);
        assert_eq!(target.track_id, 3);
        assert!(stream.url.contains("itag=251"));
        drop(server.join().unwrap());

        // Dropping the request sender shuts the persistent worker thread down cleanly.
        native.cancel();
        let worker = native.play_worker.take().unwrap();
        drop(worker.requests);
        worker.thread.join().unwrap();
    }

    /// A click queued behind a slow lookup the user skipped falls back to yt-dlp at its budget,
    /// but only a lookup that itself ran past the budget pauses native lookups for later clicks.
    #[test]
    fn native_timeout_pauses_lookups_only_after_a_lookup_ran_past_its_budget() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup =
            native::tests::lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        drop(listener);
        let paused = |lookup: &native::Lookup| {
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err_and(|error| error.to_string().contains("paused"))
        };
        let (commands, _received) = command_channel().unwrap();
        let mut native = NativeResolver::new(lookup.clone(), commands.wake);
        let expired = Instant::now().checked_sub(native::BUDGET).unwrap();
        // Queued with the worker idle, queued behind a fresh lookup, running past the budget.
        for busy in [None, Some(Instant::now()), Some(expired)] {
            let (requests, _jobs) = mpsc::channel();
            native.play_worker = Some(NativeWorker {
                requests,
                busy_since: BusySince(Arc::new(Mutex::new(busy))),
                thread: thread::spawn(|| {}),
            });
            native.target = Some(resolver_target("abcdefghijk", 1));
            native.started = expired;
            let (_, result, _) = native.finish().unwrap();
            assert!(result.is_err_and(|error| error.to_string().contains("timed out")));
            assert_eq!(paused(&lookup), busy == Some(expired), "{busy:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn idle_warm_resolver_is_reaped_at_deadline_and_respawns_cleanly() {
        let directory = tempfile::tempdir().unwrap();
        let extractor = counting_full_extractor(directory.path(), 0);
        let mut resolver = StreamResolver::new(&extractor, None, None);
        resolver.warm_idle_timeout = Duration::from_millis(60);

        resolver
            .start(resolver_target("abcdefghijk", 1), None)
            .unwrap();
        assert!(resolved(&mut resolver, None).url.ends_with("call=1"));
        let pid = resolver.warm.as_ref().unwrap().child.id();
        assert!(alive(pid));

        // Idle warm resolver publishes its idle deadline so the actor wakes once to reap it.
        let idle_deadline = resolver
            .deadline()
            .expect("idle warm resolver must schedule its reap deadline");
        let (socket, _mpv) = IpcStream::pair().unwrap();
        let (commands, _received) = command_channel().unwrap();
        assert!(
            !wait_for_player_input(&socket, &commands.wake, resolver.fd(), Some(idle_deadline))
                .unwrap()
        );
        assert!(resolver.finish(None, None).is_none());
        assert!(resolver.warm.is_none());
        assert!(!alive(pid), "idle warm resolver must be reaped at deadline");
        assert!(resolver.fd().is_none() && resolver.deadline().is_none());
        assert!(resolver.warm_enabled);

        // The next full-lane request cleanly respawns a fresh warm resolver.
        resolver
            .start(resolver_target("dQw4w9WgXcQ", 2), None)
            .unwrap();
        assert!(resolved(&mut resolver, None).url.ends_with("call=1"));
        let respawned = resolver.warm.as_ref().unwrap().child.id();
        assert_ne!(respawned, pid);
        assert!(alive(respawned));

        // An active in-flight request is never reaped by the idle timeout.
        let blocked_dir = tempfile::tempdir().unwrap();
        let blocked_extractor = synthetic_full_extractor(blocked_dir.path(), true);
        let mut active = StreamResolver::new(&blocked_extractor, None, None);
        active.warm_idle_timeout = Duration::from_millis(20);
        active
            .start(resolver_target("blocked0000", 3), None)
            .unwrap();
        let active_pid = active.warm.as_ref().unwrap().child.id();
        thread::sleep(Duration::from_millis(40));
        assert!(active.finish(None, None).is_none());
        assert!(active.warm.is_some());
        assert!(alive(active_pid));
    }

    #[test]
    fn stalled_native_preparation_does_not_block_interactive_play() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup =
            native::tests::lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let (stalled_tx, stalled_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let server = thread::spawn(move || {
            let mut handlers = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let stalled_tx = stalled_tx.clone();
                let release_rx = release_rx.clone();
                handlers.push(thread::spawn(move || {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut input = BufReader::new(&stream);
                    let mut line = String::new();
                    input.read_line(&mut line).unwrap();
                    let mut content_length = 0usize;
                    loop {
                        let mut header = String::new();
                        input.read_line(&mut header).unwrap();
                        if header == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = header.trim().split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            content_length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; content_length];
                    input.read_exact(&mut body).unwrap();
                    let response = if line.starts_with("GET / ") {
                        native::tests::homepage()
                    } else {
                        let video_id = serde_json::from_slice::<Value>(&body).unwrap()["videoId"]
                            .as_str()
                            .unwrap()
                            .to_owned();
                        if video_id == "stalled0001" {
                            let _ = stalled_tx.send(());
                            let _ = release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(5));
                        }
                        let mut player = native::tests::fixture();
                        player["videoDetails"]["videoId"] = json!(video_id);
                        player.to_string()
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
                }));
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });

        let (commands, _received) = command_channel().unwrap();
        let mut native = NativeResolver::new(lookup, commands.wake);
        assert!(native.play_worker.is_none() && native.prepare_worker.is_none());

        // Start a background preparation that stalls on the server.
        let mut prep = resolver_target("stalled0001", 1);
        prep.preparing = true;
        native.start(prep).unwrap();
        assert!(native.prepare_worker.is_some() && native.play_worker.is_none());
        stalled_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Interactive click arrives while preparation is blocked.
        let click = resolver_target("interactive", 2);
        let started = Instant::now();
        native.start(click).unwrap();
        assert!(native.play_worker.is_some());

        let deadline = Instant::now() + Duration::from_secs(2);
        let (target, stream) = loop {
            if let Some((target, result, _)) = native.finish() {
                break (target, result.unwrap());
            }
            assert!(
                Instant::now() < deadline,
                "interactive play was blocked by stalled preparation"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(target.track_id, 2);
        assert!(stream.url.contains("itag=251"));
        assert!(started.elapsed() < Duration::from_secs(2));

        // Unblock the stalled preparation and shut both workers down cleanly.
        let _ = release_tx.send(());
        native.cancel();
        for worker in [native.play_worker.take(), native.prepare_worker.take()]
            .into_iter()
            .flatten()
        {
            drop(worker.requests);
            worker.thread.join().unwrap();
        }
        server.join().unwrap();
    }

    #[test]
    fn promoted_prepare_timeout_marks_lookup_stalled_using_prepare_worker() {
        let (commands, _received) = command_channel().unwrap();
        let lookup = native::Lookup::new().unwrap();
        let mut native = NativeResolver::new(lookup, commands.wake);

        let (requests, _jobs) = mpsc::channel();
        let busy_since = BusySince::default();
        let thread = thread::spawn(|| {});
        native.prepare_worker = Some(NativeWorker {
            requests,
            busy_since: busy_since.clone(),
            thread,
        });

        let mut prep = resolver_target("stalled0002", 1);
        prep.preparing = true;
        native.start(prep).unwrap();
        assert!(native.dispatched_to_prepare);
        // The worker has been on this lookup for longer than its budget.
        busy_since.set(Instant::now().checked_sub(native::BUDGET + Duration::from_secs(1)));

        // Promote the same key to an interactive play; it still runs on prepare_worker.
        let play = resolver_target("stalled0002", 2);
        native.start(play).unwrap();
        assert!(native.dispatched_to_prepare);

        native.started = Instant::now()
            .checked_sub(native::BUDGET + Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let (target, result, _) = native.finish().expect("promoted lookup must time out");
        assert_eq!(target.track_id, 2);
        assert!(result.is_err());
        assert!(
            native.lookup.is_paused(),
            "stalled promoted prepare must trigger lookup cooldown"
        );
    }
}
