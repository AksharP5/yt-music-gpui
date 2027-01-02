//! Cookie-free VISIONOS player lookup, reviewed against yt-dlp 2026.12.12.
use super::stream::{AgeRestricted, normalization_gain};
use super::{AudioQuality, VideoQuality};
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    io::Read,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const BUDGET: Duration = Duration::from_secs(5);
const COOLDOWN: Duration = Duration::from_secs(600);
const STALL_COOLDOWN: Duration = Duration::from_secs(60);
/// YouTube serves some guest sessions only the start of most songs, and answers 403 to the
/// rest. About one session in four got that in December 2026, so three rarely all do.
const SESSIONS: usize = 3;
const SERVES_TIMEOUT: Duration = Duration::from_secs(1);
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

#[derive(Default)]
struct Visitor {
    data: Option<String>,
    /// Whether YouTube served this visitor a whole stream.
    served: bool,
    paused_until: Option<Instant>,
    // Bumped by reset(). A lookup from an earlier account session may still
    // be running; it must not write its visitor ID or pause into this one.
    epoch: u64,
}

#[derive(Clone)]
pub(super) struct Lookup {
    client: Arc<OnceLock<std::result::Result<Client, String>>>,
    visitor: Arc<Mutex<Visitor>>,
    homepage: String,
    player: String,
    prefer_h264: Arc<OnceLock<bool>>,
    /// The local server that stands in for googlevideo.com.
    #[cfg(test)]
    media: Option<String>,
}

/// Macs before the M3 decode H.264 but not AV1 in hardware. There H.264 plays
/// video at a fraction of the CPU, so it ranks above the other codecs.
#[cfg(target_os = "macos")]
fn prefer_h264() -> bool {
    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    }
    let av1 = u32::from_be_bytes(*b"av01");
    let h264 = u32::from_be_bytes(*b"avc1");
    unsafe { VTIsHardwareDecodeSupported(av1) == 0 && VTIsHardwareDecodeSupported(h264) != 0 }
}

#[cfg(not(target_os = "macos"))]
fn prefer_h264() -> bool {
    false
}

impl Lookup {
    pub(super) fn new() -> Result<Self> {
        // Defer building the blocking HTTP client (Tokio runtime + OS TLS root certs)
        // and probing hardware codec support until first use on a background thread.
        Ok(Self {
            client: Arc::new(OnceLock::new()),
            visitor: Arc::default(),
            homepage: "https://music.youtube.com/".into(),
            player: "https://www.youtube.com/youtubei/v1/player?prettyPrint=false".into(),
            prefer_h264: Arc::new(OnceLock::new()),
            #[cfg(test)]
            media: None,
        })
    }

    fn client(&self) -> Result<&Client> {
        self.client
            .get_or_init(|| {
                // No cookie store, account headers, extractor options or browser state.
                crate::catalog::client_builder()
                    .gzip(true)
                    .connect_timeout(TIMEOUT)
                    .timeout(TIMEOUT)
                    .pool_idle_timeout(Duration::from_secs(30))
                    .user_agent(USER_AGENT)
                    .build()
                    .map_err(|error| format!("{error:#}"))
            })
            .as_ref()
            .map_err(|error| anyhow::anyhow!("Native HTTP client unavailable: {error}"))
    }

    fn prefer_h264(&self) -> bool {
        *self.prefer_h264.get_or_init(prefer_h264)
    }

    pub(super) fn lookup(
        &self,
        video_id: &str,
        audio: AudioQuality,
        video: Option<VideoQuality>,
    ) -> Result<Selection> {
        let deadline = Instant::now() + BUDGET;
        let epoch = self.epoch()?;
        let result = self.selection(video_id, audio, video, deadline, epoch);
        if result.as_ref().err().is_some_and(|error| {
            Instant::now() >= deadline
                || error.chain().any(|cause| {
                    cause
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(|error| error.is_timeout())
                })
        }) {
            self.pause(STALL_COOLDOWN, epoch);
        }
        result
    }

    /// Fetch the visitor ID before the first click needs it, and open the
    /// player host's connection so the click skips its TLS handshake. A paused
    /// lookup stays paused.
    pub(super) fn warm_up(&self) -> Result<()> {
        let epoch = self.epoch()?;
        let deadline = Instant::now() + BUDGET;
        let client = self.client()?;
        let _ = self.prefer_h264();
        let empty = reqwest::Url::parse(&self.player)?.join("/generate_204")?;
        let (visitor, preconnect) = std::thread::scope(|scope| {
            let preconnect = scope.spawn(|| self.send(client.head(empty), deadline).map(drop));
            let visitor = self.visitor_data(None, deadline, epoch);
            let preconnect = preconnect
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Native preconnect thread panicked")));
            (visitor, preconnect)
        });
        visitor?;
        preconnect
    }

    /// The current account session, unless a failure paused native lookups.
    fn epoch(&self) -> Result<u64> {
        let visitor = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
        ensure!(
            !visitor
                .paused_until
                .is_some_and(|until| until > Instant::now()),
            "Native lookup is paused"
        );
        Ok(visitor.epoch)
    }

    fn pause(&self, duration: Duration, epoch: u64) {
        let mut visitor = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
        if visitor.epoch != epoch {
            return;
        }
        let until = Instant::now() + duration;
        visitor.paused_until = Some(
            visitor
                .paused_until
                .map_or(until, |current| current.max(until)),
        );
    }

    pub(super) fn stalled(&self) {
        let epoch = self
            .visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epoch;
        self.pause(STALL_COOLDOWN, epoch);
    }

    pub(super) fn is_paused(&self) -> bool {
        self.visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .paused_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Start the next lookup with a new guest session, after a stream failed to open.
    pub(super) fn replace_visitor(&self) {
        let mut visitor = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
        visitor.data = None;
        visitor.served = false;
    }

    /// Forget the guest visitor ID and any pause, so a new account session
    /// cannot be linked to the previous one through cookie-free lookups.
    pub(super) fn reset(&self) {
        let mut visitor = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
        *visitor = Visitor {
            epoch: visitor.epoch + 1,
            ..Visitor::default()
        };
    }

    fn send(
        &self,
        request: RequestBuilder,
        deadline: Instant,
    ) -> Result<reqwest::blocking::Response> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "Native lookup exceeded its budget");
        Ok(request
            .timeout(remaining.min(TIMEOUT))
            .send()?
            .error_for_status()?)
    }

    /// The guest visitor ID, or a new one if that is the one YouTube refused.
    fn visitor_data(&self, refused: Option<&str>, deadline: Instant, epoch: u64) -> Result<String> {
        let current = self
            .visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .data
            .clone();
        if let Some(data) = current
            && Some(data.as_str()) != refused
        {
            return Ok(data);
        }
        let client = self.client()?;
        // Do not hold the cache lock across IO: an obsolete preparation must
        // never make a click wait for its request to finish.
        let result = self
            .send(client.get(&self.homepage), deadline)
            .and_then(visitor_data);
        match result {
            Ok(data) => {
                let mut visitor = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
                if visitor.epoch == epoch {
                    visitor.data = Some(data.clone());
                    visitor.served = false;
                }
                Ok(data)
            }
            Err(error) => {
                // Reserve the long cooldown for HTTP 200 parse/schema failures
                // and 4xx challenge responses, not transient transport/DNS/5xx errors.
                if Instant::now() < deadline && should_cooldown_visitor_error(&error) {
                    self.pause(COOLDOWN, epoch);
                }
                Err(error)
            }
        }
    }

    fn selection(
        &self,
        video_id: &str,
        audio: AudioQuality,
        video: Option<VideoQuality>,
        deadline: Instant,
        epoch: u64,
    ) -> Result<Selection> {
        let mut refused: Option<String> = None;
        let mut bot_checked = false;
        for _ in 0..SESSIONS {
            let visitor = self.visitor_data(refused.as_deref(), deadline, epoch)?;
            let player = self.player_response(video_id, &visitor, deadline)?;
            if player["playabilityStatus"]
                .to_string()
                .to_lowercase()
                .contains("not a bot")
            {
                if bot_checked {
                    self.pause(COOLDOWN, epoch);
                    bail!("Native player requires a bot check");
                }
                bot_checked = true;
                refused = Some(visitor);
                continue;
            }
            ensure!(
                player["videoDetails"]["videoId"] == video_id,
                "Native player returned another video"
            );
            let selection = if player["videoDetails"]["isLive"] == true {
                ensure_playable(&player)?;
                let playlists = self.live_playlists(&player, deadline)?;
                select_live(&player, &playlists, audio, video, self.prefer_h264())?
            } else {
                select(&player, audio, video, self.prefer_h264())?
            };
            if !self.refuses(&selection, &visitor, deadline) {
                return Ok(selection);
            }
            refused = Some(visitor);
        }
        bail!("YouTube refused this stream to every guest session")
    }

    fn player_response(&self, video_id: &str, visitor: &str, deadline: Instant) -> Result<Value> {
        let response = self.send(
            self.client()?
                .post(&self.player)
                .header("X-YouTube-Client-Name", "101")
                .header("X-YouTube-Client-Version", "1.02")
                .header("X-Goog-Visitor-Id", visitor)
                .header("Origin", "https://www.youtube.com")
                .json(&json!({
                    "context": {"client": {
                        "clientName": "VISIONOS", "clientVersion": "1.02",
                        "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
                        "osName": "visionOS", "osVersion": "26.5.23O471",
                        "userAgent": USER_AGENT,
                        "hl": "en", "timeZone": "UTC", "utcOffsetMinutes": 0
                    }},
                    "videoId": video_id, "contentCheckOk": true, "racyCheckOk": true,
                    "playbackContext": {"contentPlaybackContext": {"html5Preference": "HTML5_PREF_WANTS"}}
                })),
            deadline,
        )?;
        Ok(serde_json::from_slice(&read_all(response)?)?)
    }

    fn live_playlists(&self, player: &Value, deadline: Instant) -> Result<String> {
        let url = player["streamingData"]["hlsManifestUrl"]
            .as_str()
            .context("Live player has no playlists")?;
        let url = reqwest::Url::parse(url)?;
        ensure!(
            url.scheme() == "https" && url.host_str() == Some("manifest.googlevideo.com"),
            "Unsupported live playlist host"
        );
        ensure!(
            !url.path().contains("/n/"),
            "Live playlists need the full extractor"
        );
        let response = self.send(self.client()?.get(self.media_url(url)), deadline)?;
        Ok(String::from_utf8(read_all(response)?)?)
    }

    #[cfg(not(test))]
    fn media_url(&self, url: reqwest::Url) -> reqwest::Url {
        url
    }

    #[cfg(test)]
    fn media_url(&self, mut url: reqwest::Url) -> reqwest::Url {
        if let Some(media) = &self.media {
            let server = reqwest::Url::parse(media).unwrap();
            url.set_scheme(server.scheme()).unwrap();
            url.set_host(server.host_str()).unwrap();
            url.set_port(server.port()).unwrap();
        }
        url
    }

    /// Whether YouTube serves this visitor only the start of the stream. Asking for its last
    /// byte tells, and one whole stream is enough to trust the visitor with the next ones.
    fn refuses(&self, selection: &Selection, visitor: &str, deadline: Instant) -> bool {
        let is_current = |current: &Visitor| current.data.as_deref() == Some(visitor);
        {
            let current = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
            if is_current(&current) && current.served {
                return false;
            }
        }
        let Some((url, last)) = selection.urls.first().and_then(|url| {
            let url = reqwest::Url::parse(url).ok()?;
            let length = url
                .query_pairs()
                .find_map(|(name, value)| (name == "clen").then(|| value.parse::<u64>().ok())?)?;
            Some((url, length.checked_sub(1)?))
        }) else {
            return false;
        };
        let Ok(client) = self.client() else {
            return false;
        };
        let request = client
            .get(self.media_url(url))
            .header(reqwest::header::RANGE, format!("bytes={last}-{last}"));
        match self.send(request, deadline.min(Instant::now() + SERVES_TIMEOUT)) {
            Ok(_) => {
                let mut current = self.visitor.lock().unwrap_or_else(PoisonError::into_inner);
                if is_current(&current) {
                    current.served = true;
                }
                false
            }
            // Any other failure is the player's to report.
            Err(error) => error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|error| error.status() == Some(reqwest::StatusCode::FORBIDDEN)),
        }
    }
}

fn read_all(response: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4 * 1024 * 1024, "Oversized native response");
    Ok(bytes)
}

fn should_cooldown_visitor_error(error: &anyhow::Error) -> bool {
    if let Some(http) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
    {
        return http.status().is_some_and(|status| status.is_client_error());
    }
    !error
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some())
}

fn visitor_data(mut page: impl Read) -> Result<String> {
    // Like auth::page_config, stop at the first complete ytcfg bootstrap. That
    // parser also validates a signed-in account, which this path must not use.
    let mut bytes = Vec::new();
    let mut chunk = [0; 16 * 1024];
    loop {
        let count = page.read(&mut chunk)?;
        bytes.extend_from_slice(&chunk[..count]);
        ensure!(bytes.len() <= 4 * 1024 * 1024, "Oversized visitor page");
        let text = String::from_utf8_lossy(&bytes);
        // yt-dlp's ytcfg pattern requires an object; `ytcfg.set("KEY", value)`
        // calls are skipped.
        if let Some(bootstrap) = text
            .find("ytcfg.set({")
            .and_then(|start| text.get(start + "ytcfg.set(".len()..))
        {
            let mut values = serde_json::Deserializer::from_str(bootstrap).into_iter::<Value>();
            match values.next() {
                Some(Ok(config))
                    if bootstrap
                        .get(values.byte_offset()..)
                        .is_some_and(|rest| rest.trim_start().starts_with(')')) =>
                {
                    return config["VISITOR_DATA"]
                        .as_str()
                        .filter(|data| !data.is_empty())
                        .map(str::to_owned)
                        .context("Missing visitor data");
                }
                Some(Err(error)) if !error.is_eof() => return Err(error.into()),
                _ => {}
            }
        }
        ensure!(count != 0, "Unreadable visitor page");
    }
}

struct Format<'a> {
    raw: &'a Value,
    url: Option<&'a str>,
    id: String,
    audio: bool,
    video: bool,
    height: Option<u64>,
    class: Option<u8>,
    abr: Option<f64>,
    score: [f64; 17],
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite())
}

fn codec_rank(codec: &str, video: bool) -> Option<f64> {
    let prefixes: &[&[&str]] = if video {
        &[
            &["av01", "av1"],
            &["vp9.2", "vp09.02"],
            &["vp9", "vp09"],
            &["hev", "hvc", "h265"],
            &["avc", "h264"],
            &["vp8", "vp08"],
            &["mp4v", "h263"],
            &["theora"],
        ]
    } else {
        &[
            &["flac", "alac"],
            &["wav", "aiff"],
            &["opus"],
            &["vorbis", "ogg"],
            &["aac"],
            &["mp4a"],
            &["mp3"],
            &["ac4", "ac-4"],
            &["ec-3", "eac3"],
            &["ac-3", "ac3"],
            &["dts"],
        ]
    };
    prefixes
        .iter()
        .position(|prefixes| prefixes.iter().any(|prefix| codec.starts_with(prefix)))
        .map(|index| (prefixes.len() - index) as f64)
        // Dolby Vision is a video codec outside yt-dlp's codec order, which
        // ranks it below every listed codec rather than dropping the format.
        .or_else(|| {
            (video
                && ["dvh1", "dvhe"]
                    .iter()
                    .any(|prefix| codec.starts_with(prefix)))
            .then_some(0.)
        })
}

/// yt-dlp's `hdr:12` rank, from its codec parsing: HDR10 above SDR, and Dolby
/// Vision, which sits past the limit, below both.
fn dynamic_range(codec: &str) -> f64 {
    // yt-dlp first drops leading zeros: re.sub(r'0+(?=\d)', '', codec).
    let mut normalized = String::new();
    let mut chars = codec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '0' {
            normalized.push(c);
            continue;
        }
        while chars.peek() == Some(&'0') {
            chars.next();
        }
        if !chars.peek().is_some_and(char::is_ascii_digit) {
            normalized.push('0');
        }
    }
    let parts: Vec<_> = normalized.split('.').collect();
    match parts.as_slice() {
        ["dvh1" | "dvhe", ..] => -8.,
        ["av1", _, _, "10", ..] | ["vp9", "2", ..] => 5.,
        _ => 2.,
    }
}

impl<'a> Format<'a> {
    fn parse(raw: &'a Value, duration: Option<f64>, prefer_h264: bool) -> Option<Self> {
        if raw["drmFamilies"]
            .as_array()
            .is_some_and(|drm| !drm.is_empty())
            || raw.get("targetDurationSec").is_some()
            || raw["type"] == "FORMAT_STREAM_TYPE_OTF"
        {
            return None;
        }
        // A ciphered format keeps its rank without a URL, so choosing it fails
        // over to the full extractor instead of quietly lowering quality.
        let url = raw["url"].as_str().filter(|url| {
            raw.get("signatureCipher").is_none()
                && raw.get("cipher").is_none()
                && reqwest::Url::parse(url).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url
                            .host_str()
                            .is_some_and(|host| host.ends_with(".googlevideo.com"))
                        && !url.query_pairs().any(|(name, _)| name == "n")
                })
        });
        let mime = raw["mimeType"].as_str()?;
        let (kind, codecs) = mime.split_once(';')?;
        let codecs = codecs.trim().strip_prefix("codecs=\"")?.strip_suffix('"')?;
        let (mut acodec, mut vcodec) = (None, None);
        let mut hdr = f64::NEG_INFINITY;
        for codec in codecs.split(',').map(str::trim) {
            if let Some(rank) = codec_rank(codec, true) {
                // Codec ranks below resolution, frame rate and dynamic range,
                // so H.264 wins only when it matches the best of those.
                let h264 = prefer_h264
                    && ["avc", "h264"]
                        .iter()
                        .any(|prefix| codec.starts_with(prefix));
                vcodec = Some(if h264 { f64::MAX } else { rank });
                hdr = dynamic_range(codec);
            } else {
                acodec = Some(codec_rank(codec, false)?);
            }
        }
        let audio = acodec.is_some();
        let video = vcodec.is_some();
        if !audio && !video {
            return None;
        }
        let itag = raw["itag"].as_u64()?;
        let drc = raw["isDrc"] == true;
        let mut quality = raw["quality"].as_str().unwrap_or("");
        if quality.is_empty() || quality == "tiny" {
            quality = raw["audioQuality"].as_str().unwrap_or(quality);
        }
        if itag == 17 {
            quality = "tiny";
        }
        let quality = [
            "tiny",
            "AUDIO_QUALITY_ULTRALOW",
            "AUDIO_QUALITY_LOW",
            "AUDIO_QUALITY_MEDIUM",
            "AUDIO_QUALITY_HIGH",
            "small",
            "medium",
            "large",
            "hd720",
            "hd1080",
            "hd1440",
            "hd2160",
            "hd2880",
            "highres",
        ]
        .iter()
        .position(|value| *value == quality)
        .map_or(-1., |rank| rank as f64)
            - if drc { 0.5 } else { 0. };
        let class = match raw["audioQuality"].as_str() {
            Some("AUDIO_QUALITY_ULTRALOW") => Some(0),
            Some("AUDIO_QUALITY_LOW") => Some(1),
            Some("AUDIO_QUALITY_MEDIUM") => Some(2),
            Some("AUDIO_QUALITY_HIGH") => Some(3),
            _ => None,
        };
        let bitrate = number(&raw["averageBitrate"])
            .or_else(|| number(&raw["bitrate"]))
            .map(|rate| rate / 1000.);
        let format_duration = number(&raw["approxDurationMs"]).map(|ms| ms / 1000.);
        let damaged = duration
            .zip(format_duration)
            .is_some_and(|(duration, format)| format < (duration / 2.).floor());
        let height = raw["height"].as_u64();
        let resolution = height
            .into_iter()
            .chain(raw["width"].as_u64())
            .min()
            .unwrap_or(0) as f64;
        let display = raw["audioTrack"]["displayName"]
            .as_str()
            .unwrap_or("")
            .to_lowercase();
        let language = if display.contains("descriptive") {
            -10.
        } else if display.contains("original") {
            10.
        } else if raw["audioTrack"]["audioIsDefault"] == true {
            5.
        } else {
            -1.
        };
        let size = number(&raw["contentLength"]).or_else(|| {
            bitrate
                .zip(format_duration)
                .map(|(rate, duration)| (rate * duration * 125.).floor())
        });
        let (vext, aext) = match kind {
            "video/mp4" => (4., 0.),
            "video/webm" => (2., 0.),
            "audio/mp4" => (0., 6.),
            "audio/webm" => (0., 1.),
            _ => return None,
        };
        // yt-dlp's YouTube order: hasvid, preference, quality, res, fps, hdr,
        // source, vcodec, channels, acodec, lang, proto, size, br, asr, ext,
        // hasaud, id. Protocol is identical for these direct HTTPS formats.
        let unknown = f64::NEG_INFINITY;
        Some(Self {
            raw,
            url,
            id: format!("{itag}{}", if drc { "-drc" } else { "" }),
            audio,
            video,
            height,
            class,
            abr: if audio && !video { bitrate } else { None },
            score: [
                f64::from(video),
                if damaged {
                    -10.
                } else if itag == 17 {
                    -2.
                } else {
                    -1.
                },
                quality,
                resolution,
                number(&raw["fps"])
                    .filter(|fps| *fps > 1.)
                    .unwrap_or(unknown),
                hdr,
                (if itag == 22 { -5. } else { -1. })
                    + if raw["qualityLabel"]
                        .as_str()
                        .is_some_and(|label| label.contains("Premium"))
                    {
                        100.
                    } else {
                        0.
                    },
                vcodec.unwrap_or(0.),
                number(&raw["audioChannels"]).unwrap_or(unknown),
                acodec.unwrap_or(0.),
                language,
                size.unwrap_or(unknown),
                bitrate.unwrap_or(unknown),
                number(&raw["audioSampleRate"]).unwrap_or(unknown),
                vext,
                aext,
                f64::from(audio),
            ],
        })
    }

    fn compare(&self, other: &Self) -> Ordering {
        self.score
            .iter()
            .zip(other.score)
            .map(|(a, b)| a.total_cmp(&b))
            .find(|order| *order != Ordering::Equal)
            .unwrap_or_else(|| self.id.cmp(&other.id))
    }

    fn url(&self) -> Result<String> {
        self.url
            .map(str::to_owned)
            .context("Selected native format needs the full extractor")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedCaption {
    pub(super) track: super::CaptionTrack,
    pub(super) url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ResolvedCaptions {
    pub(super) tracks: Vec<ResolvedCaption>,
    pub(super) default_index: Option<usize>,
}

fn base_language(code: &str) -> &str {
    code.split(['-', '_']).next().unwrap_or(code)
}

impl ResolvedCaptions {
    pub(super) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(super) fn public_tracks(&self) -> Vec<super::CaptionTrack> {
        self.tracks
            .iter()
            .map(|entry| entry.track.clone())
            .collect()
    }

    /// Picks the user's preferred language when available, otherwise matches the
    /// web's English default: manual English, auto English, the video's default,
    /// then the first track.
    pub(super) fn select(&self, preferred: Option<&super::CaptionPreference>) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        if let Some(pref) = preferred.filter(|pref| !pref.language.trim().is_empty()) {
            let code = pref.language.trim();
            let exact = |entry: &ResolvedCaption| entry.track.language.eq_ignore_ascii_case(code);
            let base = base_language(code);
            let family = |entry: &ResolvedCaption| {
                base_language(&entry.track.language).eq_ignore_ascii_case(base)
            };
            if let Some(index) = self
                .tracks
                .iter()
                .position(|entry| exact(entry) && entry.track.auto == pref.auto)
                .or_else(|| {
                    self.tracks
                        .iter()
                        .position(|entry| exact(entry) && !entry.track.auto)
                })
                .or_else(|| self.tracks.iter().position(exact))
                .or_else(|| {
                    self.tracks
                        .iter()
                        .position(|entry| family(entry) && entry.track.auto == pref.auto)
                })
                .or_else(|| {
                    self.tracks
                        .iter()
                        .position(|entry| family(entry) && !entry.track.auto)
                })
                .or_else(|| self.tracks.iter().position(family))
            {
                return Some(index);
            }
        }
        let english = |entry: &ResolvedCaption| {
            let code = entry.track.language.as_str();
            code.eq_ignore_ascii_case("en")
                || (code.len() > 3
                    && code.as_bytes()[..2].eq_ignore_ascii_case(b"en")
                    && code.as_bytes()[2] == b'-')
        };
        self.tracks
            .iter()
            .position(|entry| english(entry) && !entry.track.auto)
            .or_else(|| self.tracks.iter().position(english))
            .or_else(|| {
                self.default_index
                    .filter(|&index| index < self.tracks.len())
            })
            .or(Some(0))
    }

    pub(super) fn select_url(
        &self,
        preferred: Option<&super::CaptionPreference>,
    ) -> Option<(usize, &str)> {
        let index = self.select(preferred)?;
        Some((index, self.tracks[index].url.as_str()))
    }

    #[cfg(test)]
    pub(super) fn single(url: impl Into<String>) -> Self {
        Self {
            tracks: vec![ResolvedCaption {
                track: super::CaptionTrack {
                    language: "en".into(),
                    label: "English".into(),
                    auto: false,
                },
                url: url.into(),
            }],
            default_index: Some(0),
        }
    }
}

pub(super) struct Selection {
    pub(super) urls: Vec<String>,
    pub(super) gain_db: f64,
    pub(super) captions: ResolvedCaptions,
}

fn caption_label(track: &Value, language: &str, auto: bool) -> String {
    let raw = track["name"]["simpleText"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            track["name"]["runs"].as_array().map(|runs| {
                runs.iter()
                    .filter_map(|run| run["text"].as_str())
                    .collect::<String>()
            })
        })
        .unwrap_or_default();
    let trimmed = raw.trim();
    let mut label = if trimmed.is_empty() {
        language.to_owned()
    } else {
        trimmed.to_owned()
    };
    if auto && !label.to_ascii_lowercase().contains("auto") {
        label.push_str(" (auto)");
    }
    label
}

/// Parses every validated timedtext caption track from `playerCaptionsTracklistRenderer`.
pub(super) fn caption_tracks(renderer: &Value) -> ResolvedCaptions {
    let Some(raw_tracks) = renderer["captionTracks"].as_array() else {
        return ResolvedCaptions::default();
    };
    let raw_default = renderer["audioTracks"][0]["defaultCaptionTrackIndex"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok());
    let mut tracks: Vec<ResolvedCaption> = Vec::new();
    let mut default_index = None;
    for (raw_index, track) in raw_tracks.iter().enumerate() {
        let Some(url) = track["baseUrl"].as_str().and_then(caption_url) else {
            continue;
        };
        let language = track["languageCode"].as_str().unwrap_or("").trim();
        if language.is_empty() {
            continue;
        }
        let auto = track["kind"] == "asr";
        if let Some(existing) = tracks
            .iter()
            .position(|entry| entry.track.language == language && entry.track.auto == auto)
        {
            if raw_default == Some(raw_index) {
                default_index = Some(existing);
            }
            continue;
        }
        let index = tracks.len();
        if raw_default == Some(raw_index) {
            default_index = Some(index);
        }
        tracks.push(ResolvedCaption {
            track: super::CaptionTrack {
                language: language.to_owned(),
                label: caption_label(track, language, auto),
                auto,
            },
            url,
        });
    }
    ResolvedCaptions {
        tracks,
        default_index,
    }
}

#[cfg(test)]
pub(super) fn captions(renderer: &Value) -> Option<String> {
    caption_tracks(renderer)
        .select_url(None)
        .map(|(_, url)| url.to_owned())
}

/// mpv fetches captions itself, so only YouTube's timedtext endpoint is
/// accepted, asked for WebVTT, which mpv can read.
fn caption_url(url: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("www.youtube.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/api/timedtext"
    {
        return None;
    }
    let query: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "fmt")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    url.set_fragment(None);
    url.query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair("fmt", "vtt");
    Some(url.into())
}

/// The age check yt-dlp recognises (`_is_agegated`): a guest sees "Sign in to
/// confirm your age", and only a signed-in adult can play the video.
fn age_gated(status: &Value) -> bool {
    status["status"] != "OK"
        && (!status["desktopLegacyAgeGateReason"].is_null()
            || ["status", "reason"].into_iter().any(|field| {
                status[field].as_str().is_some_and(|text| {
                    let text = text.to_lowercase();
                    [
                        "confirm your age",
                        "age-restricted",
                        "inappropriate",
                        "age_verification_required",
                        "age_check_required",
                    ]
                    .iter()
                    .any(|reason| text.contains(reason))
                })
            }))
}

/// The value of an HLS tag's attribute, without its quotes.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag.split_once(':')?.1;
    loop {
        let (key, value) = rest.split_once('=')?;
        let (value, next) = match value.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"')?,
            None => value.split_at(value.find(',').unwrap_or(value.len())),
        };
        if key == name {
            return Some(value);
        }
        rest = next.strip_prefix(',')?;
    }
}

/// A live stream's playlists for these qualities, from its HLS master playlist.
fn select_live(
    player: &Value,
    playlists: &str,
    audio: AudioQuality,
    video: Option<VideoQuality>,
    prefer_h264: bool,
) -> Result<Selection> {
    // YouTube numbers its 48 kbps sound 233 and its 128 kbps sound 234.
    let groups = if audio == AudioQuality::Low {
        ["233", "234"]
    } else {
        ["234", "233"]
    };
    let sound = groups
        .iter()
        .find_map(|group| {
            let mut languages = playlists.lines().filter(|line| {
                line.starts_with("#EXT-X-MEDIA:")
                    && attribute(line, "TYPE") == Some("AUDIO")
                    && attribute(line, "GROUP-ID") == Some(group)
            });
            let first = languages.clone().next();
            languages
                .find(|line| attribute(line, "DEFAULT") == Some("YES"))
                .or(first)
        })
        .and_then(|line| attribute(line, "URI"))
        .context("No live sound on its own")?;
    let picture = |limit: VideoQuality| {
        playlists
            .lines()
            .zip(playlists.lines().skip(1))
            .filter(|(line, _)| line.starts_with("#EXT-X-STREAM-INF:"))
            .filter_map(|(line, url)| {
                let height: u32 = attribute(line, "RESOLUTION")?
                    .split_once('x')?
                    .1
                    .parse()
                    .ok()?;
                let number = |name| attribute(line, name)?.parse::<f64>().ok();
                let h264 = attribute(line, "CODECS")?.contains("avc1");
                let rank = [
                    f64::from(height),
                    number("FRAME-RATE").unwrap_or(0.),
                    f64::from(h264 == prefer_h264),
                    number("BANDWIDTH").unwrap_or(0.),
                ];
                (height <= u32::from(limit.height())).then_some((rank, url))
            })
            .max_by(|(a, _), (b, _)| a.partial_cmp(b).unwrap_or(Ordering::Equal))
            .map(|(_, url)| url)
            .context("No live picture matches this quality")
    };
    let urls = match video {
        Some(limit) => vec![picture(limit)?.to_owned(), sound.to_owned()],
        None => vec![sound.to_owned()],
    };
    Ok(Selection {
        urls,
        gain_db: 0.,
        captions: caption_tracks(&player["captions"]["playerCaptionsTracklistRenderer"]),
    })
}

fn ensure_playable(player: &Value) -> Result<()> {
    if age_gated(&player["playabilityStatus"]) {
        return Err(AgeRestricted.into());
    }
    ensure!(
        player["playabilityStatus"]["status"] == "OK",
        "Native player is unplayable"
    );
    Ok(())
}

pub(super) fn select(
    player: &Value,
    audio: AudioQuality,
    video: Option<VideoQuality>,
    prefer_h264: bool,
) -> Result<Selection> {
    ensure_playable(player)?;
    let duration = number(&player["videoDetails"]["lengthSeconds"]);
    let data = &player["streamingData"];
    let mut formats: Vec<_> = ["formats", "adaptiveFormats"]
        .into_iter()
        .flat_map(|field| data[field].as_array().into_iter().flatten())
        .filter_map(|raw| Format::parse(raw, duration, prefer_h264))
        .collect();
    formats.sort_by(Format::compare);
    let audio_only: Vec<_> = formats
        .iter()
        .filter(|format| format.audio && !format.video)
        .collect();
    let selected_audio = match audio {
        AudioQuality::Low | AudioQuality::Normal => {
            let class = if audio == AudioQuality::Low { 1 } else { 2 };
            let abr = if audio == AudioQuality::Low {
                64.
            } else {
                128.
            };
            audio_only
                .iter()
                .rev()
                .find(|format| format.class.is_some_and(|value| value <= class))
                .or_else(|| {
                    audio_only
                        .iter()
                        .rev()
                        .find(|format| format.abr.is_some_and(|rate| rate <= abr))
                })
                .or_else(|| {
                    if audio == AudioQuality::Low {
                        audio_only.first()
                    } else {
                        audio_only.last()
                    }
                })
                .copied()
        }
        AudioQuality::High => audio_only.last().copied(),
    };
    let selection = |urls, audio: &Format| Selection {
        urls,
        gain_db: normalization_gain(&player["playerConfig"]["audioConfig"], audio.raw),
        captions: caption_tracks(&player["captions"]["playerCaptionsTracklistRenderer"]),
    };
    if let Some(video) = video {
        if let Some(video) = formats.iter().rev().find(|format| {
            format.video
                && !format.audio
                && format
                    .height
                    .is_some_and(|height| height <= u64::from(video.height()))
        }) && let Some(audio) = selected_audio
        {
            return Ok(selection(vec![video.url()?, audio.url()?], audio));
        }
    } else if let Some(audio) = selected_audio {
        return Ok(selection(vec![audio.url()?], audio));
    }
    let progressive = formats
        .iter()
        .rev()
        .find(|format| {
            format.audio
                && format.video
                && video.is_none_or(|video| {
                    format
                        .height
                        .is_some_and(|height| height <= u64::from(video.height()))
                })
        })
        .context("No native format matches this quality")?;
    Ok(selection(vec![progressive.url()?], progressive))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    pub(in crate::player) fn fixture() -> Value {
        serde_json::from_str(include_str!("native_formats.json")).unwrap()
    }

    fn itags(selection: &Selection) -> Vec<String> {
        selection
            .urls
            .iter()
            .map(|url| {
                reqwest::Url::parse(url)
                    .unwrap()
                    .query_pairs()
                    .find_map(|(name, value)| (name == "itag").then(|| value.into_owned()))
                    .unwrap()
            })
            .collect()
    }

    /// A lookup that sends its page and player requests to a local server.
    pub(in crate::player) fn lookup_at(base: &str) -> Lookup {
        let mut lookup = Lookup::new().unwrap();
        let _ = lookup.prefer_h264.set(false);
        lookup.homepage = format!("{base}/");
        lookup.player = format!("{base}/player");
        lookup
    }

    pub(in crate::player) fn server(
        responses: Vec<String>,
    ) -> (Lookup, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup = lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            responses.into_iter().map(|response| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = BufReader::new(&stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let mut headers = serde_json::Map::new();
            loop {
                let mut header = String::new();
                input.read_line(&mut header).unwrap();
                if header == "\r\n" { break; }
                let (name, value) = header.trim().split_once(':').unwrap();
                headers.insert(name.to_lowercase(), json!(value.trim()));
            }
            assert!(!headers.contains_key("cookie"));
            let count = headers.get("content-length").and_then(Value::as_str).map_or(0, |length| length.parse().unwrap());
            let mut body = vec![0; count];
            input.read_exact(&mut body).unwrap();
            let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
            let (status, response) = match response.strip_prefix("403") {
                Some(rest) => ("403 Forbidden", rest),
                None => ("200 OK", response.as_str()),
            };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nSet-Cookie: INVISIBLE_SECRET=value\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            json!({"request": line, "headers": headers, "body": body})
        }).collect()
        });
        (lookup, server)
    }

    pub(in crate::player) fn homepage() -> String {
        "<script>ytcfg.set({\"VISITOR_DATA\":\"SYNTHETIC_VISITOR\",\"LOGGED_IN\":false});</script>"
            .into()
    }

    #[test]
    fn quality_classes_codecs_and_video_caps_match_selectors() {
        let player = fixture();
        for (audio, expected) in [
            (AudioQuality::Low, "249"),
            (AudioQuality::Normal, "251"),
            (AudioQuality::High, "141"),
        ] {
            assert_eq!(
                itags(&select(&player, audio, None, false).unwrap()),
                [expected]
            );
            for (video, expected_video) in VideoQuality::ALL
                .into_iter()
                // 480p prefers the HDR VP9.2 format, as yt-dlp does.
                .zip(["160", "133", "134", "333", "298", "303", "271", "313"])
            {
                assert_eq!(
                    itags(&select(&player, audio, Some(video), false).unwrap()),
                    [expected_video, expected]
                );
            }
        }
        let mut player = player;
        player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap()
            .retain(|format| format["mimeType"].as_str().unwrap().starts_with("video/"));
        for audio in AudioQuality::ALL {
            assert_eq!(itags(&select(&player, audio, None, false).unwrap()), ["18"]);
            assert!(select(&player, audio, Some(VideoQuality::P240), false).is_err());
            assert_eq!(
                itags(&select(&player, audio, Some(VideoQuality::P360), false).unwrap()),
                ["18"]
            );
        }
    }

    #[test]
    fn preferred_h264_wins_only_at_the_best_resolution_frame_rate_and_range() {
        let player = fixture();
        for (video, expected) in VideoQuality::ALL
            .into_iter()
            // 480p keeps HDR VP9.2, and above 1080p H.264 has no format.
            .zip(["160", "133", "134", "333", "298", "299", "271", "313"])
        {
            assert_eq!(
                itags(&select(&player, AudioQuality::Normal, Some(video), true).unwrap()),
                [expected, "251"]
            );
        }
    }

    #[test]
    fn captions_prefer_english_then_the_default_track_and_stay_on_timedtext() {
        let base = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&expire=1795349646&signature=AB.CD&key=yt8";
        let track = |language: &str, kind: Option<&str>| {
            json!({
                "baseUrl": format!("{base}&lang={language}{}", kind.map_or(String::new(), |kind| format!("&kind={kind}"))),
                "languageCode": language,
                "kind": kind,
            })
        };
        let renderer = |tracks: Vec<Value>, default: u64| json!({"captionTracks": tracks, "audioTracks": [{"defaultCaptionTrackIndex": default}]});
        let vtt = |language: &str, kind: &str| format!("{base}&lang={language}{kind}&fmt=vtt");
        for (tracks, default, expected) in [
            // Shaped like dQw4w9WgXcQ's response: the manual English track wins.
            (
                vec![
                    track("de-DE", None),
                    track("en", Some("asr")),
                    track("en", None),
                ],
                0,
                Some(vtt("en", "")),
            ),
            (
                vec![track("ja", None), track("en-GB", Some("asr"))],
                0,
                Some(vtt("en-GB", "&kind=asr")),
            ),
            (
                vec![track("ko", Some("asr")), track("ja", None)],
                1,
                Some(vtt("ja", "")),
            ),
            (
                vec![track("ko", Some("asr"))],
                7,
                Some(vtt("ko", "&kind=asr")),
            ),
            (vec![], 0, None),
        ] {
            assert_eq!(captions(&renderer(tracks, default)), expected);
        }
        assert_eq!(captions(&Value::Null), None);

        // A requested format is replaced, so mpv always gets WebVTT.
        assert_eq!(
            caption_url(&format!("{base}&fmt=srv3#top")),
            Some(format!("{base}&fmt=vtt"))
        );
        // mpv fetches the URL itself, so nothing but YouTube's timedtext endpoint passes.
        for url in [
            "http://www.youtube.com/api/timedtext?v=x",
            "https://www.youtube.com.evil.example/api/timedtext?v=x",
            "https://youtube.com/api/timedtext?v=x",
            "https://rr1.googlevideo.com/api/timedtext?v=x",
            "https://www.youtube.com:8443/api/timedtext?v=x",
            "https://user@www.youtube.com/api/timedtext?v=x",
            "https://www.youtube.com/redirect?q=https://evil.example/",
            "file:///etc/passwd",
            "edl://%10%https://evil.ex",
            "timedtext",
        ] {
            assert_eq!(caption_url(url), None, "{url}");
        }
        let mut player = fixture();
        player["captions"]["playerCaptionsTracklistRenderer"] =
            renderer(vec![track("en", None)], 0);
        assert_eq!(
            select(
                &player,
                AudioQuality::Normal,
                Some(VideoQuality::P720),
                false
            )
            .unwrap()
            .captions
            .select_url(None)
            .map(|(_, url)| url.to_owned()),
            Some(vtt("en", ""))
        );
        // Preferred language chooses manual over auto and matches base language families.
        let multi = caption_tracks(&renderer(
            vec![
                json!({
                    "baseUrl": format!("{base}&lang=ja"),
                    "languageCode": "ja",
                    "name": {"simpleText": "Japanese"},
                }),
                json!({
                    "baseUrl": format!("{base}&lang=es-419&kind=asr"),
                    "languageCode": "es-419",
                    "kind": "asr",
                    "name": {"simpleText": "Spanish"},
                }),
                json!({
                    "baseUrl": format!("{base}&lang=en"),
                    "languageCode": "en",
                    "name": {"simpleText": "English"},
                }),
            ],
            0,
        ));
        assert_eq!(multi.tracks.len(), 3);
        assert_eq!(multi.tracks[1].track.label, "Spanish (auto)");
        let pref = |language: &str, auto: bool| crate::player::CaptionPreference {
            language: language.into(),
            auto,
        };
        assert_eq!(
            multi.select_url(Some(&pref("ja", false))).map(|(i, _)| i),
            Some(0)
        );
        assert_eq!(
            multi.select_url(Some(&pref("es", false))).map(|(i, _)| i),
            Some(1)
        );
        assert_eq!(
            multi.select_url(Some(&pref("fr", false))).map(|(i, _)| i),
            Some(2)
        );
        // Choosing an auto-generated track is honored even when a manual track shares the language.
        let both_en = caption_tracks(&renderer(
            vec![
                json!({
                    "baseUrl": format!("{base}&lang=en"),
                    "languageCode": "en",
                    "name": {"simpleText": "English"},
                }),
                json!({
                    "baseUrl": format!("{base}&lang=en&kind=asr"),
                    "languageCode": "en",
                    "kind": "asr",
                    "name": {"simpleText": "English (auto-generated)"},
                }),
            ],
            0,
        ));
        assert_eq!(both_en.select_url(None).map(|(i, _)| i), Some(0));
        assert_eq!(
            both_en.select_url(Some(&pref("en", true))).map(|(i, _)| i),
            Some(1)
        );
        assert_eq!(
            both_en.select_url(Some(&pref("en", false))).map(|(i, _)| i),
            Some(0)
        );
    }

    #[test]
    fn gain_follows_the_selected_audio_format() {
        let mut player = fixture();
        player["playerConfig"]["audioConfig"] =
            json!({"trackAbsoluteLoudnessLkfs": -10.5, "loudnessTargetLkfs": -14});
        for format in player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap()
        {
            match format["itag"].as_u64() {
                Some(249) => format["trackAbsoluteLoudnessLkfs"] = json!(-12.),
                Some(141) => format["trackAbsoluteLoudnessLkfs"] = json!(-11.),
                _ => {}
            }
        }
        for (audio, video, expected) in [
            (AudioQuality::Low, None, -2.),
            (AudioQuality::High, None, -3.),
            (AudioQuality::High, Some(VideoQuality::P720), -3.),
        ] {
            let selection = select(&player, audio, video, false).unwrap();
            assert_eq!(selection.gain_db, expected, "{:?}", itags(&selection));
        }
        // The muxed fallback has no loudness of its own.
        player["streamingData"]["adaptiveFormats"] = json!([]);
        let selection = select(&player, AudioQuality::High, None, false).unwrap();
        assert_eq!(itags(&selection), ["18"]);
        assert_eq!(selection.gain_db, -3.5);
    }

    #[test]
    fn bitrate_fallbacks_and_unusable_formats() {
        let mut player = fixture();
        let formats = player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap();
        formats.retain(|format| format["mimeType"].as_str().unwrap().starts_with("audio/"));
        for format in &mut *formats {
            format.as_object_mut().unwrap().remove("audioQuality");
        }
        assert_eq!(
            itags(&select(&player, AudioQuality::Low, None, false).unwrap()),
            ["600"]
        );
        assert_eq!(
            itags(&select(&player, AudioQuality::Normal, None, false).unwrap()),
            ["249"]
        );
        let formats = player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap();
        for format in &mut *formats {
            format["averageBitrate"] = json!(200000);
        }
        assert_eq!(
            itags(&select(&player, AudioQuality::Low, None, false).unwrap()),
            ["139"]
        );
        assert_eq!(
            itags(&select(&player, AudioQuality::Normal, None, false).unwrap()),
            ["600"]
        );
        player["streamingData"]["formats"] = json!([]);
        let formats = player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap();
        for format in &mut *formats {
            format["signatureCipher"] = json!("s=encrypted&url=https://rr1.googlevideo.com/x");
            format.as_object_mut().unwrap().remove("url");
        }
        assert!(select(&player, AudioQuality::High, None, false).is_err());
        for url in [
            "https://rr1.googlevideo.com/x?n=challenge",
            "https://evil.example/x",
            "http://rr1.googlevideo.com/x",
        ] {
            let mut format = fixture()["streamingData"]["adaptiveFormats"][0].clone();
            format["url"] = json!(url);
            player["streamingData"]["adaptiveFormats"] = json!([format]);
            assert!(select(&player, AudioQuality::Low, None, false).is_err());
        }
        assert!(select(&json!({}), AudioQuality::High, None, false).is_err());
    }

    #[test]
    fn visitor_reuse_refresh_and_cookie_isolation() {
        let bot = json!({"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you're not a bot"}}).to_string();
        let (lookup, server) = server(vec![
            homepage(),
            fixture().to_string(),
            bot.clone(),
            homepage(),
            fixture().to_string(),
            bot.clone(),
            homepage(),
            bot,
        ]);
        for _ in 0..2 {
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .unwrap();
        }
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup
                .visitor
                .lock()
                .unwrap()
                .paused_until
                .unwrap()
                .saturating_duration_since(Instant::now())
                > Duration::from_secs(590)
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request["body"].is_null())
                .count(),
            3
        );
        for request in requests.iter().filter(|request| !request["body"].is_null()) {
            assert_eq!(request["headers"]["x-goog-visitor-id"], "SYNTHETIC_VISITOR");
            assert_eq!(request["headers"]["x-youtube-client-name"], "101");
            assert_eq!(request["headers"]["x-youtube-client-version"], "1.02");
            assert_eq!(
                request["body"]["context"]["client"]["clientName"],
                "VISIONOS"
            );
            assert_eq!(request["body"]["videoId"], "abcdefghijk");
        }
        let (lookup, server) = self::server(vec!["ytcfg.set({});".into()]);
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup
                .visitor
                .lock()
                .unwrap()
                .paused_until
                .unwrap()
                .saturating_duration_since(Instant::now())
                > Duration::from_secs(590)
        );
        server.join().unwrap();
        // A new account session starts with no visitor ID and no pause.
        lookup.reset();
        let visitor = lookup.visitor.lock().unwrap();
        assert!(visitor.data.is_none() && visitor.paused_until.is_none());
        drop(visitor);
        // A lookup that began before the reset cannot write into the new session.
        lookup.pause(COOLDOWN, 0);
        assert!(lookup.visitor.lock().unwrap().paused_until.is_none());
    }

    #[test]
    fn a_guest_session_youtube_refuses_streams_to_is_replaced() {
        let homepage = |visitor| homepage().replace("SYNTHETIC_VISITOR", visitor);
        let mut player = fixture();
        for format in player["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap()
        {
            format["url"] = json!(format!("{}&clen=1000", format["url"].as_str().unwrap()));
        }
        let player = player.to_string();
        let (mut lookup, server) = server(vec![
            homepage("REFUSED"),
            player.clone(),
            "403".into(),
            homepage("SERVED"),
            player.clone(),
            "x".into(),
            // The next song trusts the session.
            player.clone(),
            // A stream that failed to open ends that trust.
            homepage("REPLACED"),
            player.clone(),
            "x".into(),
        ]);
        lookup.media = Some(lookup.homepage.trim_end_matches('/').into());
        let play = || lookup.lookup("abcdefghijk", AudioQuality::Normal, None);
        play().unwrap();
        play().unwrap();
        lookup.replace_visitor();
        play().unwrap();
        let requests = server.join().unwrap();
        let visitors: Vec<_> = requests
            .iter()
            .filter_map(|request| request["headers"]["x-goog-visitor-id"].as_str())
            .collect();
        assert_eq!(visitors, ["REFUSED", "SERVED", "SERVED", "REPLACED"]);
        let ranges: Vec<_> = requests
            .iter()
            .filter_map(|request| request["headers"]["range"].as_str())
            .collect();
        assert_eq!(ranges, ["bytes=999-999"; 3]);
    }

    #[test]
    fn live_streams_play_from_their_own_playlists() {
        let playlist = |itag: u16| {
            format!(
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/{itag}\
                 /source/yt_live_broadcast/playlist/index.m3u8"
            )
        };
        let mut master = "#EXTM3U\n".to_owned();
        for (group, default) in [(233, "YES"), (234, "NO"), (234, "YES")] {
            let itag = if default == "NO" { 999 } else { group };
            master += &format!(
                "#EXT-X-MEDIA:URI=\"{}\",TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"A, B\",DEFAULT={default}\n",
                playlist(itag)
            );
        }
        for (itag, size, rate, codec) in [
            (270, "1920x1080", 30, "avc1.640028"),
            (232, "1280x720", 30, "avc1.4D401F"),
            (311, "1280x720", 60, "avc1.4D4020"),
            (612, "1280x720", 60, "vp09.00.40.08"),
            (230, "640x360", 30, "avc1.4D401E"),
        ] {
            master += &format!(
                "#EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=\"{codec},mp4a.40.2\",RESOLUTION={size},FRAME-RATE={rate},AUDIO=\"234\"\n{}\n",
                playlist(itag)
            );
        }
        let mut player = fixture();
        player["videoDetails"]["isLive"] = json!(true);
        player["streamingData"] = json!({
            "hlsManifestUrl": "https://manifest.googlevideo.com/api/manifest/hls_variant/id/x/file/index.m3u8"
        });
        let player = player.to_string();
        let (mut lookup, server) = server(vec![homepage(), player.clone(), master.clone()]);
        lookup.media = Some(lookup.homepage.clone());
        let sound = lookup
            .lookup("abcdefghijk", AudioQuality::Normal, None)
            .unwrap();
        assert_eq!(sound.urls, [playlist(234)]);
        let requests = server.join().unwrap();
        assert!(
            requests[2]["request"]
                .as_str()
                .unwrap()
                .starts_with("GET /api/manifest/hls_variant/id/x/file/index.m3u8 ")
        );

        let player = serde_json::from_str(&player).unwrap();
        let urls = |audio, video, prefer_h264| {
            select_live(&player, &master, audio, video, prefer_h264)
                .unwrap()
                .urls
        };
        assert_eq!(urls(AudioQuality::Low, None, false), [playlist(233)]);
        for (limit, prefer_h264, itag) in [
            (VideoQuality::P480, false, 230),
            (VideoQuality::P720, false, 612),
            (VideoQuality::P720, true, 311),
            (VideoQuality::P1080, false, 270),
        ] {
            assert_eq!(
                urls(AudioQuality::High, Some(limit), prefer_h264),
                [playlist(itag), playlist(234)]
            );
        }
    }

    #[test]
    fn warm_up_caches_the_visitor_for_the_first_click_and_waits_out_a_pause() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup = lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            let read_request = |stream: &mut std::net::TcpStream| -> Value {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut input = BufReader::new(&*stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let mut headers = serde_json::Map::new();
                loop {
                    let mut header = String::new();
                    input.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    let (name, value) = header.trim().split_once(':').unwrap();
                    headers.insert(name.to_lowercase(), json!(value.trim()));
                }
                assert!(!headers.contains_key("cookie"));
                let count = headers
                    .get("content-length")
                    .and_then(Value::as_str)
                    .map_or(0, |length| length.parse().unwrap());
                let mut body = vec![0; count];
                input.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                json!({"request": line, "headers": headers, "body": body})
            };
            let reply = |stream: &mut std::net::TcpStream, body: &str| {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            };
            // Accept both warm-up connections before replying to either, proving
            // visitor fetch and player-host preconnect run concurrently.
            let (mut first, _) = listener.accept().unwrap();
            let first_request = read_request(&mut first);
            let (mut second, _) = listener.accept().unwrap();
            let second_request = read_request(&mut second);
            for (stream, request) in [(&mut first, &first_request), (&mut second, &second_request)]
            {
                let line = request["request"].as_str().unwrap();
                let body = if line.starts_with("GET / ") {
                    homepage()
                } else {
                    String::new()
                };
                reply(stream, &body);
            }
            let (mut third, _) = listener.accept().unwrap();
            let third_request = read_request(&mut third);
            reply(&mut third, &fixture().to_string());
            vec![first_request, second_request, third_request]
        });
        lookup.warm_up().unwrap();
        // The click sends only the player request. A second page load would get
        // the player response and fail.
        lookup
            .lookup("abcdefghijk", AudioQuality::Normal, None)
            .unwrap();
        let requests = server.join().unwrap();
        let warm_up_lines: Vec<_> = requests[..2]
            .iter()
            .map(|request| request["request"].as_str().unwrap())
            .collect();
        assert!(
            warm_up_lines.iter().any(|line| line.starts_with("GET / ")),
            "{warm_up_lines:?}"
        );
        // Warming up opens the player host's connection with an empty request.
        assert!(
            warm_up_lines
                .iter()
                .any(|line| line.starts_with("HEAD /generate_204 ")),
            "{warm_up_lines:?}"
        );
        assert_eq!(
            requests[2]["headers"]["x-goog-visitor-id"],
            "SYNTHETIC_VISITOR"
        );
        // During a pause, warming up sends nothing.
        lookup.reset();
        lookup.stalled();
        assert_eq!(
            lookup.warm_up().unwrap_err().to_string(),
            "Native lookup is paused"
        );
    }

    #[test]
    fn visitor_data_skips_key_value_ytcfg_calls_and_dolby_vision_is_kept() {
        let page = "ytcfg.set(\"EXPERIMENT\", true);ytcfg.set({\"VISITOR_DATA\":\"VD\"});";
        assert_eq!(visitor_data(page.as_bytes()).unwrap(), "VD");
        // yt-dlp ranks an unlisted video codec below listed ones, not out.
        assert_eq!(codec_rank("dvh1.05.06", true), Some(0.));
        assert!(codec_rank("theora", true) > codec_rank("dvh1.05.06", true));
        assert_eq!(dynamic_range("dvh1.05.06"), -8.);
    }

    #[test]
    fn trickling_response_has_one_budget_and_short_cooldown() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut lookup = Lookup::new().unwrap();
        lookup.player = format!("http://{}", listener.local_addr().unwrap());
        lookup.visitor.lock().unwrap().data = Some("SYNTHETIC_VISITOR".into());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 8192];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n").unwrap();
            for _ in 0..200 {
                if stream.write_all(b" ").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::High, None)
                .is_err()
        );
        assert!(start.elapsed() < BUDGET);
        let pause = lookup
            .visitor
            .lock()
            .unwrap()
            .paused_until
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(
            pause > Duration::from_secs(55) && pause <= STALL_COOLDOWN,
            "{pause:?}"
        );
        server.join().unwrap();
    }

    pub(in crate::player) fn compare_ytdlp(player: &Value) {
        use std::process::{Command, Stdio};
        let cases: Vec<_> = AudioQuality::ALL.into_iter().flat_map(|audio| {
            [None].into_iter().chain(VideoQuality::ALL.map(Some)).map(move |video| {
                json!({
                    "selector": video.map_or_else(|| audio.selector().to_owned(), |video| video.selector(audio)),
                    "itags": select(player, audio, video, false).ok().map(|selection| itags(&selection))
                })
            })
        }).collect();
        let python = std::env::var_os("YT_DLP_TEST_PYTHON").unwrap_or_else(|| "python3".into());
        let mut child = Command::new(python).args(["-I", "-B", "-c", r#"
import copy, json, os, sys
if zipapp := os.environ.get('YT_DLP_TEST_ZIPAPP'):
    sys.path.insert(0, zipapp)
from yt_dlp import YoutubeDL
from yt_dlp.extractor.youtube import YoutubeIE
data = json.load(sys.stdin)
player = data['player']
YoutubeIE._extract_player_response = lambda *args, **kwargs: copy.deepcopy(player)
opts = {
    'quiet': True, 'no_warnings': True, 'cachedir': False,
    'skip_download': True,
    'extractor_args': {'youtube': {
        'player_client': ['visionos'],
        'player_skip': ['webpage', 'initial_data', 'configs'],
        'skip': ['hls', 'dash'], 'visitor_data': ['SYNTHETIC_VISITOR'],
    }},
}
with YoutubeDL(opts, auto_init=False) as ydl:
    def no_network(*args, **kwargs):
        raise AssertionError('contract attempted a network request')
    ydl.urlopen = no_network
    ydl.add_info_extractor(YoutubeIE())
    info = ydl.extract_info('https://www.youtube.com/watch?v=' + player['videoDetails']['videoId'], download=False)
    formats = info['formats']
    context = {'formats': formats, 'has_merged_format': any(f.get('acodec') != 'none' and f.get('vcodec') != 'none' for f in formats), 'incomplete_formats': False}
    for case in data['cases']:
        chosen = list(ydl.build_format_selector(case['selector'])(context))
        itags = [f['format_id'].split('-')[0] for f in chosen[0].get('requested_formats', chosen)] if chosen else None
        assert itags == case['itags'], (case['selector'], itags, case['itags'])
print('27 selectors matched')
"#]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        serde_json::to_writer(
            child.stdin.take().unwrap(),
            &json!({"player":player,"cases":cases}),
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        eprintln!(
            "{}: {}",
            player["videoDetails"]["videoId"],
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }

    #[test]
    #[ignore = "requires public YouTube endpoints and reviewed yt-dlp; no account"]
    fn live_native_formats_match_ytdlp_and_download() {
        let lookup = Lookup::new().unwrap();
        // Settles on a guest session YouTube serves whole streams to.
        lookup
            .lookup("fJ9rUzIMcZQ", AudioQuality::Normal, None)
            .unwrap();
        let visitor = lookup
            .visitor_data(None, Instant::now() + BUDGET, 0)
            .unwrap();
        for id in ["dQw4w9WgXcQ", "csILUDfmtqM", "fJ9rUzIMcZQ", "jNQXAC9IVRw"] {
            let player = lookup
                .player_response(id, &visitor, Instant::now() + BUDGET)
                .unwrap();
            compare_ytdlp(&player);
            let mut checked = std::collections::HashSet::new();
            for audio in AudioQuality::ALL {
                let selection = select(&player, audio, Some(VideoQuality::P1080), false).unwrap();
                eprintln!("{id} {} 1080p: {:?}", audio.label(), itags(&selection));
                for url in selection.urls {
                    let parsed = reqwest::Url::parse(&url).unwrap();
                    let itag = parsed
                        .query_pairs()
                        .find_map(|(name, value)| (name == "itag").then(|| value.into_owned()))
                        .unwrap();
                    if !checked.insert(itag.clone()) {
                        continue;
                    }
                    let length = parsed
                        .query_pairs()
                        .find_map(|(name, value)| {
                            (name == "clen").then(|| value.parse::<u64>().unwrap())
                        })
                        .unwrap();
                    for start in [0, length / 2] {
                        let response = lookup
                            .client()
                            .unwrap()
                            .get(&url)
                            .header("Range", format!("bytes={start}-{}", start + 1023))
                            .timeout(Duration::from_secs(20))
                            .send()
                            .unwrap();
                        assert_eq!(response.status(), 206);
                        assert_eq!(response.bytes().unwrap().len(), 1024);
                    }
                    // YouTube throttles some large, single-range transfers.
                    // yt-dlp also downloads these formats in bounded chunks.
                    let mut bytes = 0;
                    for start in (0..length).step_by(1024 * 1024) {
                        let end = (start + 1024 * 1024 - 1).min(length - 1);
                        let mut response = lookup
                            .client()
                            .unwrap()
                            .get(&url)
                            .header("Range", format!("bytes={start}-{end}"))
                            .timeout(Duration::from_secs(20))
                            .send()
                            .unwrap();
                        assert_eq!(response.status(), 206);
                        let count = std::io::copy(&mut response, &mut std::io::sink()).unwrap();
                        assert_eq!(count, end - start + 1);
                        bytes += count;
                    }
                    assert_eq!(bytes, length);
                    eprintln!("{id} itag {itag}: start/mid HTTP 206, complete {bytes} bytes");
                }
            }
        }
    }

    #[test]
    fn lookup_defers_client_and_codec_probe_until_first_use() {
        let lookup = Lookup::new().unwrap();
        let clone = lookup.clone();
        assert!(lookup.client.get().is_none());
        assert!(lookup.prefer_h264.get().is_none());

        let _ = clone.client().unwrap();
        let _ = clone.prefer_h264();
        assert!(lookup.client.get().is_some());
        assert!(lookup.prefer_h264.get().is_some());
    }

    #[test]
    fn transient_visitor_errors_do_not_trigger_long_cooldown() {
        // 1. Connection refused on homepage must not disable native lookups for 10 minutes.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);
        let lookup = lookup_at(&format!("http://{closed_addr}"));
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup.visitor.lock().unwrap().paused_until.is_none(),
            "connection error must not apply 10-minute cooldown"
        );

        // 2. Transient HTTP 503 on homepage must not apply 10-minute cooldown, so the
        // next request succeeds immediately once the server recovers.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lookup = lookup_at(&format!("http://{}", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            for (status, body) in [
                ("503 Service Unavailable", String::new()),
                ("200 OK", homepage()),
                ("200 OK", fixture().to_string()),
                ("403 Forbidden", String::new()),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut input = BufReader::new(&stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    input.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.trim().split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut req_body = vec![0; length];
                input.read_exact(&mut req_body).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup.visitor.lock().unwrap().paused_until.is_none(),
            "HTTP 503 must not apply 10-minute cooldown"
        );
        lookup
            .lookup("abcdefghijk", AudioQuality::Normal, None)
            .unwrap();

        // 3. HTTP 403 challenge response still applies the 10-minute cooldown.
        lookup.reset();
        assert!(
            lookup
                .lookup("abcdefghijk", AudioQuality::Normal, None)
                .is_err()
        );
        assert!(
            lookup
                .visitor
                .lock()
                .unwrap()
                .paused_until
                .unwrap()
                .saturating_duration_since(Instant::now())
                > Duration::from_secs(590),
            "HTTP 403 must still trigger the 10-minute cooldown"
        );
        server.join().unwrap();
    }
}
