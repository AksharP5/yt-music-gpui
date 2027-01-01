//! Stale-while-revalidate disk cache for Home, Explore, sidebar playlists, Library, Liked
//! Music, and the most recently visited browse pages (playlists, albums, artists, charts and podcasts).
//!
//! Only public display fields are persisted. Session cookies, credentials, visitor IDs,
//! continuations, and server mutation tokens are never written to disk.

use crate::{
    account::Section,
    auth::Session,
    catalog::{
        BrowseChoice, BrowseLink, CardControls, ChartRank, Collection, CollectionDetails,
        CreditRun, DescriptionSection, Item, LibraryFilters, Page, PageHeader, PlaylistTarget,
        PodcastFilters, Rating, Shelf, ShelfLayout, ShelfMore, ShelfThumbnail, SortChoice, Track,
        WatchTarget,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError,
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

const SCHEMA_VERSION: u32 = 3;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Visited browse pages beyond these limits are evicted, least recently used first.
const MAX_BROWSE_ENTRIES: usize = 200;
const MAX_BROWSE_BYTES: u64 = 16 * 1024 * 1024;
const BROWSE_PREFIX: &str = "browse-";
const JSON_SUFFIX: &str = ".json";
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_FUTURE_SKEW_SECS: u64 = 5 * 60;
const SCOPE_MARKER: &str = "scope";

static WIPE_COUNTER: AtomicU64 = AtomicU64::new(0);
const WIPED_PREFIX: &str = ".pages-wipe-";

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
        let digest = digest(&[b"yt-music-gpui-page-cache-v1:", identity.as_bytes()]);
        Self(format!("acct-{}", hex(&digest)))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.0 == "guest"
    }
}

fn digest(parts: &[&[u8]]) -> Vec<u8> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut hasher = Sha256::new();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let mut hasher = Sha1::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheKey {
    Home,
    Explore,
    Sidebar,
    Library(Section),
    /// A visited browse page, named by a digest of its ID, params and chart country.
    Browse(u128),
}

impl std::hash::Hash for CacheKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Self::Browse(id) => id.hash(state),
            // Every other key has a static file name, so hashing it never allocates.
            key => key.filename().hash(state),
        }
    }
}

impl CacheKey {
    pub(crate) fn browse(link: &BrowseLink) -> Self {
        let field = |value: Option<&String>| {
            value.map_or_else(
                || u64::MAX.to_le_bytes().to_vec(),
                |text| {
                    let mut bytes = (text.len() as u64).to_le_bytes().to_vec();
                    bytes.extend_from_slice(text.as_bytes());
                    bytes
                },
            )
        };
        let digest = digest(&[
            b"yt-music-gpui-browse-page-v1:",
            &field(Some(&link.id)),
            &field(link.params.as_ref()),
            &field(link.chart_country.as_ref()),
        ]);
        let mut id = [0; 16];
        for (slot, byte) in id.iter_mut().zip(digest) {
            *slot = byte;
        }
        Self::Browse(u128::from_be_bytes(id))
    }

    /// The default view of the page at `id`, such as a playlist's `VL…` or an album's `MPRE…`.
    pub(crate) fn browse_id(id: &str) -> Self {
        Self::browse(&BrowseLink::new(id, ""))
    }

    pub(crate) fn filename(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Home => "home.json",
            Self::Explore => "explore.json",
            Self::Sidebar => "sidebar.json",
            Self::Browse(id) => {
                return Cow::Owned(format!("{BROWSE_PREFIX}{id:032x}{JSON_SUFFIX}"));
            }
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
        })
    }

    fn from_filename(name: &str) -> Option<Self> {
        if let Some(id) = name
            .strip_prefix(BROWSE_PREFIX)
            .and_then(|rest| rest.strip_suffix(JSON_SUFFIX))
        {
            return (id.len() == 32
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| u128::from_str_radix(id, 16).ok().map(Self::Browse))
            .flatten();
        }
        Some(match name {
            "home.json" => Self::Home,
            "explore.json" => Self::Explore,
            "sidebar.json" => Self::Sidebar,
            "library-landing.json" => Self::Library(Section::Landing),
            "library-songs.json" => Self::Library(Section::Songs),
            "library-albums.json" => Self::Library(Section::Albums),
            "library-artists.json" => Self::Library(Section::Artists),
            "library-subscriptions.json" => Self::Library(Section::Subscriptions),
            "library-profiles.json" => Self::Library(Section::Profiles),
            "library-playlists.json" => Self::Library(Section::Playlists),
            "library-liked.json" => Self::Library(Section::Liked),
            "library-history.json" => Self::Library(Section::History),
            "library-podcasts.json" => Self::Library(Section::Podcasts),
            "library-channels.json" => Self::Library(Section::Channels),
            "library-episodes.json" => Self::Library(Section::Episodes),
            "library-uploads.json" => Self::Library(Section::Uploads),
            "library-upload-albums.json" => Self::Library(Section::UploadAlbums),
            "library-upload-artists.json" => Self::Library(Section::UploadArtists),
            _ => return None,
        })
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
    #[serde(default)] CachedChoices,
    #[serde(default)] Option<(CachedChoices, Option<String>)>,
    #[serde(default)] bool,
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
            CachedChoices::from_choices(&page.playlist_sort),
            page.podcast.as_ref().map(|podcast| {
                (
                    CachedChoices::from_choices(&podcast.chips),
                    podcast.empty.clone(),
                )
            }),
            first_page_shelves.is_some() || page.continuation.is_some() || page.saved_without_rest,
        )
    }

    fn into_page(self) -> Page {
        Page {
            disk_source: None,
            title: self.0,
            header: self.1.map(CachedPageHeader::into_header),
            background: self.2,
            shelves: self.3.into_iter().map(CachedShelf::into_shelf).collect(),
            about: self.4,
            continuation: None,
            saved_without_rest: self.14,
            retained_previous_tail: false,
            custom_reload: false,
            playlist_edits: Default::default(),
            editable: self.5,
            description: self.6,
            privacy: self.7,
            chips: self.8,
            countries: self.9,
            country_divider: self.10,
            search_filters: Vec::new(),
            correction: None,
            results_notice: None,
            search_empty: None,
            library: self.11.map(CachedLibraryFilters::into_filters),
            playlist_sort: self.12.into_choices(),
            podcast: self.13.map(|(chips, empty)| PodcastFilters {
                chips: chips.into_choices(),
                empty,
                reload: None,
            }),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedPageHeader(
    CachedCollectionDetails,
    Option<String>,
    u8,
    Option<Vec<CreditRun>>,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    Option<bool>,
    String,
    String,
    String,
    Option<Value>,
    Option<Value>,
    #[serde(default)] Option<String>,
    #[serde(default)] Option<BrowseLink>,
);

/// Header Shuffle and Radio destinations are public watch endpoints, kept so a cached
/// artist or playlist header shows the same buttons as the live one.
fn playlist_target(saved: Option<Value>) -> Option<Arc<PlaylistTarget>> {
    PlaylistTarget::from_navigation(&serde_json::json!({ "watchEndpoint": saved? })).map(Arc::new)
}

impl CachedPageHeader {
    fn from_header(header: &PageHeader) -> Self {
        let flags = u8::from(header.wide_thumbnail) | (u8::from(header.profile) << 1);
        Self(
            CachedCollectionDetails::from_details(&header.collection),
            header.thumbnail.clone(),
            flags,
            (!header.artist.is_empty()).then(|| header.artist.clone()),
            header.artist_thumbnail.clone(),
            header.owner.clone(),
            header.owner_thumbnail.clone(),
            header.subtitle.clone(),
            header.stats.clone(),
            header.subscribed,
            header.subscription_label.clone(),
            header.subscriber_count.clone(),
            header.about_views.clone(),
            header.shuffle.as_ref().map(|target| target.request()),
            header.mix.as_ref().map(|target| target.request()),
            header.banner.clone(),
            header.owner_link.clone(),
        )
    }

    fn into_header(self) -> PageHeader {
        PageHeader {
            collection: self.0.into_details(),
            thumbnail: self.1,
            wide_thumbnail: (self.2 & 1) != 0,
            profile: (self.2 & 2) != 0,
            banner: self.15,
            artist: self.3.unwrap_or_default(),
            artist_thumbnail: self.4,
            owner: self.5,
            owner_link: self.16,
            owner_thumbnail: self.6,
            subtitle: self.7,
            stats: self.8,
            shuffle: playlist_target(self.13),
            mix: playlist_target(self.14),
            suggestions: None,
            related_playlists: None,
            subscribed: self.9,
            subscription_label: self.10,
            subscriber_count: self.11,
            about_views: self.12,
            recommendations: None,
            description_links: Vec::new(),
        }
    }
}

/// Sort and filter controls by label and selection. Their reload tokens are bound to a
/// session, so they come back with the page's refresh.
#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedChoices(Vec<(String, bool)>);

impl CachedChoices {
    fn from_choices(choices: &[SortChoice]) -> Self {
        Self(
            choices
                .iter()
                .map(|choice| (choice.label.clone(), choice.selected))
                .collect(),
        )
    }

    fn into_choices(self) -> Vec<SortChoice> {
        self.0
            .into_iter()
            .map(|(label, selected)| SortChoice {
                label,
                selected,
                reload: None,
            })
            .collect()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedLibraryFilters(
    Option<BrowseLink>,
    Vec<BrowseChoice>,
    Option<(String, String)>,
    #[serde(default)] CachedChoices,
    #[serde(default)] CachedChoices,
);

impl CachedLibraryFilters {
    fn from_filters(filters: &LibraryFilters) -> Self {
        Self(
            filters.clear.clone(),
            filters.chips.clone(),
            filters.empty.clone(),
            CachedChoices::from_choices(&filters.reload_chips),
            CachedChoices::from_choices(&filters.sort),
        )
    }

    fn into_filters(self) -> LibraryFilters {
        LibraryFilters {
            clear: self.0,
            chips: self.1,
            reload_chips: self.3.into_choices(),
            sort: self.4.into_choices(),
            reload: None,
            empty: self.2,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedShelf(
    String,
    String,
    Option<ShelfThumbnail>,
    #[serde(
        serialize_with = "CachedItem::serialize_rows",
        deserialize_with = "CachedItem::deserialize_rows"
    )]
    Vec<Item>,
    ShelfLayout,
    Option<usize>,
    Option<CachedShelfMore>,
    #[serde(default)] Option<BrowseLink>,
);

impl CachedShelf {
    fn from_shelf(shelf: &Shelf) -> Self {
        Self(
            shelf.strapline.clone(),
            shelf.title.clone(),
            shelf.thumbnail.clone(),
            shelf.items.clone(),
            shelf.layout,
            shelf.rows_per_column.map(NonZeroUsize::get),
            shelf.more.as_ref().map(CachedShelfMore::from_more),
            shelf.link.clone(),
        )
    }

    fn into_shelf(self) -> Shelf {
        Shelf {
            strapline: self.0,
            link: self.7,
            title: self.1,
            thumbnail: self.2,
            items: self.3,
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

#[derive(Serialize, Deserialize)]
enum CachedItem {
    Track(Box<CachedTrack>),
    Collection(Box<CachedCollection>),
    Navigation(BrowseLink),
}

impl CachedItem {
    // The UI shares the rows. The writer copies just one row's display fields at a time.
    fn serialize_rows<S: serde::Serializer>(
        items: &[Item],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(items.iter().map(Self::from_item))
    }

    fn deserialize_rows<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<Item>, D::Error> {
        let items = Vec::<Self>::deserialize(de)?;
        Ok(items.into_iter().map(Self::into_item).collect())
    }

    fn from_item(item: &Item) -> Self {
        match item {
            Item::Track(track) => Self::Track(Box::new(CachedTrack::from_track(track))),
            Item::Collection(collection) => {
                Self::Collection(Box::new(CachedCollection::from_collection(collection)))
            }
            Item::Navigation(link) => Self::Navigation(link.as_ref().clone()),
        }
    }

    fn into_item(self) -> Item {
        match self {
            Self::Track(track) => Item::from(track.into_track()),
            Self::Collection(collection) => Item::from(collection.into_collection()),
            Self::Navigation(link) => Item::from(link),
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
#[derive(Serialize, Deserialize)]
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
    Vec<CachedCreditRun>,
    Option<String>,
    Vec<CachedCreditRun>,
);

impl CachedTrack {
    fn from_track(track: &Track) -> Self {
        let d = &track.details;
        let episode = d.episode.as_ref().map(|ep| {
            let mut ep = (**ep).clone();
            ep.watch_params = None;
            ep.saved_for_later = None;
            Box::new(ep)
        });
        // Build `clean` with only the serialized fields of Track/TrackDetails
        // instead of cloning skipped fields twice.
        let clean = Track {
            id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration: track.duration,
            thumbnail: track.thumbnail.clone(),
            details: crate::catalog::TrackDetails {
                video: d.video,
                artist_id: d.artist_id.clone(),
                album_id: d.album_id.clone(),
                credits_id: d.credits_id.clone(),
                episode,
                links: d.links.clone(),
                credits: d.credits.clone(),
                explicit: d.explicit,
                ..Default::default()
            },
        };
        let flags =
            u8::from(d.wide_thumbnail) | (u8::from(d.unavailable) << 1) | (u8::from(d.live) << 2);
        let (page_link, show_link) = d.episode.as_ref().map_or((None, None), |ep| {
            (ep.page_link.clone(), ep.show_link.clone())
        });
        let (credits_before, plain_artist, credits_after) = d.credits.as_ref().map_or_else(
            || (Vec::new(), None, Vec::new()),
            |credits| {
                let (before, _, after) = credits.parts();
                let plain_artist = (!credits.has_artist_link())
                    .then(|| credits.artist_text())
                    .filter(|text| !text.is_empty());
                (
                    before.iter().map(CachedCreditRun::from_run).collect(),
                    plain_artist,
                    after.iter().map(CachedCreditRun::from_run).collect(),
                )
            },
        );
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
            credits_before,
            plain_artist,
            credits_after,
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
        track.details.live = (self.8 & 4) != 0;
        if let Some(ep) = &mut track.details.episode {
            ep.page_link = self.9;
            ep.show_link = self.10;
        }
        if let Some(credits) = &mut track.details.credits {
            credits.restore_parts(
                self.11.into_iter().map(CachedCreditRun::into_run).collect(),
                self.12,
                self.13.into_iter().map(CachedCreditRun::into_run).collect(),
            );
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
            | (u8::from(d.new_release) << 3)
            | (u8::from(d.wide_thumbnail) << 4);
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
        details.wide_thumbnail = (self.1 & 16) != 0;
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
    trash: VecDeque<PathBuf>,
    index_loaded: bool,
    index_scope: Option<String>,
    index_entries: HashSet<CacheKey>,
    /// Browse entries on disk with their sizes, least recently used first.
    browse_lru: VecDeque<(CacheKey, u64)>,
    busy: bool,
    closed: bool,
}

impl WriterState {
    fn clear_index(&mut self) {
        self.index_entries.clear();
        self.browse_lru.clear();
    }

    fn index_insert(&mut self, key: CacheKey, bytes: u64) {
        self.index_entries.insert(key);
        if matches!(key, CacheKey::Browse(_)) {
            self.browse_lru.retain(|(entry, _)| *entry != key);
            self.browse_lru.push_back((key, bytes));
        }
    }

    fn mark_used(&mut self, key: CacheKey) {
        if let Some(at) = self.browse_lru.iter().position(|(entry, _)| *entry == key)
            && let Some(entry) = self.browse_lru.remove(at)
        {
            self.browse_lru.push_back(entry);
        }
    }

    fn index_remove(&mut self, key: CacheKey) {
        self.index_entries.remove(&key);
        if matches!(key, CacheKey::Browse(_)) {
            self.browse_lru.retain(|(entry, _)| *entry != key);
        }
    }

    /// Drops the least recently used browse entries past the count and size budgets,
    /// returning the keys whose files the caller deletes.
    fn evict_browse(&mut self) -> Vec<CacheKey> {
        let mut total: u64 = self.browse_lru.iter().map(|(_, bytes)| bytes).sum();
        let mut evicted = Vec::new();
        while self.browse_lru.len() > MAX_BROWSE_ENTRIES || total > MAX_BROWSE_BYTES {
            let Some((key, bytes)) = self.browse_lru.pop_front() else {
                break;
            };
            total = total.saturating_sub(bytes);
            self.index_entries.remove(&key);
            evicted.push(key);
        }
        evicted
    }

    fn latest_op(&self, key: CacheKey) -> Option<&PendingOp> {
        self.pending.get(&key).or_else(|| {
            self.in_flight
                .as_ref()
                .and_then(|(active, op)| (*active == key).then_some(op))
        })
    }

    fn has_non_guest_scope(&self) -> bool {
        self.index_scope
            .as_deref()
            .is_some_and(|existing| existing != CacheScope::guest().as_str())
            || self
                .pending
                .values()
                .chain(self.in_flight.iter().map(|(_, op)| op))
                .any(|op| op.scope().is_some_and(|scope| !scope.is_guest()))
    }
}

struct SharedCache {
    directory: PathBuf,
    state: Mutex<WriterState>,
    changed: Condvar,
    /// Serializes disk mutations and wipes so an in-flight write can never outlive a wipe.
    io_lock: Mutex<()>,
}

impl SharedCache {
    fn read(&self, scope: &CacheScope, key: CacheKey) -> (Option<u64>, RawEntry) {
        // The writer publishes whole files by rename. While it owns the lock,
        // read the last complete file without changing its index or removing it.
        let Ok(_io) = self.io_lock.try_lock() else {
            return (None, read_entry_bytes(&self.directory, scope, key, |_| {}));
        };
        let generation = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generation;
        let raw = read_entry_bytes(&self.directory, scope, key, remove_regular_file);
        (Some(generation), raw)
    }
}

pub(crate) struct PlaylistPress(Arc<OnceLock<Option<Page>>>);

impl PlaylistPress {
    /// Finish a decode already in progress, or let the click take over. The
    /// worker does all filesystem I/O before claiming the decode.
    pub(crate) fn finish(&self) -> Option<&Page> {
        self.0.get_or_init(|| None).as_ref()
    }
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
            state: Mutex::new(WriterState {
                busy: true,
                ..WriterState::default()
            }),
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

    /// Cheap in-memory check used by navigation to decide whether a route can hydrate
    /// from disk without touching the filesystem or blocking on `io_lock`.
    pub(crate) fn has_entry(&self, scope: &CacheScope, key: CacheKey) -> bool {
        let Some(shared) = &self.shared else {
            return false;
        };
        let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pending) = state.latest_op(key) {
            return pending.scope() == Some(scope);
        }
        state.index_loaded
            && state
                .index_scope
                .as_deref()
                .is_none_or(|marker| marker == scope.as_str())
            && state.index_entries.contains(&key)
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
            match read_scope_marker(&shared.directory, remove_regular_file) {
                Some(marker) => marker != scope.as_str(),
                None => dir_has_any_entries(&shared.directory),
            }
        };
        if disk_mismatch {
            self.wipe();
        }
    }

    pub(crate) fn load_page(&self, scope: &CacheScope, key: CacheKey) -> Option<Page> {
        self.revisit(scope, key, std::iter::empty(), None)
    }

    pub(crate) fn revisit<'a>(
        &self,
        scope: &CacheScope,
        key: CacheKey,
        history: impl Iterator<Item = &'a Page>,
        playlist: Option<Arc<str>>,
    ) -> Option<Page> {
        let shared = self.shared.as_ref()?;
        if let Some(cached) = self.pending_page(shared, scope, key) {
            return cached;
        }
        let (generation, raw) = shared.read(scope, key);
        // Always recheck the file and its scope. A previous visit can save the JSON
        // decode only while its source is still valid and the contents match.
        let raw = match raw {
            RawEntry::Bytes(bytes) if matches!(key, CacheKey::Browse(_)) => {
                let mut fingerprint = None;
                if let Some(prev) =
                    history
                        .filter_map(|page| page.disk_source.as_ref())
                        .find(|prev| {
                            prev.key == key
                                && &prev.scope == scope
                                && valid_timestamp(prev.saved_at)
                                && &prev.fingerprint
                                    == fingerprint.get_or_insert_with(|| digest(&[&bytes]))
                        })
                {
                    let hit = ReadOutcome::Hit {
                        data: (),
                        bytes,
                        saved_at: prev.saved_at,
                    };
                    record_read_outcome(shared, generation, scope, key, &hit);
                    let mut page = prev.page.clone();
                    page.disk_source = Some(prev.clone());
                    return Some(page);
                }
                RawEntry::Bytes(bytes)
            }
            other => other,
        };
        let outcome = decode_entry::<CachedPageData>(
            &shared.directory,
            Some(&shared.io_lock),
            scope,
            key,
            raw,
        );
        record_read_outcome(shared, generation, scope, key, &outcome);
        outcome.into_page(scope, key, playlist)
    }

    /// A cancelled press must not touch the disk index or evict a bad entry.
    pub(crate) fn prepare_playlist(
        &self,
        scope: CacheScope,
        key: CacheKey,
        playlist: Arc<str>,
    ) -> (PlaylistPress, impl Future<Output = ()> + use<>) {
        let directory = self.shared.as_ref().map(|cache| cache.directory.clone());
        let press = PlaylistPress(Arc::default());
        let slot = Arc::downgrade(&press.0);
        let read = async move {
            let Some(directory) = directory else { return };
            let raw = read_entry_bytes(&directory, &scope, key, |_| {});
            let Some(slot) = slot.upgrade() else { return };
            slot.get_or_init(|| {
                parse_entry(&scope, raw)
                    .ok()?
                    .into_page(&scope, key, Some(playlist))
            });
        };
        (press, read)
    }

    pub(crate) fn load_sidebar(&self, scope: &CacheScope) -> Option<CachedSidebar> {
        let shared = self.shared.as_ref()?;
        if let Some(cached) = self.pending_sidebar(shared, scope) {
            return cached;
        }
        let (generation, raw) = shared.read(scope, CacheKey::Sidebar);
        let outcome = decode_entry::<CachedSidebarData>(
            &shared.directory,
            Some(&shared.io_lock),
            scope,
            CacheKey::Sidebar,
            raw,
        );
        record_read_outcome(shared, generation, scope, CacheKey::Sidebar, &outcome);
        match outcome {
            ReadOutcome::Hit { data, .. } => Some(data.into_sidebar()),
            ReadOutcome::Miss | ReadOutcome::ScopeMismatch(_) => None,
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
        if scope.is_guest()
            && shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .has_non_guest_scope()
        {
            return;
        }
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
        if scope.is_guest()
            && shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .has_non_guest_scope()
        {
            return;
        }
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
    /// The directory is renamed away immediately and deleted on the background worker.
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
            state.index_loaded = true;
            state.index_scope = None;
            state.clear_index();
            shared.changed.notify_all();
        }
        let trash = {
            let _io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            detach_directory_for_wipe(&shared.directory)
        };
        if let Some(trash) = trash {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.trash.push_back(trash);
            shared.changed.notify_one();
        }
    }

    fn pending_page(
        &self,
        shared: &SharedCache,
        scope: &CacheScope,
        key: CacheKey,
    ) -> Option<Option<Page>> {
        let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        let page = match state.latest_op(key)? {
            PendingOp::WritePage {
                scope: pending_scope,
                page,
            } if pending_scope == scope => Arc::clone(page),
            PendingOp::WritePage { .. } | PendingOp::Remove => return Some(None),
            PendingOp::WriteSidebar { .. } => return None,
        };
        drop(state);
        // A pending read must strip the same action tokens as a disk read.
        let mut snapshot = (*page).clone().into_page();
        for item in snapshot.shelves.iter_mut().flat_map(|s| &mut s.items) {
            *item = CachedItem::from_item(item).into_item();
        }
        Some(Some(snapshot))
    }

    fn pending_sidebar(
        &self,
        shared: &SharedCache,
        scope: &CacheScope,
    ) -> Option<Option<CachedSidebar>> {
        let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        match state.latest_op(CacheKey::Sidebar) {
            Some(PendingOp::Remove) => Some(None),
            Some(PendingOp::WriteSidebar {
                scope: pending_scope,
                sidebar,
            }) => {
                if pending_scope == scope {
                    Some(Some((**sidebar).clone().into_sidebar()))
                } else {
                    Some(None)
                }
            }
            _ => None,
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
        while !state.pending.is_empty() || !state.trash.is_empty() || state.busy {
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
    match read_startup_entry::<CachedPageData>(directory, scope, key) {
        ReadOutcome::Hit { data, .. } => Some(data.into_page()),
        ReadOutcome::Miss | ReadOutcome::ScopeMismatch(_) => None,
    }
}

fn load_startup_sidebar_in(directory: &Path, scope: &CacheScope) -> Option<CachedSidebar> {
    match read_startup_entry::<CachedSidebarData>(directory, scope, CacheKey::Sidebar) {
        ReadOutcome::Hit { data, .. } => Some(data.into_sidebar()),
        ReadOutcome::Miss | ReadOutcome::ScopeMismatch(_) => None,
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

enum WorkerTask {
    RemoveTrash(PathBuf),
    Write {
        generation: u64,
        key: CacheKey,
        op: PendingOp,
    },
}

fn record_read_outcome<T>(
    shared: &SharedCache,
    generation: Option<u64>,
    scope: &CacheScope,
    key: CacheKey,
    outcome: &ReadOutcome<T>,
) {
    let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(generation) = generation else {
        // The writer was busy, so the index may already be ahead of what was read.
        if matches!(outcome, ReadOutcome::Hit { .. })
            && state.index_scope.as_deref() == Some(scope.as_str())
        {
            state.mark_used(key);
        }
        return;
    };
    if state.generation != generation || state.latest_op(key).is_some() {
        return;
    }
    match outcome {
        ReadOutcome::Hit { bytes, .. } => {
            if state.index_scope.as_deref() != Some(scope.as_str()) {
                state.index_scope = Some(scope.as_str().to_owned());
                state.clear_index();
            }
            // A read counts as a use, so a page visited every day outlives one seen once.
            state.index_insert(key, bytes.len() as u64);
        }
        ReadOutcome::Miss => {
            state.index_remove(key);
        }
        ReadOutcome::ScopeMismatch(actual) => {
            if state.index_scope.as_deref() != Some(actual.as_str()) {
                state.index_scope = Some(actual.clone());
                state.clear_index();
            }
        }
    }
}

/// The entries on disk with their sizes, oldest write first.
fn scan_directory(directory: &Path) -> (Option<String>, Vec<(CacheKey, u64)>) {
    if !validate_existing_dir(directory) {
        return (None, Vec::new());
    }
    let scope = read_scope_marker(directory, remove_regular_file);
    let mut entries = Vec::new();
    if let Ok(read_dir) = fs::read_dir(directory) {
        for entry in read_dir.flatten() {
            let Some(key) = entry.file_name().to_str().and_then(CacheKey::from_filename) else {
                continue;
            };
            if let Ok(meta) = fs::symlink_metadata(entry.path())
                && meta.file_type().is_file()
                && meta.len() as usize <= MAX_ENTRY_BYTES
            {
                entries.push((key, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)));
            }
        }
    }
    entries.sort_by_key(|(_, _, modified)| *modified);
    let entries = entries
        .into_iter()
        .map(|(key, bytes, _)| (key, bytes))
        .collect();
    (scope, entries)
}

fn remove_entries(directory: &Path, keys: &[CacheKey]) {
    for key in keys {
        remove_regular_file(&directory.join(&*key.filename()));
    }
}

fn run_writer(shared: &SharedCache) {
    {
        let _io = shared
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let should_scan = {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            !state.closed && state.generation == 0 && !state.index_loaded
        };
        if should_scan {
            let (scope, entries) = scan_directory(&shared.directory);
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.generation == 0 && !state.index_loaded {
                state.index_scope = scope;
                for (key, bytes) in entries {
                    state.index_insert(key, bytes);
                }
                state.index_loaded = true;
                let evicted = state.evict_browse();
                drop(state);
                remove_entries(&shared.directory, &evicted);
            }
        }
    }

    // A wipe that an earlier run didn't finish leaves its pages behind.
    for trash in shared
        .directory
        .parent()
        .into_iter()
        .flat_map(wiped_directories)
    {
        let _ = fs::remove_dir_all(trash);
    }

    loop {
        let task = {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(trash) = state.trash.pop_front() {
                    state.busy = true;
                    break WorkerTask::RemoveTrash(trash);
                }
                if let Some(key) = state.order.pop_front()
                    && let Some(op) = state.pending.remove(&key)
                {
                    state.in_flight = Some((key, op.clone()));
                    state.busy = true;
                    break WorkerTask::Write {
                        generation: state.generation,
                        key,
                        op,
                    };
                }
                state.in_flight = None;
                state.busy = false;
                shared.changed.notify_all();
                if state.closed {
                    return;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        let (generation, key, op) = match task {
            WorkerTask::RemoveTrash(trash) => {
                let _ = fs::remove_dir_all(&trash);
                continue;
            }
            WorkerTask::Write {
                generation,
                key,
                op,
            } => (generation, key, op),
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

        let mut trash_to_remove = None;
        {
            let io = shared
                .io_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let current_generation = shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .generation;
            let mut index_update = None;
            if current_generation == generation {
                match prepared {
                    PreparedWrite::Write { scope, bytes } => {
                        if ensure_cache_dir(&shared.directory).is_ok() {
                            let existing =
                                read_scope_marker(&shared.directory, remove_regular_file);
                            let scope_conflict = existing
                                .as_deref()
                                .is_some_and(|marker| marker != scope.as_str());
                            if scope_conflict && scope.is_guest() {
                                // Guest writes must never wipe or overwrite an account cache.
                                index_update = existing.map(IndexUpdate::KeepScope);
                            } else {
                                if scope_conflict {
                                    trash_to_remove = detach_directory_for_wipe(&shared.directory);
                                    let _ = ensure_cache_dir(&shared.directory);
                                }
                                let wrote_scope = existing.as_deref() == Some(scope.as_str())
                                    || write_private_file(
                                        &shared.directory,
                                        SCOPE_MARKER,
                                        scope.as_str().as_bytes(),
                                    )
                                    .is_ok();
                                let wrote_entry =
                                    write_private_file(&shared.directory, &key.filename(), &bytes)
                                        .is_ok();
                                if wrote_scope && wrote_entry {
                                    index_update = Some(IndexUpdate::Inserted {
                                        scope: scope.as_str().to_owned(),
                                        key,
                                        bytes: bytes.len() as u64,
                                        reset: scope_conflict,
                                    });
                                }
                            }
                        }
                    }
                    PreparedWrite::Remove => {
                        remove_regular_file(&shared.directory.join(&*key.filename()));
                        index_update = Some(IndexUpdate::Removed(key));
                    }
                }
            }
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.generation == generation
                && let Some(update) = index_update
            {
                match update {
                    IndexUpdate::KeepScope(existing) => {
                        if state.index_scope.as_deref() != Some(existing.as_str()) {
                            state.index_scope = Some(existing);
                            state.clear_index();
                        }
                        state.index_loaded = true;
                    }
                    IndexUpdate::Inserted {
                        scope,
                        key,
                        bytes,
                        reset,
                    } => {
                        if reset || state.index_scope.as_deref() != Some(scope.as_str()) {
                            state.index_scope = Some(scope);
                            state.clear_index();
                        }
                        state.index_insert(key, bytes);
                        state.index_loaded = true;
                        let evicted = state.evict_browse();
                        if !evicted.is_empty() {
                            // The io lock is still held, so no wipe can move the directory.
                            drop(state);
                            remove_entries(&shared.directory, &evicted);
                            state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                        }
                    }
                    IndexUpdate::Removed(key) => {
                        state.index_remove(key);
                    }
                }
            }
            // Whoever `flush` wakes must find the cache free to read.
            drop(io);
            state.in_flight = None;
            state.busy = false;
            if state.pending.is_empty() && state.trash.is_empty() {
                shared.changed.notify_all();
            }
        }
        if let Some(trash) = trash_to_remove {
            let _ = fs::remove_dir_all(&trash);
        }
    }
}

enum IndexUpdate {
    KeepScope(String),
    Inserted {
        scope: String,
        key: CacheKey,
        bytes: u64,
        reset: bool,
    },
    Removed(CacheKey),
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

/// The original disk response, before the UI replays edits and ratings.
#[derive(Debug)]
pub(crate) struct BrowseSource {
    key: CacheKey,
    scope: CacheScope,
    fingerprint: Vec<u8>,
    saved_at: u64,
    page: Page,
}

fn valid_timestamp(saved_at: u64) -> bool {
    let now = now_unix_secs();
    saved_at <= now.saturating_add(MAX_FUTURE_SKEW_SECS)
        && now.saturating_sub(saved_at) <= MAX_AGE.as_secs()
}

enum ReadOutcome<T> {
    Hit {
        data: T,
        bytes: Vec<u8>,
        saved_at: u64,
    },
    Miss,
    ScopeMismatch(String),
}

impl ReadOutcome<CachedPageData> {
    fn into_page(
        self,
        scope: &CacheScope,
        key: CacheKey,
        playlist: Option<Arc<str>>,
    ) -> Option<Page> {
        let ReadOutcome::Hit {
            data,
            bytes,
            saved_at,
        } = self
        else {
            return None;
        };
        // A retry may have read a replacement. Identify only the bytes we decoded.
        let fingerprint = matches!(key, CacheKey::Browse(_)).then(|| digest(&[&bytes]));
        drop(bytes);
        let mut page = data.into_page();
        // Assign positions before sharing the songs. Doing this during layout
        // would copy every track, even when the disk page is unchanged.
        if let Some(id) = playlist
            && let [shelf] = page.shelves.as_mut_slice()
            && shelf.layout == ShelfLayout::Songs
        {
            for (row, item) in shelf.items.iter_mut().enumerate() {
                item.set_playlist_row(&id, row);
            }
        }
        page.disk_source = fingerprint.map(|fingerprint| {
            Arc::new(BrowseSource {
                key,
                scope: scope.clone(),
                fingerprint,
                saved_at,
                page: page.clone(),
            })
        });
        Some(page)
    }
}

enum RawEntry {
    Bytes(Vec<u8>),
    Miss,
    ScopeMismatch(String),
}

fn read_entry_bytes(
    directory: &Path,
    expected_scope: &CacheScope,
    key: CacheKey,
    reject: fn(&Path),
) -> RawEntry {
    if !validate_existing_dir(directory) {
        return RawEntry::Miss;
    }
    if let Some(marker) = read_scope_marker(directory, reject)
        && marker != expected_scope.as_str()
    {
        return RawEntry::ScopeMismatch(marker);
    }
    let path = directory.join(&*key.filename());
    match read_private_file(&path, MAX_ENTRY_BYTES, reject) {
        Some(bytes) => RawEntry::Bytes(bytes),
        None => RawEntry::Miss,
    }
}

fn decode_entry<T: for<'de> Deserialize<'de>>(
    directory: &Path,
    io_lock: Option<&Mutex<()>>,
    scope: &CacheScope,
    key: CacheKey,
    raw: RawEntry,
) -> ReadOutcome<T> {
    let invalid = match parse_entry(scope, raw) {
        Ok(outcome) => return outcome,
        Err(invalid) => invalid,
    };

    // A refresh can finish during decoding. Only the cache owner may evict
    // the original file. Startup has no writer lock and stays read-only.
    let current = {
        let guard = io_lock.and_then(|lock| lock.try_lock().ok());
        let current = read_entry_bytes(directory, scope, key, |_| {});
        if matches!(&current, RawEntry::Bytes(bytes) if bytes == &invalid) {
            if guard.is_some() {
                remove_regular_file(&directory.join(&*key.filename()));
            }
            return ReadOutcome::Miss;
        }
        current
    };
    parse_entry(scope, current).unwrap_or(ReadOutcome::Miss)
}

/// Return the rejected bytes so a late decode can't evict a newer file.
fn parse_entry<T: for<'de> Deserialize<'de>>(
    expected_scope: &CacheScope,
    raw: RawEntry,
) -> Result<ReadOutcome<T>, Vec<u8>> {
    let bytes = match raw {
        RawEntry::Bytes(bytes) => bytes,
        RawEntry::Miss => return Ok(ReadOutcome::Miss),
        RawEntry::ScopeMismatch(marker) => return Ok(ReadOutcome::ScopeMismatch(marker)),
    };
    let Ok(envelope) = serde_json::from_slice::<CacheEnvelope<T>>(&bytes) else {
        return Err(bytes);
    };
    if envelope.schema_version != SCHEMA_VERSION {
        return Err(bytes);
    }
    if envelope.scope != expected_scope.as_str() {
        return Ok(ReadOutcome::ScopeMismatch(envelope.scope));
    }
    if !valid_timestamp(envelope.saved_at_secs) {
        return Err(bytes);
    }
    Ok(ReadOutcome::Hit {
        data: envelope.payload,
        bytes,
        saved_at: envelope.saved_at_secs,
    })
}

fn read_startup_entry<T: for<'de> Deserialize<'de>>(
    directory: &Path,
    scope: &CacheScope,
    key: CacheKey,
) -> ReadOutcome<T> {
    let raw = read_entry_bytes(directory, scope, key, |_| {});
    decode_entry(directory, None, scope, key, raw)
}

fn read_scope_marker(directory: &Path, reject: fn(&Path)) -> Option<String> {
    if !validate_existing_dir(directory) {
        return None;
    }
    let path = directory.join(SCOPE_MARKER);
    let bytes = read_private_file(&path, 256, reject)?;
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

fn read_private_file(path: &Path, max_bytes: usize, reject: fn(&Path)) -> Option<Vec<u8>> {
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
            reject(path);
            return None;
        }
    }
    if metadata.len() as usize > max_bytes {
        reject(path);
        return None;
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(max_bytes));
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.len() > max_bytes {
        reject(path);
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

fn wiped_directories(parent: &Path) -> Vec<PathBuf> {
    fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(WIPED_PREFIX)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
        .collect()
}

fn detach_directory_for_wipe(directory: &Path) -> Option<PathBuf> {
    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return None;
    };
    // Never follow a symlink planted at the cache directory path.
    if !metadata.file_type().is_dir() {
        return None;
    }
    #[cfg(unix)]
    if metadata.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    if let Some(parent) = directory.parent() {
        let seq = WIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let trash = parent.join(format!("{WIPED_PREFIX}{}-{seq}", std::process::id()));
        if fs::rename(directory, &trash).is_ok() {
            return Some(trash);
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
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        BrowseChoice, BrowseLink, CardAction, CardControls, ChartMovement, ChartRank, Collection,
        CollectionDetails, CreditRun, Item, LibraryFilters, Page, PageHeader, Rating, Shelf,
        ShelfLayout, ShelfMore, ShelfThumbnail, Track,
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
                wide_thumbnail: true,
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
                link: Some(BrowseLink::new("UCartist", "Daft Punk")),
                title: "Quick picks".into(),
                thumbnail: Some(ShelfThumbnail {
                    url: "https://lh3.googleusercontent.com/avatar=w64-h64".into(),
                    circle: true,
                }),
                items: vec![
                    Item::from(sample_track("00000000001", "One More Time")),
                    Item::from(sample_collection("VLPLmix", "Night Drive")),
                    Item::from(BrowseLink::new("FEmusic_moods_and_genres", "Chill")),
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
                items: vec![Item::from(sample_collection("VLPL1", "Favorites"))],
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
                banner: None,
                artist: vec![CreditRun::Plain("Auto playlist".into())],
                artist_thumbnail: None,
                owner: "You".into(),
                owner_link: None,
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
                recommendations: None,
                description_links: Vec::new(),
            }),
            shelves: vec![Shelf {
                title: String::new(),
                layout: ShelfLayout::Songs,
                items: vec![Item::from(sample_track("00000000002", "Aerodynamic"))],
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
            Some(liked.shelves.len()),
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
        assert_eq!(loaded_home.shelves[0].link, home.shelves[0].link);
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
        let raw = fs::read_to_string(pages_dir.join(&*CacheKey::Home.filename())).unwrap();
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
        assert!(loaded_liked.saved_without_rest, "More songs were loaded");
        assert!(!loaded_home.saved_without_rest);

        let loaded_sidebar = reloaded.load_sidebar(&scope).unwrap();
        assert!(loaded_sidebar.has_saved_episodes);
        assert_eq!(loaded_sidebar.playlists.len(), 1);
        assert_eq!(loaded_sidebar.playlists[0].title, "Road Trip");
        assert!(loaded_sidebar.playlists[0].details.pinned);

        #[cfg(unix)]
        {
            let dir_mode = fs::symlink_metadata(&pages_dir).unwrap().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = fs::symlink_metadata(pages_dir.join(&*CacheKey::Home.filename()))
                .unwrap()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn passive_mismatched_reads_and_guest_writes_preserve_account_cache() {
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
        assert!(pages_dir.join(&*CacheKey::Home.filename()).is_file());
        assert!(pages_dir.join(&*CacheKey::Sidebar.filename()).is_file());

        // Passive reads under another account or guest scope must miss without wiping.
        assert!(!cache.has_entry(&account_b, CacheKey::Home));
        assert!(!cache.has_entry(&guest, CacheKey::Home));
        assert!(cache.load_page(&account_b, CacheKey::Home).is_none());
        assert!(cache.load_sidebar(&account_b).is_none());
        assert!(cache.load_page(&guest, CacheKey::Home).is_none());
        assert!(cache.load_sidebar(&guest).is_none());
        assert!(pages_dir.join(&*CacheKey::Home.filename()).is_file());
        assert!(pages_dir.join(&*CacheKey::Sidebar.filename()).is_file());

        // Guest writes (e.g. offline RestoreFailed or --guest) must not wipe or overwrite
        // the saved account's cache.
        let mut guest_home = sample_home_page();
        guest_home.title = "Guest Home".into();
        cache.save_page(guest.clone(), CacheKey::Home, &guest_home, None);
        cache.flush();
        assert_eq!(
            cache.load_page(&account_a, CacheKey::Home).unwrap().title,
            "Home"
        );
        assert!(cache.load_sidebar(&account_a).is_some());

        // Even from a fresh PageCache instance before startup scan completes, guest writes
        // must not overwrite Account A on disk.
        let fresh = PageCache::open_in(pages_dir.clone());
        fresh.save_page(guest.clone(), CacheKey::Home, &guest_home, None);
        fresh.flush();
        assert_eq!(
            fresh.load_page(&account_a, CacheKey::Home).unwrap().title,
            "Home"
        );

        // Explicit account switch wipes Account A and lets Account B write cleanly.
        fresh.ensure_scope(&account_b);
        fresh.flush();
        assert!(!pages_dir.exists());
        fresh.save_page(account_b.clone(), CacheKey::Home, &sample_home_page(), None);
        fresh.flush();
        assert!(fresh.load_page(&account_b, CacheKey::Home).is_some());

        // Explicit sign-out wipe clears Account B and allows guest caching again.
        fresh.wipe();
        fresh.flush();
        assert!(!pages_dir.exists());
        fresh.save_page(guest.clone(), CacheKey::Home, &guest_home, None);
        fresh.flush();
        assert_eq!(
            fresh.load_page(&guest, CacheKey::Home).unwrap().title,
            "Guest Home"
        );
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
        assert!(pages_dir.join(&*CacheKey::Home.filename()).is_file());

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
    fn a_late_read_reuses_only_the_valid_replacement_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let pages = dir.path().join("pages");
        let cache = PageCache::open_in(pages.clone());
        let scope = CacheScope::guest();
        let key = CacheKey::browse_id("VLPLretry");
        let broken = b"{incomplete";
        ensure_cache_dir(&pages).unwrap();
        write_private_file(&pages, &key.filename(), broken).unwrap();
        let old = read_entry_bytes(&pages, &scope, key, remove_regular_file);

        cache.save_page(scope.clone(), key, &playlist_page("Fresh"), None);
        cache.flush();
        let shared = cache.shared.as_ref().unwrap();
        let result =
            decode_entry::<CachedPageData>(&pages, Some(&shared.io_lock), &scope, key, old);
        let page = result.into_page(&scope, key, None).unwrap();
        assert_eq!(page.title, "Fresh");
        assert!(cache.load_page(&scope, key).is_some());

        write_private_file(&pages, &key.filename(), broken).unwrap();
        let reopened = cache.revisit(&scope, key, [&page].into_iter(), None);
        assert!(reopened.is_none());
    }

    #[test]
    fn corrupt_json_version_mismatch_and_expired_entries_recover_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        ensure_cache_dir(&pages_dir).unwrap();
        let scope = CacheScope::guest();
        write_private_file(&pages_dir, SCOPE_MARKER, scope.as_str().as_bytes()).unwrap();

        let cache = PageCache::open_in(pages_dir.clone());
        cache.flush();

        // 1. Corrupt JSON
        let home_path = pages_dir.join(&*CacheKey::Home.filename());
        write_private_file(&pages_dir, &CacheKey::Home.filename(), b"{not valid json").unwrap();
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
        write_private_file(&pages_dir, &CacheKey::Home.filename(), &bad_version).unwrap();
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
        write_private_file(&pages_dir, &CacheKey::Home.filename(), &expired).unwrap();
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
                .join(&*CacheKey::Library(Section::Landing).filename())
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
        assert!(!pages_dir.join(&*CacheKey::Home.filename()).exists());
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
        symlink(&target_file, real_pages.join(&*CacheKey::Home.filename())).unwrap();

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
        let shared = cache.shared.as_ref().unwrap();
        let writing = shared.io_lock.lock().unwrap();
        cache.save_page(scope.clone(), CacheKey::Home, &multi, Some(1));
        let queued = cache
            .pending_page(shared, &scope, CacheKey::Home)
            .flatten()
            .unwrap();
        drop(writing);
        cache.flush();
        let saved = cache.load_page(&scope, CacheKey::Home).unwrap();
        for page in [queued, saved] {
            assert_eq!(page.shelves.len(), 1);
            assert_eq!(page.shelves[0].title, "Quick picks");
            assert!(page.saved_without_rest);
            let track = page.shelves[0].items[0].playable_track().unwrap();
            assert_eq!(track.details.rating, Some(Rating::Like));
            assert!(track.details.add_library.is_none());
            assert!(track.details.set_video_id.is_none());
        }

        // An oversized payload (> 4 MiB) is skipped and clears any stale copy on disk.
        let mut huge = sample_home_page();
        huge.description = "x".repeat(MAX_ENTRY_BYTES + 1024);
        cache.save_page(scope.clone(), CacheKey::Home, &huge, None);
        cache.flush();
        assert!(!pages_dir.join(&*CacheKey::Home.filename()).exists());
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
    fn startup_reads_are_read_only_on_scope_mismatch_or_corrupt_data() {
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
        assert!(pages_dir.join(&*CacheKey::Home.filename()).is_file());
        assert!(pages_dir.join(&*CacheKey::Sidebar.filename()).is_file());
        assert!(load_startup_page_in(&pages_dir, &account_a, CacheKey::Home).is_some());
        assert!(load_startup_sidebar_in(&pages_dir, &account_a).is_some());

        let path = pages_dir.join(&*CacheKey::Home.filename());
        write_private_file(&pages_dir, &CacheKey::Home.filename(), b"{incomplete").unwrap();
        assert!(load_startup_page_in(&pages_dir, &account_a, CacheKey::Home).is_none());
        assert!(
            path.is_file(),
            "startup must leave eviction to the cache owner"
        );
    }

    #[test]
    fn round_trip_preserves_visible_runs_for_linked_and_unlinked_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("credits-user");

        let linked_item = crate::catalog::parse_item(&json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": {"videoId": "00000000011"},
                "flexColumns": [
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Harder Better"}]}}},
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                        {"text": "Song"},
                        {"text": " • "},
                        {"text": "Daft Punk", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCdaftpunk01"}}},
                        {"text": " • "},
                        {"text": "Discovery", "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_disc"}}},
                        {"text": " • 120M plays"}
                    ]}}}
                ]
            }
        }))
        .unwrap();
        let unlinked_item = crate::catalog::parse_item(&json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": {"videoId": "00000000012"},
                "flexColumns": [
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Plain Song"}]}}},
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                        {"text": "Video • Indie Artist • 4M views"}
                    ]}}}
                ]
            }
        }))
        .unwrap();
        let plain_artist_only = crate::catalog::parse_item(&json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": {"videoId": "00000000013"},
                "flexColumns": [
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Minimal Song"}]}}},
                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Solo Artist"}]}}}
                ]
            }
        }))
        .unwrap();

        let page = Page {
            title: "Home".into(),
            shelves: vec![Shelf {
                title: "Quick picks".into(),
                layout: ShelfLayout::Songs,
                items: vec![linked_item, unlinked_item, plain_artist_only],
                ..Default::default()
            }],
            ..Default::default()
        };

        let cache = PageCache::open_in(pages_dir.clone());
        cache.save_page(scope.clone(), CacheKey::Home, &page, None);
        cache.flush();

        let reloaded = PageCache::open_in(pages_dir);
        let loaded = reloaded.load_page(&scope, CacheKey::Home).unwrap();
        let runs_text = |item: &Item| -> String {
            let Item::Track(track) = item else {
                panic!("expected track");
            };
            let runs = track.visible_runs();
            assert!(!runs.is_empty(), "subtitle must never be blank");
            runs.iter().map(CreditRun::label).collect()
        };
        assert_eq!(
            runs_text(&loaded.shelves[0].items[0]),
            "Song • Daft Punk • Discovery • 120M plays"
        );
        let Item::Track(linked) = &loaded.shelves[0].items[0] else {
            panic!("expected linked track");
        };
        assert!(
            linked
                .visible_runs()
                .iter()
                .any(|run| run.link().is_some_and(|link| link.id == "UCdaftpunk01"))
        );
        assert!(
            linked
                .visible_runs()
                .iter()
                .any(|run| run.link().is_some_and(|link| link.id == "MPREb_disc"))
        );
        assert_eq!(
            runs_text(&loaded.shelves[0].items[1]),
            "Video • Indie Artist • 4M views"
        );
        assert_eq!(runs_text(&loaded.shelves[0].items[2]), "Solo Artist");
    }

    #[test]
    fn has_entry_checks_in_memory_index_without_blocking_on_io_lock() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("index-user");
        let other = CacheScope::for_identity("other-user");

        let cache = PageCache::open_in(pages_dir.clone());
        cache.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.flush();

        // Reload in a fresh PageCache, wait for startup scan, then hold `io_lock` on this
        // thread: `has_entry` would deadlock if it tried to acquire `io_lock`.
        let reloaded = PageCache::open_in(pages_dir);
        reloaded.flush();
        let shared = reloaded.shared.as_ref().unwrap();
        let _hold_io = shared.io_lock.lock().unwrap();
        assert!(reloaded.has_entry(&scope, CacheKey::Home));
        assert!(!reloaded.has_entry(&scope, CacheKey::Library(Section::Liked)));
        assert!(!reloaded.has_entry(&other, CacheKey::Home));
    }

    #[test]
    fn wipe_detaches_directory_and_offloads_trash_removal_to_worker() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("wipe-trash-user");

        let cache = PageCache::open_in(pages_dir.clone());
        cache.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.flush();
        assert!(cache.has_entry(&scope, CacheKey::Home));

        cache.wipe();
        // Cache directory is immediately detached and index is cleared.
        assert!(!pages_dir.exists());
        assert!(!cache.has_entry(&scope, CacheKey::Home));

        // Background worker removes the detached trash directory.
        cache.flush();
        let remaining: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert!(
            remaining.is_empty(),
            "expected no leftover wipe trash directories, found {remaining:?}"
        );
    }

    #[test]
    fn pages_left_by_an_unfinished_wipe_are_removed_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let left_behind = dir.path().join(".pages-wipe-1-0");
        fs::create_dir(&left_behind).unwrap();
        fs::write(left_behind.join("home.json"), "{}").unwrap();
        let artwork = dir.path().join("artwork");
        fs::create_dir(&artwork).unwrap();

        PageCache::open_in(dir.path().join("pages")).flush();

        assert!(!left_behind.exists());
        assert!(artwork.exists());
    }

    fn playlist_page(title: &str) -> Page {
        let mut page = sample_liked_page();
        page.title = title.into();
        page
    }

    fn browse_link(id: &str, params: Option<&str>, country: Option<&str>) -> BrowseLink {
        BrowseLink {
            params: params.map(Into::into),
            chart_country: country.map(Into::into),
            ..BrowseLink::new(id, "Ignored title")
        }
    }

    #[test]
    fn opening_cached_pages_does_not_wait_for_an_unrelated_write() {
        let dir = tempfile::tempdir().unwrap();
        let pages = dir.path().join("pages");
        let cache = PageCache::open_in(pages.clone());
        let scope = CacheScope::for_identity("listener");
        let key = CacheKey::browse_id("VLPLsaved");
        cache.save_page(scope.clone(), key, &playlist_page("Saved"), None);
        cache.save_sidebar(
            scope.clone(),
            &[sample_collection("VLPLsaved", "Saved")],
            false,
        );
        cache.flush();
        let corrupt = pages.join(&*CacheKey::Explore.filename());
        write_private_file(&pages, &CacheKey::Explore.filename(), b"{incomplete").unwrap();

        let (done, finished) = std::sync::mpsc::channel();
        thread::scope(|threads| {
            let lock = cache.shared.as_ref().unwrap().io_lock.lock().unwrap();
            threads.spawn(|| {
                assert!(cache.load_page(&CacheScope::guest(), key).is_none());
                assert_eq!(cache.load_page(&scope, key).unwrap().title, "Saved");
                assert_eq!(
                    cache.load_sidebar(&scope).unwrap().playlists[0].title,
                    "Saved"
                );
                assert!(cache.load_page(&scope, CacheKey::Explore).is_none());
                done.send(()).unwrap();
            });
            let read = finished.recv_timeout(Duration::from_secs(3));
            drop(lock);
            read.expect("cache reads waited for the writer");
        });
        assert!(
            corrupt.exists(),
            "a concurrent read must not evict the file"
        );
        assert!(cache.load_page(&scope, CacheKey::Explore).is_none());
        assert!(!corrupt.exists());
    }

    #[test]
    fn pressing_a_playlist_does_not_evict_the_file_before_the_click() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("pages");
        let cache = PageCache::open_in(dir.clone());
        let scope = CacheScope::guest();
        let key = CacheKey::browse_id("VLPLpressed");
        cache.save_page(scope.clone(), key, &playlist_page("Before"), None);
        cache.flush();
        let path = dir.join(&*key.filename());
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_ENTRY_BYTES as u64 + 1)
            .unwrap();

        let (press, read) = cache.prepare_playlist(scope.clone(), key, "VLPLpressed".into());
        gpui::block_on(read);
        assert!(press.finish().is_none());
        assert!(path.exists(), "pressing a card must not change the cache");
        assert!(cache.load_page(&scope, key).is_none());
        assert!(!path.exists());
    }

    #[test]
    fn reopening_a_playlist_uses_the_current_file_even_with_an_edit_in_back_history() {
        let dir = tempfile::tempdir().unwrap();
        let cache = PageCache::open_in(dir.path().join("pages"));
        let owner = CacheScope::for_identity("owner");
        let key = CacheKey::browse_id("VLPLvisit");
        cache.save_page(owner.clone(), key, &playlist_page("First"), None);
        cache.flush();

        let mut previous = cache.load_page(&owner, key).unwrap();
        previous.shelves[0].items.clear();
        let reopen = |scope: &CacheScope| {
            cache.revisit(
                scope,
                key,
                [&previous].into_iter(),
                Some("VLPLvisit".into()),
            )
        };
        let restored = reopen(&owner).unwrap();
        assert_eq!(restored.shelves[0].items[0].title(), "Aerodynamic");
        assert!(reopen(&CacheScope::guest()).is_none());

        cache.save_page(owner.clone(), key, &playlist_page("Later"), None);
        cache.flush();
        assert_eq!(reopen(&owner).unwrap().title, "Later");

        cache.invalidate(key);
        cache.flush();
        assert!(reopen(&owner).is_none());
    }

    #[test]
    fn browse_keys_name_one_view_and_survive_a_directory_scan() {
        let playlist = CacheKey::browse(&browse_link("VLPLone", None, None));
        assert_eq!(playlist, CacheKey::browse_id("VLPLone"));
        assert_eq!(
            playlist,
            CacheKey::browse(&BrowseLink::new("VLPLone", "Renamed")),
            "the title is display text, not part of the page"
        );
        let views = [
            CacheKey::browse(&browse_link("VLPLtwo", None, None)),
            CacheKey::browse(&browse_link("FEmusic_charts", Some("sp"), None)),
            CacheKey::browse(&browse_link("FEmusic_charts", None, Some("sp"))),
            CacheKey::browse(&browse_link("FEmusic_charts", Some("sp"), Some("US"))),
            CacheKey::browse(&browse_link("FEmusic_charts", Some("sp"), Some("ZZ"))),
        ];
        let distinct: HashSet<_> = views.iter().chain([&playlist]).collect();
        assert_eq!(distinct.len(), views.len() + 1);
        for key in views.into_iter().chain([playlist, CacheKey::Explore]) {
            let name = key.filename();
            assert!(
                !name.contains(['/', '\\']),
                "{name} must stay inside the cache directory"
            );
            assert_eq!(CacheKey::from_filename(&name), Some(key));
        }
        for stray in [
            "browse-.json",
            "browse-XYZ.json",
            "browse-00.json",
            "../browse-0.json",
        ] {
            assert_eq!(CacheKey::from_filename(stray), None, "{stray}");
        }
    }

    #[test]
    fn browse_pages_round_trip_header_buttons_and_respect_account_scope() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let owner = CacheScope::for_identity("browse-owner");
        let other = CacheScope::for_identity("browse-other");
        let key = CacheKey::browse_id("UCartist");
        let target = |playlist: &str| {
            PlaylistTarget::from_navigation(&json!({"watchPlaylistEndpoint": {
                "playlistId": playlist,
                "params": "wAEB"
            }}))
            .map(Arc::new)
        };
        let mut artist = playlist_page("Artist");
        let header = artist.header.as_mut().unwrap();
        header.shuffle = target("RDAOartist");
        header.mix = target("RDEMartist");
        header.subscribed = Some(true);

        let cache = PageCache::open_in(pages_dir.clone());
        cache.save_page(owner.clone(), key, &artist, None);
        cache.save_page(owner.clone(), CacheKey::Explore, &sample_home_page(), None);
        cache.flush();

        let reloaded = PageCache::open_in(pages_dir);
        reloaded.flush();
        assert!(reloaded.has_entry(&owner, key));
        assert!(reloaded.has_entry(&owner, CacheKey::Explore));
        let restored = reloaded.load_page(&owner, key).unwrap();
        let header = restored.header.unwrap();
        assert_eq!(header.shuffle, target("RDAOartist"));
        assert_eq!(header.mix, target("RDEMartist"));
        assert_eq!(header.subscribed, Some(true));
        assert_eq!(
            reloaded.load_page(&owner, CacheKey::Explore).unwrap().title,
            "Home"
        );

        // Another account never sees the page, and taking over the cache wipes it.
        assert!(reloaded.load_page(&other, key).is_none());
        assert!(!reloaded.has_entry(&other, key));
        reloaded.ensure_scope(&other);
        assert!(reloaded.load_page(&owner, key).is_none());
    }

    #[test]
    fn browse_entries_past_the_budget_evict_the_least_recently_used() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("lru-user");
        let key = |index: usize| CacheKey::browse_id(&format!("VLPL{index}"));
        let cache = PageCache::open_in(pages_dir.clone());
        for index in 0..MAX_BROWSE_ENTRIES {
            cache.save_page(scope.clone(), key(index), &playlist_page("Playlist"), None);
            cache.flush();
        }
        // Reading the two oldest entries, one of them during a write, makes the third the next to go.
        let writing = cache.shared.as_ref().unwrap().io_lock.lock().unwrap();
        assert!(cache.load_page(&scope, key(0)).is_some());
        drop(writing);
        assert!(cache.load_page(&scope, key(1)).is_some());
        cache.save_page(
            scope.clone(),
            key(MAX_BROWSE_ENTRIES),
            &playlist_page("New"),
            None,
        );
        cache.flush();
        assert!(cache.has_entry(&scope, key(0)));
        assert!(cache.has_entry(&scope, key(1)));
        assert!(!cache.has_entry(&scope, key(2)));
        assert!(!pages_dir.join(&*key(2).filename()).exists());
        assert!(cache.has_entry(&scope, key(MAX_BROWSE_ENTRIES)));

        // Home, Explore, Library and the sidebar never count against the browse budget.
        cache.save_page(scope.clone(), CacheKey::Home, &sample_home_page(), None);
        cache.save_page(scope.clone(), CacheKey::Explore, &sample_home_page(), None);
        cache.flush();
        assert!(cache.has_entry(&scope, key(3)));
        drop(cache);

        // After a restart the oldest write goes first. The reads above left key 0 unwritten;
        // the app rewrites every page it opens once the page revalidates.
        // Windows can give pages saved close together the same time, so set it.
        fs::File::options()
            .write(true)
            .open(pages_dir.join(&*key(0).filename()))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        let reloaded = PageCache::open_in(pages_dir.clone());
        reloaded.flush();
        let newer = key(MAX_BROWSE_ENTRIES + 1);
        reloaded.save_page(scope.clone(), newer, &playlist_page("Newer"), None);
        reloaded.flush();
        assert!(!reloaded.has_entry(&scope, key(0)));
        assert!(!pages_dir.join(&*key(0).filename()).exists());
        assert!(reloaded.has_entry(&scope, key(3)));
        let browse_files = fs::read_dir(&pages_dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(BROWSE_PREFIX)
            })
            .count();
        assert_eq!(browse_files, MAX_BROWSE_ENTRIES);
        assert!(reloaded.has_entry(&scope, CacheKey::Home));
        assert!(reloaded.has_entry(&scope, CacheKey::Explore));
    }

    #[test]
    fn browse_eviction_keeps_total_size_under_budget() {
        let mut state = WriterState::default();
        let big = MAX_BROWSE_BYTES / 3 + 1;
        for index in 0..3 {
            state.index_insert(CacheKey::browse_id(&format!("MPRE{index}")), big);
        }
        state.index_insert(CacheKey::Home, MAX_BROWSE_BYTES);
        assert_eq!(state.evict_browse(), [CacheKey::browse_id("MPRE0")]);
        assert!(state.index_entries.contains(&CacheKey::Home));
        assert!(state.evict_browse().is_empty());
    }

    #[test]
    fn saved_pages_keep_their_sort_and_filter_controls_without_their_tokens() {
        let choices = |labels: [&str; 2]| {
            labels.map(|label| SortChoice {
                label: label.into(),
                selected: label == labels[0],
                reload: crate::catalog::Continuation::from_response(
                    "secret-reload-token",
                    &Value::Null,
                    None,
                )
                .ok(),
            })
        };
        let mut page = playlist_page("Public playlist");
        page.playlist_sort = choices(["Default ordering", "Title"]).into();
        page.library = Some(LibraryFilters {
            sort: choices(["Recently saved", "A to Z"]).into(),
            reload_chips: choices(["Albums", "Singles & EPs"]).into(),
            ..Default::default()
        });
        page.podcast = Some(PodcastFilters {
            chips: choices(["Unplayed", "Downloaded"]).into(),
            empty: Some("No episodes".into()),
            reload: None,
        });
        let raw = serde_json::to_string(&CachedPageData::from_page(&page, None)).unwrap();
        assert!(!raw.contains("secret-reload-token"));

        // Versions before these controls were saved wrote shorter entries, which still open.
        let mut older: Value = serde_json::from_str(&raw).unwrap();
        older.as_array_mut().unwrap().truncate(12);
        older[11].as_array_mut().unwrap().truncate(3);
        let older: CachedPageData = serde_json::from_value(older).unwrap();
        assert_eq!(older.into_page().title, "Public playlist");

        let saved: CachedPageData = serde_json::from_str(&raw).unwrap();
        let restored = saved.into_page();
        let library = restored.library.unwrap();
        let podcast = restored.podcast.unwrap();
        assert_eq!(podcast.empty.as_deref(), Some("No episodes"));
        for (controls, labels) in [
            (restored.playlist_sort, ["Default ordering", "Title"]),
            (library.sort, ["Recently saved", "A to Z"]),
            (library.reload_chips, ["Albums", "Singles & EPs"]),
            (podcast.chips, ["Unplayed", "Downloaded"]),
        ] {
            assert!(controls.iter().all(|choice| choice.reload.is_none()));
            let controls: Vec<_> = controls
                .iter()
                .map(|choice| (choice.label.as_str(), choice.selected))
                .collect();
            assert_eq!(controls, [(labels[0], true), (labels[1], false)]);
        }
    }

    #[test]
    #[ignore = "measures caller-thread cache cost for a 100-song playlist; run with --release"]
    fn browse_page_cache_latency() {
        let dir = tempfile::tempdir().unwrap();
        let pages_dir = dir.path().join("pages");
        let scope = CacheScope::for_identity("latency-user");
        let key = CacheKey::browse_id("VLPLlatency");
        let mut page = playlist_page("Latency");
        page.shelves[0].items = (0..100)
            .map(|index| Item::from(sample_track(&format!("{index:011}"), "A song title")))
            .collect();
        let cache = PageCache::open_in(pages_dir.clone());
        let start = std::time::Instant::now();
        for _ in 0..20 {
            cache.save_page(scope.clone(), key, &page, None);
        }
        let save = start.elapsed().as_secs_f64() * 1000. / 20.;
        cache.flush();
        let bytes = fs::metadata(pages_dir.join(&*key.filename()))
            .unwrap()
            .len();
        let mut reads = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            assert!(cache.load_page(&scope, key).is_some());
            reads.push(start.elapsed().as_secs_f64() * 1000.);
        }
        reads.sort_by(f64::total_cmp);
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            assert!(cache.has_entry(&scope, key));
        }
        let lookup = start.elapsed().as_secs_f64() * 1_000_000. / 1000.;
        println!(
            "100-song playlist entry: {bytes} bytes; save (caller thread) {save:.3} ms; \
             load median {:.3} ms, worst {:.3} ms; has_entry {lookup:.2} us",
            reads[reads.len() / 2],
            reads[reads.len() - 1],
        );
    }
}
