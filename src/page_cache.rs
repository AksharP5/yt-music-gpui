//! Stale-while-revalidate disk cache for Home, sidebar playlists, Library, and Liked Music.
//!
//! Only public display fields are persisted. Session cookies, credentials, visitor IDs,
//! continuations, and server mutation tokens are never written to disk.

use crate::{
    account::Section,
    auth::Session,
    catalog::{
        BrowseChoice, BrowseLink, CardControls, ChartRank, Collection, CollectionDetails,
        CreditRun, DescriptionSection, HeaderArtist, Item, LibraryFilters, Page, PageHeader,
        Rating, Shelf, ShelfLayout, ShelfMore, ShelfThumbnail, Track, WatchTarget,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use sha1::{Digest, Sha1};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use sha2::{Digest, Sha256};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

const SCHEMA_VERSION: u32 = 1;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_FUTURE_SKEW_SECS: u64 = 5 * 60;
const SCOPE_MARKER: &str = "scope";

static WIPE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Account scope for disk cache isolation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CacheScope(String);

impl CacheScope {
    pub(crate) fn guest() -> Self {
        Self("guest".into())
    }

    pub(crate) fn for_session(session: &Session) -> Self {
        Self::for_identity(&session.resume_scope())
    }

    /// Derive a non-reversible, domain-separated scope key from a stable account identifier.
    pub(crate) fn for_identity(identity: &str) -> Self {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let digest = {
            let mut hasher = Sha256::new();
            hasher.update(b"yt-music-gpui-page-cache-v1:");
            hasher.update(identity.as_bytes());
            format!("acct-{:x}", hasher.finalize())
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let digest = {
            let mut hasher = Sha1::new();
            hasher.update(b"yt-music-gpui-page-cache-v1:");
            hasher.update(identity.as_bytes());
            format!("acct-{:x}", hasher.finalize())
        };
        Self(digest)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheKey {
    Home,
    Sidebar,
    Library(Section),
}

impl std::hash::Hash for CacheKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.filename().hash(state);
    }
}

impl CacheKey {
    pub(crate) fn filename(self) -> &'static str {
        match self {
            Self::Home => "home.json",
            Self::Sidebar => "sidebar.json",
            Self::Library(section) => match section {
                Section::Landing => "library-landing.json",
                Section::Songs => "library-songs.json",
                Section::Albums => "library-albums.json",
                Section::Artists => "library-artists.json",
                Section::Subscriptions => "library-subscriptions.json",
                Section::Profiles => "library-profiles.json",
                Section::Playlists => "library-playlists.json",
                Section::Liked => "library-liked.json",
                Section::History => "library-history.json",
                Section::Podcasts => "library-podcasts.json",
                Section::Channels => "library-channels.json",
                Section::Episodes => "library-episodes.json",
                Section::Uploads => "library-uploads.json",
                Section::UploadAlbums => "library-upload-albums.json",
                Section::UploadArtists => "library-upload-artists.json",
            },
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CachedSidebar {
    pub(crate) playlists: Vec<Collection>,
    pub(crate) has_saved_episodes: bool,
}

#[derive(Serialize, Deserialize)]
struct CacheEnvelope<T> {
    schema_version: u32,
    scope: String,
    saved_at_secs: u64,
    payload: T,
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedSidebarData(Vec<CachedCollection>, bool);

impl CachedSidebarData {
    fn from_sidebar(playlists: &[Collection], has_saved_episodes: bool) -> Self {
        Self(
            playlists
                .iter()
                .map(CachedCollection::from_collection)
                .collect(),
            has_saved_episodes,
        )
    }

    fn into_sidebar(self) -> CachedSidebar {
        CachedSidebar {
            playlists: self
                .0
                .into_iter()
                .map(CachedCollection::into_collection)
                .collect(),
            has_saved_episodes: self.1,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedPageData(
    String,
    Option<CachedPageHeader>,
    Option<String>,
    Vec<CachedShelf>,
    Option<DescriptionSection>,
    bool,
    String,
    Option<String>,
    Vec<BrowseChoice>,
    Vec<BrowseChoice>,
    Option<usize>,
    Option<CachedLibraryFilters>,
);

impl CachedPageData {
    fn from_page(page: &Page, first_page_shelves: Option<usize>) -> Self {
        let shelves = match first_page_shelves {
            Some(limit) => &page.shelves[..limit.min(page.shelves.len())],
            None => &page.shelves,
        };
        Self(
            page.title.clone(),
            page.header.as_ref().map(CachedPageHeader::from_header),
            page.background.clone(),
            shelves.iter().map(CachedShelf::from_shelf).collect(),
            page.about.clone(),
            page.editable,
            page.description.clone(),
            page.privacy.clone(),
            page.chips.clone(),
            page.countries.clone(),
            page.country_divider,
            page.library
                .as_ref()
                .map(CachedLibraryFilters::from_filters),
        )
    }

    fn into_page(self) -> Page {
        Page {
            title: self.0,
            header: self.1.map(CachedPageHeader::into_header),
            background: self.2,
            shelves: self.3.into_iter().map(CachedShelf::into_shelf).collect(),
            about: self.4,
            continuation: None,
            retained_previous_tail: false,
            playlist_edits: Default::default(),
            editable: self.5,
            description: self.6,
            privacy: self.7,
            chips: self.8,
            countries: self.9,
            country_divider: self.10,
            search_filters: Vec::new(),
            correction: None,
            search_empty: None,
            library: self.11.map(CachedLibraryFilters::into_filters),
            playlist_sort: Vec::new(),
            podcast: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedPageHeader(
    CachedCollectionDetails,
    Option<String>,
    u8,
    Option<HeaderArtist>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    Option<bool>,
    String,
    String,
    String,
);

impl CachedPageHeader {
    fn from_header(header: &PageHeader) -> Self {
        let flags = u8::from(header.wide_thumbnail) | (u8::from(header.profile) << 1);
        Self(
            CachedCollectionDetails::from_details(&header.collection),
            header.thumbnail.clone(),
            flags,
            header.artist.clone(),
            header.artist_thumbnail.clone(),
            header.owner.clone(),
            header.owner_thumbnail.clone(),
            header.subtitle.clone(),
            header.stats.clone(),
            header.subscribed,
            header.subscription_label.clone(),
            header.subscriber_count.clone(),
            header.about_views.clone(),
        )
    }

    fn into_header(self) -> PageHeader {
        PageHeader {
            collection: self.0.into_details(),
            thumbnail: self.1,
            wide_thumbnail: (self.2 & 1) != 0,
            profile: (self.2 & 2) != 0,
            artist: self.3,
            artist_thumbnail: self.4,
            owner: self.5,
            owner_thumbnail: self.6,
            subtitle: self.7,
            stats: self.8,
            shuffle: None,
            mix: None,
            suggestions: None,
            related_playlists: None,
            subscribed: self.9,
            subscription_label: self.10,
            subscriber_count: self.11,
            about_views: self.12,
            description_links: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedLibraryFilters(
    Option<BrowseLink>,
    Vec<BrowseChoice>,
    Option<(String, String)>,
);

impl CachedLibraryFilters {
    fn from_filters(filters: &LibraryFilters) -> Self {
        Self(
            filters.clear.clone(),
            filters.chips.clone(),
            filters.empty.clone(),
        )
    }

    fn into_filters(self) -> LibraryFilters {
        LibraryFilters {
            clear: self.0,
            chips: self.1,
            reload_chips: Vec::new(),
            sort: Vec::new(),
            empty: self.2,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedShelf(
    String,
    String,
    Option<ShelfThumbnail>,
    Vec<CachedItem>,
    ShelfLayout,
    Option<usize>,
    Option<CachedShelfMore>,
);

impl CachedShelf {
    fn from_shelf(shelf: &Shelf) -> Self {
        Self(
            shelf.strapline.clone(),
            shelf.title.clone(),
            shelf.thumbnail.clone(),
            shelf.items.iter().map(CachedItem::from_item).collect(),
            shelf.layout,
            shelf.rows_per_column.map(NonZeroUsize::get),
            shelf.more.as_ref().map(CachedShelfMore::from_more),
        )
    }

    fn into_shelf(self) -> Shelf {
        Shelf {
            strapline: self.0,
            title: self.1,
            thumbnail: self.2,
            items: self.3.into_iter().map(CachedItem::into_item).collect(),
            layout: self.4,
            rows_per_column: self.5.and_then(NonZeroUsize::new),
            more: self.6.map(CachedShelfMore::into_more),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedShelfMore {
    Browse(BrowseLink),
    Play(String, WatchTarget),
}

impl CachedShelfMore {
    fn from_more(more: &ShelfMore) -> Self {
        match more {
            ShelfMore::Browse(link) => Self::Browse(link.clone()),
            ShelfMore::Play { title, watch } => Self::Play(title.clone(), (**watch).clone()),
        }
    }

    fn into_more(self) -> ShelfMore {
        match self {
            Self::Browse(link) => ShelfMore::Browse(link),
            Self::Play(title, watch) => ShelfMore::Play {
                title,
                watch: Arc::new(watch),
            },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedItem {
    Track(Box<CachedTrack>),
    Collection(Box<CachedCollection>),
    Navigation(BrowseLink),
}

impl CachedItem {
    fn from_item(item: &Item) -> Self {
        match item {
            Item::Track(track) => Self::Track(Box::new(CachedTrack::from_track(track))),
            Item::Collection(collection) => {
                Self::Collection(Box::new(CachedCollection::from_collection(collection)))
            }
            Item::Navigation(link) => Self::Navigation(link.clone()),
        }
    }

    fn into_item(self) -> Item {
        match self {
            Self::Track(track) => Item::Track(track.into_track()),
            Self::Collection(collection) => Item::Collection(collection.into_collection()),
            Self::Navigation(link) => Item::Navigation(link),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum CachedCreditRun {
    Plain(String),
    Link(BrowseLink),
}

impl CachedCreditRun {
    fn from_run(run: &CreditRun) -> Self {
        match run {
            CreditRun::Plain(text) => Self::Plain(text.clone()),
            CreditRun::Link(link) => Self::Link(link.clone()),
        }
    }

    fn into_run(self) -> CreditRun {
        match self {
            Self::Plain(text) => CreditRun::Plain(text),
            Self::Link(link) => CreditRun::Link(link),
        }
    }
}

/// Reuses `Track`'s existing serde impl (which already skips all mutation tokens,
/// watch targets, and session fields) and stores only the extra public display fields.
#[derive(Clone, Serialize, Deserialize)]
struct CachedTrack(
    Track,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<Vec<CachedCreditRun>>>,
    Option<ChartRank>,
    Option<Rating>,
    Option<bool>,
    u8,
    Option<BrowseLink>,
    Option<BrowseLink>,
);

impl CachedTrack {
    fn from_track(track: &Track) -> Self {
        let mut clean = track.clone();
        clean.details.clear_account_state();
        let d = &track.details;
        let flags = u8::from(d.wide_thumbnail) | (u8::from(d.unavailable) << 1);
        let (page_link, show_link) = d.episode.as_ref().map_or((None, None), |ep| {
            (ep.page_link.clone(), ep.show_link.clone())
        });
        Self(
            clean,
            d.plays.clone(),
            d.year.clone(),
            d.byline.clone(),
            d.byline_columns.as_ref().map(|cols| {
                cols.iter()
                    .map(|col| col.iter().map(CachedCreditRun::from_run).collect())
                    .collect()
            }),
            d.rank.clone(),
            d.rating,
            d.in_library,
            flags,
            page_link,
            show_link,
        )
    }

    fn into_track(self) -> Track {
        let mut track = self.0;
        track.details.plays = self.1;
        track.details.year = self.2;
        track.details.byline = self.3;
        track.details.byline_columns = self.4.map(|cols| {
            cols.into_iter()
                .map(|col| col.into_iter().map(CachedCreditRun::into_run).collect())
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        track.details.rank = self.5;
        track.details.rating = self.6;
        track.details.in_library = self.7;
        track.details.wide_thumbnail = (self.8 & 1) != 0;
        track.details.unavailable = (self.8 & 2) != 0;
        if let Some(ep) = &mut track.details.episode {
            ep.page_link = self.9;
            ep.show_link = self.10;
        }
        track
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedCollectionDetails(
    CollectionDetails,
    u8,
    Option<(String, BrowseLink)>,
    CardControls,
    Option<ChartRank>,
    Vec<CachedCreditRun>,
);

impl CachedCollectionDetails {
    fn from_details(d: &CollectionDetails) -> Self {
        let flags = u8::from(d.editable)
            | (u8::from(d.explicit) << 1)
            | (u8::from(d.pinned) << 2)
            | (u8::from(d.new_release) << 3);
        Self(
            CollectionDetails {
                playlist_id: d.playlist_id.clone(),
                saved: d.saved,
                ..Default::default()
            },
            flags,
            d.thumbnail_corner.as_ref().map(|c| (**c).clone()),
            d.card.clone(),
            d.rank.clone(),
            d.subtitle_runs
                .iter()
                .map(CachedCreditRun::from_run)
                .collect(),
        )
    }

    fn into_details(self) -> CollectionDetails {
        let mut details = self.0;
        details.editable = (self.1 & 1) != 0;
        details.explicit = (self.1 & 2) != 0;
        details.pinned = (self.1 & 4) != 0;
        details.new_release = (self.1 & 8) != 0;
        details.thumbnail_corner = self.2.map(Arc::new);
        details.card = self.3;
        details.rank = self.4;
        details.subtitle_runs = self.5.into_iter().map(CachedCreditRun::into_run).collect();
        details
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedCollection(
    String,
    String,
    String,
    Option<String>,
    CachedCollectionDetails,
);

impl CachedCollection {
    fn from_collection(c: &Collection) -> Self {
        Self(
            c.id.clone(),
            c.title.clone(),
            c.subtitle.clone(),
            c.thumbnail.clone(),
            CachedCollectionDetails::from_details(&c.details),
        )
    }

    fn into_collection(self) -> Collection {
        Collection {
            id: self.0,
            title: self.1,
            subtitle: self.2,
            thumbnail: self.3,
            details: self.4.into_details(),
        }
    }
}

#[derive(Clone)]
enum PendingOp {
    WritePage {
        scope: CacheScope,
        page: Arc<CachedPageData>,
    },
    WriteSidebar {
        scope: CacheScope,
        sidebar: Arc<CachedSidebarData>,
    },
    Remove,
}

impl PendingOp {
    fn scope(&self) -> Option<&CacheScope> {
        match self {
            Self::WritePage { scope, .. } | Self::WriteSidebar { scope, .. } => Some(scope),
            Self::Remove => None,
        }
    }
}

#[derive(Default)]
struct WriterState {
    generation: u64,
    pending: HashMap<CacheKey, PendingOp>,
    order: VecDeque<CacheKey>,
    in_flight: Option<(CacheKey, PendingOp)>,
    busy: bool,
    closed: bool,
}

impl WriterState {
    fn latest_op(&self, key: CacheKey) -> Option<&PendingOp> {
        self.pending.get(&key).or_else(|| {
            self.in_flight
                .as_ref()
                .and_then(|(active, op)| (*active == key).then_some(op))
        })
    }
}

struct SharedCache {
    directory: PathBuf,
    state: Mutex<WriterState>,
    changed: Condvar,
    /// Serializes disk mutations and wipes so an in-flight write can never outlive a wipe.
    io_lock: Mutex<()>,
}

/// Handle to the background-persisted disk page cache.
pub(crate) struct PageCache {
    shared: Option<Arc<SharedCache>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl PageCache {
    pub(crate) fn open_default() -> Self {
        Self::open_with_perf_env(
            default_directory(),
            std::env::var_os("YTM_PERF_HOME").as_deref(),
        )
    }

    pub(crate) fn disabled() -> Self {
        Self {
            shared: None,
            worker: None,
        }
    }

    fn open_with_perf_env(directory: Option<PathBuf>, perf_home: Option<&OsStr>) -> Self {
        if perf_home.is_some() {
            return Self::disabled();
        }
        let Some(directory) = directory else {
            return Self::disabled();
        };
        let shared = Arc::new(SharedCache {
            directory,
            state: Mutex::new(WriterState::default()),
            changed: Condvar::new(),
            io_lock: Mutex::new(()),
        });
        let worker_shared = Arc::clone(&shared);
        let Ok(worker) = thread::Builder::new()
            .name("page-cache".into())
            .spawn(move || run_writer(&worker_shared))
        else {
            return Self::disabled();
        };
        Self {
            shared: Some(shared),
            worker: Some(worker),
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.shared.is_some()
    }

    /// Cheap check used by navigation to decide whether a route can hydrate from disk.
    pub(crate) fn has_entry(&self, scope: &CacheScope, key: CacheKey) -> bool {
        let Some(shared) = &self.shared else {
            return false;
        };
        {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pending) = state.latest_op(key) {
                return pending.scope() == Some(scope);
            }
        }
        let _io = shared
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let path = shared.directory.join(key.filename());
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return false;
        };
        if !metadata.file_type().is_file() || metadata.len() as usize > MAX_ENTRY_BYTES {
            return false;
        }
        if let Some(marker) = read_scope_marker(&shared.directory)
            && marker != scope.as_str()
        {
            return false;
        }
        true
    }

    /// Ensure any existing on-disk entries belong to `scope`; wipe the cache if they do not.
    pub(crate) fn ensure_scope(&self, scope: &CacheScope) {
        let Some(shared) = &self.shared else {
            return;
        };
        let pending_mismatch = {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .pending
                .values()
                .chain(state.in_flight.iter().map(|(_, op)| op))
                .any(|op| op.scope().is_some_and(|pending| pending != scope))
        };
        if pending_mismatch {
            self.wipe();
            return;
        }
        let disk_mismatch = {
            let _io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match read_scope_marker(&shared.directory) {
                Some(marker) => marker != scope.as_str(),
                None => dir_has_any_entries(&shared.directory),
            }
        };
        if disk_mismatch {
            self.wipe();
        }
    }

    pub(crate) fn load_page(&self, scope: &CacheScope, key: CacheKey) -> Option<Page> {
        let shared = self.shared.as_ref()?;
        if let Some(cached) = self.pending_page(shared, scope, key) {
            return cached;
        }
        let outcome = {
            let _io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            read_entry::<CachedPageData>(&shared.directory, scope, key)
        };
        match outcome {
            ReadOutcome::Hit(data) => Some(data.into_page()),
            ReadOutcome::Miss => None,
            ReadOutcome::ScopeMismatch => {
                self.wipe();
                None
            }
        }
    }

    pub(crate) fn load_sidebar(&self, scope: &CacheScope) -> Option<CachedSidebar> {
        let shared = self.shared.as_ref()?;
        if let Some(cached) = self.pending_sidebar(shared, scope) {
            return cached;
        }
        let outcome = {
            let _io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            read_entry::<CachedSidebarData>(&shared.directory, scope, CacheKey::Sidebar)
        };
        match outcome {
            ReadOutcome::Hit(data) => Some(data.into_sidebar()),
            ReadOutcome::Miss => None,
            ReadOutcome::ScopeMismatch => {
                self.wipe();
                None
            }
        }
    }

    pub(crate) fn save_page(
        &self,
        scope: CacheScope,
        key: CacheKey,
        page: &Page,
        first_page_shelves: Option<usize>,
    ) {
        let Some(shared) = &self.shared else {
            return;
        };
        let data = CachedPageData::from_page(page, first_page_shelves);
        enqueue(
            shared,
            key,
            PendingOp::WritePage {
                scope,
                page: Arc::new(data),
            },
        );
    }

    pub(crate) fn save_sidebar(
        &self,
        scope: CacheScope,
        playlists: &[Collection],
        has_saved_episodes: bool,
    ) {
        let Some(shared) = &self.shared else {
            return;
        };
        let sidebar = CachedSidebarData::from_sidebar(playlists, has_saved_episodes);
        enqueue(
            shared,
            CacheKey::Sidebar,
            PendingOp::WriteSidebar {
                scope,
                sidebar: Arc::new(sidebar),
            },
        );
    }

    pub(crate) fn invalidate(&self, key: CacheKey) {
        let Some(shared) = &self.shared else {
            return;
        };
        enqueue(shared, key, PendingOp::Remove);
    }

    /// Atomically wipe all cached pages and cancel any queued or in-flight writes.
    pub(crate) fn wipe(&self) {
        let Some(shared) = &self.shared else {
            return;
        };
        {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.generation = state.generation.wrapping_add(1);
            state.pending.clear();
            state.order.clear();
            state.in_flight = None;
            shared.changed.notify_all();
        }
        let _io = shared
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        wipe_directory(&shared.directory);
    }

    fn pending_page(
        &self,
        shared: &SharedCache,
        scope: &CacheScope,
        key: CacheKey,
    ) -> Option<Option<Page>> {
        let result = {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            match state.latest_op(key) {
                Some(PendingOp::Remove) => Some(Ok(None)),
                Some(PendingOp::WritePage {
                    scope: pending_scope,
                    page,
                }) => {
                    if pending_scope == scope {
                        Some(Ok(Some((**page).clone().into_page())))
                    } else {
                        Some(Err(()))
                    }
                }
                _ => None,
            }
        }?;
        match result {
            Ok(page) => Some(page),
            Err(()) => {
                self.wipe();
                Some(None)
            }
        }
    }

    fn pending_sidebar(
        &self,
        shared: &SharedCache,
        scope: &CacheScope,
    ) -> Option<Option<CachedSidebar>> {
        let result = {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            match state.latest_op(CacheKey::Sidebar) {
                Some(PendingOp::Remove) => Some(Ok(None)),
                Some(PendingOp::WriteSidebar {
                    scope: pending_scope,
                    sidebar,
                }) => {
                    if pending_scope == scope {
                        Some(Ok(Some((**sidebar).clone().into_sidebar())))
                    } else {
                        Some(Err(()))
                    }
                }
                _ => None,
            }
        }?;
        match result {
            Ok(sidebar) => Some(sidebar),
            Err(()) => {
                self.wipe();
                Some(None)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn open_in(directory: PathBuf) -> Self {
        Self::open_with_perf_env(Some(directory), None)
    }

    #[cfg(test)]
    pub(crate) fn flush(&self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.pending.is_empty() || state.busy {
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for PageCache {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            shared.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn load_startup_page_in(directory: &Path, scope: &CacheScope, key: CacheKey) -> Option<Page> {
    match read_entry::<CachedPageData>(directory, scope, key) {
        ReadOutcome::Hit(data) => Some(data.into_page()),
        ReadOutcome::Miss | ReadOutcome::ScopeMismatch => None,
    }
}

fn load_startup_sidebar_in(directory: &Path, scope: &CacheScope) -> Option<CachedSidebar> {
    match read_entry::<CachedSidebarData>(directory, scope, CacheKey::Sidebar) {
        ReadOutcome::Hit(data) => Some(data.into_sidebar()),
        ReadOutcome::Miss | ReadOutcome::ScopeMismatch => None,
    }
}

/// Pre-window startup read for a cached page; bypasses disk when `YTM_PERF_HOME` is set.
pub(crate) fn load_startup_page(scope: &CacheScope, key: CacheKey) -> Option<Page> {
    if std::env::var_os("YTM_PERF_HOME").is_some() {
        return None;
    }
    let directory = default_directory()?;
    load_startup_page_in(&directory, scope, key)
}

/// Pre-window startup read for cached sidebar playlists; bypasses disk when `YTM_PERF_HOME` is set.
pub(crate) fn load_startup_sidebar(scope: &CacheScope) -> Option<CachedSidebar> {
    if std::env::var_os("YTM_PERF_HOME").is_some() {
        return None;
    }
    let directory = default_directory()?;
    load_startup_sidebar_in(&directory, scope)
}

fn default_directory() -> Option<PathBuf> {
    crate::dirs::cache().map(|cache| cache.join("pages"))
}

fn enqueue(shared: &SharedCache, key: CacheKey, op: PendingOp) {
    let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
    if !state.pending.contains_key(&key) {
        state.order.push_back(key);
    }
    state.pending.insert(key, op);
    shared.changed.notify_one();
}

fn run_writer(shared: &SharedCache) {
    loop {
        let (generation, key, op) = {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(key) = state.order.pop_front()
                    && let Some(op) = state.pending.remove(&key)
                {
                    state.in_flight = Some((key, op.clone()));
                    state.busy = true;
                    break (state.generation, key, op);
                }
                if state.closed {
                    state.in_flight = None;
                    state.busy = false;
                    shared.changed.notify_all();
                    return;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        // Serialize JSON off the UI thread and outside the IO lock.
        let prepared = match op {
            PendingOp::WritePage { scope, page } => {
                let envelope = CacheEnvelope {
                    schema_version: SCHEMA_VERSION,
                    scope: scope.as_str().to_owned(),
                    saved_at_secs: now_unix_secs(),
                    payload: page.as_ref(),
                };
                PreparedWrite::from_serialized(scope, serde_json::to_vec(&envelope).ok())
            }
            PendingOp::WriteSidebar { scope, sidebar } => {
                let envelope = CacheEnvelope {
                    schema_version: SCHEMA_VERSION,
                    scope: scope.as_str().to_owned(),
                    saved_at_secs: now_unix_secs(),
                    payload: sidebar.as_ref(),
                };
                PreparedWrite::from_serialized(scope, serde_json::to_vec(&envelope).ok())
            }
            PendingOp::Remove => PreparedWrite::Remove,
        };

        {
            let _io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let current_generation = shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .generation;
            if current_generation == generation {
                match prepared {
                    PreparedWrite::Write { scope, bytes } => {
                        if ensure_cache_dir(&shared.directory).is_ok() {
                            if let Some(existing) = read_scope_marker(&shared.directory)
                                && existing != scope.as_str()
                            {
                                wipe_directory(&shared.directory);
                                let _ = ensure_cache_dir(&shared.directory);
                            }
                            let _ = write_private_file(
                                &shared.directory,
                                SCOPE_MARKER,
                                scope.as_str().as_bytes(),
                            );
                            let _ = write_private_file(&shared.directory, key.filename(), &bytes);
                        }
                    }
                    PreparedWrite::Remove => {
                        remove_regular_file(&shared.directory.join(key.filename()));
                    }
                }
            }
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.in_flight = None;
            state.busy = false;
            if state.pending.is_empty() {
                shared.changed.notify_all();
            }
        }
    }
}

enum PreparedWrite {
    Write { scope: CacheScope, bytes: Vec<u8> },
    Remove,
}

impl PreparedWrite {
    fn from_serialized(scope: CacheScope, bytes: Option<Vec<u8>>) -> Self {
        match bytes {
            Some(bytes) if bytes.len() <= MAX_ENTRY_BYTES => Self::Write { scope, bytes },
            // Oversized payloads are skipped and any stale copy is removed.
            _ => Self::Remove,
        }
    }
}

enum ReadOutcome<T> {
    Hit(T),
    Miss,
    ScopeMismatch,
}

fn read_entry<T: for<'de> Deserialize<'de>>(
    directory: &Path,
    expected_scope: &CacheScope,
    key: CacheKey,
) -> ReadOutcome<T> {
    if !validate_existing_dir(directory) {
        return ReadOutcome::Miss;
    }
    if let Some(marker) = read_scope_marker(directory)
        && marker != expected_scope.as_str()
    {
        return ReadOutcome::ScopeMismatch;
    }
    let path = directory.join(key.filename());
    let Some(bytes) = read_private_file(&path, MAX_ENTRY_BYTES) else {
        return ReadOutcome::Miss;
    };
    let Ok(envelope) = serde_json::from_slice::<CacheEnvelope<T>>(&bytes) else {
        remove_regular_file(&path);
        return ReadOutcome::Miss;
    };
    if envelope.schema_version != SCHEMA_VERSION {
        remove_regular_file(&path);
        return ReadOutcome::Miss;
    }
    if envelope.scope != expected_scope.as_str() {
        return ReadOutcome::ScopeMismatch;
    }
    let now = now_unix_secs();
    if envelope.saved_at_secs > now.saturating_add(MAX_FUTURE_SKEW_SECS)
        || now.saturating_sub(envelope.saved_at_secs) > MAX_AGE.as_secs()
    {
        remove_regular_file(&path);
        return ReadOutcome::Miss;
    }
    ReadOutcome::Hit(envelope.payload)
}

fn read_scope_marker(directory: &Path) -> Option<String> {
    if !validate_existing_dir(directory) {
        return None;
    }
    let path = directory.join(SCOPE_MARKER);
    let bytes = read_private_file(&path, 256)?;
    let scope = String::from_utf8(bytes).ok()?;
    let trimmed = scope.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn dir_has_any_entries(directory: &Path) -> bool {
    if !validate_existing_dir(directory) {
        return false;
    }
    fs::read_dir(directory)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn validate_existing_dir(directory: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return false;
    };
    #[cfg(unix)]
    {
        metadata.file_type().is_dir() && metadata.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        metadata.file_type().is_dir()
    }
}

fn ensure_cache_dir(directory: &Path) -> std::io::Result<()> {
    if let Some(parent) = directory.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(directory) {
        Ok(metadata) => {
            if !metadata.file_type().is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "page cache path is not a directory",
                ));
            }
            #[cfg(unix)]
            {
                if metadata.uid() != unsafe { libc::geteuid() } {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "page cache directory is not owned by the current user",
                    ));
                }
                if (metadata.mode() & 0o777) != 0o700 {
                    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
                }
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                fs::DirBuilder::new().mode(0o700).create(directory)?;
                fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
            }
            #[cfg(not(unix))]
            {
                fs::create_dir(directory)?;
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn write_private_file(directory: &Path, filename: &str, bytes: &[u8]) -> std::io::Result<()> {
    let target = directory.join(filename);
    match fs::symlink_metadata(&target) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "page cache target is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    #[cfg(unix)]
    {
        let mut file = tempfile::Builder::new()
            .prefix(".page-cache-")
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(directory)?;
        file.write_all(bytes)?;
        file.persist(&target).map_err(|error| error.error)?;
    }

    #[cfg(not(unix))]
    {
        let canonical = directory.canonicalize()?;
        let mut file = tempfile::Builder::new()
            .prefix(".page-cache-")
            .tempfile_in(&canonical)?;
        file.write_all(bytes)?;
        file.persist(canonical.join(filename))
            .map_err(|error| error.error)?;
    }

    Ok(())
}

fn read_private_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    #[cfg(unix)]
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;

    #[cfg(not(unix))]
    let file = {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        OpenOptions::new().read(true).open(path).ok()?
    };

    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        if metadata.uid() != unsafe { libc::geteuid() } || (metadata.mode() & 0o077) != 0 {
            remove_regular_file(path);
            return None;
        }
    }
    if metadata.len() as usize > max_bytes {
        remove_regular_file(path);
        return None;
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(max_bytes));
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.len() > max_bytes {
        remove_regular_file(path);
        return None;
    }
    Some(bytes)
}

fn remove_regular_file(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && metadata.file_type().is_file()
    {
        let _ = fs::remove_file(path);
    }
}

fn wipe_directory(directory: &Path) {
    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return;
    };
    // Never follow a symlink planted at the cache directory path.
    if !metadata.file_type().is_dir() {
        return;
    }
    #[cfg(unix)]
    if metadata.uid() != unsafe { libc::geteuid() } {
        return;
    }
    if let Some(parent) = directory.parent() {
        let seq = WIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let trash = parent.join(format!(".pages-wipe-{}-{seq}", std::process::id()));
        if fs::rename(directory, &trash).is_ok() {
            let _ = fs::remove_dir_all(&trash);
            return;
        }
    }
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.file_type().is_file() {
                    let _ = fs::remove_file(&path);
                } else if meta.file_type().is_dir() {
                    let _ = fs::remove_dir_all(&path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        BrowseChoice, BrowseLink, CardAction, CardControls, ChartMovement, ChartRank, Collection,
        CollectionDetails, CreditRun, HeaderArtist, Item, LibraryFilters, Page, PageHeader, Rating,
        Shelf, ShelfLayout, ShelfMore, ShelfThumbnail, Track,
    };
    use serde_json::json;

    fn sample_track(id: &str, title: &str) -> Track {
        let mut track: Track = serde_json::from_value(json!({
            "id": id,
            "title": title,
            "artist": "Daft Punk",
            "album": "Discovery",
            "duration": 220,
            "thumbnail": "https://lh3.googleusercontent.com/cover=w120-h120",
        }))
        .unwrap();
        track.details.plays = Some("120M plays".into());
        track.details.rating = Some(Rating::Like);
        track.details.in_library = Some(true);
        track.details.year = Some("2001".into());
        track.details.byline = Some("Song • Daft Punk • 120M plays".into());
        track.details.byline_columns = Some(
            vec![
                vec![CreditRun::Link(BrowseLink::new("UCartist123", "Daft Punk"))],
                vec![CreditRun::Link(BrowseLink::new(
                    "MPREalbum123",
                    "Discovery",
                ))],
            ]
            .into_boxed_slice(),
        );
        track.details.wide_thumbnail = true;
        track.details.rank = Some(ChartRank {
            position: "1".into(),
            movement: Some(ChartMovement::Up),
        });
        // Sensitive/mutation tokens that must be stripped before writing to disk.
        track.details.add_library = Some("secret-add-token".into());
        track.details.remove_library = Some("secret-remove-token".into());
        track.details.remove_history = Some("secret-history-token".into());
        track.details.set_video_id = Some("secret-set-video-id".into());
        track
    }

    fn sample_collection(id: &str, title: &str) -> Collection {
        Collection {
            id: id.into(),
            title: title.into(),
            subtitle: "Owner • 42 tracks".into(),
            thumbnail: Some("https://lh3.googleusercontent.com/pl=w226-h226".into()),
            details: CollectionDetails {
                playlist_id: Some(id.trim_start_matches("VL").into()),
                saved: Some(true),
                editable: true,
                explicit: true,
                pinned: true,
                new_release: true,
                thumbnail_corner: Some(Arc::new((
                    "Album".into(),
                    BrowseLink::new("MPREcorner", "Corner"),
                ))),
                card: CardControls {
                    actions: vec![CardAction::Play, CardAction::Shuffle],
                    chevron: true,
                },
                rank: Some(ChartRank {
                    position: "2".into(),
                    movement: Some(ChartMovement::Same),
                }),
                subtitle_runs: vec![
                    CreditRun::Plain("Album • ".into()),
                    CreditRun::Link(BrowseLink::new("MPREsub", "Sub")),
                ],
                ..Default::default()
            },
        }
    }

    fn sample_home_page() -> Page {
        Page {
            title: "Home".into(),
            background: Some("https://lh3.googleusercontent.com/bg=w544-h544".into()),
            chips: vec![BrowseChoice {
                label: "Relax".into(),
                selected: false,
                target: BrowseLink {
                    title: "Relax".into(),
                    id: "FEmusic_home".into(),
                    params: Some("ggMCCNAB".into()),
                    chart_country: None,
                    accent: None,
                },
            }],
            shelves: vec![Shelf {
                strapline: "START RADIO FROM A SONG".into(),
                title: "Quick picks".into(),
                thumbnail: Some(ShelfThumbnail {
                    url: "https://lh3.googleusercontent.com/avatar=w64-h64".into(),
                    circle: true,
                }),
                items: vec![
                    Item::Track(sample_track("00000000001", "One More Time")),
                    Item::Collection(sample_collection("VLPLmix", "Night Drive")),
                    Item::Navigation(BrowseLink::new("FEmusic_moods_and_genres", "Chill")),
                ],
                layout: ShelfLayout::Songs,
                rows_per_column: NonZeroUsize::new(4),
                more: Some(ShelfMore::Browse(BrowseLink::new(
                    "FEmusic_listen_again",
                    "More",
                ))),
            }],
            ..Default::default()
        }
    }

    fn sample_library_page() -> Page {
        Page {
            title: "Library".into(),
            library: Some(LibraryFilters {
                clear: Some(Section::Landing.link()),
                chips: vec![BrowseChoice {
                    label: "Playlists".into(),
                    selected: true,
                    target: Section::Playlists.link(),
                }],
                empty: Some(("No playlists".into(), "Create one".into())),
                ..Default::default()
            }),
            shelves: vec![Shelf {
                title: String::new(),
                layout: ShelfLayout::Grid,
                items: vec![Item::Collection(sample_collection("VLPL1", "Favorites"))],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn sample_liked_page() -> Page {
        Page {
            title: "Liked Music".into(),
            header: Some(PageHeader {
                collection: CollectionDetails {
                    saved: Some(true),
                    ..Default::default()
                },
                thumbnail: Some("https://www.gstatic.com/youtube/media/ytm/liked.png".into()),
                wide_thumbnail: false,
                profile: false,
                artist: Some(HeaderArtist::Text("Auto playlist".into())),
                artist_thumbnail: None,
                owner: "You".into(),
                owner_thumbnail: None,
                subtitle: "Auto playlist".into(),
                stats: "123 songs".into(),
                shuffle: None,
                mix: None,
                suggestions: None,
                related_playlists: None,
                subscribed: None,
                subscription_label: String::new(),
                subscriber_count: String::new(),
                about_views: String::new(),
                description_links: Vec::new(),
            }),
            shelves: vec![Shelf {
                title: String::new(),
                layout: ShelfLayout::Songs,
                items: vec![Item::Track(sample_track("00000000002", "Aerodynamic"))],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn round_trip_home_sidebar_library_and_liked_strips_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("user-alpha");
        let cache = PageCache::open_in(pages_dir.clone());

        let home = sample_home_page();
        let library = sample_library_page();
        let liked = sample_liked_page();
        let playlists = vec![sample_collection("VLPL1", "Road Trip")];

        cache.save_page(scope.clone(), CacheKey::Home, &home, None);
        cache.save_page(
            scope.clone(),
            CacheKey::Library(Section::Landing),
            &library,
            None,
        );
        cache.save_page(
            scope.clone(),
            CacheKey::Library(Section::Liked),
            &liked,
            None,
        );
        cache.save_sidebar(scope.clone(), &playlists, true);
        cache.flush();

        // Reload from a fresh PageCache instance to verify disk persistence, not memory.
        let reloaded = PageCache::open_in(pages_dir.clone());
        let loaded_home = reloaded.load_page(&scope, CacheKey::Home).unwrap();
        assert_eq!(loaded_home.title, "Home");
        assert_eq!(loaded_home.background, home.background);
        assert_eq!(loaded_home.chips.len(), 1);
        assert_eq!(loaded_home.chips[0].label, "Relax");
        assert_eq!(loaded_home.shelves.len(), 1);
        assert_eq!(loaded_home.shelves[0].title, "Quick picks");
        assert_eq!(loaded_home.shelves[0].rows_per_column, NonZeroUsize::new(4));
        let Item::Track(track) = &loaded_home.shelves[0].items[0] else {
            panic!("expected track");
        };
        assert_eq!(track.details.plays.as_deref(), Some("120M plays"));
        assert_eq!(track.details.rating, Some(Rating::Like));
        assert_eq!(
            track.details.byline.as_deref(),
            Some("Song • Daft Punk • 120M plays")
        );
        assert!(track.details.byline_columns.is_some());
        assert!(track.details.wide_thumbnail);
        assert_eq!(track.details.rank.as_ref().unwrap().position, "1");
        // Verify mutation tokens were stripped.
        assert!(track.details.add_library.is_none());
        assert!(track.details.remove_library.is_none());
        assert!(track.details.remove_history.is_none());
        assert!(track.details.set_video_id.is_none());
        let raw = fs::read_to_string(pages_dir.join(CacheKey::Home.filename())).unwrap();
        assert!(!raw.contains("secret-add-token"));
        assert!(!raw.contains("secret-remove-token"));
        assert!(!raw.contains("secret-history-token"));
        assert!(!raw.contains("secret-set-video-id"));
        assert!(!raw.contains("user-alpha"));

        let loaded_lib = reloaded
            .load_page(&scope, CacheKey::Library(Section::Landing))
            .unwrap();
        assert_eq!(loaded_lib.title, "Library");
        assert_eq!(
            loaded_lib.library.as_ref().unwrap().chips[0].label,
            "Playlists"
        );

        let loaded_liked = reloaded
            .load_page(&scope, CacheKey::Library(Section::Liked))
            .unwrap();
        assert_eq!(loaded_liked.title, "Liked Music");
        assert_eq!(loaded_liked.header.as_ref().unwrap().stats, "123 songs");

        let loaded_sidebar = reloaded.load_sidebar(&scope).unwrap();
        assert!(loaded_sidebar.has_saved_episodes);
        assert_eq!(loaded_sidebar.playlists.len(), 1);
        assert_eq!(loaded_sidebar.playlists[0].title, "Road Trip");
        assert!(loaded_sidebar.playlists[0].details.pinned);

        #[cfg(unix)]
        {
            let dir_mode = fs::symlink_metadata(&pages_dir).unwrap().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = fs::symlink_metadata(pages_dir.join(CacheKey::Home.filename()))
                .unwrap()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn scope_isolation_wipes_on_account_mismatch_and_guest_vs_account() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let guest = CacheScope::guest();
        let account_a = CacheScope::for_identity("account-a");
        let account_b = CacheScope::for_identity("account-b");
        assert_ne!(guest, account_a);
        assert_ne!(account_a, account_b);
        assert!(!account_a.as_str().contains("account-a"));

        let cache = PageCache::open_in(pages_dir.clone());
        cache.save_page(account_a.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.save_sidebar(
            account_a.clone(),
            &[sample_collection("VL1", "Private")],
            true,
        );
        cache.flush();
        assert!(pages_dir.join(CacheKey::Home.filename()).is_file());
        assert!(pages_dir.join(CacheKey::Sidebar.filename()).is_file());

        // Reading as Account B must fail and wipe Account A's files completely.
        assert!(cache.load_page(&account_b, CacheKey::Home).is_none());
        assert!(!pages_dir.exists());

        // Write Account B, then verify Guest read wipes Account B too.
        cache.save_page(account_b.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.flush();
        assert!(cache.load_page(&account_b, CacheKey::Home).is_some());
        assert!(cache.load_page(&guest, CacheKey::Home).is_none());
        assert!(!pages_dir.exists());
    }

    #[test]
    fn sign_out_wipe_clears_disk_and_pending_writes() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("account-signout");
        let cache = PageCache::open_in(pages_dir.clone());

        cache.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.save_page(
            scope.clone(),
            CacheKey::Library(Section::Liked),
            &sample_liked_page(),
            None,
        );
        cache.save_sidebar(scope.clone(), &[sample_collection("VL1", "Mine")], true);
        cache.flush();
        assert!(pages_dir.join(CacheKey::Home.filename()).is_file());

        // Enqueue another write and immediately wipe before flush.
        cache.save_page(
            scope.clone(),
            CacheKey::Library(Section::Landing),
            &sample_library_page(),
            None,
        );
        cache.wipe();
        cache.flush();

        assert!(!pages_dir.exists());
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
        assert!(cache.load_sidebar(&scope).is_none());
    }

    #[test]
    fn corrupt_json_version_mismatch_and_expired_entries_recover_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        ensure_cache_dir(&pages_dir).unwrap();
        let scope = CacheScope::guest();
        write_private_file(&pages_dir, SCOPE_MARKER, scope.as_str().as_bytes()).unwrap();

        let cache = PageCache::open_in(pages_dir.clone());

        // 1. Corrupt JSON
        let home_path = pages_dir.join(CacheKey::Home.filename());
        write_private_file(&pages_dir, CacheKey::Home.filename(), b"{not valid json").unwrap();
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
        assert!(!home_path.exists());

        // 2. Schema version mismatch
        let bad_version = serde_json::to_vec(&CacheEnvelope {
            schema_version: SCHEMA_VERSION + 99,
            scope: scope.as_str().to_owned(),
            saved_at_secs: now_unix_secs(),
            payload: CachedPageData::from_page(&sample_home_page(), None),
        })
        .unwrap();
        write_private_file(&pages_dir, CacheKey::Home.filename(), &bad_version).unwrap();
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
        assert!(!home_path.exists());

        // 3. Expired (> 7 days old)
        let expired = serde_json::to_vec(&CacheEnvelope {
            schema_version: SCHEMA_VERSION,
            scope: scope.as_str().to_owned(),
            saved_at_secs: now_unix_secs().saturating_sub(MAX_AGE.as_secs() + 60),
            payload: CachedPageData::from_page(&sample_home_page(), None),
        })
        .unwrap();
        write_private_file(&pages_dir, CacheKey::Home.filename(), &expired).unwrap();
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
        assert!(!home_path.exists());
    }

    #[test]
    fn ytm_perf_home_completely_bypasses_disk_cache() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::guest();

        // Populate a valid cache first.
        let active = PageCache::open_with_perf_env(Some(pages_dir.clone()), None);
        active.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        active.flush();
        assert!(active.load_page(&scope, CacheKey::Home).is_some());

        // With YTM_PERF_HOME set, reads return None and writes are ignored.
        let perf =
            PageCache::open_with_perf_env(Some(pages_dir.clone()), Some(OsStr::new("/fixture")));
        assert!(!perf.is_enabled());
        assert!(!perf.has_entry(&scope, CacheKey::Home));
        assert!(perf.load_page(&scope, CacheKey::Home).is_none());
        perf.save_page(
            scope.clone(),
            CacheKey::Library(Section::Landing),
            &sample_library_page(),
            None,
        );
        perf.flush();
        assert!(
            !pages_dir
                .join(CacheKey::Library(Section::Landing).filename())
                .exists()
        );
    }

    #[test]
    fn background_writer_coalesces_latest_writes_and_invalidations() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("coalesce-user");
        let cache = PageCache::open_in(pages_dir.clone());

        for i in 0..20 {
            let mut page = sample_home_page();
            page.title = format!("Home v{i}");
            cache.save_page(scope.clone(), CacheKey::Home, &page, None);
        }
        // Immediately readable via read-your-own-writes before or after flush.
        assert_eq!(
            cache.load_page(&scope, CacheKey::Home).unwrap().title,
            "Home v19"
        );
        cache.flush();

        let reloaded = PageCache::open_in(pages_dir.clone());
        assert_eq!(
            reloaded.load_page(&scope, CacheKey::Home).unwrap().title,
            "Home v19"
        );

        // Invalidation overrides any prior entry.
        cache.invalidate(CacheKey::Home);
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
        cache.flush();
        assert!(!pages_dir.join(CacheKey::Home.filename()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_at_cache_dir_or_entry_are_rejected() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let pages_link = dir.path().join("pages");
        symlink(&outside, &pages_link).unwrap();

        let scope = CacheScope::guest();
        let cache = PageCache::open_in(pages_link.clone());
        cache.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.flush();
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());

        // Also reject a symlink planted for a single entry inside a real cache dir.
        let real_pages = dir.path().join("real-pages");
        ensure_cache_dir(&real_pages).unwrap();
        let target_file = dir.path().join("secret.txt");
        fs::write(&target_file, b"keep-me").unwrap();
        symlink(&target_file, real_pages.join(CacheKey::Home.filename())).unwrap();

        let cache2 = PageCache::open_in(real_pages.clone());
        cache2.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache2.flush();
        assert_eq!(fs::read(&target_file).unwrap(), b"keep-me");
        assert!(cache2.load_page(&scope, CacheKey::Home).is_none());
    }

    #[test]
    fn oversized_entry_is_skipped_and_first_page_limit_truncates_shelves() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("bounded-user");
        let cache = PageCache::open_in(pages_dir.clone());

        let mut multi = sample_home_page();
        multi.shelves.push(Shelf {
            title: "Continuation shelf".into(),
            layout: ShelfLayout::Cards,
            ..Default::default()
        });
        cache.save_page(scope.clone(), CacheKey::Home, &multi, Some(1));
        cache.flush();
        let loaded = cache.load_page(&scope, CacheKey::Home).unwrap();
        assert_eq!(loaded.shelves.len(), 1);
        assert_eq!(loaded.shelves[0].title, "Quick picks");

        // An oversized payload (> 4 MiB) is skipped and clears any stale copy on disk.
        let mut huge = sample_home_page();
        huge.description = "x".repeat(MAX_ENTRY_BYTES + 1024);
        cache.save_page(scope.clone(), CacheKey::Home, &huge, None);
        cache.flush();
        assert!(!pages_dir.join(CacheKey::Home.filename()).exists());
        assert!(cache.load_page(&scope, CacheKey::Home).is_none());
    }

    #[test]
    fn ensure_scope_preserves_matching_scope_and_wipes_on_switch() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let account_a = CacheScope::for_identity("switch-a");
        let account_b = CacheScope::for_identity("switch-b");
        let cache = PageCache::open_in(pages_dir.clone());

        cache.save_page(account_a.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.flush();

        cache.ensure_scope(&account_a);
        assert!(cache.has_entry(&account_a, CacheKey::Home));
        assert!(cache.load_page(&account_a, CacheKey::Home).is_some());

        cache.ensure_scope(&account_b);
        assert!(!pages_dir.exists());
        assert!(!cache.has_entry(&account_a, CacheKey::Home));
    }

    #[test]
    fn startup_reads_return_none_without_wiping_on_scope_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let account_a = CacheScope::for_identity("startup-a");
        let account_b = CacheScope::for_identity("startup-b");
        let cache = PageCache::open_in(pages_dir.clone());

        cache.save_page(account_a.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.save_sidebar(
            account_a.clone(),
            &[sample_collection("VL1", "Keep me")],
            true,
        );
        cache.flush();

        // Speculative startup reads for another scope must return None without wiping
        // the directory outside PageCache::io_lock.
        assert!(load_startup_page_in(&pages_dir, &account_b, CacheKey::Home).is_none());
        assert!(load_startup_sidebar_in(&pages_dir, &account_b).is_none());
        assert!(pages_dir.join(CacheKey::Home.filename()).is_file());
        assert!(pages_dir.join(CacheKey::Sidebar.filename()).is_file());
        assert!(load_startup_page_in(&pages_dir, &account_a, CacheKey::Home).is_some());
        assert!(load_startup_sidebar_in(&pages_dir, &account_a).is_some());
    }
}
