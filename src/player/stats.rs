//! What mpv reports about the playing stream, for Stats for nerds.

use serde_json::Value;

/// The properties a reading asks mpv for, one request each.
const PROPERTIES: [&str; 11] = [
    "audio-codec-name",
    "audio-bitrate",
    "audio-params",
    "video-format",
    "video-params",
    "container-fps",
    "frame-drop-count",
    "decoder-frame-drop-count",
    "volume",
    "volume-gain",
    "demuxer-cache-duration",
];

/// One reading of the loaded file. mpv leaves out what it doesn't know yet, and
/// everything about video while only audio plays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackStats {
    /// The player's ID for the track mpv had loaded when this was read.
    pub track_id: u64,
    audio_codec: Option<String>,
    audio_bitrate: Option<f64>,
    sample_rate: Option<u64>,
    channels: Option<u64>,
    video: Option<VideoStats>,
    volume: Option<f64>,
    gain: Option<f64>,
    buffer: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct VideoStats {
    codec: String,
    size: Option<(u64, u64)>,
    fps: Option<f64>,
    dropped: Option<u64>,
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

/// `value` with at most `places` decimals and no trailing zeros, so 30 fps reads "30"
/// and NTSC's reads "29.97".
fn decimal(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    if !text.contains('.') {
        return text;
    }
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl PlaybackStats {
    /// `property` answers one of `PROPERTIES` with mpv's value, or `None` when mpv
    /// has none.
    pub(crate) fn read(track_id: u64, mut property: impl FnMut(&str) -> Option<Value>) -> Self {
        let [
            audio_codec,
            audio_bitrate,
            audio,
            video_codec,
            video,
            fps,
            dropped,
            decoder_dropped,
            volume,
            gain,
            buffer,
        ] = PROPERTIES.map(|name| property(name).unwrap_or_default());
        let video = text(&video_codec).map(|codec| VideoStats {
            codec,
            size: video["w"].as_u64().zip(video["h"].as_u64()),
            fps: number(&fps).filter(|fps| *fps > 0.),
            dropped: match (dropped.as_u64(), decoder_dropped.as_u64()) {
                (None, None) => None,
                (vo, decoder) => Some(vo.unwrap_or(0) + decoder.unwrap_or(0)),
            },
        });
        Self {
            track_id,
            audio_codec: text(&audio_codec),
            audio_bitrate: number(&audio_bitrate).filter(|bits| *bits > 0.),
            sample_rate: audio["samplerate"].as_u64(),
            channels: audio["channel-count"].as_u64(),
            video,
            volume: number(&volume),
            gain: number(&gain),
            buffer: number(&buffer),
        }
    }

    /// Labelled rows for what mpv reported, in the panel's order.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let sample_rate = self.sample_rate.map(|rate| match self.channels {
            Some(1) => format!("{rate} Hz, 1 channel"),
            Some(channels) => format!("{rate} Hz, {channels} channels"),
            None => format!("{rate} Hz"),
        });
        let video = self.video.as_ref();
        let picture = video.map(|video| {
            let mut text = video.codec.clone();
            if let Some((width, height)) = video.size {
                text += &format!(", {width}x{height}");
                if let Some(fps) = video.fps {
                    text += &format!("@{}", decimal(fps, 2));
                }
            }
            text
        });
        let volume = self.volume.map(|volume| match self.gain {
            Some(gain) if gain.abs() >= 0.05 => {
                format!("{}%, gain {} dB", volume.round(), decimal(gain, 1))
            }
            _ => format!("{}%", volume.round()),
        });
        [
            ("Audio codec", self.audio_codec.clone()),
            (
                "Audio bitrate",
                self.audio_bitrate
                    .map(|bits| format!("{} kbps", (bits / 1000.).round())),
            ),
            ("Sample rate", sample_rate),
            ("Video", picture),
            (
                "Dropped frames",
                video.and_then(|video| video.dropped).map(|n| n.to_string()),
            ),
            ("Volume", volume),
            (
                "Buffer health",
                self.buffer.map(|seconds| format!("{seconds:.2} s")),
            ),
        ]
        .into_iter()
        .filter_map(|(label, value)| Some((label, value?)))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{PROPERTIES, PlaybackStats};
    use serde_json::{Value, json};

    fn read(values: Value) -> PlaybackStats {
        PlaybackStats::read(7, |name| {
            assert!(PROPERTIES.contains(&name), "unlisted property {name}");
            values.get(name).cloned()
        })
    }

    #[test]
    fn a_music_video_reports_every_row() {
        let stats = read(json!({
            "audio-codec-name": "opus",
            "audio-bitrate": 131_412.,
            "audio-params": {"samplerate": 48000, "channel-count": 2, "format": "floatp"},
            "video-format": "vp9",
            "video-params": {"w": 1920, "h": 1080, "pixelformat": "yuv420p"},
            "container-fps": 29.97002997,
            "frame-drop-count": 3,
            "decoder-frame-drop-count": 1,
            "volume": 40.,
            "volume-gain": -4.24,
            "demuxer-cache-duration": 12.346,
        }));
        assert_eq!(stats.track_id, 7);
        assert_eq!(
            stats.rows(),
            [
                ("Audio codec", "opus".to_owned()),
                ("Audio bitrate", "131 kbps".to_owned()),
                ("Sample rate", "48000 Hz, 2 channels".to_owned()),
                ("Video", "vp9, 1920x1080@29.97".to_owned()),
                ("Dropped frames", "4".to_owned()),
                ("Volume", "40%, gain -4.2 dB".to_owned()),
                ("Buffer health", "12.35 s".to_owned()),
            ]
        );
    }

    #[test]
    fn a_song_shows_no_video_rows_and_skips_what_mpv_lacks() {
        // Just after a song opens, mpv has no bitrate yet, and audio files have no video
        // track even though the renderer still counts frames.
        let stats = read(json!({
            "audio-codec-name": "aac",
            "audio-params": {"samplerate": 44100, "channel-count": 1},
            "container-fps": 25.,
            "frame-drop-count": 0,
            "volume": 100.,
            "volume-gain": 0.,
            "demuxer-cache-duration": 0.5,
        }));
        assert_eq!(
            stats.rows(),
            [
                ("Audio codec", "aac".to_owned()),
                ("Sample rate", "44100 Hz, 1 channel".to_owned()),
                ("Volume", "100%".to_owned()),
                ("Buffer health", "0.50 s".to_owned()),
            ]
        );
    }

    #[test]
    fn whole_frame_rates_drop_their_decimals() {
        let stats = read(json!({
            "video-format": "av1",
            "video-params": {"w": 3840, "h": 2160},
            "container-fps": 60.,
        }));
        assert_eq!(stats.rows(), [("Video", "av1, 3840x2160@60".to_owned())]);
    }
}
