use crate::catalog::{Collection, ContentSettings, Location, Track};
use crate::player::{AudioDevice, AudioQuality, Equalizer, PlaybackSpeed, VideoQuality};
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::VecDeque,
    fs,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, PoisonError},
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub positions: crate::listening::ResumePositions,
    /// Where the current song stopped when listening last ended, for Play after a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_position: Option<LastPosition>,
    /// Shared with save snapshots, which the writer may keep after it writes, so a save
    /// does not copy unchanged likes and a like toggle copies the list at most once.
    pub liked: Arc<Vec<Track>>,
    pub recent: Vec<Track>,
    pub saved: Vec<Collection>,
    pub queue: Queue,
    pub repeat: Repeat,
    pub autoplay: bool,
    pub autoplay_notice_seen: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: PlaybackSpeed,
    pub equalizer: Equalizer,
    /// The sound output to play to while it is connected, instead of the system's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<AudioDevice>,
    pub quality: AudioQuality,
    pub video: bool,
    pub video_quality: VideoQuality,
    /// Whether captions show over videos that have them, as the web's CC button sets.
    pub captions: bool,
    pub discord_presence: bool,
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
}

impl Default for Library {
    fn default() -> Self {
        Self {
            positions: crate::listening::ResumePositions::default(),
            last_position: None,
            liked: Arc::default(),
            recent: Vec::new(),
            saved: Vec::new(),
            queue: Queue::default(),
            repeat: Repeat::default(),
            autoplay: true,
            autoplay_notice_seen: false,
            volume: 0.,
            muted: false,
            speed: PlaybackSpeed::default(),
            equalizer: Equalizer::default(),
            audio_device: None,
            quality: AudioQuality::default(),
            video: false,
            video_quality: VideoQuality::default(),
            captions: false,
            discord_presence: false,
            restricted_mode: false,
            location: None,
            pause_history: false,
            discord_application_id: None,
            check_updates: true,
            auto_install_updates: false,
            installer_required_update: None,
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
    pub fn music_autoplay(&self) -> bool {
        self.autoplay
            && !self.queue.incomplete
            && self
                .queue
                .current()
                .is_some_and(|track| track.details.episode.is_none())
    }
    pub fn toggle_like(&mut self, track: &Track) {
        let liked = Arc::make_mut(&mut self.liked);
        if let Some(i) = liked.iter().position(|t| t.id == track.id) {
            liked.remove(i);
        } else {
            // Liked songs hold one copy per song, not the playlist occurrence it was liked from.
            let mut track = track.clone();
            track.details.set_video_id = None;
            liked.insert(0, track);
        }
    }
    pub fn record_play(&mut self, track: &Track) {
        self.recent.retain(|t| t.id != track.id);
        self.recent.insert(0, track.clone());
        self.recent.truncate(100);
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

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub tracks: Arc<Vec<Track>>,
    pub index: Option<usize>,
    /// More explicit tracks exist. Restored partial queues must not enter autoplay.
    pub incomplete: bool,
    /// The album, playlist or mix this queue came from, shown as "Playing from".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing_from: Option<String>,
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
    /// Changes when rows already in the queue move, leave or are replaced, not
    /// when their details change or songs join the end.
    #[serde(skip)]
    pub(crate) arrangement: u64,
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
        self.tracks.get(self.index?)
    }
    pub fn replace(&mut self, tracks: Vec<Track>, selected: usize) {
        self.index = (selected < tracks.len()).then_some(selected);
        self.tracks = Arc::new(tracks);
        self.arrangement += 1;
        self.incomplete = false;
        self.playing_from = None;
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
        self.placed = self.placed.min(kept);
        self.arrangement += 1;
        let tracks = self.tracks_mut();
        tracks.truncate(kept);
        let mut seen: std::collections::HashSet<_> =
            tracks.iter().map(|track| track.id.clone()).collect();
        tracks.extend(
            upcoming
                .into_iter()
                .filter(|track| seen.insert(track.id.clone())),
        );
        if self.shuffled {
            self.shuffle_remaining();
        }
    }
    /// Editing detaches from any immutable library snapshot held by the writer.
    pub(crate) fn tracks_mut(&mut self) -> &mut Vec<Track> {
        Arc::make_mut(&mut self.tracks)
    }
    /// Keep saved snapshots shared until a track actually needs editing.
    pub(crate) fn update_tracks(
        &mut self,
        needs_update: impl Fn(&Track) -> bool,
        mut update: impl FnMut(&mut Track),
    ) {
        let Some(first) = self.tracks.iter().position(&needs_update) else {
            return;
        };
        for track in self.tracks_mut().iter_mut().skip(first) {
            if needs_update(track) {
                update(track);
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
        self.tracks_mut().push(track);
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
        self.index = self.index.map(|current| match current {
            i if i == from => to,
            i if from < i && i <= to => i - 1,
            i if to <= i && i < from => i + 1,
            i => i,
        });
        self.placed = (self.placed - usize::from(from < self.placed)).max(to) + 1;
        true
    }
    /// Insert songs after the current one, as Play next does.
    pub fn play_next(&mut self, tracks: Vec<Track>) {
        let at = self.index.map_or(0, |i| i + 1);
        let count = tracks.len();
        self.tracks_mut().splice(at..at, tracks);
        self.arrangement += 1;
        self.placed = self.placed.max(at) + count;
    }
    pub fn enqueue(&mut self, tracks: impl IntoIterator<Item = Track>) {
        self.tracks_mut().extend(tracks);
        self.placed = self.tracks.len();
    }
    /// Reshuffles every upcoming song, including the ones the user placed.
    pub fn shuffle_upcoming(&mut self) {
        self.shuffled = true;
        self.placed = 0;
        self.shuffle_remaining();
    }

    pub(crate) fn append_source(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let first_new = self.tracks.len();
        self.tracks_mut().extend(tracks);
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
        let tracks = self.tracks_mut();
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
        }
    }
}

pub struct Store {
    path: PathBuf,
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

impl Store {
    pub fn load() -> Result<(Self, Library)> {
        let directory = crate::dirs::data().context("Could not find your user data directory")?;
        Self::open(directory.join("library.json"))
    }

    pub(crate) fn open(path: PathBuf) -> Result<(Self, Library)> {
        let store = Self { path };
        let mut library = store.read()?;
        if !library.volume.is_finite() {
            library.volume = 60.;
        }
        library.volume = library.volume.clamp(0., 100.);
        if library.queue.current().is_none() {
            library.queue.index = (!library.queue.tracks.is_empty()).then_some(0);
        }
        library.recent.truncate(100);
        Ok((store, library))
    }

    fn read(&self) -> Result<Library> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| {
                format!(
                    "Could not read {}. The original file has been preserved.",
                    self.path.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Library::new()),
            Err(e) => Err(e).context("Could not read your saved music"),
        }
    }

    #[cfg(test)]
    pub fn save(&self, library: &Library) -> Result<()> {
        self.save_with_durability(library, true)
    }

    pub fn save_with_durability(&self, library: &Library, durable: bool) -> Result<()> {
        let directory = self.path.parent().context("Missing data directory")?;
        fs::create_dir_all(directory).context("Could not create the music data directory")?;
        // tempfile passes both paths directly to Win32 when it replaces the file.
        // Canonicalizing the directory gives both paths the extended-length prefix.
        #[cfg(windows)]
        let directory = directory
            .canonicalize()
            .context("Could not resolve the music data directory")?;
        #[cfg(windows)]
        let path = directory.join(self.path.file_name().context("Missing library file name")?);
        #[cfg(unix)]
        let path = &self.path;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        {
            let mut writer = BufWriter::new(&mut file);
            serde_json::to_writer(&mut writer, library)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
        if durable {
            file.as_file().sync_all()?;
        }
        file.persist(path)
            .context("Could not save your music library")?;
        Ok(())
    }

    fn sync(&self) -> Result<()> {
        #[cfg(unix)]
        let file = fs::File::open(&self.path)?;
        #[cfg(windows)]
        let file = fs::OpenOptions::new().write(true).open(&self.path)?;
        file.sync_all()?;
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

/// Short window to coalesce back-to-back position saves with an immediate full save
/// (such as `finish_listening` followed by `play_current_at` on track switches).
const POSITION_COALESCE_WINDOW: Duration = Duration::from_millis(15);

/// A full save replaces everything queued before it. Later partial saves replace
/// just their fields, whether the base is this snapshot, worker memory, or disk.
#[derive(Default)]
struct SaveRequest {
    snapshot: Option<Box<Library>>,
    preferences: Option<Preferences>,
    positions: Option<(crate::listening::ResumePositions, Option<LastPosition>)>,
    durable: bool,
    not_before: Option<Instant>,
}

#[derive(Clone)]
struct Preferences {
    repeat: Repeat,
    autoplay: bool,
    autoplay_notice_seen: bool,
    volume: f64,
    muted: bool,
    speed: PlaybackSpeed,
    equalizer: Equalizer,
    audio_device: Option<AudioDevice>,
    quality: AudioQuality,
    video: bool,
    video_quality: VideoQuality,
    captions: bool,
    discord_presence: bool,
    restricted_mode: bool,
    location: Option<Location>,
    pause_history: bool,
    discord_application_id: Option<std::num::NonZeroU64>,
    check_updates: bool,
    auto_install_updates: bool,
    installer_required_update: Option<crate::updates::Version>,
}

impl From<&Library> for Preferences {
    fn from(library: &Library) -> Self {
        Self {
            repeat: library.repeat,
            autoplay: library.autoplay,
            autoplay_notice_seen: library.autoplay_notice_seen,
            volume: library.volume,
            muted: library.muted,
            speed: library.speed,
            equalizer: library.equalizer,
            audio_device: library.audio_device.clone(),
            quality: library.quality,
            video: library.video,
            video_quality: library.video_quality,
            captions: library.captions,
            discord_presence: library.discord_presence,
            restricted_mode: library.restricted_mode,
            location: library.location,
            pause_history: library.pause_history,
            discord_application_id: library.discord_application_id,
            check_updates: library.check_updates,
            auto_install_updates: library.auto_install_updates,
            installer_required_update: library.installer_required_update,
        }
    }
}

impl Preferences {
    fn apply(self, library: &mut Library) {
        library.repeat = self.repeat;
        library.autoplay = self.autoplay;
        library.autoplay_notice_seen = self.autoplay_notice_seen;
        library.volume = self.volume;
        library.muted = self.muted;
        library.speed = self.speed;
        library.equalizer = self.equalizer;
        library.audio_device = self.audio_device;
        library.quality = self.quality;
        library.video = self.video;
        library.video_quality = self.video_quality;
        library.captions = self.captions;
        library.discord_presence = self.discord_presence;
        library.restricted_mode = self.restricted_mode;
        library.location = self.location;
        library.pause_history = self.pause_history;
        library.discord_application_id = self.discord_application_id;
        library.check_updates = self.check_updates;
        library.auto_install_updates = self.auto_install_updates;
        library.installer_required_update = self.installer_required_update;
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

impl LibraryWriter {
    #[cfg(test)]
    pub fn new(store: Store) -> (Self, async_channel::Receiver<String>) {
        Self::with_save_and_initial(store, None, Store::save_with_durability)
    }

    pub fn with_initial(store: Store, initial: Library) -> (Self, async_channel::Receiver<String>) {
        Self::with_save_and_initial(store, Some(initial), Store::save_with_durability)
    }

    #[cfg(test)]
    fn with_save(
        store: Store,
        save: impl FnMut(&Store, &Library, bool) -> Result<()> + Send + 'static,
    ) -> (Self, async_channel::Receiver<String>) {
        Self::with_save_and_initial(store, None, save)
    }

    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
    fn with_save_and_initial(
        store: Store,
        initial: Option<Library>,
        mut save: impl FnMut(&Store, &Library, bool) -> Result<()> + Send + 'static,
    ) -> (Self, async_channel::Receiver<String>) {
        let queue = Arc::new(SaveQueue::default());
        let worker_queue = queue.clone();
        let (errors, failed) = async_channel::unbounded();
        let worker = std::thread::Builder::new()
            .name("library-writer".into())
            .spawn(move || {
                let mut current = initial;
                let mut needs_sync = false;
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
                            if let Some(deadline) = request.not_before {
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
                        let Some(request) = pending.request.take() else {
                            break;
                        };
                        (request, pending.closed)
                    };
                    if let Some(snapshot) = request.snapshot {
                        current = Some(*snapshot);
                    }
                    let library = match &mut current {
                        Some(library) => library,
                        None => match store.read() {
                            Ok(library) => current.insert(library),
                            Err(error) => {
                                let _ = errors.send_blocking(format!("{error:#}"));
                                continue;
                            }
                        },
                    };
                    if let Some(preferences) = request.preferences {
                        preferences.apply(library);
                    }
                    if let Some((positions, last_position)) = request.positions {
                        library.positions = positions;
                        library.last_position = last_position;
                    }
                    let durable = request.durable || closing;
                    match save(&store, library, durable) {
                        Ok(()) => {
                            needs_sync = !durable;
                        }
                        Err(error) => {
                            let _ = errors.send_blocking(format!("{error:#}"));
                        }
                    }
                }
                if needs_sync {
                    let _ = store.sync();
                }
            })
            .expect("start library writer");
        (
            Self {
                queue,
                worker: Some(worker),
            },
            failed,
        )
    }

    pub fn save(&self, library: &Library) {
        let snapshot = Box::new(library.clone());
        self.enqueue(|request| {
            *request = SaveRequest {
                snapshot: Some(snapshot),
                durable: true,
                ..Default::default()
            };
        });
    }

    /// Save settings without cloning queue or library collections on the UI thread.
    pub fn save_preferences(&self, library: &Library) {
        let preferences = Preferences::from(library);
        self.enqueue(|request| {
            request.preferences = Some(preferences);
            request.durable = true;
            request.not_before = None;
        });
    }

    pub fn save_positions(&self, library: &Library) {
        self.save_positions_with_durability(library, true);
    }

    /// Save periodic resume checkpoints without forcing an fsync on every tick.
    /// Shutdown still syncs the file if no later durable write occurred.
    pub fn save_checkpoint(&self, library: &Library) {
        self.save_positions_with_durability(library, false);
    }

    fn save_positions_with_durability(&self, library: &Library, durable: bool) {
        let positions = (library.positions.clone(), library.last_position.clone());
        self.enqueue(|request| {
            request.positions = Some(positions);
            request.durable |= durable;
            if request.snapshot.is_none() && request.preferences.is_none() {
                request.not_before = Some(Instant::now() + POSITION_COALESCE_WINDOW);
            }
        });
    }

    fn enqueue(&self, update: impl FnOnce(&mut SaveRequest)) {
        let mut pending = self
            .queue
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        update(pending.request.get_or_insert_with(SaveRequest::default));
        self.queue.ready.notify_one();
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
        let (store, library) = Store::open(path).unwrap();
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
    fn saves_and_reopens_a_library_with_a_long_windows_path() {
        let profile = tempfile::tempdir().unwrap();
        let directory = profile
            .path()
            .join("Répertoire de musique ".repeat(7) + "data")
            .join("local application data ".repeat(7) + "library");
        let path = directory.join("library.json");
        let (store, mut library) = Store::open(path.clone()).unwrap();
        store.save(&library).unwrap();
        library.volume = 15.;
        store.save(&library).unwrap();
        let (_, restored) = Store::open(path).unwrap();
        assert_eq!(restored.volume, 15.);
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
        let store = Store { path: path.clone() };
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
        let (writer, errors) = LibraryWriter::new(Store { path: path.clone() });
        library.queue.tracks_mut().push(track("new-tail"));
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
        Store { path: path.clone() }.save(&library).unwrap();

        for snapshot in [false, true] {
            let (writer, errors) = LibraryWriter::new(Store { path: path.clone() });
            if snapshot {
                library.queue.tracks_mut().push(track("queued"));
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
    fn queue_edits_after_a_write_reuse_the_queue_and_later_updates_keep_the_written_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (written, saved_rx) = std::sync::mpsc::channel();
        let (writer, errors) = LibraryWriter::with_save(
            Store { path: path.clone() },
            move |store, library, durable| {
                let ptr = Arc::as_ptr(&library.queue.tracks) as usize;
                store.save_with_durability(library, durable)?;
                let _ = written.send(ptr);
                Ok(())
            },
        );
        let mut library = Library::new();
        library
            .queue
            .replace((0..500).map(|i| track(&format!("song-{i}"))).collect(), 0);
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
    fn checkpoint_saves_skip_fsync_and_coalesce_with_immediate_full_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        let mut episode = track("episode");
        episode.details.episode = Some(Box::default());
        episode.duration = Some(3600);
        library
            .queue
            .replace(vec![episode.clone(), track("next")], 0);
        Store { path: path.clone() }.save(&library).unwrap();

        let (written, saved_rx) = std::sync::mpsc::channel();
        let (writer, errors) = LibraryWriter::with_save(
            Store { path: path.clone() },
            move |store, library, durable| {
                store.save_with_durability(library, durable)?;
                let _ = written.send((durable, library.queue.index, library.last_position.clone()));
                Ok(())
            },
        );

        // Periodic checkpoint writes without blocking on fsync.
        library.positions.set("guest", &episode, 120., 3600., false);
        writer.save_checkpoint(&library);
        let (durable, index, _) = saved_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(!durable, "periodic checkpoints must skip fsync");
        assert_eq!(index, Some(0));

        // Back-to-back track switch: finish_listening (save_positions) immediately followed
        // by play_current_at (save) must coalesce into a single durable write.
        library.last_position = Some(LastPosition {
            track_id: "episode".into(),
            seconds: 125.,
            duration: Some(3600.),
        });
        writer.save_positions(&library);
        library.queue.select(1);
        writer.save(&library);
        let (durable, index, last_position) = saved_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(durable, "full track-switch save must be durable");
        assert_eq!(index, Some(1));
        assert_eq!(last_position.as_ref().map(|p| p.seconds), Some(125.));
        assert!(
            saved_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "track switch must write library.json once instead of twice"
        );

        // A pending non-durable checkpoint flushed by shutdown upgrades to durable.
        library.positions.set("guest", &episode, 130., 3600., false);
        writer.save_checkpoint(&library);
        drop(writer);
        let (durable, _, _) = saved_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(durable, "shutdown must flush pending checkpoints durably");
        assert!(errors.is_empty());
    }

    #[test]
    fn partial_saves_read_the_library_file_at_most_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let mut library = Library::new();
        library
            .queue
            .replace(vec![track("first"), track("second")], 0);
        Store { path: path.clone() }.save(&library).unwrap();
        let (written, saved) = std::sync::mpsc::channel();
        let unreadable = path.clone();
        let (writer, errors) = LibraryWriter::with_save(
            Store { path: path.clone() },
            move |store, library, durable| {
                store.save_with_durability(library, durable)?;
                // Any later read of the file fails, so a save that reads it never arrives.
                fs::write(&unreadable, b"unreadable")?;
                let ids = library.queue.tracks.iter().map(|t| t.id.clone());
                written.send((library.volume, ids.collect::<Vec<_>>()))?;
                Ok(())
            },
        );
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
        library.queue.tracks_mut().push(track("third"));
        writer.save(&library);
        assert_eq!(next_save().1, ["first", "second", "third"]);
        library.queue.tracks_mut()[0].title = "Edited without a save".into();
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
            let (writer, errors) = LibraryWriter::with_save(
                Store { path: path.clone() },
                |store, library, durable| {
                    std::thread::yield_now();
                    store.save_with_durability(library, durable)
                },
            );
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
        let (writer, errors) = LibraryWriter::new(Store {
            path: directory.path().join("library.json"),
        });
        let mut library = Library::new();
        library.queue.replace(
            (0..10_000).map(|i| track(&format!("song-{i}"))).collect(),
            0,
        );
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
    fn writer_flushes_the_latest_large_snapshot_before_exit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (writer, errors) = LibraryWriter::new(Store { path: path.clone() });
        let mut library = Library::new();
        let mut song = track("saved");
        song.title = "Café \"live\"\n".repeat(1024);
        library.queue.replace(vec![song.clone(), song], 1);
        for n in 0..40 {
            library.volume = n as f64;
            writer.save(&library);
        }
        drop(writer);
        assert!(errors.try_recv().is_err());
        let saved: Library = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.volume, 39.);
        assert_eq!(saved.queue.index, Some(1));
        assert_eq!(saved.queue.tracks, library.queue.tracks);
    }

    #[test]
    fn saves_share_unchanged_likes_and_keep_the_likes_they_were_given() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (started, writing) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (writer, errors) = LibraryWriter::with_save(
            Store { path: path.clone() },
            move |store, library, durable| {
                started.send(())?;
                wait.recv_timeout(std::time::Duration::from_secs(10))?;
                store.save_with_durability(library, durable)
            },
        );
        let mut library = Library::new();
        library.toggle_like(&track("first"));
        writer.save(&library);
        writing
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            Arc::strong_count(&library.liked),
            2,
            "a save copied the likes"
        );
        library.toggle_like(&track("second"));
        release.send(()).unwrap();
        let liked = |path: &std::path::Path| -> Vec<String> {
            let saved: Library = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            saved.liked.iter().map(|t| t.id.clone()).collect()
        };
        writer.save(&library);
        writing
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(liked(&path), ["first"]);
        release.send(()).unwrap();
        drop(writer);
        assert!(errors.is_empty());
        assert_eq!(liked(&path), ["second", "first"]);
    }

    #[test]
    fn a_snapshot_supersedes_pending_updates_and_preserves_its_submitted_queue() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.json");
        let (started, writing) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (writer, errors) = LibraryWriter::with_save(
            Store { path: path.clone() },
            move |store, library, durable| {
                if library.queue.tracks.is_empty() {
                    started.send(())?;
                    wait.recv_timeout(std::time::Duration::from_secs(10))?;
                }
                store.save_with_durability(library, durable)
            },
        );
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
        library.queue.tracks_mut()[1].title = "Edited in the app".into();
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
    fn saved_queues_keep_videos_out_of_song_credits() {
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
        assert_eq!(song.credits_id().as_deref(), Some("MPTCabcdefghijk"));

        let mut library = Library::default();
        let mut video = track("lmnopqrstuv");
        video.details.video = true;
        assert_eq!(video.credits_id(), None);
        library.queue.replace(vec![video, track("abcdefghijk")], 0);
        // A restored queue is saved again on the next change, then restored on the next launch.
        let restore = |library: &Library| -> Library {
            serde_json::from_slice(&serde_json::to_vec(library).unwrap()).unwrap()
        };
        let restored = restore(&restore(&library));
        assert_eq!(restored.queue.tracks[0].credits_id(), None);
        assert_eq!(
            restored.queue.tracks[1].credits_id().as_deref(),
            Some("MPTCabcdefghijk")
        );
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
        assert_eq!(migrated.liked[0].id, "saved");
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
    fn autoplay_off_leaves_prefilled_recommendations_pending_at_queue_end() {
        let mut queue = Queue::default();
        queue.replace(vec![track("explicit")], 0);
        let mut recommendations = VecDeque::from([track("next"), track("later")]);
        let before = queue.clone();
        let pending = recommendations.clone();
        for natural_end in [false, true] {
            assert!(!queue.advance_with_autoplay(
                Repeat::Off,
                natural_end,
                false,
                &mut recommendations,
                |_| false
            ));
            assert_eq!(queue.tracks, before.tracks);
            assert_eq!(queue.index, before.index);
            assert_eq!(recommendations, pending);
        }
    }

    #[test]
    fn explicit_enqueues_advance_before_pending_recommendations() {
        let mut queue = Queue::default();
        queue.replace(vec![track("playing")], 0);
        let mut recommendations = VecDeque::from([track("recommended")]);
        queue.tracks_mut().push(track("enqueued"));
        assert!(
            queue.advance_with_autoplay(Repeat::Off, true, true, &mut recommendations, |_| false)
        );
        assert_eq!(queue.current().unwrap().id, "enqueued");
        assert_eq!(queue.tracks.len(), 2);
        assert_eq!(recommendations.len(), 1);
        assert!(
            queue.advance_with_autoplay(Repeat::Off, true, true, &mut recommendations, |_| false)
        );
        assert_eq!(queue.current().unwrap().id, "recommended");
        assert!(recommendations.is_empty());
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
                song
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
        q.replace((0..20).map(|n| track(&n.to_string())).collect(), 3);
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

    fn ids(queue: &Queue) -> Vec<&str> {
        queue.tracks.iter().map(|track| track.id.as_str()).collect()
    }

    fn shuffled_page_queue() -> Queue {
        let mut queue = Queue::default();
        queue.replace((0..10).map(|n| track(&format!("s{n}"))).collect(), 0);
        queue.incomplete = true;
        queue.shuffle_upcoming();
        queue
    }

    fn page() -> Vec<Track> {
        (0..80).map(|n| track(&format!("p{n}"))).collect()
    }

    #[test]
    fn continuation_pages_keep_songs_the_user_placed_in_a_shuffled_queue() {
        for _ in 0..50 {
            let mut queue = shuffled_page_queue();
            queue.play_next(vec![track("next-a"), track("next-b")]);
            queue.append_source(page());
            assert_eq!(&ids(&queue)[1..3], ["next-a", "next-b"]);

            let mut queue = shuffled_page_queue();
            queue.move_track(8, 3);
            let placed = queue.tracks[..4].to_vec();
            queue.append_source(page());
            assert_eq!(queue.tracks[..4], placed);

            let mut queue = shuffled_page_queue();
            queue.enqueue(vec![track("queued")]);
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
            queue.play_next(vec![track("next")]);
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
        let (writer, _) = LibraryWriter::new(store);
        writer.save_preferences(&library);
        drop(writer);

        let (_, reloaded) = Store::open(path).unwrap();
        assert!(!reloaded.check_updates);
        assert!(reloaded.auto_install_updates);
        assert_eq!(reloaded.installer_required_update, installer_required);
    }
}
