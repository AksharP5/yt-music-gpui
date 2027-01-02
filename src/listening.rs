//! Local resume positions and the listening intervals sent to YouTube.
use crate::catalog::Track;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Default, Deserialize)]
#[serde(transparent)]
pub struct ResumePositions {
    saved: Arc<HashMap<String, SavedPosition>>,
    // A seek supersedes one key without copying the map held by an earlier save.
    #[serde(skip)]
    latest: Option<(String, SavedPosition)>,
}

impl Serialize for ResumePositions {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Some((key, latest)) = &self.latest else {
            return self.saved.serialize(serializer);
        };
        let saved = self
            .saved
            .iter()
            .filter(|(id, entry)| *id != key && entry.keep_at(latest.updated_at));
        serializer.collect_map(saved.chain(std::iter::once((key, latest))))
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct SavedPosition {
    seconds: f64,
    updated_at: u64,
    /// The account's position when this was saved. Rows loaded earlier keep showing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replaces: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    reset: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl SavedPosition {
    const ACCOUNT_LAG_SECS: u64 = 180;

    // Completed episodes only need to override stale account progress briefly.
    fn keep_at(&self, timestamp: u64) -> bool {
        self.seconds > 0.
            || (self.reset && self.replaces.is_some())
            || timestamp.saturating_sub(self.updated_at) < Self::ACCOUNT_LAG_SECS
    }

    /// YouTube takes a while to show new progress, and a row may predate this save.
    fn is_newer_than(&self, account: f64, duration: Option<u64>) -> bool {
        // Rows give progress as a whole percentage, while a playback's start gives seconds.
        let rounding = duration.map_or(1., |duration| duration as f64 / 100.);
        let explicit_reset = self.reset && self.replaces.is_some();
        (!explicit_reset && now().saturating_sub(self.updated_at) < Self::ACCOUNT_LAG_SECS)
            || self
                .replaces
                .is_some_and(|replaced| (replaced - account).abs() <= rounding)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl ResumePositions {
    pub fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.saved, &other.saved) && self.latest == other.latest
    }

    fn lookup(&self, key: &str) -> Option<&SavedPosition> {
        match &self.latest {
            Some((id, latest)) if id == key => Some(latest),
            Some((_, latest)) => self
                .saved
                .get(key)
                .filter(|entry| entry.keep_at(latest.updated_at)),
            None => self.saved.get(key),
        }
    }

    pub fn get(&self, scope: &str, track: &Track) -> f64 {
        let local = self.lookup(&format!("{scope}:{}", track.id));
        if !resumable(track) && local.is_none() {
            return 0.;
        }
        let seconds = match (local, track.details.resume_seconds) {
            (Some(local), Some(account)) if !local.is_newer_than(account, track.duration) => {
                account
            }
            (Some(local), _) => local.seconds,
            (None, account) => account.unwrap_or(0.),
        };
        normalize(seconds, track.duration.map(|duration| duration as f64))
    }

    pub fn set(
        &mut self,
        scope: &str,
        track: &Track,
        seconds: f64,
        duration: f64,
        completed: bool,
    ) -> bool {
        if !seconds.is_finite() {
            return false;
        }
        let next = if completed {
            0.
        } else {
            normalize(seconds, (duration > 0.).then_some(duration))
        };
        self.save(scope, track, next, false)
    }

    pub fn reset(&mut self, scope: &str, track: &Track) -> bool {
        self.save(scope, track, 0., true)
    }

    fn save(&mut self, scope: &str, track: &Track, seconds: f64, reset: bool) -> bool {
        let key = format!("{scope}:{}", track.id);
        let local = self.lookup(&key);
        if !resumable(track) && local.is_none() {
            return false;
        }
        let now = now();
        if let Some(existing) = local
            && (existing.seconds - seconds).abs() < 0.01
            && (!reset || (existing.reset && existing.replaces == track.details.resume_seconds))
            && now.saturating_sub(existing.updated_at) < 30
        {
            return false;
        }
        let position = SavedPosition {
            seconds,
            reset,
            updated_at: now,
            replaces: track.details.resume_seconds,
        };
        if let Some((id, last)) = self.latest.take()
            && id != key
        {
            let saved = Arc::make_mut(&mut self.saved);
            saved.insert(id, last);
            saved.retain(|_, entry| entry.keep_at(now));
        }
        self.latest = Some((key, position));
        true
    }
}

pub fn resumable(track: &Track) -> bool {
    track.details.episode.is_some() || track.details.resume_seconds.is_some()
}

pub fn normalize(seconds: f64, duration: Option<f64>) -> f64 {
    if !seconds.is_finite()
        || seconds < 0.
        || duration.is_some_and(|duration| seconds >= duration - 5.)
    {
        0.
    } else {
        seconds
    }
}

/// Only parse progress explicitly issued for this row. Feedback tokens are never retained.
pub fn account_progress(row: &Value) -> Option<f64> {
    let progress = row
        .pointer("/playbackProgress/musicPlaybackProgressRenderer")
        .or_else(|| row.pointer("/progress/musicPlaybackProgressRenderer"));
    let percent = progress
        .and_then(|progress| progress["playbackProgressPercentage"].as_f64())
        .or_else(|| {
            row["thumbnailOverlays"]
                .as_array()?
                .iter()
                .find_map(|overlay| {
                    overlay
                        .pointer("/thumbnailOverlayResumePlaybackRenderer/percentDurationWatched")?
                        .as_f64()
                })
        })?;
    if !percent.is_finite() || !(0. ..=100.).contains(&percent) {
        return None;
    }
    if percent == 100. {
        return Some(0.);
    }
    let total = progress_duration(&crate::catalog::text(&row["lengthText"])).or_else(|| {
        row["fixedColumns"].as_array()?.iter().find_map(|column| {
            progress_duration(&crate::catalog::text(
                &column["musicResponsiveListItemFixedColumnRenderer"]["text"],
            ))
        })
    });
    if let Some(total) = total {
        return Some(normalize(total as f64 * percent / 100., Some(total as f64)));
    }
    let label = crate::catalog::text(&progress?["durationText"]);
    let (label, remaining) = label
        .strip_suffix(" left")
        .map_or((label.as_str(), false), |label| (label, true));
    let seconds = progress_duration(label)? as f64;
    let total = if remaining {
        seconds / (1. - percent / 100.)
    } else {
        seconds
    };
    Some(normalize(total * percent / 100., Some(total)))
}

fn progress_duration(label: &str) -> Option<u64> {
    let label = label.trim_start_matches([' ', '•']);
    if let Some(seconds) = crate::catalog::duration(label) {
        return Some(seconds);
    }
    let mut parts = label.split_whitespace();
    let mut seconds = 0_u64;
    let mut found = false;
    while let Some(number) = parts.next() {
        let number = number.parse::<u64>().ok()?;
        let scale = match parts.next()?.trim_end_matches(',') {
            "hr" | "hrs" | "hour" | "hours" => 3600,
            "min" | "mins" | "minute" | "minutes" => 60,
            "sec" | "secs" | "second" | "seconds" => 1,
            _ => return None,
        };
        seconds = seconds.checked_add(number.checked_mul(scale)?)?;
        found = true;
    }
    found.then_some(seconds)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Interval {
    pub start: f64,
    pub end: f64,
}

#[derive(Default)]
pub struct ListeningTime {
    last: Option<(f64, Instant)>,
    intervals: Vec<Interval>,
    listened: f64,
}

impl ListeningTime {
    pub fn sample(&mut self, position: f64, advancing: bool, speed: f64, now: Instant) {
        if !position.is_finite() || position < 0. {
            return;
        }
        if advancing && let Some((last, at)) = self.last {
            let elapsed = now.saturating_duration_since(at).as_secs_f64();
            let delta = position - last;
            // A seek must never turn the skipped portion into listening time.
            if delta > 0. && elapsed <= 5. && delta <= elapsed * speed + 1. {
                self.listened += delta / speed;
                if let Some(interval) = self
                    .intervals
                    .last_mut()
                    .filter(|interval| (interval.end - last).abs() < 0.01)
                {
                    interval.end = position;
                } else {
                    self.intervals.push(Interval {
                        start: last,
                        end: position,
                    });
                }
            }
        }
        self.last = advancing.then_some((position, now));
    }
    pub fn discontinuity(&mut self) {
        self.last = None;
    }
    pub fn due(&self) -> bool {
        self.listened >= 30. || self.intervals.len() >= 20
    }
    pub fn take(&mut self) -> Vec<Interval> {
        self.listened = 0.;
        std::mem::take(&mut self.intervals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    #[test]
    fn watchtime_excludes_pauses_seeks_and_buffering() {
        let mut time = ListeningTime::default();
        let start = Instant::now();
        for (at, position, playing) in [
            (0, 0., true),
            (1, 1., true),
            (2, 2., false),
            (30, 2., false),
            (31, 2., true),
            (32, 3., true),
            (33, 100., true),
            (34, 101., true),
        ] {
            time.sample(position, playing, 1., start + Duration::from_secs(at));
        }
        assert_eq!(
            time.take(),
            vec![
                Interval { start: 0., end: 1. },
                Interval { start: 2., end: 3. },
                Interval {
                    start: 100.,
                    end: 101.
                }
            ]
        );
    }
    #[test]
    fn episode_progress_and_local_resume_survive_restart() {
        let mut track: Track = serde_json::from_value(
            json!({"id":"abcdefghijk","title":"Episode","artist":"Show","details":{"episode":{}}}),
        )
        .unwrap();
        track.duration = Some(9000);
        track.details.resume_seconds = account_progress(
            &json!({"lengthText":{"simpleText":"2:30:00"},"playbackProgress":{"musicPlaybackProgressRenderer":{"playbackProgressPercentage":37,"videoPlaybackPositionFeedbackToken":"secret"}}}),
        );
        let mut positions = ResumePositions::default();
        assert_eq!(positions.get("account", &track), 3330.);
        positions.set("account", &track, 4000., 9000., false);
        let mut library = crate::library::Library::new();
        library.positions = positions;
        library.queue.replace(vec![track.clone()], 0);
        let serialized = serde_json::to_string(&library).unwrap();
        assert!(!serialized.contains("secret"));
        let mut restored: crate::library::Library = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            restored
                .positions
                .get("account", restored.queue.current().unwrap()),
            4000.
        );
        assert_eq!(restored.positions.get("guest", &track), 3330.);
        let positions = &mut restored.positions;
        positions.set("account", &track, 4100., 9000., false);
        let pending_save = positions.clone();
        positions.set("account", &track, 9000., 9000., true);
        assert_eq!(positions.get("account", &track), 0.);
        assert_eq!(pending_save.get("account", &track), 4100.);
        positions.set("guest", &track, 120., 9000., false);
        let saved = serde_json::to_value(positions).unwrap();
        assert_eq!(saved["account:abcdefghijk"]["seconds"], 0.);
        assert_eq!(saved["guest:abcdefghijk"]["seconds"], 120.);
        let earlier = serde_json::to_string(&pending_save).unwrap();
        assert_eq!(earlier.matches("account:abcdefghijk").count(), 1);
        let earlier: ResumePositions = serde_json::from_str(&earlier).unwrap();
        assert_eq!(earlier.get("account", &track), 4100.);
        track.details.episode = None;
        track.details.resume_seconds = None;
        track.id = "ordinary-song".into();
        assert_eq!(restored.positions.get("account", &track), 0.);
    }

    #[test]
    fn a_row_loaded_before_listening_does_not_move_the_episode_back() {
        let mut row: Track = serde_json::from_value(
            json!({"id":"abcdefghijk","title":"Episode","artist":"Show","duration":9000,"details":{"episode":{}}}),
        )
        .unwrap();
        // The playback's start gives the exact second, the show's row a whole percentage.
        let mut playing = row.clone();
        playing.details.resume_seconds = Some(3352.);
        row.details.resume_seconds = Some(3330.);
        let mut positions = ResumePositions::default();
        positions.set("account", &playing, 4000., 9000., false);
        let mut saved = serde_json::to_value(positions).unwrap();
        saved["account:abcdefghijk"]["updated_at"] = json!(1);
        let positions: ResumePositions = serde_json::from_value(saved).unwrap();
        assert_eq!(positions.get("account", &row), 4000.);

        // Listening on another device moved the account on.
        row.details.resume_seconds = Some(5400.);
        assert_eq!(positions.get("account", &row), 5400.);
    }

    #[test]
    fn resetting_an_episode_survives_other_playback_until_account_progress_changes() {
        let mut episode: Track = serde_json::from_value(
            json!({"id":"abcdefghijk","title":"Episode","artist":"Show","duration":900,"details":{"episode":{}}}),
        )
        .unwrap();
        episode.details.resume_seconds = Some(180.);
        let mut other = episode.clone();
        other.id = "other000001".into();
        let mut positions = ResumePositions::default();
        // Seeking the current episode to zero can checkpoint just before the reset.
        positions.set("account", &episode, 0., 900., false);
        assert!(positions.reset("account", &episode));
        episode.details.resume_seconds = Some(400.);
        assert_eq!(positions.get("account", &episode), 400.);
        episode.details.resume_seconds = Some(180.);

        let mut saved = serde_json::to_value(positions).unwrap();
        saved["account:abcdefghijk"]["updated_at"] = json!(now() - 300);
        let mut positions: ResumePositions = serde_json::from_value(saved).unwrap();
        positions.set("account", &other, 300., 900., false);
        assert_eq!(positions.get("account", &episode), 0.);

        let mut positions: ResumePositions =
            serde_json::from_value(serde_json::to_value(positions).unwrap()).unwrap();
        episode.details.resume_seconds = Some(184.);
        assert_eq!(positions.get("account", &episode), 0.);
        episode.details.resume_seconds = Some(400.);
        assert_eq!(positions.get("account", &episode), 400.);

        positions.set("account", &episode, 420., 900., false);
        episode.details.resume_seconds = Some(440.);
        assert_eq!(positions.get("account", &episode), 420.);
    }

    #[test]
    fn resumable_video_progress_is_scoped_to_the_row_and_uses_its_duration() {
        let row = json!({"lengthText":{"simpleText":"2:00:00"},"thumbnailOverlays":[{"thumbnailOverlayResumePlaybackRenderer":{"percentDurationWatched":25}}]});
        assert_eq!(account_progress(&row), Some(1800.));
        assert_eq!(account_progress(&json!({"unrelated":row})), None);
        assert_eq!(
            account_progress(
                &json!({"progress":{"musicPlaybackProgressRenderer":{"durationText":{"runs":[{"text":" • 2 hr 30 min"}]},"playbackProgressPercentage":37}}})
            ),
            Some(3330.)
        );
    }

    #[test]
    fn remaining_time_progress_is_not_mistaken_for_total_duration() {
        assert_eq!(
            account_progress(
                &json!({"progress":{"musicPlaybackProgressRenderer":{"durationText":{"simpleText":"2 min left"},"playbackProgressPercentage":50}}})
            ),
            Some(120.)
        );
        assert_eq!(progress_duration("42K views"), None);
    }

    #[test]
    fn invalid_or_finished_account_progress_does_not_seek() {
        for percent in [json!(-1), json!(101), json!("37"), json!(100)] {
            let seconds = account_progress(
                &json!({"lengthText":{"simpleText":"10:00"},"progress":{"musicPlaybackProgressRenderer":{"playbackProgressPercentage":percent}}}),
            );
            assert!(seconds.is_none_or(|seconds| seconds == 0.));
        }
    }

    #[test]
    fn resume_positions_skip_unchanged_writes_and_prune_expired_tombstones() {
        let track: Track = serde_json::from_value(
            json!({"id":"abcdefghijk","title":"Episode","artist":"Show","details":{"episode":{}}}),
        )
        .unwrap();
        let mut positions: ResumePositions = serde_json::from_value(json!({
            "guest:expired0001":{"seconds":0., "updated_at":1, "replaces":180.}
        }))
        .unwrap();
        assert!(positions.set("guest", &track, 120., 600., false));
        let saved = serde_json::to_value(&positions).unwrap();
        assert!(saved.get("guest:expired0001").is_none());
        assert!(
            !positions.set("guest", &track, 120., 600., false),
            "repeating an unchanged position within 30s must not trigger a disk rewrite"
        );
    }
}
