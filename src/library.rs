use crate::catalog::{Collection, ContentSettings, Location, Track};
use crate::player::{AudioDevice, AudioQuality, Equalizer, PlaybackSpeed, VideoQuality};
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    borrow::{Borrow, Cow},
    collections::{HashMap, HashSet, VecDeque},
    fs,
    hash::{Hash, Hasher},
    io::{BufWriter, Write},
    marker::PhantomData,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

pub(crate) type SharedTracks = Arc<Vec<Arc<Track>>>;

pub(crate) fn shared_tracks(tracks: impl IntoIterator<Item = Track>) -> SharedTracks {
    Arc::new(tracks.into_iter().map(Arc::new).collect())
}

/// Guest likes are keyed by video ID, even when a queued copy has newer details.
struct LikedTrack(Arc<Track>);

impl Borrow<str> for LikedTrack {
    fn borrow(&self) -> &str {
        &self.0.id
    }
}

impl PartialEq for LikedTrack {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for LikedTrack {}

impl Hash for LikedTrack {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.id.hash(state);
    }
}

/// The file and pending saves only need the songs in newest-first order.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LikedSongs {
    tracks: SharedTracks,
    #[serde(skip)]
    by_id: OnceLock<HashSet<LikedTrack>>,
}

impl Clone for LikedSongs {
    fn clone(&self) -> Self {
        Self {
            tracks: self.tracks.clone(),
            by_id: OnceLock::new(),
        }
    }
}

#[cfg(test)]
impl From<Vec<Track>> for LikedSongs {
    fn from(tracks: Vec<Track>) -> Self {
        Self {
            tracks: shared_tracks(tracks),
            by_id: OnceLock::new(),
        }
    }
}

impl LikedSongs {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Track> + DoubleEndedIterator {
        self.tracks.iter().map(Arc::as_ref)
    }

    pub(crate) fn snapshot(&self) -> SharedTracks {
        self.tracks.clone()
    }

    fn by_id(&self) -> &HashSet<LikedTrack> {
        self.by_id
            .get_or_init(|| self.tracks.iter().cloned().map(LikedTrack).collect())
    }

    pub fn contains(&self, id: &str) -> bool {
        self.by_id().contains(id)
    }

    pub(crate) fn playable(&self) -> SharedTracks {
        if self.iter().all(|track| !track.details.unavailable) {
            return self.snapshot();
        }
        Arc::new(
            self.tracks
                .iter()
                .filter(|track| !track.details.unavailable)
                .cloned()
                .collect(),
        )
    }

    /// Report removed rows in list order, accounting for earlier removals.
    /// Returns true when a new song was inserted at the front.
    pub fn toggle(&mut self, track: &Track, mut on_remove: impl FnMut(usize)) -> bool {
        let duplicates = self.by_id().len() != self.tracks.len();
        let removed = self
            .by_id
            .get_mut()
            .and_then(|index| index.take(track.id.as_str()));
        let tracks = Arc::make_mut(&mut self.tracks);
        if let Some(LikedTrack(liked)) = removed {
            // Unique IDs let us compare pointers without reading every song.
            // Older files can contain several distinct copies of the same ID.
            let mut row = 0;
            tracks.retain(|song| {
                if Arc::ptr_eq(song, &liked) || (duplicates && song.id == track.id) {
                    on_remove(row);
                    return false;
                }
                row += 1;
                true
            });
            false
        } else {
            // A like belongs to the song, not to an occurrence in a playlist.
            let mut track = track.clone();
            track.details.set_video_id = None;
            track.details.playlist_row = None;
            let track = Arc::new(track);
            if let Some(index) = self.by_id.get_mut() {
                index.insert(LikedTrack(track.clone()));
            }
            tracks.insert(0, track);
            true
        }
    }

    /// Before v0.2.109, liking an album's song signed out saved its music video instead.
    fn prefer_credited_songs(&mut self) {
        let tracks = Arc::make_mut(&mut self.tracks);
        let mut changed = false;
        for track in tracks.iter_mut() {
            changed |= track.prefer_credited_song();
        }
        if changed {
            self.by_id.take();
            let mut seen = HashSet::new();
            tracks.retain(|track| seen.insert(track.id.clone()));
        }
    }

    pub(crate) fn clear_account_state(&mut self) {
        self.by_id.take();
        clear_track_accounts(&mut self.tracks);
    }
}

fn fill_lengths(tracks: &mut SharedTracks, lengths: &HashMap<String, u64>) -> bool {
    let missing = |track: &Track| track.duration.is_none() && lengths.contains_key(&track.id);
    if !tracks.iter().any(|track| missing(track)) {
        return false;
    }
    for track in Arc::make_mut(tracks) {
        if missing(track) {
            Arc::make_mut(track).duration = lengths.get(&track.id).copied();
        }
    }
    true
}

pub(crate) fn clear_track_accounts(tracks: &mut SharedTracks) {
    if tracks.iter().any(|t| t.details.has_account_state()) {
        for track in Arc::make_mut(tracks) {
            if track.details.has_account_state() {
                Arc::make_mut(track).details.clear_account_state();
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    /// Asks YouTube to hide songs and videos with potentially mature content.
    pub restricted_mode: bool,
    /// The country chosen in Settings, or `None` for Automatic. A code YouTube no longer
    /// offers reads as Automatic.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "location_code",
        deserialize_with = "known_location"
    )]
    pub location: Option<Location>,
    pub positions: crate::listening::ResumePositions,
    /// Where the current song stopped when listening last ended, for Play after a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_position: Option<LastPosition>,
    pub liked: LikedSongs,
    pub recent: SharedTracks,
    pub saved: Arc<Vec<Arc<Collection>>>,
    pub queue: Queue,
    pub repeat: Repeat,
    pub autoplay: bool,
    pub autoplay_notice_seen: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: PlaybackSpeed,
    /// Separate playback speed for podcast episodes, or `None` to follow `speed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub podcast_speed: Option<PlaybackSpeed>,
    pub equalizer: Equalizer,
    /// The sound output to play to while it is connected, instead of the system's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<AudioDevice>,
    pub quality: AudioQuality,
    pub video: bool,
    pub video_quality: VideoQuality,
    /// Whether captions show over videos that have them, as the web's CC button sets.
    pub captions: bool,
    /// Preferred caption language code, or `None` for YouTube's default choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption_language: Option<crate::player::CaptionPreference>,
    pub discord_presence: bool,
    /// Plays stay out of the guest History and out of the account's YouTube history.
    pub pause_history: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discord_application_id: Option<std::num::NonZeroU64>,
    /// Whether the app checks GitHub Releases for newer stable versions in the background.
    pub check_updates: bool,
    /// Whether verified updates install automatically in the background where the app can update itself.
    pub auto_install_updates: bool,
    /// A release the app can't install itself, so automatic installs skip it: its runtime pins
    /// need the installer, or on macOS its copy couldn't replace the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_required_update: Option<crate::updates::Version>,
    /// A release that didn't install, so automatic installs leave it to the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_update: Option<crate::updates::Version>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            positions: crate::listening::ResumePositions::default(),
            last_position: None,
            liked: LikedSongs::default(),
            recent: SharedTracks::default(),
            saved: Arc::default(),
            queue: Queue::default(),
            repeat: Repeat::default(),
            autoplay: true,
            autoplay_notice_seen: false,
            volume: 0.,
            muted: false,
            speed: PlaybackSpeed::default(),
            podcast_speed: None,
            equalizer: Equalizer::default(),
            audio_device: None,
            quality: AudioQuality::default(),
            video: false,
            video_quality: VideoQuality::default(),
            captions: false,
            caption_language: None,
            discord_presence: false,
            restricted_mode: false,
            location: None,
            pause_history: false,
            discord_application_id: None,
            check_updates: true,
            auto_install_updates: false,
            installer_required_update: None,
            failed_update: None,
        }
    }
}

impl Library {
    pub fn new() -> Self {
        Self {
            volume: 60.,
            ..Default::default()
        }
    }

    pub(crate) fn content_settings(&self) -> ContentSettings {
        ContentSettings {
            restricted: self.restricted_mode,
            location: self.location,
        }
    }

    pub fn effective_volume(&self) -> f64 {
        if self.muted { 0. } else { self.volume }
    }

    pub fn speed_for(&self, track: Option<&Track>) -> PlaybackSpeed {
        if track.is_some_and(|track| track.details.episode.is_some()) {
            self.podcast_speed.unwrap_or(self.speed)
        } else {
            self.speed
        }
    }
    pub fn music_autoplay(&self) -> bool {
        self.autoplay
            && !self.queue.incomplete
            && self
                .queue
                .current()
                .is_some_and(|track| track.details.episode.is_none())
    }
    pub fn toggle_saved(&mut self, collection: Collection) -> bool {
        if let Some(index) = self.saved.iter().position(|c| c.id == collection.id) {
            Arc::make_mut(&mut self.saved).remove(index);
            return false;
        }
        let mut saved = Vec::with_capacity(self.saved.len() + 1);
        saved.push(Arc::new(collection));
        saved.extend(self.saved.iter().cloned());
        self.saved = Arc::new(saved);
        true
    }

    pub(crate) fn clear_saved_actions(&mut self) {
        for i in 0..self.saved.len() {
            let details = &self.saved[i].details;
            if details.play.is_none() && details.shuffle.is_none() && details.mix.is_none() {
                continue;
            }
            let saved = Arc::make_mut(&mut self.saved);
            let details = &mut Arc::make_mut(&mut saved[i]).details;
            details.play = None;
            details.shuffle = None;
            details.mix = None;
        }
    }

    /// Adds lengths to songs that came from a list without them. Returns whether any changed.
    pub(crate) fn fill_lengths(&mut self, lengths: &HashMap<String, u64>) -> bool {
        let queued = fill_lengths(&mut self.queue.tracks, lengths);
        let recent = fill_lengths(&mut self.recent, lengths);
        let liked = fill_lengths(&mut self.liked.tracks, lengths);
        if liked {
            self.liked.by_id.take();
        }
        queued || recent || liked
    }

    pub fn record_play(&mut self, track: &Track) -> bool {
        if self.recent.first().map(Arc::as_ref) == Some(track) {
            return false;
        }
        let recent = Arc::make_mut(&mut self.recent);
        recent.retain(|t| t.id != track.id);
        recent.insert(0, Arc::new(track.clone()));
        recent.truncate(100);
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastPosition {
    pub track_id: String,
    pub seconds: f64,
    /// The measured length, since rows such as search results list songs without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuePlace {
    /// After the playing song.
    Next,
    End,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    /// Saves share the order. Editing one song copies only that row and the list of pointers.
    pub tracks: SharedTracks,
    pub index: Option<usize>,
    /// More explicit tracks exist. Restored partial queues must not enter autoplay.
    pub incomplete: bool,
    /// The album, playlist or mix this queue came from, shown as "Playing from".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing_from: Option<String>,
    /// The album or playlist this queue plays, whose similar songs autoplay adds after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) playlist: Option<String>,
    /// Local shuffle mixes continuation pages. Service ordering lives in `collection`.
    pub(crate) shuffled: bool,
    /// Rows before this index stay where Play next, Add to queue or a drag put
    /// them: a shuffled queue mixes later pages only into the rows after it.
    #[serde(skip_serializing_if = "is_zero")]
    pub(crate) placed: usize,
    #[serde(skip)]
    pub(crate) radio_shuffle: Option<RadioShuffle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) collection: Option<crate::queue_source::CollectionPlayback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<crate::queue_source::SavedSource>,
    #[serde(skip)]
    pub(crate) source_id: Option<Arc<()>>,
    /// The mix's filters. Choosing one replaces the songs after the current one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) chips: Vec<crate::watch::QueueChip>,
    /// Changes when existing rows move, leave or are replaced. Switching between
    /// a song and its video keeps the same row.
    #[serde(skip)]
    pub(crate) arrangement: u64,
    #[serde(skip)]
    pub(crate) additions: Option<Arc<QueueAdditions>>,
}

/// Additions that should also appear in a replacement queue once it arrives.
/// Several rows can refer to the same song, even to the same Arc.
#[derive(Clone, Default, Debug)]
pub(crate) struct QueueAdditions {
    batches: Vec<(QueuePlace, Vec<Option<Arc<Track>>>)>,
    rows: Vec<Option<(usize, usize)>>,
}

impl QueueAdditions {
    fn insert(&mut self, place: QueuePlace, at: usize, tracks: &[Arc<Track>]) {
        let batch = self.batches.len();
        self.batches
            .push((place, tracks.iter().cloned().map(Some).collect()));
        // Rows beyond the last addition need no slots until they move.
        if at > self.rows.len() {
            self.rows.reserve(at + tracks.len() - self.rows.len());
            self.rows.resize(at, None);
        }
        self.rows
            .splice(at..at, (0..tracks.len()).map(|i| Some((batch, i))));
    }

    pub(crate) fn replay(&self, queue: &mut Queue) {
        for (place, tracks) in &self.batches {
            let mut tracks = tracks.iter().flatten().cloned().peekable();
            if tracks.peek().is_some() {
                queue.add(*place, tracks);
            }
        }
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug)]
pub(crate) enum RadioShuffle {
    Autoplay(bool),
    Issued(crate::watch::QueueShuffle),
}

impl Queue {
    pub fn current(&self) -> Option<&Track> {
        self.current_shared().map(Arc::as_ref)
    }
    pub(crate) fn current_shared(&self) -> Option<&Arc<Track>> {
        self.tracks.get(self.index?)
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter().map(Arc::as_ref)
    }
    pub(crate) fn track(&self, index: usize) -> Option<&Track> {
        self.tracks.get(index).map(Arc::as_ref)
    }
    pub(crate) fn track_mut(&mut self, index: usize) -> &mut Track {
        Arc::make_mut(&mut self.tracks_mut()[index])
    }
    pub fn replace(&mut self, tracks: impl IntoIterator<Item = Track>, selected: usize) {
        self.replace_tracks(shared_tracks(tracks), selected);
    }

    pub(crate) fn replace_tracks(&mut self, tracks: SharedTracks, selected: usize) {
        self.tracks = tracks;
        self.additions = None;
        self.index = (selected < self.tracks.len()).then_some(selected);
        self.arrangement += 1;
        self.incomplete = false;
        self.playing_from = None;
        self.playlist = None;
        self.shuffled = false;
        self.placed = 0;
        self.radio_shuffle = None;
        self.collection = None;
        self.source_id = None;
        self.source = None;
        self.chips.clear();
    }

    /// Keep the songs up to the current one and play `upcoming` after it, as
    /// a mix's filter does on the web.
    pub(crate) fn replace_upcoming(&mut self, upcoming: Vec<Track>) {
        let kept = self.index.map_or(0, |index| index + 1);
        let additions = self.additions.take();
        self.placed = self.placed.min(kept);
        self.arrangement += 1;
        let tracks = self.tracks_mut();
        tracks.truncate(kept);
        let mut incoming = Vec::new();
        let mut keep = HashSet::with_capacity(upcoming.len());
        for track in upcoming {
            if keep.insert(track.id.clone()) {
                incoming.push(track);
            }
        }
        if !incoming.is_empty() {
            for track in tracks.iter() {
                keep.remove(&track.id);
                if keep.is_empty() {
                    break;
                }
            }
            if !keep.is_empty() {
                tracks.extend(
                    incoming
                        .into_iter()
                        .filter(|track| keep.contains(&track.id))
                        .map(Arc::new),
                );
            }
        }
        if self.shuffled {
            self.shuffle_remaining();
        }
        if let Some(mut additions) = additions {
            // A row dragged above the playing song already survived the filter.
            if additions.rows.iter().take(kept).any(Option::is_some) {
                let added = Arc::make_mut(&mut additions);
                for &(batch, row) in added.rows.iter().take(kept).flatten() {
                    added.batches[batch].1[row] = None;
                }
            }
            additions.replay(self);
        }
    }
    /// Editing detaches from any immutable library snapshot held by the writer.
    pub(crate) fn tracks_mut(&mut self) -> &mut Vec<Arc<Track>> {
        Arc::make_mut(&mut self.tracks)
    }
    /// Makes a row the song or the video, where YouTube Music offers both.
    pub(crate) fn switch_version(&mut self, index: usize, video: bool) -> bool {
        let differs = |track: &Track| track.version(video).id != track.id;
        if !self.track(index).is_some_and(differs) {
            return false;
        }
        self.track_mut(index).switch_version(video);
        true
    }
    pub(crate) fn clear_account_state(&mut self) {
        clear_track_accounts(&mut self.tracks);
        if let Some(additions) = &mut self.additions {
            for (_, tracks) in &mut Arc::make_mut(additions).batches {
                for track in tracks.iter_mut().flatten() {
                    Arc::make_mut(track).details.clear_account_state();
                }
            }
        }
    }

    /// Keep saved snapshots shared until a track actually needs editing.
    pub(crate) fn update_tracks(
        &mut self,
        needs_update: impl Fn(&Track) -> bool,
        mut update: impl FnMut(&mut Track),
    ) {
        let Some(first) = self.iter().position(&needs_update) else {
            return;
        };
        for track in self.tracks_mut().iter_mut().skip(first) {
            if needs_update(track) {
                update(Arc::make_mut(track));
            }
        }
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.tracks.len() {
            return false;
        }
        self.index = Some(index);
        true
    }
    #[cfg(test)]
    pub fn advance(&mut self, repeat: Repeat, natural_end: bool) -> bool {
        let next = self.next_index(repeat, natural_end, |_| false);
        next.is_some_and(|index| self.select(index))
    }
    /// The track an automatic advance or Next selects, passing over tracks `skip` rejects.
    /// Repeat One replays the current track at its natural end, even a skipped one,
    /// and Next moves on as with Repeat off. As on music.youtube.com, only Repeat All
    /// wraps to the start, and Next never restarts a lone song.
    pub fn next_index(
        &self,
        repeat: Repeat,
        natural_end: bool,
        skip: impl Fn(&Track) -> bool,
    ) -> Option<usize> {
        let Some(current) = self.index else {
            return (0..self.tracks.len()).find(|&i| !skip(&self.tracks[i]));
        };
        if natural_end && repeat == Repeat::One {
            return Some(current);
        }
        let wrap = !self.incomplete && repeat == Repeat::All;
        let wrap_end = if natural_end { current + 1 } else { current };
        (current + 1..self.tracks.len())
            .chain((0..wrap_end).filter(|_| wrap))
            .find(|&i| !skip(&self.tracks[i]))
    }
    pub fn advance_with_autoplay(
        &mut self,
        repeat: Repeat,
        natural_end: bool,
        autoplay: bool,
        recommendations: &mut VecDeque<Track>,
        skip: impl Fn(&Track) -> bool,
    ) -> bool {
        if let Some(index) = self.next_index(repeat, natural_end, &skip) {
            return self.select(index);
        }
        // Repeat All keeps to the queue, even with Autoplay on.
        if self.incomplete || !autoplay || repeat == Repeat::All {
            return false;
        }
        let Some(track) =
            std::iter::from_fn(|| recommendations.pop_front()).find(|track| !skip(track))
        else {
            return false;
        };
        self.index = Some(self.tracks.len());
        self.tracks_mut().push(Arc::new(track));
        true
    }
    pub fn previous(&mut self) -> bool {
        self.index.is_some_and(|i| i > 0 && self.select(i - 1))
    }
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.tracks.len() {
            return false;
        }
        let was_current = self.index == Some(index);
        self.tracks_mut().remove(index);
        if let Some(additions) = &mut self.additions {
            let additions = Arc::make_mut(additions);
            if index < additions.rows.len()
                && let Some((batch, row)) = additions.rows.remove(index)
            {
                additions.batches[batch].1[row] = None;
            }
        }
        self.arrangement += 1;
        if index < self.placed {
            self.placed -= 1;
        }
        self.index = match self.index {
            Some(i) if i > index => Some(i - 1),
            Some(_) if self.tracks.is_empty() => None,
            Some(i) => Some(i.min(self.tracks.len() - 1)),
            None => None,
        };
        was_current
    }
    pub fn move_track(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.tracks.len() || to >= self.tracks.len() {
            return false;
        }
        self.arrangement += 1;
        let tracks = self.tracks_mut();
        let track = tracks.remove(from);
        tracks.insert(to, track);
        if let Some(additions) = &mut self.additions {
            let rows = &mut Arc::make_mut(additions).rows;
            rows.resize(self.tracks.len(), None);
            let added = rows.remove(from);
            rows.insert(to, added);
        }
        self.index = self.index.map(|current| match current {
            i if i == from => to,
            i if from < i && i <= to => i - 1,
            i if to <= i && i < from => i + 1,
            i => i,
        });
        self.placed = (self.placed - usize::from(from < self.placed)).max(to) + 1;
        true
    }

    pub fn add(
        &mut self,
        place: QueuePlace,
        tracks: impl IntoIterator<Item = impl Into<Arc<Track>>>,
    ) {
        let tracks = tracks.into_iter().map(Into::into);
        let before = self.tracks.len();
        let at = match place {
            QueuePlace::Next => {
                let at = self.index.map_or(0, |i| i + 1);
                self.tracks_mut().splice(at..at, tracks);
                self.arrangement += 1;
                self.placed = self.placed.max(at) + (self.tracks.len() - before);
                at
            }
            QueuePlace::End => {
                self.tracks_mut().extend(tracks);
                self.placed = self.tracks.len();
                before
            }
        };
        if let Some(additions) = &mut self.additions {
            let count = self.tracks.len() - before;
            Arc::make_mut(additions).insert(place, at, &self.tracks[at..at + count]);
        }
    }

    /// Reshuffles every upcoming song, including the ones the user placed.
    pub fn shuffle_upcoming(&mut self) {
        self.shuffled = true;
        self.placed = 0;
        self.shuffle_remaining();
    }

    /// Puts the upcoming songs back in the order they had in `earlier`. Songs added
    /// since stay next or go after them. Returns false if none of them are still coming up.
    pub(crate) fn restore_order(&mut self, earlier: &[Arc<Track>]) -> bool {
        let start = self.index.map_or(0, |index| index + 1);
        // A queue can hold the same song more than once.
        let mut places = HashMap::<_, VecDeque<_>>::new();
        for (place, track) in earlier.iter().enumerate() {
            places.entry(&track.id).or_default().push_back(place);
        }
        let mut order: Vec<_> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(row, track)| {
                let place = places.get_mut(&track.id).and_then(VecDeque::pop_front);
                (place.unwrap_or(usize::MAX), row)
            })
            .collect();
        let upcoming = order.get_mut(start..).unwrap_or_default();
        let added_next = upcoming
            .iter()
            .take_while(|(place, _)| *place == usize::MAX)
            .count();
        if added_next == upcoming.len() {
            return false;
        }
        upcoming[added_next..].sort_unstable();
        self.arrangement += 1;
        self.shuffled = false;
        self.tracks = Arc::new(
            order
                .iter()
                .map(|(_, row)| self.tracks[*row].clone())
                .collect(),
        );
        if let Some(additions) = &mut self.additions {
            let rows = &mut Arc::make_mut(additions).rows;
            rows.resize(order.len(), None);
            *rows = order.iter().map(|(_, row)| rows[*row]).collect();
        }
        true
    }

    pub(crate) fn append_source(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let first_new = self.tracks.len();
        self.tracks_mut().extend(tracks.into_iter().map(Arc::new));
        if self.shuffled {
            let start = self.index.map_or(0, |i| i + 1);
            self.shuffle_from(start.max(self.placed.min(first_new)), first_new);
        }
    }

    fn shuffle_remaining(&mut self) {
        let start = self.index.map_or(0, |i| i + 1);
        self.shuffle_from(start, start);
    }

    /// Shuffle the rows from `first` into `start..`, leaving the rows before `start` alone.
    fn shuffle_from(&mut self, start: usize, first: usize) {
        let first = first.max(start + 1);
        if first >= self.tracks.len() {
            return;
        }
        self.arrangement += 1;
        let tracks = Arc::make_mut(&mut self.tracks);
        let mut additions = self.additions.as_mut().map(Arc::make_mut);
        if let Some(added) = &mut additions {
            added.rows.resize(tracks.len(), None);
        }
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        // Forward Fisher-Yates also inserts new pages into an already shuffled
        // suffix in O(page size), without revisiting the entire loaded queue.
        for i in first..tracks.len() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let j = start + seed as usize % (i - start + 1);
            tracks.swap(i, j);
            if let Some(added) = &mut additions {
                added.rows.swap(i, j);
            }
        }
    }
}

pub struct Store {
    path: PathBuf,
    checkpoint: Checkpoint,
}

enum Checkpoint {
    Unavailable,
    Ready { id: u64, controls: PlaybackControls },
    // Fold the recovered changes into the library before a later
    // bookmark can replace their checkpoint.
    Recovered,
}

/// Hold a lock that survives atomic replacements of library.json.
pub(crate) fn lock_directory(directory: &std::path::Path) -> Result<fs::File> {
    fs::create_dir_all(directory).context("Could not create the music data directory")?;
    #[cfg(unix)]
    let handle = fs::File::open(directory).context("Could not open the music data directory")?;
    // Windows cannot lock a directory handle. Keep this file in place so every
    // login session opens and locks the same file, even during a library save.
    #[cfg(windows)]
    let handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("library.lock"))
        .context("Could not open the music library lock")?;
    match handle.try_lock() {
        Ok(()) => Ok(handle),
        Err(fs::TryLockError::WouldBlock) => anyhow::bail!(
            "Another instance is using your music library at {}. Close its window and try again.",
            directory.display()
        ),
        Err(fs::TryLockError::Error(error)) => {
            Err(error).context("Could not lock the music data directory")
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LibraryHeader {
    restricted_mode: bool,
    #[serde(deserialize_with = "known_location")]
    location: Option<Location>,
}

struct HeaderState<F> {
    ready: Option<F>,
    checkpoint_id: Option<u64>,
    restricted_mode: bool,
    location: Option<Location>,
    saw_restricted_mode: bool,
    in_prefix: bool,
}

impl<F: FnOnce(ContentSettings)> HeaderState<F> {
    fn new(ready: F) -> Self {
        Self {
            ready: Some(ready),
            checkpoint_id: None,
            restricted_mode: false,
            location: None,
            saw_restricted_mode: false,
            in_prefix: true,
        }
    }

    fn fire_ready(&mut self) {
        if let Some(ready) = self.ready.take() {
            ready(ContentSettings {
                restricted: self.restricted_mode,
                location: self.location,
            });
        }
    }
}

struct MapKey<'de>(Cow<'de, str>);

impl<'de> Deserialize<'de> for MapKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct KeyVisitor;

        impl<'de> serde::de::Visitor<'de> for KeyVisitor {
            type Value = MapKey<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object key")
            }

            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                value: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(MapKey(Cow::Borrowed(value)))
            }

            fn visit_str<E: serde::de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(MapKey(Cow::Owned(value.to_owned())))
            }

            fn visit_string<E: serde::de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(MapKey(Cow::Owned(value)))
            }
        }

        deserializer.deserialize_str(KeyVisitor)
    }
}

enum PendingHeaderValue {
    Bool(bool),
    Location(Option<String>),
}

struct PendingHeaderValueDeserializer<E> {
    value: PendingHeaderValue,
    _error: PhantomData<E>,
}

impl<'de, E: serde::de::Error> Deserializer<'de> for PendingHeaderValueDeserializer<E> {
    type Error = E;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.value {
            PendingHeaderValue::Bool(value) => visitor.visit_bool(value),
            PendingHeaderValue::Location(Some(value)) => visitor.visit_string(value),
            PendingHeaderValue::Location(None) => visitor.visit_none(),
        }
    }

    fn deserialize_bool<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }

    fn deserialize_option<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        use serde::de::IntoDeserializer;

        match self.value {
            PendingHeaderValue::Location(Some(value)) => {
                visitor.visit_some(value.into_deserializer())
            }
            PendingHeaderValue::Location(None) => visitor.visit_none(),
            PendingHeaderValue::Bool(value) => visitor.visit_some(value.into_deserializer()),
        }
    }

    serde::forward_to_deserialize_any! {
        i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct HeaderMapAccess<'a, M, F> {
    map: M,
    state: &'a mut HeaderState<F>,
    pending: Option<PendingHeaderValue>,
}

impl<'de, M, F> serde::de::MapAccess<'de> for HeaderMapAccess<'_, M, F>
where
    M: serde::de::MapAccess<'de>,
    F: FnOnce(ContentSettings),
{
    type Error = M::Error;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        use serde::de::IntoDeserializer;

        loop {
            let Some(MapKey(key)) = self.map.next_key::<MapKey<'de>>()? else {
                self.state.fire_ready();
                return Ok(None);
            };
            match key.as_ref() {
                "checkpoint_id" => {
                    let value: serde_json::Value = self.map.next_value()?;
                    self.state.checkpoint_id = value.as_u64();
                }
                "restricted_mode" => {
                    let value: bool = self.map.next_value()?;
                    self.state.restricted_mode = value;
                    self.state.saw_restricted_mode = true;
                    self.pending = Some(PendingHeaderValue::Bool(value));
                    return seed.deserialize(key.into_deserializer()).map(Some);
                }
                "location" => {
                    let raw: Option<String> = self.map.next_value()?;
                    self.state.location = raw.as_deref().and_then(Location::from_code);
                    if self.state.in_prefix && self.state.saw_restricted_mode {
                        self.state.fire_ready();
                    }
                    self.pending = Some(PendingHeaderValue::Location(raw));
                    return seed.deserialize(key.into_deserializer()).map(Some);
                }
                _ => {
                    if self.state.in_prefix && self.state.saw_restricted_mode {
                        self.state.fire_ready();
                    }
                    self.state.in_prefix = false;
                    return seed.deserialize(key.into_deserializer()).map(Some);
                }
            }
        }
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        match self.pending.take() {
            Some(value) => seed.deserialize(PendingHeaderValueDeserializer {
                value,
                _error: PhantomData,
            }),
            None => self.map.next_value_seed(seed),
        }
    }
}

struct HeaderVisitor<'a, V, F> {
    inner: V,
    state: &'a mut HeaderState<F>,
}

impl<'de, V, F> serde::de::Visitor<'de> for HeaderVisitor<'_, V, F>
where
    V: serde::de::Visitor<'de>,
    F: FnOnce(ContentSettings),
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.expecting(formatter)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        self.inner.visit_map(HeaderMapAccess {
            map,
            state: self.state,
            pending: None,
        })
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        self.inner.visit_seq(seq)
    }
}

struct HeaderDeserializer<'a, D, F> {
    inner: D,
    state: &'a mut HeaderState<F>,
}

impl<'de, D, F> Deserializer<'de> for HeaderDeserializer<'_, D, F>
where
    D: Deserializer<'de>,
    F: FnOnce(ContentSettings),
{
    type Error = D::Error;

    fn deserialize_any<V: serde::de::Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.inner.deserialize_any(visitor)
    }

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.inner.deserialize_struct(
            name,
            fields,
            HeaderVisitor {
                inner: visitor,
                state: self.state,
            },
        )
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map enum identifier ignored_any
    }
}

#[derive(Serialize, Deserialize)]
struct Progress {
    checkpoint_id: u64,
    positions: crate::listening::ResumePositions,
    last_position: Option<LastPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<Selection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    controls: Option<PlaybackControls>,
}

#[derive(Serialize, Deserialize)]
struct Selection {
    index: usize,
    recent: SharedTracks,
}

impl Library {
    // A checkpoint can replace the selection, history, positions and controls.
    // The library file must still describe everything else. The shared lists
    // detach on edit, including when just one song's details change.
    fn can_checkpoint_selection(&self, saved: &Self) -> bool {
        let queue = &self.queue;
        let previous = &saved.queue;
        queue.current().is_some()
            && Arc::ptr_eq(&queue.tracks, &previous.tracks)
            && Arc::ptr_eq(&self.liked.tracks, &saved.liked.tracks)
            && Arc::ptr_eq(&self.saved, &saved.saved)
            && queue.incomplete == previous.incomplete
            && queue.playing_from == previous.playing_from
            && queue.playlist == previous.playlist
            && queue.shuffled == previous.shuffled
            && queue.placed == previous.placed
            && queue.collection == previous.collection
            && queue.source == previous.source
            && queue.chips == previous.chips
            && Preferences::from(self) == Preferences::from(saved)
    }
}

impl Store {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            checkpoint: Checkpoint::Unavailable,
        }
    }

    #[cfg(all(test, unix))]
    pub fn load() -> Result<(Self, Library)> {
        Self::load_with_settings(|_| {})
    }

    pub(crate) fn load_with_settings(
        ready: impl FnOnce(ContentSettings),
    ) -> Result<(Self, Library)> {
        let directory = crate::dirs::data().context("Could not find your user data directory")?;
        Self::read_library(directory.join("library.json"), ready)
    }

    #[cfg(test)]
    pub(crate) fn open(path: PathBuf) -> Result<(Self, Library)> {
        Self::read_library(path, |_| {})
    }

    fn read_library(path: PathBuf, ready: impl FnOnce(ContentSettings)) -> Result<(Self, Library)> {
        let mut store = Self::new(path);
        let mut library = store.read(ready)?;
        library.liked.prefer_credited_songs();
        // Shuffling the queue or removing a like moves songs to different rows.
        // An ID finds a candidate, but the queue may have newer details.
        if !library.liked.tracks.is_empty() && !library.queue.tracks.is_empty() {
            let likes = library.liked.by_id();
            for queued in library.queue.tracks_mut() {
                if let Some(LikedTrack(liked)) = likes.get(queued.id.as_str())
                    && queued == liked
                {
                    *queued = liked.clone();
                }
            }
        }
        if !library.volume.is_finite() {
            library.volume = 60.;
        }
        library.volume = library.volume.clamp(0., 100.);
        if library.queue.current().is_none() {
            library.queue.index = (!library.queue.tracks.is_empty()).then_some(0);
        }
        Arc::make_mut(&mut library.recent).truncate(100);
        Ok((store, library))
    }

    fn read(&mut self, ready: impl FnOnce(ContentSettings)) -> Result<Library> {
        self.checkpoint = Checkpoint::Unavailable;
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ready(ContentSettings::default());
                return Ok(Library::new());
            }
            Err(e) => return Err(e).context("Could not read your saved music"),
        };
        let read_error = || {
            format!(
                "Could not read {}. The original file has been preserved.",
                self.path.display()
            )
        };
        // Validate UTF-8 once instead of once per string in every saved track, and start
        // Home as soon as the content settings at the front of the file are read.
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) => {
                ready(ContentSettings::default());
                return Err(error).with_context(read_error);
            }
        };
        let mut state = HeaderState::new(ready);
        let mut deserializer = serde_json::Deserializer::from_str(text);
        let parsed = Library::deserialize(HeaderDeserializer {
            inner: &mut deserializer,
            state: &mut state,
        })
        .and_then(|library| deserializer.end().map(|()| library));
        let mut library = match parsed {
            Ok(library) => {
                state.fire_ready();
                library
            }
            Err(error) => {
                if let Some(ready) = state.ready.take() {
                    let settings: LibraryHeader = serde_json::from_str(text).unwrap_or_default();
                    ready(ContentSettings {
                        restricted: settings.restricted_mode,
                        location: settings.location,
                    });
                }
                return Err(error).with_context(read_error);
            }
        };
        if let Some(id) = state.checkpoint_id {
            self.checkpoint = Checkpoint::Ready {
                id,
                controls: PlaybackControls::from(&library),
            };
            match self.read_progress() {
                Ok(progress) if progress.checkpoint_id == id => {
                    self.checkpoint = Checkpoint::Recovered;
                    library.positions = progress.positions;
                    library.last_position = progress.last_position;
                    if let Some(controls) = progress.controls {
                        controls.apply(&mut library);
                    }
                    if let Some(selection) = progress.selection
                        && library.queue.select(selection.index)
                    {
                        library.recent = selection.recent;
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => eprintln!("Could not restore the last playback checkpoint: {error}"),
            }
        }
        Ok(library)
    }

    fn progress_path(&self) -> PathBuf {
        self.path.with_extension("progress.json")
    }

    fn read_progress(&self) -> std::io::Result<Progress> {
        Ok(serde_json::from_slice(&fs::read(self.progress_path())?)?)
    }

    /// A new ID makes a previous checkpoint obsolete even if the app exits
    /// between replacing the library and removing that checkpoint.
    pub fn save(&mut self, library: &Library) -> Result<()> {
        #[derive(Serialize)]
        struct Saved<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            checkpoint_id: Option<u64>,
            #[serde(flatten)]
            library: &'a Library,
        }
        let checkpoint_id = getrandom::u64().ok();
        Self::write(
            &self.path,
            &Saved {
                checkpoint_id,
                library,
            },
        )?;
        if let Err(error) = fs::remove_file(self.progress_path())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("Could not remove the previous playback checkpoint: {error}");
        }
        self.checkpoint = checkpoint_id.map_or(Checkpoint::Unavailable, |id| Checkpoint::Ready {
            id,
            controls: PlaybackControls::from(library),
        });
        Ok(())
    }

    fn save_progress(
        &self,
        library: &Library,
        checkpoint_id: u64,
        saved_controls: PlaybackControls,
        selection: Option<usize>,
    ) -> Result<()> {
        let controls = PlaybackControls::from(library);
        Self::write(
            &self.progress_path(),
            &Progress {
                checkpoint_id,
                positions: library.positions.clone(),
                last_position: library.last_position.clone(),
                controls: (controls != saved_controls).then_some(controls),
                selection: selection.map(|index| Selection {
                    index,
                    recent: library.recent.clone(),
                }),
            },
        )
    }

    /// Flush the new file before replacing the old one.
    fn write(path: &std::path::Path, value: &impl Serialize) -> Result<()> {
        let directory = path.parent().context("Missing data directory")?;
        fs::create_dir_all(directory).context("Could not create the music data directory")?;
        // std::fs::rename can replace a file open for reading on Windows.
        // Create a regular file there so the replacement has no temporary attribute.
        #[cfg(windows)]
        let mut file = tempfile::Builder::new().make_in(directory, |p| fs::File::create_new(p))?;
        #[cfg(not(windows))]
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        {
            let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
            serde_json::to_writer(&mut writer, value)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
        file.as_file().sync_all()?;
        fs::rename(file.path(), path).context("Could not save your music library")?;
        file.disable_cleanup(true);
        Ok(())
    }
}

fn location_code<S: Serializer>(
    location: &Option<Location>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    location.map(|location| location.code).serialize(serializer)
}

fn known_location<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Location>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?
        .as_deref()
        .and_then(Location::from_code))
}

pub(crate) const INPUT_SAVE_DELAY: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Default)]
enum SaveWhen {
    #[default]
    Now,
    // Let a track switch and its final bookmark share one write.
    Checkpoint(Instant),
    // Let a slider, desktop mixer or held key settle before rewriting the library.
    AfterInput(Instant),
}

impl SaveWhen {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Now => None,
            Self::Checkpoint(at) => Some(at + Duration::from_millis(15)),
            Self::AfterInput(at) => Some(at + INPUT_SAVE_DELAY),
        }
    }
}

/// A full save replaces everything queued before it. Later partial saves replace
/// just their fields, whether the base is this snapshot, worker memory, or disk.
#[derive(Default)]
struct SaveRequest {
    snapshot: Option<Box<Library>>,
    controls: Option<PlaybackControls>,
    preferences: Option<Preferences>,
    positions: Option<(crate::listening::ResumePositions, Option<LastPosition>)>,
    when: SaveWhen,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct PlaybackControls {
    repeat: Repeat,
    volume: f64,
    muted: bool,
    speed: PlaybackSpeed,
    #[serde(default)]
    podcast_speed: Option<PlaybackSpeed>,
}

impl From<&Library> for PlaybackControls {
    fn from(library: &Library) -> Self {
        Self {
            repeat: library.repeat,
            volume: library.volume,
            muted: library.muted,
            speed: library.speed,
            podcast_speed: library.podcast_speed,
        }
    }
}

impl PlaybackControls {
    fn apply(self, library: &mut Library) {
        library.repeat = self.repeat;
        library.volume = self.volume;
        library.muted = self.muted;
        library.speed = self.speed;
        library.podcast_speed = self.podcast_speed;
    }
}

#[derive(Clone, PartialEq)]
struct Preferences {
    autoplay: bool,
    autoplay_notice_seen: bool,
    equalizer: Equalizer,
    audio_device: Option<AudioDevice>,
    quality: AudioQuality,
    video: bool,
    video_quality: VideoQuality,
    captions: bool,
    caption_language: Option<crate::player::CaptionPreference>,
    discord_presence: bool,
    restricted_mode: bool,
    location: Option<Location>,
    pause_history: bool,
    discord_application_id: Option<std::num::NonZeroU64>,
    check_updates: bool,
    auto_install_updates: bool,
    installer_required_update: Option<crate::updates::Version>,
    failed_update: Option<crate::updates::Version>,
}

impl From<&Library> for Preferences {
    fn from(library: &Library) -> Self {
        Self {
            autoplay: library.autoplay,
            autoplay_notice_seen: library.autoplay_notice_seen,
            equalizer: library.equalizer,
            audio_device: library.audio_device.clone(),
            quality: library.quality,
            video: library.video,
            video_quality: library.video_quality,
            captions: library.captions,
            caption_language: library.caption_language.clone(),
            discord_presence: library.discord_presence,
            restricted_mode: library.restricted_mode,
            location: library.location,
            pause_history: library.pause_history,
            discord_application_id: library.discord_application_id,
            check_updates: library.check_updates,
            auto_install_updates: library.auto_install_updates,
            installer_required_update: library.installer_required_update,
            failed_update: library.failed_update,
        }
    }
}

impl Preferences {
    fn apply(self, library: &mut Library) {
        library.autoplay = self.autoplay;
        library.autoplay_notice_seen = self.autoplay_notice_seen;
        library.equalizer = self.equalizer;
        library.audio_device = self.audio_device;
        library.quality = self.quality;
        library.video = self.video;
        library.video_quality = self.video_quality;
        library.captions = self.captions;
        library.caption_language = self.caption_language;
        library.discord_presence = self.discord_presence;
        library.restricted_mode = self.restricted_mode;
        library.location = self.location;
        library.pause_history = self.pause_history;
        library.discord_application_id = self.discord_application_id;
        library.check_updates = self.check_updates;
        library.auto_install_updates = self.auto_install_updates;
        library.installer_required_update = self.installer_required_update;
        library.failed_update = self.failed_update;
    }
}

#[derive(Default)]
struct PendingSave {
    request: Option<SaveRequest>,
    closed: bool,
}

#[derive(Default)]
struct SaveQueue {
    pending: Mutex<PendingSave>,
    ready: Condvar,
}

/// Coalesces pending saves without waiting for disk I/O. Drop flushes and joins the worker.
pub struct LibraryWriter {
    queue: Arc<SaveQueue>,
    worker: Option<std::thread::JoinHandle<()>>,
}

// A successful retry clears the warning. Routine saves never wake the UI.
type SaveWarnings = async_channel::Receiver<Option<String>>;

impl LibraryWriter {
    #[cfg(test)]
    pub fn new(store: Store) -> (Self, SaveWarnings) {
        Self::with_save_and_initial(store, None, Store::save)
    }

    pub fn with_initial(store: Store, initial: Library) -> (Self, SaveWarnings) {
        if matches!(store.checkpoint, Checkpoint::Recovered) {
            let (writer, warnings) = Self::with_save_and_initial(store, None, Store::save);
            writer.save(&initial);
            return (writer, warnings);
        }
        Self::with_save_and_initial(store, Some(initial), Store::save)
    }

    #[cfg(test)]
    fn with_save(
        store: Store,
        save: impl FnMut(&mut Store, &Library) -> Result<()> + Send + 'static,
    ) -> (Self, SaveWarnings) {
        Self::with_save_and_initial(store, None, save)
    }

    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
    fn with_save_and_initial(
        mut store: Store,
        initial: Option<Library>,
        mut save: impl FnMut(&mut Store, &Library) -> Result<()> + Send + 'static,
    ) -> (Self, SaveWarnings) {
        let queue = Arc::new(SaveQueue::default());
        let worker_queue = queue.clone();
        let (report, warnings) = async_channel::unbounded();
        let worker = std::thread::Builder::new()
            .name("library-writer".into())
            .spawn(move || {
                let mut current = initial;
                let mut has_checkpoint = false;
                let mut checkpointed_index = None;
                let mut save_failed = false;
                loop {
                    let (request, closing) = {
                        let mut pending = worker_queue
                            .pending
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if pending.closed {
                                break;
                            }
                            let Some(request) = &pending.request else {
                                pending = worker_queue
                                    .ready
                                    .wait(pending)
                                    .unwrap_or_else(PoisonError::into_inner);
                                continue;
                            };
                            if let Some(deadline) = request.when.deadline() {
                                let now = Instant::now();
                                if now < deadline {
                                    let (guard, _) = worker_queue
                                        .ready
                                        .wait_timeout(pending, deadline - now)
                                        .unwrap_or_else(PoisonError::into_inner);
                                    pending = guard;
                                    continue;
                                }
                            }
                            break;
                        }
                        match pending.request.take() {
                            Some(request) => (request, pending.closed),
                            // Fold the last checkpoint into library.json on quit.
                            None if has_checkpoint => (SaveRequest::default(), true),
                            None => break,
                        }
                    };
                    let mut checkpoint = !matches!(request.when, SaveWhen::Now);
                    let mut dirty = request.snapshot.is_some();
                    if let Some(snapshot) = request.snapshot {
                        checkpoint = checkpoint
                            && current
                                .as_ref()
                                .is_some_and(|saved| snapshot.can_checkpoint_selection(saved));
                        // Later bookmarks and control changes must carry this selection too.
                        checkpointed_index = snapshot.queue.index;
                        current = Some(*snapshot);
                    }
                    let library = match &mut current {
                        Some(library) => library,
                        None => match store.read(|_| {}) {
                            Ok(library) => current.insert(library),
                            Err(error) => {
                                let _ = report.send_blocking(Some(format!("{error:#}")));
                                continue;
                            }
                        },
                    };
                    if let Some(controls) = request.controls {
                        dirty |= controls != PlaybackControls::from(&*library);
                        controls.apply(library);
                    }
                    if let Some(preferences) = request.preferences {
                        dirty |= preferences != Preferences::from(&*library);
                        preferences.apply(library);
                    }
                    if let Some((positions, last_position)) = request.positions {
                        dirty |= last_position != library.last_position
                            || !positions.same_snapshot(&library.positions);
                        library.positions = positions;
                        library.last_position = last_position;
                    }
                    if !dirty && !save_failed && matches!(request.when, SaveWhen::AfterInput(_)) {
                        continue;
                    }
                    if !closing
                        && checkpoint
                        && let Checkpoint::Ready { id, controls } = store.checkpoint
                    {
                        match store.save_progress(library, id, controls, checkpointed_index) {
                            Ok(()) => {
                                has_checkpoint = true;
                                continue;
                            }
                            Err(error) => eprintln!(
                                "Saving the full library after a checkpoint failed: {error:#}"
                            ),
                        }
                    }
                    has_checkpoint = false;
                    checkpointed_index = None;
                    match save(&mut store, library) {
                        Ok(()) => {
                            if save_failed {
                                save_failed = false;
                                let _ = report.send_blocking(None);
                            }
                        }
                        Err(error) => {
                            store.checkpoint = Checkpoint::Unavailable;
                            save_failed = true;
                            let _ = report.send_blocking(Some(format!("{error:#}")));
                        }
                    }
                }
            })
            .expect("start library writer");
        (
            Self {
                queue,
                worker: Some(worker),
            },
            warnings,
        )
    }

    pub fn save(&self, library: &Library) {
        self.write_snapshot(library, SaveWhen::Now);
    }

    pub fn save_after_input(&self, library: &Library) {
        self.write_snapshot(library, SaveWhen::AfterInput(Instant::now()));
    }

    fn write_snapshot(&self, library: &Library, when: SaveWhen) {
        let snapshot = Box::new(library.clone());
        self.enqueue(when, |request| {
            *request = SaveRequest {
                when: request.when,
                snapshot: Some(snapshot),
                ..Default::default()
            };
        });
    }

    /// Save settings without cloning queue or library collections on the UI thread.
    pub fn save_preferences(&self, library: &Library) {
        let preferences = Preferences::from(library);
        let controls = PlaybackControls::from(library);
        self.enqueue(SaveWhen::Now, |request| {
            request.preferences = Some(preferences);
            request.controls = Some(controls);
        });
    }

    pub fn save_controls_after_input(&self, library: &Library) {
        let controls = PlaybackControls::from(library);
        self.enqueue(SaveWhen::AfterInput(Instant::now()), |request| {
            request.controls = Some(controls)
        });
    }

    pub fn save_positions(&self, library: &Library) {
        self.write_positions(library, SaveWhen::Checkpoint(Instant::now()));
    }

    pub fn save_positions_after_input(&self, library: &Library) {
        self.write_positions(library, SaveWhen::AfterInput(Instant::now()));
    }

    fn write_positions(&self, library: &Library, when: SaveWhen) {
        let positions = (library.positions.clone(), library.last_position.clone());
        self.enqueue(when, |request| request.positions = Some(positions));
    }

    fn enqueue(&self, when: SaveWhen, update: impl FnOnce(&mut SaveRequest)) {
        let mut pending = self
            .queue
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // More input can only postpone a pending save. The writer will check the
        // new deadline when its current wait ends.
        let wake_writer = pending.request.is_none() || !matches!(when, SaveWhen::AfterInput(_));
        let request = pending.request.get_or_insert_with(|| SaveRequest {
            when,
            ..Default::default()
        });
        // Only repeated input can move its own deadline back.
        if matches!(request.when, SaveWhen::AfterInput(_)) || matches!(when, SaveWhen::Now) {
            request.when = when;
        }
        update(request);
        if wake_writer {
            self.queue.ready.notify_one();
        }
    }
}

impl Drop for LibraryWriter {
    fn drop(&mut self) {
        self.queue
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed = true;
        self.queue.ready.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_the_library_does_not_let_another_instance_use_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let owner = lock_directory(directory.path()).unwrap();
        let (mut store, library) = Store::open(path).unwrap();
        store.save(&library).unwrap();
        let error = lock_directory(directory.path()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Another instance is using your music library")
        );
        drop(owner);
        assert!(lock_directory(directory.path()).is_ok());
    }

    #[test]
    fn episodes_advance_and_repeat_without_consuming_music_recommendations() {
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        for natural in [false, true] {
            let mut library = Library::default();
            library
                .queue
                .replace(vec![episode.clone(), episode.clone()], 0);
            let mut recommendations = VecDeque::from([track("music")]);
            let autoplay = library.music_autoplay();
            assert!(library.queue.advance_with_autoplay(
                Repeat::Off,
                natural,
                autoplay,
                &mut recommendations,
                |_| false
            ));
            assert_eq!(library.queue.index, Some(1));
            assert!(!library.queue.advance_with_autoplay(
                Repeat::Off,
                natural,
                autoplay,
                &mut recommendations,
                |_| false
            ));
            assert_eq!(library.queue.tracks.len(), 2);
            assert_eq!(recommendations.front().unwrap().id, "music");
            assert!(library.queue.advance_with_autoplay(
                Repeat::All,
                natural,
                autoplay,
                &mut recommendations,
                |_| false
            ));
            assert_eq!(library.queue.index, Some(0));
        }
    }
    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn replaces_an_open_library_with_a_long_windows_path() -> Result<()> {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY;

        let profile = tempfile::tempdir()?;
        let directory = profile
            .path()
            .join("Répertoire de musique ".repeat(7) + "data")
            .join("local application data ".repeat(7) + "library");
        let path = directory.join("library.json");
        let (mut store, mut library) = Store::open(path.clone())?;
        store.save(&library)?;
        let reader = fs::File::open(&path)?;
        let original = library.volume;
        library.volume = 15.;
        store.save(&library)?;
        let attributes = fs::metadata(&path)?.file_attributes();
        assert_eq!(attributes & FILE_ATTRIBUTE_TEMPORARY, 0);
        let (_, restored) = Store::open(path)?;
        assert_eq!(restored.volume, 15.);
        assert_eq!(
            serde_json::from_reader::<_, Library>(reader)?.volume,
            original
        );
        Ok(())
    }

    #[test]
    fn preferences_keep_the_latest_queue_snapshot_and_existing_disk_library() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        library
            .queue
            .replace(vec![track("first"), track("second")], 1);
        let source =
            serde_json::json!({"target": {"Browse": "VLtest"}, "loaded": ["first", "second"]});
        library.queue.incomplete = true;
        library.queue.source = Some(serde_json::from_value(source.clone()).unwrap());
        let mut store = Store::new(path.clone());
        store.save(&library).unwrap();
        let (writer, errors) = LibraryWriter::new(store);
        let saved_queue = library.queue.clone();
        library.queue.replace(vec![track("unsaved")], 0);
        library.volume = 17.;
        library.muted = true;
        writer.save_preferences(&library);
        drop(writer);
        assert!(errors.is_empty());
        let saved: Library = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.volume, 17.);
        assert!(saved.muted);
        assert_eq!(saved.effective_volume(), 0.);
        assert_eq!(saved.queue.tracks, saved_queue.tracks);
        assert_eq!(saved.queue.index, saved_queue.index);
        assert!(saved.queue.incomplete);
        assert_eq!(serde_json::to_value(saved.queue.source).unwrap(), source);
        let (writer, errors) = LibraryWriter::new(Store::new(path.clone()));
        library.queue.add(QueuePlace::End, [track("new-tail")]);
        writer.save(&library);
        for n in 0..100 {
            library.volume = n as f64;
            library.muted = n % 2 == 0;
            writer.save_preferences(&library);
        }
        drop(writer);
        assert!(errors.is_empty());
        let saved: Library = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.volume, 99.);
        assert!(!saved.muted);
        assert_eq!(saved.queue.tracks, library.queue.tracks);
    }

    #[test]
    fn checkpoints_and_preferences_preserve_each_other_and_pending_queue_edits() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.duration = Some(3600);
        library.queue.replace(vec![episode.clone()], 0);
        Store::new(path.clone()).save(&library).unwrap();

        for snapshot in [false, true] {
            let (writer, errors) = LibraryWriter::new(Store::new(path.clone()));
            if snapshot {
                library.queue.add(QueuePlace::End, [track("queued")]);
                writer.save(&library);
            }
            for seconds in 100..200 {
                library
                    .positions
                    .set("guest", &episode, f64::from(seconds), 3600., false);
                writer.save_positions(&library);
                library.volume = f64::from(seconds % 100);
                writer.save_preferences(&library);
            }
            drop(writer);
            assert!(errors.is_empty());
            let saved: Library = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved.positions.get("guest", &episode), 199.);
            assert_eq!(saved.volume, 99.);
            assert_eq!(saved.queue.tracks, library.queue.tracks);
        }
    }

    #[test]
    fn changing_accounts_only_detaches_songs_with_account_data() {
        let mut queue = Queue::default();
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.details.episode.as_mut().unwrap().saved_for_later = Some(true);
        queue.replace([track("song"), episode], 0);
        let saved = queue.clone();
        queue.clear_account_state();
        assert!(Arc::ptr_eq(&queue.tracks[0], &saved.tracks[0]));
        let saved_flag = |queue: &Queue| {
            queue.tracks[1]
                .details
                .episode
                .as_ref()
                .unwrap()
                .saved_for_later
        };
        assert_eq!(saved_flag(&queue), None);
        assert_eq!(saved_flag(&saved), Some(true));

        let clean = queue.clone();
        queue.clear_account_state();
        assert!(Arc::ptr_eq(&queue.tracks, &clean.tracks));
    }

    #[test]
    fn queue_edits_after_a_write_reuse_the_queue_and_later_updates_keep_the_written_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (written, saved_rx) = std::sync::mpsc::channel();
        let (writer, errors) =
            LibraryWriter::with_save(Store::new(path.clone()), move |store, library| {
                let ptr = Arc::as_ptr(&library.queue.tracks) as usize;
                store.save(library)?;
                let _ = written.send(ptr);
                Ok(())
            });
        let mut library = Library::new();
        library
            .queue
            .replace((0..500).map(|i| track(&format!("song-{i}"))), 0);
        let original_arc_ptr = Arc::as_ptr(&library.queue.tracks) as usize;
        writer.save(&library);
        let saved_ptr = saved_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            saved_ptr, original_arc_ptr,
            "save must share the queue Arc without deep-copying it"
        );
        // A second save without queue edits still shares the exact same Arc allocation.
        library.volume = 19.;
        writer.save(&library);
        let second_ptr = saved_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(second_ptr, original_arc_ptr);
        assert_eq!(Arc::strong_count(&library.queue.tracks), 2);

        // Mutating the queue lazily detaches via Arc::make_mut once, then reuses in place.
        library.queue.remove(1);
        assert_eq!(Arc::strong_count(&library.queue.tracks), 1);
        let detached = library.queue.tracks.as_ptr();
        library.queue.remove(1);
        assert_eq!(
            library.queue.tracks.as_ptr(),
            detached,
            "subsequent queue edits must reuse the detached Vec in place"
        );

        library.volume = 23.;
        writer.save_preferences(&library);
        let pref_ptr = saved_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            pref_ptr, original_arc_ptr,
            "partial saves must still hold the previously written queue snapshot"
        );
        drop(writer);
        assert!(errors.is_empty());
        let saved: Library = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.volume, 23.);
        assert_eq!(saved.queue.tracks.len(), 500);
        assert_eq!(saved.queue.tracks[1].id, "song-1");
    }

    #[test]
    fn a_checkpoint_joins_the_full_save_that_follows_it_and_survives_release() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.duration = Some(3600);
        library
            .queue
            .replace(vec![episode.clone(), track("next"), track("last")], 0);

        // Each write waits for `resume`, so what follows is queued before the writer can take it.
        let (written, saved_rx) = std::sync::mpsc::channel();
        let (resume, held) = std::sync::mpsc::channel();
        let (writer, errors) =
            LibraryWriter::with_save(Store::new(path.clone()), move |store, library| {
                store.save(library)?;
                let _ = written.send((library.queue.index, library.last_position.clone()));
                let _ = held.recv_timeout(Duration::from_secs(5));
                Ok(())
            });

        library.positions.set("guest", &episode, 120., 3600., false);
        writer.save(&library);
        let (index, _) = saved_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(index, Some(0));

        // Input can wait, but a checkpoint or an explicit save takes priority.
        library.last_position = Some(LastPosition {
            track_id: "episode".into(),
            seconds: 125.,
            duration: Some(3600.),
        });
        let pending_save = || {
            let pending = writer.queue.pending.lock().unwrap();
            pending.request.as_ref().unwrap().when
        };
        writer.save_positions_after_input(&library);
        writer.save_controls_after_input(&library);
        assert!(matches!(pending_save(), SaveWhen::AfterInput(_)));

        writer.save_positions(&library);
        writer.save_controls_after_input(&library);
        writer.save_after_input(&library);
        assert!(
            matches!(pending_save(), SaveWhen::Checkpoint(_)),
            "input must not postpone a checkpoint"
        );
        let deadline = pending_save().deadline();
        library.queue.select(1);
        writer.save_after_input(&library);
        assert_eq!(
            pending_save().deadline(),
            deadline,
            "selecting the next song must leave the checkpoint open for history"
        );
        library.record_play(&track("next"));
        writer.save(&library);
        writer.save_after_input(&library);
        library.volume = 55.;
        writer.save_controls_after_input(&library);
        assert!(
            matches!(pending_save(), SaveWhen::Now),
            "queued input must not delay an explicit save"
        );
        resume.send(()).unwrap();
        let (index, last_position) = saved_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(index, Some(1), "the pending changes must be one write");
        let (_, saved) = Store::open(path.clone()).unwrap();
        assert_eq!(saved.volume, 55.);
        assert_eq!(saved.recent.first().unwrap().id, "next");
        assert_eq!(last_position.as_ref().map(|p| p.seconds), Some(125.));

        // The final stopped selection must survive a quit before input settles.
        for index in [0, 1, 2] {
            library.queue.select(index);
            writer.save_after_input(&library);
        }
        assert!(matches!(pending_save(), SaveWhen::AfterInput(_)));

        library.positions.set("guest", &episode, 130., 3600., false);
        writer.save_positions(&library);
        writer.queue.pending.lock().unwrap().closed = true;
        drop(resume);
        drop(writer);
        let saved: Library = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.queue.index, Some(2));
        assert_eq!(
            saved.positions.get("guest", &episode),
            130.,
            "shutdown must write a pending checkpoint"
        );
        assert!(errors.is_empty());
    }

    fn wait_for_save(ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the library writer"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn track_changes_recover_the_selected_occurrence_and_history_until_quit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.json");
        let (store, mut library) = Store::open(path.clone())?;
        let progress = store.progress_path();
        let (writer, errors) = LibraryWriter::new(store);
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        library
            .queue
            .replace([episode.clone(), track("song"), episode.clone()], 1);
        writer.save(&library);
        wait_for_save(|| path.exists());
        let original = fs::read(&path)?;

        // Leaving an episode can put the next selection on the bookmark deadline.
        library.positions.set("guest", &episode, 12., 3600., false);
        writer.save_positions(&library);
        library.queue.select(2);
        library.record_play(&episode);
        writer.save_after_input(&library);
        wait_for_save(|| {
            Store::open(path.clone()).is_ok_and(|(_, saved)| saved.queue.index == Some(2))
        });
        let (_, recovered) = Store::open(path.clone())?;
        assert_eq!(recovered.queue.index, Some(2));
        assert_eq!(recovered.recent[0].id, "episode");
        assert_eq!(recovered.positions.get("guest", &episode), 12.);

        library.positions.set("guest", &episode, 30., 3600., false);
        writer.save_positions(&library);
        wait_for_save(|| {
            Store::open(path.clone())
                .is_ok_and(|(_, saved)| saved.positions.get("guest", &episode) == 30.)
        });
        assert_eq!(fs::read(&path)?, original);
        let (_, recovered) = Store::open(path.clone())?;
        assert_eq!(recovered.queue.index, Some(2));
        assert_eq!(recovered.recent[0].id, "episode");

        drop(writer);
        assert!(errors.is_empty());
        assert!(!progress.exists());
        let saved: Library = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(saved.queue.index, Some(2));
        assert_eq!(saved.recent[0].id, "episode");
        assert_eq!(saved.positions.get("guest", &episode), 30.);
        Ok(())
    }

    #[test]
    fn changing_the_queue_source_or_song_details_requires_a_full_save() {
        let mut saved = Library::new();
        saved.queue.replace([track("one"), track("two")], 0);
        let mut selected = saved.clone();
        selected.queue.select(1);
        let mut different_source = selected.clone();
        different_source.queue.playing_from = Some("Another playlist".into());
        assert!(!different_source.can_checkpoint_selection(&saved));
        selected.queue.track_mut(1).title = "Corrected title".into();
        assert!(!selected.can_checkpoint_selection(&saved));
    }

    #[test]
    fn replaying_a_playlist_can_checkpoint_only_the_same_rows_in_the_same_order() {
        use crate::queue_source::{PageRequest, Worker, tests::page};

        let (mut source, _events) = Worker::start();
        let playlist = page(&["one", "two", "one"], None);
        let mut play = |library: &mut Library, index| {
            source.replace_queue(
                &mut library.queue,
                &playlist,
                index,
                PageRequest::Browse,
                None,
            );
        };
        let mut library = Library::new();
        play(&mut library, 0);
        let saved = library.clone();
        play(&mut library, 2);
        assert_eq!(library.queue.index, Some(2));
        assert!(library.can_checkpoint_selection(&saved));

        library.queue.track_mut(0).title = "Live version".into();
        let edited = library.clone();
        play(&mut library, 1);
        assert_eq!(library.queue.tracks[0].title, saved.queue.tracks[0].title);
        assert!(!library.can_checkpoint_selection(&edited));

        assert!(library.queue.move_track(1, 0));
        play(&mut library, 2);
        assert_eq!(library.queue.tracks, saved.queue.tracks);
    }

    #[test]
    fn seeking_and_pausing_save_only_bookmarks_until_quit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        library.queue.replace([episode.clone()], 0);
        Store::new(path.clone()).save(&library)?;
        let original = fs::read(&path)?;

        let (store, mut library) = Store::open(path.clone())?;
        let progress = store.progress_path();
        let (writer, errors) = LibraryWriter::with_initial(store, library.clone());
        for (seconds, paused) in [(30., false), (75., true)] {
            library
                .positions
                .set("guest", &episode, seconds, 3600., false);
            library.last_position = Some(LastPosition {
                track_id: episode.id.clone(),
                seconds,
                duration: Some(3600.),
            });
            if paused {
                writer.save_positions(&library);
            } else {
                writer.save_positions_after_input(&library);
            }
            wait_for_save(|| {
                Store::open(path.clone()).is_ok_and(|(_, saved)| {
                    saved.positions.get("guest", &episode) == seconds
                        && saved
                            .last_position
                            .is_some_and(|last| last.seconds == seconds)
                })
            });
            assert_eq!(fs::read(&path)?, original);
        }

        drop(writer);
        assert!(errors.is_empty());
        assert!(!progress.exists());
        let saved: Library = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(saved.positions.get("guest", &episode), 75.);
        assert_eq!(saved.last_position.unwrap().seconds, 75.);
        Ok(())
    }

    #[test]
    fn a_bookmark_recovers_only_with_its_original_library() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.json");
        let mut store = Store::new(path.clone());
        let mut episode = track("episode");
        episode.duration = Some(3600);
        episode.details.resume_seconds = Some(14.);
        let mut library = Library::new();
        library.queue.replace([episode.clone()], 0);
        library.positions.set("guest", &episode, 65., 3600., false);
        library
            .positions
            .set("account", &episode, 75., 3600., false);
        store.save(&library)?;
        let Checkpoint::Ready { id, controls } = store.checkpoint else {
            panic!("missing checkpoint ID");
        };
        let track = library.queue.current().unwrap().clone();
        assert!(library.positions.set("guest", &track, 95., 3600., false));
        library.last_position = Some(LastPosition {
            track_id: track.id.clone(),
            seconds: 95.,
            duration: Some(3600.),
        });
        store.save_progress(&library, id, controls, None)?;
        let (store, saved) = Store::open(path.clone())?;
        assert_eq!(saved.last_position.as_ref().unwrap().seconds, 95.);
        assert_eq!(saved.positions.get("guest", &track), 95.);
        assert_eq!(saved.positions.get("account", &track), 75.);

        let progress = fs::read(store.progress_path())?;
        let (writer, errors) = LibraryWriter::with_initial(store, saved);
        drop(writer);
        assert!(errors.is_empty());
        let (mut store, mut saved) = Store::open(path.clone())?;
        assert!(
            !store.progress_path().exists(),
            "recovery left a separate checkpoint"
        );
        assert_eq!(saved.last_position.as_ref().unwrap().seconds, 95.);
        assert_eq!(saved.positions.get("guest", &track), 95.);

        saved.last_position = None;
        saved.positions.set("guest", &track, 0., 3600., false);
        store.save(&saved)?;
        assert!(!store.progress_path().exists());
        // An interruption after the full save can leave an older checkpoint.
        fs::write(store.progress_path(), progress)?;
        let (_, stopped) = Store::open(path)?;
        assert!(stopped.last_position.is_none());
        assert_eq!(stopped.positions.get("guest", &track), 0.);
        Ok(())
    }

    #[test]
    fn playback_controls_recover_with_later_skips_and_fold_into_settings() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        library.queue.replace([track("one"), track("two")], 0);
        library.muted = true;
        Store::new(path.clone()).save(&library)?;
        let original = fs::read(&path)?;
        let (store, mut library) = Store::open(path.clone())?;
        let progress = store.progress_path();
        let (writer, errors) = LibraryWriter::with_initial(store, library.clone());

        library.volume = 14.;
        library.muted = false;
        library.speed = PlaybackSpeed::try_from(1.25).unwrap();
        library.podcast_speed = Some(PlaybackSpeed::try_from(1.75).unwrap());
        library.repeat = Repeat::One;
        writer.save_controls_after_input(&library);
        wait_for_save(|| {
            Store::open(path.clone()).is_ok_and(|(_, saved)| saved.effective_volume() == 14.)
        });
        assert!(progress.exists(), "adjusting volume rewrote the library");

        library.queue.select(1);
        writer.save_after_input(&library);
        wait_for_save(|| {
            Store::open(path.clone()).is_ok_and(|(_, saved)| saved.queue.index == Some(1))
        });
        let (_, saved) = Store::open(path.clone())?;
        assert_eq!(saved.effective_volume(), 14.);
        assert_eq!(saved.speed, library.speed);
        assert_eq!(saved.podcast_speed, library.podcast_speed);
        assert_eq!(saved.repeat, Repeat::One);
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        assert_eq!(saved.speed_for(Some(&track("song"))), library.speed);
        assert_eq!(
            saved.speed_for(Some(&episode)),
            library.podcast_speed.unwrap()
        );
        let mut fallback = saved.clone();
        fallback.podcast_speed = None;
        assert_eq!(fallback.speed_for(Some(&episode)), fallback.speed);
        assert_eq!(fs::read(&path)?, original);

        library.pause_history = true;
        writer.save_preferences(&library);
        wait_for_save(|| !progress.exists());
        let saved: Library = serde_json::from_slice(&fs::read(path)?)?;
        assert!(saved.pause_history);
        assert_eq!(saved.effective_volume(), 14.);
        assert_eq!(saved.queue.index, Some(1));
        assert!(errors.is_empty());
        Ok(())
    }

    #[test]
    fn reverted_input_leaves_the_file_alone_but_new_bookmarks_are_saved() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let original = br#"{"volume":31}"#;
        fs::write(&path, original).unwrap();
        let (store, mut library) = Store::open(path.clone()).unwrap();
        let (writer, errors) = LibraryWriter::with_initial(store, library.clone());
        library.volume = 41.;
        writer.save_controls_after_input(&library);
        library.volume = 31.;
        writer.save_controls_after_input(&library);
        writer.save_positions_after_input(&library);
        drop(writer);
        assert!(errors.is_empty());
        assert_eq!(fs::read(&path).unwrap(), original);

        let (store, mut library) = Store::open(path.clone()).unwrap();
        let (writer, errors) = LibraryWriter::with_initial(store, library.clone());
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.duration = Some(3600);
        library.positions.set("guest", &episode, 75., 3600., false);
        writer.save_positions_after_input(&library);
        writer.save_controls_after_input(&library);
        drop(writer);
        assert!(errors.is_empty());
        let (_, saved) = Store::open(path).unwrap();
        assert_eq!(saved.positions.get("guest", &episode), 75.);
    }

    #[test]
    fn matching_settings_retry_a_failed_library_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (store, mut library) = Store::open(path.clone()).unwrap();
        let (failed, first_attempt) = std::sync::mpsc::channel();
        let mut fail_once = true;
        let (writer, errors) = LibraryWriter::with_save(store, move |store, library| {
            if fail_once {
                fail_once = false;
                failed.send(())?;
                anyhow::bail!("disk full");
            }
            store.save(library)
        });
        library.queue.replace(vec![track("first")], 0);
        writer.save(&library);
        first_attempt.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.save_controls_after_input(&library);
        drop(writer);
        assert_eq!(errors.try_recv().unwrap().as_deref(), Some("disk full"));
        assert_eq!(errors.try_recv().unwrap(), None);
        assert_eq!(
            Store::open(path).unwrap().1.queue.current().unwrap().id,
            "first"
        );
    }

    #[test]
    fn partial_saves_read_the_library_file_at_most_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        library
            .queue
            .replace(vec![track("first"), track("second")], 0);
        Store::new(path.clone()).save(&library).unwrap();
        let (written, saved) = std::sync::mpsc::channel();
        let unreadable = path.clone();
        let (writer, errors) =
            LibraryWriter::with_save(Store::new(path.clone()), move |store, library| {
                store.save(library)?;
                // Any later read of the file fails, so a save that reads it never arrives.
                fs::write(&unreadable, b"unreadable")?;
                let ids = library.queue.tracks.iter().map(|t| t.id.clone());
                written.send((library.volume, ids.collect::<Vec<_>>()))?;
                Ok(())
            });
        let next_save = || {
            saved
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("a partial save read the library file again")
        };
        for volume in [1., 2., 3.] {
            library.volume = volume;
            writer.save_preferences(&library);
            assert_eq!(next_save(), (volume, vec!["first".into(), "second".into()]));
        }
        library.queue.add(QueuePlace::End, [track("third")]);
        writer.save(&library);
        assert_eq!(next_save().1, ["first", "second", "third"]);
        library.queue.track_mut(0).title = "Edited without a save".into();
        library.volume = 4.;
        writer.save_preferences(&library);
        assert_eq!(
            next_save(),
            (4., vec!["first".into(), "second".into(), "third".into()])
        );
        drop(writer);
        assert!(errors.is_empty());
    }

    #[test]
    fn interleaved_saves_keep_latest_state_with_a_slow_store() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.duration = Some(3600);
        let mut library = Library::new();
        for round in 0..2000 {
            let (writer, errors) =
                LibraryWriter::with_save(Store::new(path.clone()), |store, library| {
                    std::thread::yield_now();
                    store.save(library)
                });
            for n in 0..32 {
                library
                    .queue
                    .replace(vec![track(&format!("{round}-{n}"))], 0);
                writer.save(&library);
                library.volume = f64::from(n);
                library.autoplay = n % 2 == 0;
                writer.save_preferences(&library);
                library
                    .positions
                    .set("guest", &episode, f64::from(100 + n), 3600., false);
                library.last_position = Some(LastPosition {
                    track_id: format!("{round}-{n}"),
                    seconds: f64::from(n),
                    duration: None,
                });
                writer.save_positions(&library);
            }
            drop(writer);
            assert!(errors.is_empty());
            let saved: Library = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                serde_json::to_value(&saved).unwrap(),
                serde_json::to_value(&library).unwrap(),
                "latest library, preferences and positions must survive release in round {round}"
            );
        }
    }

    #[test]
    #[ignore = "measures caller-thread save cost with a 10,000-song queue"]
    fn large_queue_preference_save_latency() {
        let directory = tempfile::tempdir().unwrap();
        let (writer, errors) =
            LibraryWriter::new(Store::new(directory.path().join("library.json")));
        let mut library = Library::new();
        library
            .queue
            .replace((0..10_000).map(|i| track(&format!("song-{i}"))), 0);
        let start = std::time::Instant::now();
        for _ in 0..20 {
            writer.save(&library);
        }
        let full = start.elapsed().as_secs_f64() * 1000. / 20.;
        let start = std::time::Instant::now();
        for n in 0..20 {
            library.volume = n as f64;
            writer.save_preferences(&library);
        }
        let preferences = start.elapsed().as_secs_f64() * 1000. / 20.;
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        let start = std::time::Instant::now();
        for seconds in 100..120 {
            library
                .positions
                .set("guest", &episode, f64::from(seconds), 3600., false);
            writer.save_positions(&library);
        }
        let checkpoint = start.elapsed().as_secs_f64() * 1000. / 20.;
        drop(writer);
        assert!(errors.is_empty());
        println!(
            "queue_tracks=10000 snapshot_save_ms={full:.4} preference_save_ms={preferences:.4} checkpoint_save_ms={checkpoint:.4}"
        );
    }

    #[test]
    fn restored_queue_shares_reordered_likes_but_keeps_newer_details() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (mut store, mut library) = Store::open(path.clone()).unwrap();
        library.liked = vec![track("a"), track("b"), track("c")].into();
        library.queue.replace_tracks(library.liked.playable(), 1);
        library.queue.tracks_mut().swap(0, 2);
        library.queue.track_mut(1).details.explicit = true;
        store.save(&library).unwrap();

        let (_, mut restored) = Store::open(path).unwrap();
        assert_eq!(restored.queue.tracks[0].id, "c");
        assert!(Arc::ptr_eq(
            &restored.queue.tracks[0],
            &restored.liked.tracks[2]
        ));
        assert!(restored.queue.current().unwrap().details.explicit);
        assert!(!restored.liked.tracks[1].details.explicit);
        restored.queue.track_mut(0).title = "Updated".into();
        assert_eq!(restored.liked.tracks[2].title, "c");
    }

    #[test]
    fn replaying_the_latest_song_only_changes_history_if_its_details_changed() {
        let mut library = Library::new();
        let mut song = track("a");
        assert!(library.record_play(&song));
        assert!(!library.record_play(&song));

        song.title = "Updated title".into();
        assert!(library.record_play(&song));
        assert_eq!(library.recent.len(), 1);
        assert_eq!(library.recent[0].title, "Updated title");

        library.record_play(&track("b"));
        assert!(library.record_play(&song));
        assert!(library.recent.iter().map(|t| &t.id).eq(["a", "b"]));
    }

    #[test]
    fn lengths_reach_every_list_and_never_replace_a_known_one() {
        let mut library = Library::new();
        let mut known = track("known");
        known.duration = Some(10);
        for song in [&known, &track("searched")] {
            library.record_play(song);
            library.liked.toggle(song, |_| {});
            library.queue.add(QueuePlace::End, [song.clone()]);
        }
        let lengths = HashMap::from([("known".into(), 99), ("searched".into(), 223)]);
        assert!(library.fill_lengths(&lengths));
        assert!(!library.fill_lengths(&lengths));
        for list in [
            &library.queue.tracks,
            &library.recent,
            &library.liked.tracks,
        ] {
            assert!(
                list.iter()
                    .all(|song| song.duration == Some(if song.id == "known" { 10 } else { 223 }))
            );
        }
        assert!(!library.liked.toggle(&track("searched"), |_| {}));
        assert!(!library.liked.contains("searched"));
        assert_eq!(library.liked.tracks.len(), 1);
    }

    #[test]
    fn unliking_a_queued_copy_removes_all_matching_rows_in_order() {
        let mut likes: LikedSongs = vec![track("a"), track("b"), track("a"), track("c")].into();
        let mut queued = track("a");
        queued.title = "Updated title".into();
        let mut removed = Vec::new();
        assert!(!likes.toggle(&queued, |row| removed.push(row)));
        assert_eq!(removed, [0, 1]);
        assert!(!likes.contains("a"));
        assert!(likes.iter().map(|song| song.id.as_str()).eq(["b", "c"]));
    }

    #[test]
    fn guest_likes_keep_their_order_and_membership_across_saves() {
        let mut likes: LikedSongs =
            serde_json::from_value(serde_json::json!([track("a"), track("b")])).unwrap();
        assert!(likes.contains("a"));
        let snapshot = likes.clone();
        let mut song = track("c");
        song.details.set_video_id = Some("playlist-row".into());
        likes.toggle(&song, |_| {});
        likes.toggle(&track("a"), |_| {});
        assert!(!likes.contains("a"));
        assert!(likes.contains("c"));
        assert!(snapshot.contains("a"));
        assert!(!snapshot.contains("c"));
        assert_eq!(
            serde_json::to_value(likes).unwrap(),
            serde_json::json!([track("c"), track("b")])
        );
    }

    #[test]
    fn changing_accounts_only_detaches_saved_collections_with_session_actions() {
        let mut library: Library = serde_json::from_value(serde_json::json!({"saved":[
            {"id":"MPREalbum","title":"Album","subtitle":"Artist"}
        ]}))
        .unwrap();
        let restored = library.clone();
        library.clear_saved_actions();
        assert!(Arc::ptr_eq(&library.saved, &restored.saved));

        let action = Arc::new(
            crate::catalog::PlaylistTarget::from_navigation(&serde_json::json!({
                "watchPlaylistEndpoint": { "playlistId": "PLmix" }
            }))
            .unwrap(),
        );
        let mut playlist = (*library.saved[0]).clone();
        playlist.id = "VLPLmix".into();
        playlist.details.mix = Some(action);
        assert!(library.toggle_saved(playlist));
        let snapshot = library.clone();
        library.clear_saved_actions();
        assert!(library.saved[0].details.mix.is_none());
        assert!(snapshot.saved[0].details.mix.is_some());
        assert!(Arc::ptr_eq(&library.saved[1], &restored.saved[0]));
    }

    #[test]
    fn pending_saves_share_guest_lists_until_the_next_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (started, writing) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (writer, errors) =
            LibraryWriter::with_save(Store::new(path.clone()), move |store, library| {
                started.send(())?;
                wait.recv_timeout(std::time::Duration::from_secs(10))?;
                store.save(library)
            });
        let mut library = Library::new();
        let album = Collection {
            id: "MPREalbum".into(),
            title: "Album".into(),
            subtitle: "Artist".into(),
            thumbnail: None,
            details: Default::default(),
        };
        assert!(library.toggle_saved(album.clone()));
        library.record_play(&track("first"));
        library.liked.toggle(&track("first"), |_| {});
        writer.save(&library);
        writing
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            Arc::strong_count(&library.liked.tracks),
            2,
            "a save copied the likes"
        );
        assert_eq!(
            Arc::strong_count(&library.saved),
            2,
            "a save copied the albums"
        );
        assert!(!library.toggle_saved(album));
        library.record_play(&track("second"));
        library.liked.toggle(&track("second"), |_| {});
        release.send(()).unwrap();
        let read = || serde_json::from_slice::<Library>(&fs::read(&path).unwrap()).unwrap();
        writer.save(&library);
        writing
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let first = read();
        assert!(first.liked.iter().map(|t| &t.id).eq(["first"]));
        assert_eq!(first.saved[0].id, "MPREalbum");
        assert!(first.recent.iter().map(|t| &t.id).eq(["first"]));
        release.send(()).unwrap();
        drop(writer);
        assert!(errors.is_empty());
        let last = read();
        assert!(last.liked.iter().map(|t| &t.id).eq(["second", "first"]));
        assert!(last.saved.is_empty());
        assert!(last.recent.iter().map(|t| &t.id).eq(["second", "first"]));
    }

    #[test]
    fn a_snapshot_supersedes_pending_updates_and_preserves_its_submitted_queue() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (started, writing) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (writer, errors) =
            LibraryWriter::with_save(Store::new(path.clone()), move |store, library| {
                if library.queue.tracks.is_empty() {
                    started.send(())?;
                    wait.recv_timeout(std::time::Duration::from_secs(10))?;
                }
                store.save(library)
            });
        let mut library = Library::new();
        writer.save(&library);
        writing
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        writer.save_preferences(&library);
        library.last_position = Some(LastPosition {
            track_id: "old".into(),
            seconds: 7.,
            duration: None,
        });
        writer.save_positions(&library);
        library.volume = 17.;
        library.last_position = None;
        library
            .queue
            .replace(vec![track("first"), track("second")], 1);
        writer.save(&library);
        library.queue.track_mut(1).title = "Edited in the app".into();
        library.queue.move_track(1, 0);
        release.send(()).unwrap();
        drop(writer);

        assert!(errors.is_empty());
        let saved = fs::read(path).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert!(json["queue"]["tracks"].is_array());
        let restored: Library = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored.volume, 17.);
        assert!(restored.last_position.is_none());
        assert_eq!(restored.queue.tracks[0].id, "first");
        assert_eq!(restored.queue.index, Some(1));
        assert_eq!(restored.queue.current().unwrap().title, "second");
    }

    #[test]
    fn saved_queues_preserve_video_thumbnails_and_song_credits() {
        // A queue file written before videos were marked, as the app saved it then.
        let old: Library = serde_json::from_value(serde_json::json!({
            "queue": {
                "tracks": [{
                    "id": "abcdefghijk", "title": "Song", "artist": "Artist", "album": null,
                    "duration": 200, "thumbnail": null,
                    "details": { "artist_id": null, "album_id": null, "credits_id": null }
                }],
                "index": 0
            }
        }))
        .unwrap();
        let song = old.queue.current().unwrap();
        assert_eq!(song.title, "Song");
        assert!(!song.details.wide_thumbnail);
        assert_eq!(song.credits_id().as_deref(), Some("MPTCabcdefghijk"));

        let mut library = Library::default();
        let mut video = track("lmnopqrstuv");
        video.details.video = true;
        video.details.wide_thumbnail = true;
        assert_eq!(video.credits_id(), None);
        library.queue.replace(vec![video, track("abcdefghijk")], 0);
        // A restored queue is saved again on the next change, then restored on the next launch.
        let restore = |library: &Library| -> Library {
            serde_json::from_slice(&serde_json::to_vec(library).unwrap()).unwrap()
        };
        let restored = restore(&restore(&library));
        assert!(restored.queue.tracks[0].details.wide_thumbnail);
        assert!(!restored.queue.tracks[1].details.wide_thumbnail);
        assert_eq!(restored.queue.tracks[0].credits_id(), None);
        assert_eq!(
            restored.queue.tracks[1].credits_id().as_deref(),
            Some("MPTCabcdefghijk")
        );
    }

    #[test]
    fn album_songs_liked_as_their_videos_become_the_songs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut video = track("lmnopqrstuv");
        video.details.video = true;
        video.details.credits_id = Some("MPTCabcdefghijk".into());
        let mut liked_twice = video.clone();
        liked_twice.id = "mnopqrstuvw".into();
        liked_twice.details.credits_id = Some("MPTCbcdefghijkl".into());
        let mut music_video = track("nopqrstuvwx");
        music_video.details.video = true;
        let library = Library {
            liked: vec![video, track("bcdefghijkl"), music_video, liked_twice].into(),
            ..Library::default()
        };
        fs::write(&path, serde_json::to_vec(&library).unwrap()).unwrap();
        let (_, library) = Store::open(path).unwrap();
        let liked: Vec<_> = library.liked.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(liked, ["abcdefghijk", "bcdefghijkl", "nopqrstuvwx"]);
        assert!(library.liked.contains("abcdefghijk"));
        assert!(!library.liked.iter().next().unwrap().details.video);
    }

    #[test]
    fn playback_preferences_migrate_and_round_trip() {
        assert!(Library::default().autoplay);
        assert!(Library::new().autoplay);
        assert_eq!(Library::new().effective_volume(), 60.);
        let silent: Library = serde_json::from_value(serde_json::json!({ "volume": 0. })).unwrap();
        assert_eq!(silent.effective_volume(), 0.);
        let migrated: Library = serde_json::from_value(serde_json::json!({
            "volume": 37., "repeat": "All", "liked": [track("saved")]
        }))
        .unwrap();
        assert!(migrated.autoplay);
        assert_eq!(migrated.speed, PlaybackSpeed::default());
        assert_eq!(migrated.quality, AudioQuality::Normal);
        assert!(!migrated.video);
        assert_eq!(migrated.video_quality, VideoQuality::P720);
        assert_eq!(migrated.volume, 37.);
        assert!(!migrated.muted);
        assert_eq!(migrated.effective_volume(), 37.);
        assert_eq!(migrated.repeat, Repeat::All);
        assert_eq!(migrated.liked.iter().next().unwrap().id, "saved");
        let library = Library {
            autoplay: false,
            volume: 37.,
            muted: true,
            quality: AudioQuality::High,
            video: true,
            video_quality: VideoQuality::P1080,
            ..Library::new()
        };
        let saved = serde_json::to_value(library).unwrap();
        assert_eq!(saved["autoplay"], false);
        assert_eq!(saved["volume"], 37.);
        assert_eq!(saved["muted"], true);
        assert_eq!(saved["quality"], "high");
        assert_eq!(saved["video"], true);
        assert_eq!(saved["video_quality"], "1080p");
        let restored = serde_json::from_value::<Library>(saved).unwrap();
        assert!(!restored.autoplay);
        assert!(restored.muted);
        assert_eq!(restored.volume, 37.);
        assert_eq!(restored.effective_volume(), 0.);
        assert_eq!(restored.quality, AudioQuality::High);
        assert!(restored.video);
        assert_eq!(restored.video_quality, VideoQuality::P1080);
    }

    #[test]
    fn autoplay_consumes_one_occurrence_only_after_normal_advance_is_exhausted() {
        let mut queue = Queue::default();
        queue.replace(vec![track("duplicate")], 0);
        let mut recommendations = VecDeque::from([track("duplicate"), track("later")]);
        // Repeat One replays at the end; Repeat All's Next stays on a lone song.
        for (repeat, natural_end, moved) in [(Repeat::One, true, true), (Repeat::All, false, false)]
        {
            assert_eq!(
                queue.advance_with_autoplay(
                    repeat,
                    natural_end,
                    true,
                    &mut recommendations,
                    |_| false
                ),
                moved
            );
            assert_eq!(queue.index, Some(0));
            assert_eq!(queue.tracks.len(), 1);
            assert_eq!(recommendations.len(), 2);
        }
        assert!(queue.advance_with_autoplay(
            Repeat::Off,
            false,
            true,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(queue.index, Some(1));
        assert_eq!(queue.current().unwrap().id, "duplicate");
        assert_eq!(queue.tracks.len(), 2);
        assert_eq!(recommendations.len(), 1);
        assert!(
            queue.advance_with_autoplay(Repeat::Off, true, true, &mut recommendations, |_| false)
        );
        assert_eq!(queue.index, Some(2));
        assert_eq!(queue.current().unwrap().id, "later");
        assert!(recommendations.is_empty());
        assert!(!queue.advance_with_autoplay(
            Repeat::Off,
            true,
            true,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(queue.index, Some(2));
        assert_eq!(queue.tracks.len(), 3);
    }

    #[test]
    fn page_boundaries_do_not_change_the_sequence_of_playable_occurrences() {
        // Distinguish occurrences of the same song even though ratings follow its ID.
        let songs: Vec<_> = ["a", "b", "a", "c", "b", "d"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| Track {
                title: format!("row {i}"),
                ..track(id)
            })
            .collect();

        for cuts in 0..8 {
            for dislikes in 0..16 {
                for autoplay in [false, true] {
                    for natural in [false, true] {
                        check_page_order(&songs, cuts, dislikes, autoplay, natural);
                    }
                }
            }
        }
    }

    fn check_page_order(songs: &[Track], cuts: u8, dislikes: u8, autoplay: bool, natural: bool) {
        let case = (cuts, dislikes, autoplay, natural);
        let disliked = |t: &Track| dislikes & (1 << (t.id.as_bytes()[0] - b'a')) != 0;
        let mut queue = Queue::default();
        let mut radio = VecDeque::from(songs[4..].to_vec());
        let mut start = 0;

        // Every partition of four explicit rows into ordered pages.
        for end in (1..=4).filter(|&end| end == 4 || cuts & (1 << (end - 1)) != 0) {
            if start == 0 {
                queue.replace(songs[..end].to_vec(), 0);
            } else {
                queue.append_source(songs[start..end].to_vec());
            }
            queue.incomplete = end < 4;
            let repeat = if queue.incomplete {
                Repeat::All
            } else {
                Repeat::Off
            };

            // Read the itinerary from the fixture independently of the queue cursor.
            // Radio rows become available only after the last explicit page arrives.
            let use_radio = end == 4 && autoplay;
            let limit = if use_radio { songs.len() } else { end };
            for expected in songs[start.max(1)..limit].iter().filter(|t| !disliked(t)) {
                let current = queue.index;
                assert!(
                    queue.advance_with_autoplay(Repeat::One, true, autoplay, &mut radio, disliked),
                    "{case:?}"
                );
                assert_eq!(queue.index, current, "{case:?}");
                assert!(
                    queue.advance_with_autoplay(repeat, natural, autoplay, &mut radio, disliked),
                    "{case:?}"
                );
                assert_eq!(queue.current(), Some(expected), "{case:?} end={end}");
            }
            let current = queue.index;
            assert!(
                !queue.advance_with_autoplay(repeat, natural, autoplay, &mut radio, disliked),
                "{case:?}"
            );
            assert_eq!(queue.index, current, "{case:?}");
            let pending = if use_radio { &[][..] } else { &songs[4..] };
            assert!(radio.iter().eq(pending), "{case:?}");
            start = end;
        }
    }

    #[test]
    fn moving_tracks_preserves_the_selected_duplicate_occurrence() {
        let tracks: Vec<_> = (0..4)
            .map(|n| {
                let mut song = track("duplicate");
                song.title = format!("Occurrence {n}");
                Arc::new(song)
            })
            .collect();
        for from in 0..tracks.len() {
            for to in 0..tracks.len() {
                for selected in [None, Some(0), Some(1), Some(2), Some(3)] {
                    let mut queue = Queue {
                        tracks: Arc::new(tracks.clone()),
                        index: selected,
                        ..Default::default()
                    };
                    let current = queue.current().cloned();
                    assert_eq!(queue.move_track(from, to), from != to);
                    assert_eq!(queue.current(), current.as_ref());
                    assert_eq!(queue.tracks[to], tracks[from]);
                    let remaining: Vec<_> = queue
                        .tracks
                        .iter()
                        .filter(|song| song.title != tracks[from].title)
                        .collect();
                    let expected: Vec<_> = tracks
                        .iter()
                        .enumerate()
                        .filter_map(|(i, song)| (i != from).then_some(song))
                        .collect();
                    assert_eq!(remaining, expected);
                }
            }
        }
    }

    #[test]
    fn invalid_queue_moves_leave_everything_unchanged() {
        let mut queue = Queue::default();
        assert!(!queue.move_track(0, 0));
        assert!(queue.tracks.is_empty());
        assert_eq!(queue.index, None);
        queue.replace(vec![track("a"), track("b")], 1);
        for (from, to) in [(0, 2), (2, 0), (usize::MAX, usize::MAX), (1, 1)] {
            let before = queue.clone();
            assert!(!queue.move_track(from, to));
            assert_eq!(queue.tracks, before.tracks);
            assert_eq!(queue.index, before.index);
        }
    }

    #[test]
    fn removing_before_current_keeps_the_same_song() {
        let mut q = Queue::default();
        q.replace(vec![track("a"), track("b"), track("c")], 1);
        assert!(!q.remove(0));
        assert_eq!(q.current().unwrap().id, "b");
        assert!(q.remove(0));
        assert_eq!(q.current().unwrap().id, "c");
        assert!(q.remove(0));
        assert!(q.current().is_none());
    }

    #[test]
    fn a_mix_filter_keeps_played_songs_and_replaces_everything_after_the_current_one() {
        let mut queue = Queue::default();
        queue.replace(vec![track("a"), track("b"), track("added"), track("c")], 1);
        queue.replace_upcoming(vec![track("a"), track("x"), track("b"), track("y")]);
        let ids: Vec<_> = queue.tracks.iter().map(|track| track.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "x", "y"]);
        assert_eq!(queue.current().unwrap().id, "b");
    }

    #[test]
    fn automatic_advances_pass_over_skipped_tracks_and_stop_when_none_remain() {
        let disliked = |track: &Track| track.id.starts_with("disliked");
        let mut queue = Queue::default();
        queue.replace(
            vec![
                track("a"),
                track("disliked 1"),
                track("b"),
                track("disliked 2"),
            ],
            0,
        );
        let mut recommendations = VecDeque::from([track("disliked 3"), track("c")]);
        assert!(queue.advance_with_autoplay(
            Repeat::Off,
            true,
            true,
            &mut recommendations,
            disliked
        ));
        assert_eq!(queue.current().unwrap().id, "b");
        assert!(queue.advance_with_autoplay(
            Repeat::Off,
            false,
            true,
            &mut recommendations,
            disliked
        ));
        assert_eq!(queue.current().unwrap().id, "c");
        assert!(recommendations.is_empty());

        queue.replace(vec![track("a"), track("disliked 1"), track("b")], 2);
        assert!(queue.advance_with_autoplay(
            Repeat::All,
            true,
            false,
            &mut recommendations,
            disliked
        ));
        assert_eq!(queue.current().unwrap().id, "a");

        queue.replace(vec![track("disliked 1"), track("disliked 2")], 0);
        let mut recommendations = VecDeque::from([track("disliked 3")]);
        assert!(!queue.advance_with_autoplay(
            Repeat::Off,
            false,
            true,
            &mut recommendations,
            disliked
        ));
        assert_eq!(queue.index, Some(0));
        assert!(recommendations.is_empty());

        // Repeat One replays a disliked song that was clicked explicitly.
        queue.replace(vec![track("disliked 1"), track("b")], 0);
        assert!(queue.advance_with_autoplay(
            Repeat::One,
            true,
            true,
            &mut recommendations,
            disliked
        ));
        assert_eq!(queue.index, Some(0));
    }

    #[test]
    fn repeat_one_only_repeats_natural_end() {
        let mut q = Queue::default();
        q.replace(vec![track("a"), track("b")], 0);
        assert!(q.advance(Repeat::One, true));
        assert_eq!(q.index, Some(0));
        assert!(q.advance(Repeat::One, false));
        assert_eq!(q.index, Some(1));
        assert!(!q.advance(Repeat::Off, true));
        // Next on the last song wraps only with Repeat All, as on music.youtube.com.
        assert!(!q.advance(Repeat::One, false));
        assert_eq!(q.index, Some(1));
        assert!(q.advance(Repeat::All, false));
        assert_eq!(q.index, Some(0));
        q.select(1);
        assert!(q.advance(Repeat::All, true));
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn next_on_the_last_song_with_repeat_one_reaches_autoplay() {
        let mut queue = Queue::default();
        queue.replace(vec![track("a"), track("b")], 1);
        let mut recommendations = VecDeque::from([track("recommended")]);
        assert!(queue.advance_with_autoplay(
            Repeat::One,
            false,
            true,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(queue.current().unwrap().id, "recommended");

        // Repeat All wraps instead, leaving the recommendation for later.
        queue.replace(vec![track("a"), track("b")], 1);
        let mut recommendations = VecDeque::from([track("recommended")]);
        assert!(queue.advance_with_autoplay(
            Repeat::All,
            false,
            true,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(queue.current().unwrap().id, "a");
        assert_eq!(recommendations.len(), 1);
    }

    #[test]
    fn shuffle_preserves_current_and_all_songs() {
        let mut q = Queue::default();
        q.replace((0..20).map(|n| track(&n.to_string())), 3);
        let prefix: Vec<_> = q.tracks[..4].to_vec();
        q.shuffle_upcoming();
        assert_eq!(q.tracks[..4], prefix);
        let mut ids: Vec<_> = q
            .tracks
            .iter()
            .map(|t| t.id.parse::<usize>().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn undoing_a_shuffle_restores_what_is_still_coming_up() {
        let mut queue = Queue::default();
        let songs = ["a", "b", "c", "b", "d", "e", "f", "g"];
        queue.replace(songs.map(track), 1);
        let earlier = queue.tracks.clone();
        queue.shuffle_upcoming();
        assert!(queue.restore_order(&earlier));
        assert_eq!(ids(&queue), songs);

        queue.shuffle_upcoming();
        let row = |queue: &Queue, id| ids(queue).iter().position(|other| *other == id).unwrap();
        // The next song starts, another is removed and two are added before the undo.
        let from = row(&queue, "f");
        queue.move_track(from, 2);
        queue.index = Some(2);
        queue.remove(row(&queue, "d"));
        queue.add(QueuePlace::Next, [track("next")]);
        queue.add(QueuePlace::End, [track("last")]);
        assert!(queue.restore_order(&earlier));
        assert_eq!(
            ids(&queue),
            ["a", "b", "f", "next", "c", "b", "e", "g", "last"]
        );

        queue.replace([track("x"), track("y")], 0);
        assert!(!queue.restore_order(&earlier));
    }

    fn ids(queue: &Queue) -> Vec<&str> {
        queue.tracks.iter().map(|track| track.id.as_str()).collect()
    }

    fn shuffled_page_queue() -> Queue {
        let mut queue = Queue::default();
        queue.replace((0..10).map(|n| track(&format!("s{n}"))), 0);
        queue.incomplete = true;
        queue.shuffle_upcoming();
        queue
    }

    fn page() -> Vec<Track> {
        (0..80).map(|n| track(&format!("p{n}"))).collect()
    }

    #[test]
    fn a_mix_filter_keeps_both_copies_if_one_moved_above_the_current_song() {
        let mut queue = shuffled_page_queue();
        queue.additions = Some(Arc::default());
        let extra = Arc::new(track("extra"));
        queue.add(QueuePlace::End, [extra.clone(), extra]);
        assert!(queue.move_track(10, 0));
        queue.replace_upcoming(vec![track("fresh")]);
        assert_eq!(ids(&queue), ["extra", "s0", "fresh", "extra"]);
    }

    #[test]
    fn removing_a_moved_song_after_shuffle_cancels_just_its_addition() {
        let mut queue = shuffled_page_queue();
        queue.additions = Some(Arc::default());
        queue.add(QueuePlace::End, [track("a"), track("b"), track("c")]);
        queue.add(QueuePlace::Next, [track("next")]);
        queue.shuffle_upcoming();
        queue.append_source(page());

        let b = queue.iter().position(|song| song.id == "b").unwrap();
        let moved = if b == 1 { 2 } else { 1 };
        queue.move_track(b, moved);
        queue.remove(moved);
        let additions = queue.additions.take().unwrap();
        queue.replace([track("first"), track("second")], 0);
        additions.replay(&mut queue);
        assert_eq!(ids(&queue), ["first", "next", "second", "a", "c"]);
    }

    #[test]
    fn continuation_pages_keep_songs_the_user_placed_in_a_shuffled_queue() {
        for _ in 0..50 {
            let mut queue = shuffled_page_queue();
            queue.add(QueuePlace::Next, vec![track("next-a"), track("next-b")]);
            queue.append_source(page());
            assert_eq!(&ids(&queue)[1..3], ["next-a", "next-b"]);

            let mut queue = shuffled_page_queue();
            queue.move_track(8, 3);
            let placed = queue.tracks[..4].to_vec();
            queue.append_source(page());
            assert_eq!(queue.tracks[..4], placed);

            let mut queue = shuffled_page_queue();
            queue.add(QueuePlace::End, vec![track("queued")]);
            let loaded = queue.tracks.to_vec();
            queue.append_source(page());
            assert_eq!(queue.tracks[..loaded.len()], loaded);

            let saved = serde_json::to_string(&queue).unwrap();
            let mut restored: Queue = serde_json::from_str(&saved).unwrap();
            restored.append_source(vec![track("restored-page")]);
            assert_eq!(restored.tracks[..loaded.len()], loaded);
        }
    }

    #[test]
    fn continuation_pages_still_shuffle_into_songs_after_the_placed_ones() {
        let landed_early = (0..50).any(|_| {
            let mut queue = shuffled_page_queue();
            queue.add(QueuePlace::Next, vec![track("next")]);
            let before = queue.tracks.len();
            queue.append_source(page());
            assert_eq!(ids(&queue)[1], "next");
            assert_eq!(queue.tracks.len(), before + 80);
            ids(&queue)[2..before].iter().any(|id| id.starts_with('p'))
        });
        assert!(landed_early, "New songs never mixed into the loaded ones");
    }

    #[test]
    fn discord_sharing_requires_opt_in_and_persists_through_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        fs::write(&path, "{}").unwrap();
        let (store, mut library) = Store::open(path.clone()).unwrap();
        assert!(!library.discord_presence);
        assert_eq!(library.discord_application_id, None);
        library.discord_application_id = std::num::NonZeroU64::new(219);
        library.discord_presence = true;
        let (writer, _) = LibraryWriter::new(store);
        writer.save_preferences(&library);
        drop(writer);
        let (_, saved) = Store::open(path).unwrap();
        assert!(saved.discord_presence);
        assert_eq!(saved.discord_application_id, library.discord_application_id);
    }

    #[test]
    fn settings_default_off_and_persist_through_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        fs::write(&path, "{}").unwrap();
        let (store, mut library) = Store::open(path.clone()).unwrap();
        assert_eq!(library.content_settings(), ContentSettings::default());
        assert!(!library.pause_history);
        library.restricted_mode = true;
        library.pause_history = true;
        library.location = Location::from_code("JP");
        let (writer, _) = LibraryWriter::new(store);
        writer.save_preferences(&library);
        drop(writer);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains(r#""location":"JP""#)
        );
        let (_, saved) = Store::open(path.clone()).unwrap();
        assert!(saved.content_settings().restricted);
        assert!(saved.pause_history);
        assert_eq!(saved.location.map(|location| location.name), Some("Japan"));

        fs::write(&path, r#"{"location":"XX"}"#).unwrap();
        let (_, unknown) = Store::open(path).unwrap();
        assert_eq!(
            unknown.location, None,
            "A location YouTube dropped reads as Automatic"
        );
    }

    #[test]
    fn check_updates_defaults_on_and_persists_through_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        fs::write(&path, r#"{"volume":50}"#).unwrap();

        let (store, mut library) = Store::open(path.clone()).unwrap();
        assert!(library.check_updates);
        assert!(!library.auto_install_updates);

        library.check_updates = false;
        library.auto_install_updates = true;
        let installer_required = crate::updates::Version::parse_semver("0.2.54");
        library.installer_required_update = installer_required;
        let failed = crate::updates::Version::parse_semver("0.2.55");
        library.failed_update = failed;
        let (writer, _) = LibraryWriter::new(store);
        writer.save_preferences(&library);
        drop(writer);

        let (_, reloaded) = Store::open(path).unwrap();
        assert!(!reloaded.check_updates);
        assert!(reloaded.auto_install_updates);
        assert_eq!(reloaded.installer_required_update, installer_required);
        assert_eq!(reloaded.failed_update, failed);
    }

    #[test]
    fn saved_library_puts_content_settings_first_and_reads_in_one_pass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let mut store = Store::new(path.clone());
        let mut library = Library::new();
        library.restricted_mode = true;
        library.location = Location::from_code("JP");
        library.liked = LikedSongs::from(vec![track("a"), track("b")]);
        store.save(&library).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let restricted_pos = text.find(r#""restricted_mode":"#).unwrap();
        let location_pos = text.find(r#""location":"#).unwrap();
        let liked_pos = text.find(r#""liked":"#).unwrap();
        assert!(restricted_pos < liked_pos);
        assert!(location_pos < liked_pos);

        let mut seen = Vec::new();
        let (reopened_store, reopened) =
            Store::read_library(path.clone(), |settings| seen.push(settings)).unwrap();
        assert_eq!(
            seen,
            vec![ContentSettings {
                restricted: true,
                location: Location::from_code("JP"),
            }]
        );
        assert!(reopened.restricted_mode);
        assert_eq!(reopened.location, Location::from_code("JP"));
        assert!(matches!(
            reopened_store.checkpoint,
            Checkpoint::Ready { .. }
        ));

        // Omitted location fires ready before decoding songs too.
        library.location = None;
        store.save(&library).unwrap();
        let mut seen = Vec::new();
        let (_, reopened) =
            Store::read_library(path.clone(), |settings| seen.push(settings)).unwrap();
        assert_eq!(
            seen,
            vec![ContentSettings {
                restricted: true,
                location: None,
            }]
        );
        assert_eq!(reopened.location, None);

        // Legacy ordering with songs before settings and checkpoint_id at the end still works.
        fs::write(
            &path,
            r#"{"liked":[{"id":"a","title":"a","artist":""}],"restricted_mode":true,"location":"DE","checkpoint_id":77}"#,
        )
        .unwrap();
        let mut seen = Vec::new();
        let (legacy_store, legacy) =
            Store::read_library(path.clone(), |settings| seen.push(settings)).unwrap();
        assert_eq!(
            seen,
            vec![ContentSettings {
                restricted: true,
                location: Location::from_code("DE"),
            }]
        );
        assert!(legacy.restricted_mode);
        assert_eq!(legacy.location, Location::from_code("DE"));
        assert!(matches!(
            legacy_store.checkpoint,
            Checkpoint::Ready { id: 77, .. }
        ));

        // Damaged files still report readable content settings once, whether before or after the error.
        for damaged in [
            r#"{"restricted_mode":true,"location":"FR","liked":"bad"}"#,
            r#"{"liked":"bad","restricted_mode":true,"location":"FR"}"#,
        ] {
            fs::write(&path, damaged).unwrap();
            let mut seen = Vec::new();
            assert!(Store::read_library(path.clone(), |settings| seen.push(settings)).is_err());
            assert_eq!(
                seen,
                vec![ContentSettings {
                    restricted: true,
                    location: Location::from_code("FR"),
                }]
            );
        }

        // Invalid UTF-8 and trailing garbage still call ready once and fail.
        fs::write(&path, [0xff, 0xfe]).unwrap();
        let mut seen = Vec::new();
        assert!(Store::read_library(path.clone(), |settings| seen.push(settings)).is_err());
        assert_eq!(seen, vec![ContentSettings::default()]);

        fs::write(&path, r#"{"restricted_mode":true} trailing"#).unwrap();
        let mut seen = Vec::new();
        assert!(Store::read_library(path, |settings| seen.push(settings)).is_err());
        assert_eq!(
            seen,
            vec![ContentSettings {
                restricted: true,
                location: None,
            }]
        );
    }
}
