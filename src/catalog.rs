mod credits;
use crate::auth::{self, Session};
use anyhow::{Context, Result, bail, ensure};
pub(crate) use credits::{CreditRun, Credits};
use reqwest::{blocking::Client, header::HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::Read,
    num::NonZeroUsize,
    sync::{Arc, LazyLock, OnceLock},
    time::Duration,
};

pub(crate) const ORIGIN: &str = "https://music.youtube.com";
const CLIENT_VERSION: &str = "1.20261014.01.00";
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const SECONDARY_SECTIONS: &str =
    "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer";

/// A client builder for YouTube's hosts. Their requests share one HTTP/2 connection per
/// host, which sleep or a network change can leave silently dead. Pinging it while
/// requests wait closes a dead one within 15 s, so the next request opens a fresh
/// connection instead of timing out on the dead one too.
pub(crate) fn client_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::Client::builder()
        .http2_keep_alive_interval(Duration::from_secs(5))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .into()
}

/// YouTube Music tries page layouts on a share of visitors, such as a playlist
/// header with or without Shuffle, and the website keeps its visitor in a
/// cookie. Guest reads keep the first visitor YouTube assigns, so each page
/// keeps one layout for the whole run.
static GUEST_VISITOR: OnceLock<HeaderValue> = OnceLock::new();

static LOCAL_TIMEZONE: OnceLock<Option<String>> = OnceLock::new();

fn local_timezone() -> Option<&'static str> {
    LOCAL_TIMEZONE
        .get_or_init(|| iana_time_zone::get_timezone().ok())
        .as_deref()
}

// Share only transport; account and continuation authority belongs to each request.
static CLIENT: LazyLock<Result<Client, String>> = LazyLock::new(|| {
    client_builder()
        .user_agent(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36",
        )
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("{error:#}"))
});

/// Whether YouTube Music answers at all. Its empty 204 page checks the connection
/// without loading anything.
pub(crate) fn reachable() -> bool {
    CLIENT
        .as_ref()
        .is_ok_and(|client| client.get(format!("{ORIGIN}/generate_204")).send().is_ok())
}

#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub handle: String,
    pub thumbnail: Option<String>,
}

impl Account {
    fn from_response(data: &Value) -> Result<Self> {
        let header = find(data, "activeAccountHeaderRenderer")
            .context("Google did not accept the account session. Connect again.")?;
        let name = text(&header["accountName"]);
        ensure!(!name.is_empty(), "Google returned no signed-in account");
        Ok(Self {
            name,
            handle: text(&header["channelHandle"]),
            thumbnail: thumbnail(&header["accountPhoto"]),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<u64>,
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub details: TrackDetails,
}

impl Track {
    pub(crate) fn matches_playback(&self, current: &Track) -> bool {
        if self.id != current.id {
            return false;
        }
        let (Some(row), Some(playing)) =
            (&self.details.set_video_id, &current.details.set_video_id)
        else {
            return true;
        };
        fn playlist(track: &Track) -> Option<&str> {
            track.details.watch.as_ref()?.playlist_id.as_deref()
        }
        row == playing
            || matches!((playlist(self), playlist(current)), (Some(a), Some(b)) if a != b)
    }

    pub fn credits_id(&self) -> Option<String> {
        if self.details.episode.is_some() {
            return None;
        }
        // Music videos and uploads have no credits, so the web's menus leave the entry out.
        let video = self.details.video;
        self.details
            .credits_id
            .clone()
            .or_else(|| (!video && valid_video_id(&self.id)).then(|| format!("MPTC{}", self.id)))
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub struct WatchTarget {
    video_id: Option<String>,
    playlist_id: Option<String>,
    params: Option<String>,
    index: Option<u32>,
    music_video_type: Option<String>,
}

impl WatchTarget {
    pub(crate) fn restorable(&self) -> bool {
        self.is_generated()
            || self
                .playlist_id
                .as_ref()
                .is_some_and(|id| id.starts_with("PL") || id.starts_with("OLAK5uy"))
    }

    pub(crate) fn is_generated(&self) -> bool {
        match &self.playlist_id {
            Some(id) => id.starts_with("RD"),
            None => {
                self.video_id.is_some() && self.music_video_type.as_deref() != Some(PODCAST_EPISODE)
            }
        }
    }
    pub(crate) fn video_id(&self) -> Option<&str> {
        self.video_id.as_deref()
    }

    fn is_video(&self) -> bool {
        matches!(
            self.music_video_type.as_deref(),
            Some("MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC")
        )
    }

    pub fn is_single_video(&self) -> bool {
        self.playlist_id.is_none() && self.params.is_none() && self.index.is_none()
    }

    fn from_row(row: &Value, video_id: &str) -> Option<Self> {
        let endpoints = [
            row.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint"),
            row.pointer("/title/runs/0/navigationEndpoint/watchEndpoint"),
            row.pointer("/navigationEndpoint/watchEndpoint"),
            row.pointer("/onTap/watchEndpoint"),
            row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint"),
            row.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint"),
        ];
        if endpoints
            .iter()
            .flatten()
            .any(|endpoint| endpoint["videoId"].as_str() != Some(video_id))
        {
            return None;
        }
        let endpoint = endpoints.into_iter().flatten().next()?;
        Self::from_endpoint(endpoint)
    }

    fn from_endpoint(endpoint: &Value) -> Option<Self> {
        let video_id = match endpoint.get("videoId") {
            Some(value) => Some(value.as_str().filter(|id| valid_video_id(id))?.to_owned()),
            None => None,
        };
        let playlist_id = match endpoint.get("playlistId") {
            Some(value) => Some(value.as_str()?.to_owned()),
            None => None,
        };
        if playlist_id.as_ref().is_some_and(|id| {
            id.is_empty()
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        }) {
            return None;
        }
        if video_id.is_none() && playlist_id.is_none() {
            return None;
        }
        let params = match endpoint.get("params") {
            Some(value) => Some(value.as_str()?.to_owned()),
            None => None,
        };
        if params
            .as_ref()
            .is_some_and(|params| params.is_empty() || !valid_service_params(params))
        {
            return None;
        }
        let index = match endpoint.get("index") {
            Some(value) => Some(u32::try_from(value.as_u64()?).ok()?),
            None => None,
        };
        let music_video_type = match endpoint
            .pointer("/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
        {
            Some(value) => Some(value.as_str()?.to_owned()),
            None => None,
        };
        if music_video_type.as_ref().is_some_and(|kind| {
            !kind.starts_with("MUSIC_VIDEO_TYPE_")
                || kind.len() <= "MUSIC_VIDEO_TYPE_".len()
                || kind.len() > 80
                || !kind
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        }) {
            return None;
        }
        Some(Self {
            video_id,
            playlist_id,
            params,
            index,
            music_video_type,
        })
    }

    pub(crate) fn request(&self, video_id: &str) -> Result<Value> {
        ensure!(
            self.video_id.as_deref() == Some(video_id),
            "The playback destination belongs to a different song. Refresh and try again."
        );
        Ok(self.body())
    }

    pub(crate) fn body(&self) -> Value {
        let mut body = json!({});
        if let Some(id) = &self.video_id {
            body["videoId"] = json!(id);
        }
        if let Some(id) = &self.playlist_id {
            body["playlistId"] = json!(id);
        }
        if let Some(params) = &self.params {
            body["params"] = json!(params);
        }
        if let Some(index) = self.index {
            body["index"] = json!(index);
        }
        if let Some(kind) = &self.music_video_type {
            body["watchEndpointMusicSupportedConfigs"] =
                json!({"watchEndpointMusicConfig":{"musicVideoType":kind}});
        }
        body
    }
}

impl TryFrom<Value> for WatchTarget {
    type Error = anyhow::Error;

    fn try_from(value: Value) -> Result<Self> {
        Self::from_endpoint(&value).context("Invalid saved playback destination")
    }
}

impl From<WatchTarget> for Value {
    fn from(target: WatchTarget) -> Self {
        target.body()
    }
}

impl fmt::Debug for WatchTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WatchTarget { .. }")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistTarget(WatchTarget);

impl PlaylistTarget {
    pub(crate) fn from_navigation(navigation: &Value) -> Option<Self> {
        let endpoint = match (
            navigation.get("watchPlaylistEndpoint"),
            navigation.get("watchEndpoint"),
        ) {
            (Some(endpoint), None) | (None, Some(endpoint)) => endpoint,
            _ => return None,
        };
        let target = WatchTarget::from_endpoint(endpoint)?;
        target.playlist_id.as_ref()?;
        Some(Self(target))
    }

    pub(crate) fn request(&self) -> Value {
        self.0.body()
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct PlaybackActions {
    pub play: Arc<PlaylistTarget>,
    pub shuffle: Arc<PlaylistTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub start_seconds: u32,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeContext {
    pub show_id: Option<String>,
    pub description: String,
    pub subtitle: String,
    pub duration_text: String,
    pub chapters: Vec<Chapter>,
    #[serde(skip)]
    pub(crate) description_timestamps: Vec<(std::ops::Range<usize>, u32)>,
    #[serde(skip)]
    pub(crate) description_links: Vec<(std::ops::Range<usize>, reqwest::Url)>,
    #[serde(skip)]
    pub(crate) watch_params: Option<String>,
    #[serde(skip)]
    pub(crate) page_link: Option<BrowseLink>,
    #[serde(skip)]
    pub(crate) show_link: Option<BrowseLink>,
}

impl fmt::Debug for EpisodeContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EpisodeContext")
            .field("show_id", &self.show_id)
            .field("description", &self.description)
            .field("subtitle", &self.subtitle)
            .field("duration_text", &self.duration_text)
            .field("chapters", &self.chapters)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Rating {
    Like,
    Dislike,
    #[default]
    Indifferent,
}
impl Rating {
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Like => "like/like",
            Self::Dislike => "like/dislike",
            Self::Indifferent => "like/removelike",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackDetails {
    #[serde(skip)]
    pub plays: Option<String>,
    #[serde(skip)]
    pub watch: Option<Arc<WatchTarget>>,
    /// A video rather than a song, read from the row's watch target.
    /// It outlives that target, which queue rows and saved queues drop.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) video: bool,
    #[serde(skip)]
    pub rating: Option<Rating>,
    #[serde(skip)]
    pub resume_seconds: Option<f64>,
    #[serde(skip)]
    pub in_library: Option<bool>,
    #[serde(skip)]
    pub add_library: Option<String>,
    #[serde(skip)]
    pub remove_library: Option<String>,
    #[serde(skip)]
    pub remove_history: Option<String>,
    #[serde(skip)]
    pub set_video_id: Option<String>,
    pub artist_id: Option<String>,
    pub album_id: Option<String>,
    pub credits_id: Option<String>,
    /// The release year from the byline, shown after the album in the player bar.
    #[serde(skip)]
    pub year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<Box<EpisodeContext>>,
    /// The secondary line exactly as the service lays it out, such as
    /// "Song • Daft Punk • 28M plays" in search results.
    #[serde(skip)]
    pub byline: Option<String>,
    #[serde(skip)]
    pub(crate) byline_columns: Option<Box<[Vec<CreditRun>]>>,
    /// Browse metadata from all columns, including fields absent from the visible subtitle.
    /// Older queue files contain this list without the artist runs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<BrowseLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) credits: Option<Credits>,
    /// Saved with the queue, so a restored queue keeps its badges.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explicit: bool,
    /// Video and episode frames are 16:9 and must not be cropped square.
    #[serde(skip)]
    pub wide_thumbnail: bool,
    #[serde(skip)]
    pub rank: Option<ChartRank>,
    /// YouTube greys out a song it won't play here, such as a removed or
    /// blocked video. The row stays visible but never joins a queue.
    #[serde(skip)]
    pub unavailable: bool,
}

impl TrackDetails {
    pub(crate) fn set_library_from(&mut self, source: &Self, saved: Option<bool>) {
        self.in_library = saved;
        self.add_library.clone_from(&source.add_library);
        self.remove_library.clone_from(&source.remove_library);
    }

    pub fn clear_account_state(&mut self) {
        self.watch = None;
        self.rating = None;
        self.resume_seconds = None;
        self.in_library = None;
        self.add_library = None;
        self.remove_library = None;
        self.remove_history = None;
        self.set_video_id = None;
        if let Some(episode) = &mut self.episode {
            episode.watch_params = None;
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CollectionDetails {
    #[serde(skip)]
    pub play: Option<Arc<PlaylistTarget>>,
    #[serde(skip)]
    pub shuffle: Option<Arc<PlaylistTarget>>,
    #[serde(skip)]
    pub(crate) playlist_shuffle: Option<bool>,
    #[serde(skip)]
    pub mix: Option<Arc<PlaylistTarget>>,
    pub playlist_id: Option<String>,
    pub saved: Option<bool>,
    #[serde(skip)]
    pub editable: bool,
    #[serde(skip)]
    pub explicit: bool,
    #[serde(skip)]
    pub pinned: bool,
    #[serde(skip)]
    pub new_release: bool,
    #[serde(skip)]
    pub(crate) thumbnail_corner: Option<Arc<(String, BrowseLink)>>,
    #[serde(skip)]
    pub card: CardControls,
    #[serde(skip)]
    pub rank: Option<ChartRank>,
    #[serde(skip)]
    pub(crate) subtitle_runs: Vec<CreditRun>,
}

/// The buttons on a top search result, which vary by kind on the web.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardControls {
    /// The service's buttons in order; the first is filled.
    pub actions: Vec<CardAction>,
    /// Artists, albums and playlists end in a chevron to their page; radios
    /// end in a menu instead.
    pub chevron: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardAction {
    Play,
    Shuffle,
    Mix,
}

/// A chart row's position and how it moved since the previous chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartRank {
    pub position: String,
    pub movement: Option<ChartMovement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartMovement {
    Up,
    Down,
    Same,
}

impl ChartRank {
    fn from_row(row: &Value) -> Option<Self> {
        let column = row.pointer("/customIndexColumn/musicCustomIndexColumnRenderer")?;
        let position = text(&column["text"]);
        if position.trim().is_empty() {
            return None;
        }
        let movement = match column.pointer("/icon/iconType").and_then(Value::as_str) {
            Some("ARROW_DROP_UP") => Some(ChartMovement::Up),
            Some("ARROW_DROP_DOWN") => Some(ChartMovement::Down),
            Some("ARROW_CHART_NEUTRAL") => Some(ChartMovement::Same),
            _ => None,
        };
        Some(Self { position, movement })
    }
}

pub(crate) struct ArtistSubscription {
    pub channel_id: String,
    pub subscribed: bool,
}

impl ArtistSubscription {
    pub(crate) fn from_response(data: &Value) -> Result<Self> {
        // Artists carry it in their hero, users' channels beside their photo.
        let button = ["musicImmersiveHeaderRenderer", "musicVisualHeaderRenderer"]
            .iter()
            .find_map(|header| {
                data.pointer(&format!(
                    "/header/{header}/subscriptionButton/subscribeButtonRenderer"
                ))
            })
            .context("YouTube did not provide this artist's subscription")?;
        Self::from_button(button)
    }

    fn from_button(button: &Value) -> Result<Self> {
        let channel_id = button["channelId"]
            .as_str()
            .filter(|id| {
                id.starts_with("UC")
                    && id.len() == 24
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            })
            .context("YouTube returned an invalid artist subscription channel")?;
        let subscribed = button["subscribed"]
            .as_bool()
            .context("YouTube did not provide this artist's subscription state")?;
        Ok(Self {
            channel_id: channel_id.to_owned(),
            subscribed,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub details: CollectionDetails,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseLink {
    pub title: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart_country: Option<String>,
    /// The colored stripe on a mood or genre button, as 0xRRGGBB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<u32>,
}

impl BrowseLink {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            id: id.into(),
            params: None,
            chart_country: None,
            accent: None,
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            valid_browse_id(&self.id),
            "This page has an invalid YouTube Music ID"
        );
        ensure!(!self.title.trim().is_empty(), "This page has no name");
        if let Some(video_id) = self.id.strip_prefix("MPED") {
            ensure!(
                valid_video_id(video_id),
                "This episode has an invalid video ID"
            );
        }
        if let Some(params) = &self.params {
            ensure!(
                valid_service_params(params),
                "YouTube Music returned an invalid page link"
            );
        }
        if let Some(country) = &self.chart_country {
            ensure!(
                self.id == "FEmusic_charts" && valid_chart_country(country),
                "YouTube Music returned an invalid chart country"
            );
        }
        Ok(())
    }

    fn from_endpoint(endpoint: &Value, title: String) -> Option<Self> {
        let link = Self {
            title,
            id: endpoint["browseId"].as_str()?.to_owned(),
            params: match endpoint.get("params") {
                Some(params) => Some(params.as_str()?.to_owned()),
                None => None,
            },
            chart_country: None,
            accent: None,
        };
        link.validate().ok()?;
        Some(link)
    }

    fn body(&self) -> Result<Value> {
        self.validate()?;
        let mut body = json!({"browseId":self.id});
        if let Some(params) = &self.params {
            body["params"] = json!(params);
        }
        if let Some(country) = &self.chart_country {
            body["formData"] = json!({"selectedValues":[country]});
        }
        Ok(body)
    }
}

#[derive(Clone, Debug)]
pub struct BrowseChoice {
    pub label: String,
    pub selected: bool,
    pub target: BrowseLink,
}

#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "Song lists dominate; keep tracks inline to avoid an allocation per row."
)]
pub enum Item {
    Track(Track),
    Collection(Collection),
    Navigation(BrowseLink),
}

impl Item {
    pub fn playable_track(&self) -> Option<&Track> {
        match self {
            Self::Track(track) if !track.details.unavailable => Some(track),
            _ => None,
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Track(t) => &t.id,
            Self::Collection(c) => &c.id,
            Self::Navigation(link) => &link.id,
        }
    }
    pub fn title(&self) -> &str {
        match self {
            Self::Track(t) => &t.title,
            Self::Collection(c) => &c.title,
            Self::Navigation(link) => &link.title,
        }
    }
    pub fn subtitle(&self) -> &str {
        match self {
            Self::Track(t) => &t.artist,
            Self::Collection(c) => &c.subtitle,
            Self::Navigation(_) => "",
        }
    }
    /// The line under a card's title. Two-row cards print the service's whole
    /// subtitle, such as "Fleetwood Mac • 144M views" under a video.
    pub fn card_subtitle(&self) -> &str {
        match self {
            Self::Track(t) => t.details.byline.as_deref().unwrap_or(&t.artist),
            _ => self.subtitle(),
        }
    }
    pub fn thumbnail(&self) -> Option<&str> {
        match self {
            Self::Track(t) => t.thumbnail.as_deref(),
            Self::Collection(c) => c.thumbnail.as_deref(),
            Self::Navigation(_) => None,
        }
    }
    pub fn rank(&self) -> Option<&ChartRank> {
        match self {
            Self::Track(t) => t.details.rank.as_ref(),
            Self::Collection(c) => c.details.rank.as_ref(),
            Self::Navigation(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShelfThumbnail {
    pub url: String,
    pub circle: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Shelf {
    /// The small caps line the web prints above some titles, such as "JUST UPDATED".
    pub strapline: String,
    pub title: String,
    /// Optional profile avatar or cover beside a carousel shelf's heading (e.g. Listen again).
    pub thumbnail: Option<ShelfThumbnail>,
    pub items: Vec<Item>,
    pub layout: ShelfLayout,
    pub rows_per_column: Option<NonZeroUsize>,
    pub more: Option<ShelfMore>,
}

/// The button the service puts beside a shelf's title or below its rows.
#[derive(Clone, Debug)]
pub enum ShelfMore {
    /// "More" or "Show all", which opens the whole list.
    Browse(BrowseLink),
    /// "Play all", which queues the shelf's songs from its first one.
    Play {
        title: String,
        watch: Arc<WatchTarget>,
    },
}

impl ShelfMore {
    pub fn title(&self) -> &str {
        match self {
            Self::Browse(link) => &link.title,
            Self::Play { title, .. } => title,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShelfLayout {
    #[default]
    Cards,
    /// The service's small-card hint, fixed at 160px on album pages.
    SmallCards,
    Videos,
    Songs,
    Featured,
    /// Podcast episodes: 16:9 rows stacked three to a column.
    Episodes,
    /// Square cards or mood buttons the service lays out in rows that wrap,
    /// such as Moods & genres, rather than in a carousel.
    Grid,
}

#[derive(Clone, Debug)]
pub enum HeaderArtist {
    Link(BrowseLink),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct PageHeader {
    pub collection: CollectionDetails,
    pub thumbnail: Option<String>,
    /// A playlist led by a video takes its 16:9 frame, which the web keeps uncropped.
    pub wide_thumbnail: bool,
    /// A user's channel rather than an artist's: its photo sits beside the
    /// name instead of behind it.
    pub profile: bool,
    pub artist: Option<HeaderArtist>,
    pub artist_thumbnail: Option<String>,
    /// The playlist owner the web prints under the title, such as "YouTube Music".
    pub owner: String,
    pub owner_thumbnail: Option<String>,
    pub subtitle: String,
    pub stats: String,
    pub shuffle: Option<Arc<PlaylistTarget>>,
    pub mix: Option<Arc<PlaylistTarget>>,
    pub suggestions: Option<Continuation>,
    pub(crate) related_playlists: Option<Continuation>,
    pub subscribed: Option<bool>,
    pub subscription_label: String,
    pub subscriber_count: String,
    pub about_views: String,
    /// Web links in the page description, as byte ranges of its text.
    pub(crate) description_links: Vec<(std::ops::Range<usize>, reqwest::Url)>,
}

impl PageHeader {
    pub(crate) fn track_count(&self) -> Option<&str> {
        // Catalog requests use English. Views and duration can surround the count.
        self.stats.split('•').map(str::trim).find(|part| {
            [" track", " tracks", " song", " songs"]
                .iter()
                .any(|suffix| part.ends_with(suffix))
        })
    }
}

#[derive(Clone)]
pub struct Continuation {
    token: String,
    visitor: Option<HeaderValue>,
    pub(crate) search_params: Option<Arc<String>>,
    session: Option<Arc<Session>>,
    show: Option<(String, String)>,
    album: Option<AlbumMetadata>,
}

impl Continuation {
    /// Bind an opaque read continuation to the response's visitor and exact account snapshot.
    pub(crate) fn from_response(
        token: &str,
        response: &Value,
        session: Option<Arc<Session>>,
    ) -> Result<Continuation> {
        let mut continuation = Self::read_token(token)?;
        continuation.session = session;
        continuation.visitor = response
            .pointer("/responseContext/visitorData")
            .and_then(Value::as_str)
            .map(HeaderValue::from_str)
            .transpose()
            .context("YouTube Music returned an invalid page visitor")?;
        if let Some(visitor) = &mut continuation.visitor {
            visitor.set_sensitive(true);
        }
        Ok(continuation)
    }

    fn from_page(
        token: &str,
        response: &Value,
        session: Option<Arc<Session>>,
        previous: Option<&Continuation>,
    ) -> Result<Self> {
        let mut continuation = Self::read_token(token)?;
        continuation.session = session;
        continuation.visitor = page_visitor(response, previous)?;
        Ok(continuation)
    }

    fn read_token(token: &str) -> Result<Self> {
        ensure!(
            !token.is_empty() && token.len() <= 32768 && !token.chars().any(char::is_whitespace),
            "YouTube Music returned an invalid read continuation"
        );
        Ok(Self::new(token))
    }

    fn new(token: &str) -> Self {
        Self {
            token: token.to_owned(),
            visitor: None,
            search_params: None,
            session: None,
            show: None,
            album: None,
        }
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn renew_session(
        &mut self,
        expected: &Arc<Session>,
        next: &Arc<Session>,
    ) -> Result<()> {
        self.require_session(Some(expected))?;
        expected.require_same_account(next)?;
        self.session = Some(next.clone());
        Ok(())
    }

    /// Keep the cursor only if it belonged to the account snapshot just renewed.
    pub(crate) fn renew_optional(
        continuation: &mut Option<Self>,
        expected: &Arc<Session>,
        next: &Arc<Session>,
    ) {
        if continuation
            .as_mut()
            .is_some_and(|token| token.renew_session(expected, next).is_err())
        {
            *continuation = None;
        }
    }

    fn require_session(&self, session: Option<&Arc<Session>>) -> Result<()> {
        let matches = match (self.session.as_ref(), session) {
            (None, None) => true,
            (Some(expected), Some(current)) => Arc::ptr_eq(expected, current),
            _ => false,
        };
        ensure!(
            matches,
            "The account changed before this page could continue"
        );
        Ok(())
    }
}

impl fmt::Debug for Continuation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Continuation { .. }")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlaylistSuggestion {
    pub track: Track,
    pub addable: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PlaylistSuggestions {
    pub tracks: Vec<PlaylistSuggestion>,
    pub reload: Option<Continuation>,
    /// Only the enclosing section response includes the related shelves.
    pub related: Option<Vec<Shelf>>,
    pub auto_reload_when_empty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescriptionSection {
    pub title: String,
    pub subheader: Option<String>,
    pub description: String,
    pub footer: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub title: String,
    pub header: Option<PageHeader>,
    pub background: Option<String>,
    pub shelves: Vec<Shelf>,
    /// Standalone text section, such as "About the artist" on the player page's Related tab.
    pub about: Option<DescriptionSection>,
    pub continuation: Option<Continuation>,
    /// A revalidation kept a tail from an earlier browse. It may have moved or missing rows.
    pub(crate) retained_previous_tail: bool,
    /// Acknowledged edits that older continuation pages can still omit or undo.
    pub(crate) playlist_edits: PlaylistEdits,
    pub editable: bool,
    pub description: String,
    pub privacy: Option<String>,
    pub chips: Vec<BrowseChoice>,
    pub countries: Vec<BrowseChoice>,
    /// How many chart countries come before the menu's divider: the
    /// selected country and Global, ahead of the rest.
    pub country_divider: Option<usize>,
    pub search_filters: Vec<crate::search::FilterChip>,
    pub correction: Option<crate::search::Correction>,
    /// The service's title and explanation for an empty search page.
    pub search_empty: Option<(String, String)>,
    pub library: Option<LibraryFilters>,
    /// A playlist's Sort menu, such as Default ordering, Title and Artist.
    pub playlist_sort: Vec<SortChoice>,
    pub podcast: Option<PodcastFilters>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PlaylistEdits {
    pub additions: Vec<Arc<Track>>,
    pub removals: Vec<String>,
}

/// A library or discography page's filter chips, sort menu and empty state.
#[derive(Clone, Debug, Default)]
pub struct LibraryFilters {
    /// The icon-only chip that returns to the library landing page.
    pub clear: Option<BrowseLink>,
    /// Each chip targets its own page, or its deselected page when selected.
    pub chips: Vec<BrowseChoice>,
    /// Reload-based filter chips, such as an artist discography's Albums and
    /// Singles & EPs filters.
    pub reload_chips: Vec<SortChoice>,
    pub sort: Vec<SortChoice>,
    /// The service's title and explanation for an empty page.
    pub empty: Option<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct PodcastFilters {
    pub chips: Vec<SortChoice>,
    pub empty: Option<String>,
    /// The request that opened this sort and filter combination. A selected
    /// chip's own action would instead clear that filter.
    pub(crate) reload: Option<Continuation>,
}

#[derive(Clone, Debug)]
pub struct SortChoice {
    pub label: String,
    pub selected: bool,
    /// Reloads the same page in this order.
    pub reload: Continuation,
}

impl Page {
    pub(crate) fn with_reload(mut self, token: &Continuation) -> Self {
        if let Some(podcast) = &mut self.podcast {
            podcast.reload = Some(token.clone());
        }
        self
    }

    pub(crate) fn selected_sort(&self) -> Option<&SortChoice> {
        self.library
            .as_ref()?
            .sort
            .iter()
            .find(|choice| choice.selected)
    }

    pub(crate) fn renew_read_continuations(
        &mut self,
        expected: &Arc<Session>,
        next: &Arc<Session>,
    ) {
        Continuation::renew_optional(&mut self.continuation, expected, next);
        if let Some(header) = &mut self.header {
            Continuation::renew_optional(&mut header.suggestions, expected, next);
            Continuation::renew_optional(&mut header.related_playlists, expected, next);
        }
        if let Some(library) = &mut self.library {
            library
                .sort
                .retain_mut(|choice| choice.reload.renew_session(expected, next).is_ok());
        }
        self.playlist_sort
            .retain_mut(|choice| choice.reload.renew_session(expected, next).is_ok());
        if let Some(podcast) = &mut self.podcast {
            Continuation::renew_optional(&mut podcast.reload, expected, next);
            podcast
                .chips
                .retain_mut(|choice| choice.reload.renew_session(expected, next).is_ok());
        }
    }

    /// The position in `tracks()` of the playable song at this item.
    pub fn track_index(&self, item_index: usize) -> Option<usize> {
        let mut items = self.shelves.iter().flat_map(|shelf| &shelf.items);
        let preceding = items
            .by_ref()
            .take(item_index)
            .filter(|item| item.playable_track().is_some())
            .count();
        items.next()?.playable_track().map(|_| preceding)
    }

    /// The songs a queue built from this page plays, without greyed-out ones.
    pub fn tracks(&self) -> Vec<Track> {
        self.shelves
            .iter()
            .flat_map(|s| &s.items)
            .filter_map(Item::playable_track)
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
pub struct Catalog {
    pub(crate) client: Client,
    pub(crate) session: Option<Arc<Session>>,
}

impl Catalog {
    pub fn new() -> Result<Self> {
        Self::with_session(None)
    }

    pub fn with_session(session: Option<Arc<Session>>) -> Result<Self> {
        let client = CLIENT
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .clone();
        Ok(Self { session, client })
    }

    pub fn for_session(&self, session: Option<Arc<Session>>) -> Self {
        Self {
            client: self.client.clone(),
            session,
        }
    }

    pub fn account(&self) -> Result<Account> {
        let session = self
            .session
            .as_ref()
            .context("Connect your Google account first")?;
        let data = self.request("account/account_menu", json!({}))?;
        session.verify_account_identity(&data, &self.client)?;
        Account::from_response(&data)
    }

    pub fn home(&self) -> Result<Page> {
        // bin/check-performance measures startup against a fixed Home response.
        #[cfg(ytm_perf)]
        if let Some(path) = std::env::var_os("YTM_PERF_HOME") {
            let data: Value = serde_json::from_slice(&std::fs::read(path)?)?;
            return self.bind_page(parse_home(&data, "Home")?, &data, None);
        }
        self.browse(&BrowseLink::new("FEmusic_home", "Home"))
    }

    pub fn explore(&self) -> Result<Page> {
        self.browse(&BrowseLink::new("FEmusic_explore", "Explore"))
    }

    pub fn browse(&self, link: &BrowseLink) -> Result<Page> {
        let data = self.request("browse", link.body()?)?;
        let mut page = if link.id == "FEmusic_home" {
            parse_home(&data, &link.title)?
        } else {
            parse_page(&data, &link.title)?
        };
        if matches!(link.id.as_str(), "FEmusic_home" | "FEmusic_explore") {
            page.continuation = data
                .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
                .and_then(owned_continuation);
        }
        if link.id == "FEmusic_charts" {
            (page.countries, page.country_divider) = chart_choices(&data, link)?;
        }
        apply_episode_page(&mut page, &data, &link.id)?;
        self.bind_page(page, &data, None)
    }

    pub(crate) fn playlist_metadata(
        &self,
        id: &str,
        additions: &[String],
        removals: &[String],
        order: Option<&Page>,
        current: impl Fn() -> bool,
    ) -> Result<Page> {
        let link = BrowseLink::new(format!("VL{}", id.trim_start_matches("VL")), "Playlist");
        // YouTube can acknowledge an edit before browse reflects it. Only retry
        // these reads, and never walk a long playlist to verify its totals.
        for attempt in 0..5 {
            ensure!(current(), "Playlist refresh was superseded");
            let page = self.browse(&link)?;
            if page.header.is_some()
                && playlist_metadata_visible(&page, additions, removals)
                && order.is_none_or(|order| playlist_order_visible(&page, order) != Some(false))
            {
                return Ok(page);
            }
            if attempt < 4 {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        anyhow::bail!("Playlist saved, but its details have not updated yet. Refresh the playlist.")
    }

    /// Every song of an album or playlist, in its own order, for Play next
    /// and Add to queue. Stops between pages once `signed_in` turns false.
    pub fn collection_tracks(
        &self,
        link: &BrowseLink,
        signed_in: impl Fn() -> bool,
    ) -> Result<Vec<Track>> {
        collect_collection_tracks(self.browse(link)?, signed_in, |next| self.more(next))
    }

    pub fn more(&self, continuation: &Continuation) -> Result<Page> {
        self.continuation(continuation, true)
    }

    pub fn reload(&self, continuation: &Continuation) -> Result<Page> {
        self.continuation(continuation, false)
    }

    fn continuation(&self, continuation: &Continuation, append: bool) -> Result<Page> {
        let data = self.request_with_continuation(
            "browse",
            json!({"continuation": continuation.token()}),
            Some(continuation),
        )?;
        self.bind_page(
            parse_browse_page(&data, if append { "More music" } else { "" }, append)?,
            &data,
            Some(continuation),
        )
    }

    pub(crate) fn playlist_suggestions(
        &self,
        continuation: &Continuation,
        playlist_id: &str,
    ) -> Result<PlaylistSuggestions> {
        let data = self.request_with_continuation(
            "browse",
            json!({"continuation": continuation.token()}),
            Some(continuation),
        )?;
        parse_playlist_suggestions(&data, playlist_id, continuation)
    }

    pub(crate) fn bind_page(
        &self,
        mut page: Page,
        response: &Value,
        previous: Option<&Continuation>,
    ) -> Result<Page> {
        let sorts = page
            .library
            .iter_mut()
            .flat_map(|filters| filters.sort.iter_mut().chain(&mut filters.reload_chips))
            .chain(&mut page.playlist_sort)
            .chain(
                page.podcast
                    .iter_mut()
                    .flat_map(|podcast| &mut podcast.chips),
            );
        let mut tokens = page
            .continuation
            .iter_mut()
            .chain(sorts.map(|sort| &mut sort.reload))
            .peekable();
        if tokens.peek().is_some() {
            let visitor = page_visitor(response, previous)?;
            for continuation in tokens {
                continuation.session = self.session.clone();
                continuation.visitor = visitor.clone();
            }
        }
        if let Some(header) = page.header.as_mut()
            && let Some(sections) = secondary_sections(response)
            && (page.editable
                || entries(&sections["contents"])
                    .any(|section| section.get("musicPlaylistShelfRenderer").is_some()))
        {
            let continuation = sections
                .pointer("/continuations/0/nextContinuationData/continuation")
                .and_then(Value::as_str)
                .and_then(|token| {
                    Continuation::from_page(token, response, self.session.clone(), previous).ok()
                });
            if page.editable {
                header.suggestions = continuation;
            } else {
                header.related_playlists = continuation;
            }
        }
        if let Some(album) = previous.and_then(|continuation| continuation.album.as_ref()) {
            album.apply(&mut page);
        }
        if let Some((id, title)) = previous.and_then(|continuation| continuation.show.as_ref()) {
            associate_show(&mut page, id, title);
        }
        Ok(page)
    }

    pub fn request(&self, endpoint: &str, body: Value) -> Result<Value> {
        self.request_with_continuation(endpoint, body, None)
    }

    pub(crate) fn request_with_continuation(
        &self,
        endpoint: &str,
        body: Value,
        continuation: Option<&Continuation>,
    ) -> Result<Value> {
        let response = self
            .page_request(endpoint, body, continuation)?
            .send()
            .map_err(reqwest::Error::without_url)
            .context("Could not reach YouTube Music. Check your connection and try again.")?
            .error_for_status()
            .map_err(reqwest::Error::without_url)
            .context("YouTube Music rejected the request")?;
        let value = read_response(response)?;
        if let Some(session) = &self.session {
            session.check_response_identity(&value)?;
            if matches!(
                value.pointer("/error/code").and_then(Value::as_u64),
                Some(401 | 403)
            ) {
                return Err(auth::RejectedSession.into());
            }
        }
        if let Some(error) = value.get("error") {
            bail!(
                "YouTube Music: {}",
                error["message"].as_str().unwrap_or("request failed")
            );
        }
        if self.session.is_none() {
            remember_guest_visitor(&value);
        }
        Ok(value)
    }

    fn page_request(
        &self,
        endpoint: &str,
        mut body: Value,
        continuation: Option<&Continuation>,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        if let Some(continuation) = continuation {
            continuation.require_session(self.session.as_ref())?;
        }
        // Parsers read English text, so hl stays fixed. Without gl, YouTube
        // picks the country from the IP address, as the website does for guests.
        // Like the web, send the local time zone: Home picks some shelves for the
        // listener's time of day.
        body["context"] = json!({"client": {
            "clientName": "WEB_REMIX", "clientVersion": CLIENT_VERSION, "hl": "en",
            "utcOffsetMinutes": chrono::Local::now().offset().local_minus_utc() / 60,
        }});
        if let Some(zone) = local_timezone() {
            body["context"]["client"]["timeZone"] = json!(zone);
        }
        let session = &self.session;
        if let Some(session) = session.as_ref() {
            body["context"]["client"]["clientVersion"] = json!(session.client_version);
            if let Some(country) = &session.country {
                body["context"]["client"]["gl"] = json!(country);
            }
            if let Some(delegated) = &session.delegated_session_id {
                body["context"]["user"] = json!({"onBehalfOfUser":delegated});
            }
        }
        let request = self
            .client
            .post(format!("{ORIGIN}/youtubei/v1/{endpoint}?prettyPrint=false"))
            .header("Origin", ORIGIN)
            .header("Referer", format!("{ORIGIN}/"))
            .header("X-YouTube-Client-Name", "67")
            .header(
                "X-YouTube-Client-Version",
                session
                    .as_ref()
                    .map_or(CLIENT_VERSION, |s| s.client_version.as_str()),
            )
            .json(&body);
        let visitor = continuation
            .and_then(|continuation| continuation.visitor.as_ref())
            .or_else(|| session.is_none().then(|| GUEST_VISITOR.get()).flatten());
        let request = match visitor {
            Some(visitor) => request.header("X-Goog-Visitor-Id", visitor),
            None => request,
        };
        let request = match session.as_ref() {
            Some(session) => session.apply(request)?,
            None => request,
        };
        let request = if endpoint == "music/get_search_suggestions" {
            request.timeout(Duration::from_secs(4))
        } else {
            request
        };
        Ok(request)
    }
}

fn collect_collection_tracks(
    page: Page,
    signed_in: impl Fn() -> bool,
    mut more: impl FnMut(&Continuation) -> Result<Page>,
) -> Result<Vec<Track>> {
    let mut tracks = page.tracks();
    let mut continuation = page.continuation;
    let mut seen = HashSet::new();
    while let Some(next) = continuation {
        ensure!(signed_in(), "Signed out while the collection was loading.");
        ensure!(
            seen.insert(next.token().to_owned()),
            "YouTube Music repeated a collection page. Open the collection again to retry."
        );
        let page = more(&next)?;
        tracks.extend(page.tracks());
        continuation = page.continuation;
    }
    Ok(tracks)
}

pub(crate) fn read_response(response: impl Read) -> Result<Value> {
    // Limit the decoded body. Content-Length may be missing or describe compressed bytes.
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("Could not read the YouTube Music response")?;
    ensure!(
        bytes.len() as u64 <= MAX_RESPONSE_BYTES,
        "YouTube Music returned an oversized response"
    );
    serde_json::from_slice(&bytes).context("YouTube Music returned an unreadable response")
}

fn remember_guest_visitor(response: &Value) {
    if GUEST_VISITOR.get().is_none()
        && let Ok(Some(visitor)) = page_visitor(response, None)
    {
        let _ = GUEST_VISITOR.set(visitor);
    }
}

fn page_visitor(response: &Value, previous: Option<&Continuation>) -> Result<Option<HeaderValue>> {
    if let Some(visitor) = previous.and_then(|previous| previous.visitor.clone()) {
        return Ok(Some(visitor));
    }
    response
        .pointer("/responseContext/visitorData")
        .map(|value| {
            let visitor = value
                .as_str()
                .context("YouTube Music returned an invalid page visitor")?;
            let mut visitor = HeaderValue::from_str(visitor)
                .context("YouTube Music returned an invalid page visitor")?;
            visitor.set_sensitive(true);
            Ok(visitor)
        })
        .transpose()
}

/// Missing or malformed optional lists have no entries.
pub(crate) fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub fn text(value: &Value) -> String {
    if let Some(s) = value["simpleText"].as_str() {
        return s.to_owned();
    }
    entries(&value["runs"])
        .filter_map(|r| r["text"].as_str())
        .collect()
}

pub fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|v| find(v, key))),
        Value::Array(items) => items.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

pub(crate) fn thumbnail(value: &Value) -> Option<String> {
    find(value, "thumbnails")?
        .as_array()?
        .iter()
        .filter(|t| {
            t["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("https://"))
        })
        .min_by_key(|t| t["width"].as_u64().unwrap_or(0).abs_diff(360))?["url"]
        .as_str()
        .map(str::to_owned)
}

pub(crate) fn duration(s: &str) -> Option<u64> {
    let parts: Vec<_> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut seconds = 0_u64;
    for (i, part) in parts.iter().enumerate() {
        let n = part.parse::<u64>().ok()?;
        if i > 0 && n >= 60 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(n)?;
    }
    Some(seconds)
}

pub(crate) fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

pub(crate) fn valid_service_params(params: &str) -> bool {
    if params.len() > 8192 {
        return false;
    }
    let mut bytes = params.bytes();
    while let Some(byte) = bytes.next() {
        let valid = if byte == b'%' {
            bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                && bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
        } else {
            byte.is_ascii_alphanumeric() || b"_-+=/.~".contains(&byte)
        };
        if !valid {
            return false;
        }
    }
    true
}

pub(crate) const PODCAST_EPISODE: &str = "MUSIC_VIDEO_TYPE_PODCAST_EPISODE";

fn valid_browse_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn valid_artist_id(id: &str) -> bool {
    id.starts_with("UC") && id.len() > 2 && valid_browse_id(id)
}

fn run_browse_id(run: &Value) -> Option<&str> {
    run.pointer("/navigationEndpoint/browseEndpoint/browseId")?
        .as_str()
}

fn valid_show_id(id: &str) -> bool {
    id.starts_with("MPSP") && id.len() > 4 && valid_browse_id(id)
}

pub(crate) fn episode_context(
    row: &Value,
    video_id: &str,
    runs: &[&Value],
) -> Result<Option<Box<EpisodeContext>>> {
    let endpoint = [
        row.pointer("/onTap/watchEndpoint"),
        row.pointer("/navigationEndpoint/watchEndpoint"),
        row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint"),
    ]
    .into_iter()
    .flatten()
    .chain(
        entries(&row["buttons"])
            .filter_map(|button| button.pointer("/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint")),
    )
    .find(|endpoint| {
        endpoint.pointer("/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")
            .and_then(Value::as_str) == Some(PODCAST_EPISODE)
    });
    let Some(endpoint) = endpoint else {
        return Ok(None);
    };
    ensure!(
        valid_video_id(video_id) && endpoint["videoId"].as_str() == Some(video_id),
        "YouTube Music returned playback details for a different episode"
    );
    let watch_params = endpoint
        .get("params")
        .map(|params| {
            params
                .as_str()
                .filter(|params| !params.is_empty() && valid_service_params(params))
                .map(str::to_owned)
                .context("YouTube Music returned invalid episode playback parameters")
        })
        .transpose()?;
    let show_id = runs
        .iter()
        .find_map(|run| run_browse_id(run).filter(|id| valid_show_id(id)));
    let show_link = show_id.and_then(|id| {
        runs.iter()
            .filter(|run| run_browse_id(run) == Some(id))
            .find_map(|run| credits::run_link(run))
    });
    let progress = row
        .pointer("/playbackProgress/musicPlaybackProgressRenderer")
        .or_else(|| row.pointer("/progress/musicPlaybackProgressRenderer"));
    let duration_text = progress
        .map(|progress| text(&progress["durationText"]))
        .filter(|duration| !duration.is_empty())
        .unwrap_or_else(|| text(&row["lengthText"]))
        .trim_start_matches([' ', '•'])
        .to_owned();
    Ok(Some(Box::new(EpisodeContext {
        show_id: show_id.map(str::to_owned),
        show_link,
        description: text(&row["description"]),
        subtitle: text(&row["subtitle"]),
        duration_text,
        chapters: Vec::new(),
        watch_params,
        ..Default::default()
    })))
}

pub(crate) fn episode_header(data: &Value, video_id: &str) -> Result<Track> {
    ensure!(
        valid_video_id(video_id),
        "This episode has an invalid video ID"
    );
    let header = data.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        .context("YouTube Music returned no episode header")?;
    let runs: Vec<_> = entries(&header["straplineTextOne"]["runs"]).collect();
    let mut episode = episode_context(header, video_id, &runs)?
        .context("YouTube Music returned no podcast episode playback details")?;
    let description = data
        .pointer("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .and_then(|sections| sections.iter().find_map(|section| {
            section.pointer("/musicDescriptionShelfRenderer/description")
        }));
    episode.description = description.map(text).unwrap_or_default();
    if let Some(description) = description {
        episode.description_links = description_links(description);
        episode.chapters = episode_chapters(description, video_id);
        episode.description_timestamps = episode_description_timestamps(description, video_id);
    }
    let title = text(&header["title"]);
    ensure!(
        !title.trim().is_empty(),
        "YouTube Music returned an unnamed episode"
    );
    let artist = text(&header["straplineTextOne"]);
    let mut details = track_details(
        header,
        &runs,
        video_id,
        Some(Credits::parse(&[&header["straplineTextOne"]], false)),
    );
    details.episode = Some(episode);
    Ok(Track {
        id: video_id.to_owned(),
        title,
        artist: if artist.is_empty() {
            "Podcast".into()
        } else {
            artist
        },
        album: None,
        duration: details
            .episode
            .as_ref()
            .and_then(|episode| duration(&episode.duration_text)),
        thumbnail: thumbnail(&header["thumbnail"]),
        details,
    })
}

fn description_links(description: &Value) -> Vec<(std::ops::Range<usize>, reqwest::Url)> {
    if description["simpleText"].is_string() {
        return Vec::new();
    }
    let mut offset = 0;
    entries(&description["runs"])
        .filter_map(|run| {
            let text = run["text"].as_str()?;
            let start = offset;
            offset += text.len();
            let url = external_url(run.pointer("/navigationEndpoint/urlEndpoint/url")?)?;
            (!text.is_empty()).then_some((start..offset, url))
        })
        .collect()
}

/// A web link from YouTube's text that is safe to hand to the browser.
pub(crate) fn external_url(url: &Value) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(url.as_str()?).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn episode_timestamp(run: &Value, video_id: &str) -> Option<u32> {
    let endpoint = run.pointer("/navigationEndpoint/watchEndpoint")?;
    let label = run["text"].as_str()?;
    if endpoint["videoId"].as_str()? != video_id || label.is_empty() || label.contains(['\n', '\r'])
    {
        return None;
    }
    match endpoint.get("startTimeSeconds") {
        Some(value) => u32::try_from(value.as_u64()?).ok(),
        None if matches!(label, "0:00" | "00:00" | "0:00:00") => Some(0),
        None => None,
    }
}

fn episode_description_timestamps(
    description: &Value,
    video_id: &str,
) -> Vec<(std::ops::Range<usize>, u32)> {
    if description["simpleText"].is_string() {
        return Vec::new();
    }
    let mut offset = 0;
    entries(&description["runs"])
        .filter_map(|run| {
            let start = offset;
            offset += run["text"].as_str()?.len();
            Some((start..offset, episode_timestamp(run, video_id)?))
        })
        .collect()
}

fn episode_chapters(description: &Value, video_id: &str) -> Vec<Chapter> {
    let Some(runs) = description["runs"].as_array() else {
        return Vec::new();
    };
    let mut chapters = Vec::new();
    let mut starts = HashSet::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(start_seconds) = episode_timestamp(run, video_id) else {
            continue;
        };
        let mut title = String::new();
        for following in &runs[index + 1..] {
            if following.get("navigationEndpoint").is_some() {
                break;
            }
            let Some(text) = following["text"].as_str() else {
                break;
            };
            if let Some((line, _)) = text.split_once(['\n', '\r']) {
                title.push_str(line);
                break;
            }
            title.push_str(text);
        }
        let title = title.trim().trim_start_matches('-').trim();
        if !title.is_empty() && starts.insert(start_seconds) {
            chapters.push(Chapter {
                title: title.to_owned(),
                start_seconds,
            });
        }
    }
    chapters
}

fn apply_episode_page(page: &mut Page, data: &Value, browse_id: &str) -> Result<()> {
    if let Some(video_id) = browse_id.strip_prefix("MPED") {
        let track = episode_header(data, video_id)?;
        page.title = track.title.clone();
        page.description = track
            .details
            .episode
            .as_ref()
            .context("YouTube Music returned no podcast episode details")?
            .description
            .clone();
        page.shelves = vec![Shelf {
            items: vec![Item::Track(track)],
            layout: ShelfLayout::Songs,
            ..Default::default()
        }];
        page.continuation = None;
        page.editable = false;
        return Ok(());
    }
    if valid_show_id(browse_id) {
        associate_show(page, browse_id, &page.title.clone());
    }
    Ok(())
}

fn associate_show(page: &mut Page, show_id: &str, title: &str) {
    for item in page.shelves.iter_mut().flat_map(|shelf| &mut shelf.items) {
        if let Item::Track(track) = item
            && let Some(episode) = &mut track.details.episode
            && episode.show_id.is_none()
        {
            episode.show_id = Some(show_id.to_owned());
            track.artist = title.to_owned();
        }
    }
    let reloads = page.playlist_sort.iter_mut().chain(
        page.podcast
            .iter_mut()
            .flat_map(|podcast| &mut podcast.chips),
    );
    for continuation in page
        .continuation
        .iter_mut()
        .chain(reloads.map(|choice| &mut choice.reload))
    {
        continuation.show = Some((show_id.to_owned(), title.to_owned()));
    }
}

fn flex_columns(row: &Value) -> impl Iterator<Item = Option<&Value>> {
    entries(&row["flexColumns"])
        .map(|column| column.pointer("/musicResponsiveListItemFlexColumnRenderer/text"))
}

pub(crate) fn parse_item(value: &Value) -> Option<Item> {
    if let Some(button) = value.get("musicNavigationButtonRenderer") {
        let endpoint = button.pointer("/clickCommand/browseEndpoint")?;
        let mut link = BrowseLink::from_endpoint(endpoint, text(&button["buttonText"]))?;
        link.accent = button
            .pointer("/solid/leftStripeColor")
            .and_then(Value::as_u64)
            .map(|argb| (argb & 0xff_ffff) as u32);
        return Some(Item::Navigation(link));
    }
    let row = value
        .get("musicResponsiveListItemRenderer")
        .or_else(|| value.get("musicTwoRowItemRenderer"))
        .or_else(|| value.get("musicCardShelfRenderer"))
        .or_else(|| value.get("musicMultiRowListItemRenderer"))?;
    let mut columns = flex_columns(row);
    let title_value = columns.next().flatten().unwrap_or(&row["title"]);
    let title = text(title_value);
    if title.is_empty() {
        return None;
    }
    let endpoint = entries(&title_value["runs"])
        .next()
        .and_then(|run| run.get("navigationEndpoint"))
        .or_else(|| row.get("navigationEndpoint"));
    let video_id = row.pointer("/playlistItemData/videoId").and_then(Value::as_str)
        .or_else(|| endpoint?.pointer("/watchEndpoint/videoId")?.as_str())
        .or_else(|| row.pointer("/onTap/watchEndpoint/videoId")?.as_str())
        .or_else(|| row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")?.as_str());
    let mut metadata: Vec<_> = columns.flatten().collect();
    let column_count = metadata.len();
    metadata.extend([&row["subtitle"], &row["secondTitle"]]);
    metadata.extend(
        entries(&row["fixedColumns"])
            .filter_map(|v| v.pointer("/musicResponsiveListItemFixedColumnRenderer/text")),
    );
    if let Some(id) = video_id.filter(|id| valid_video_id(id)) {
        let runs: Vec<&Value> = metadata.iter().flat_map(|v| entries(&v["runs"])).collect();
        let mut episode = episode_context(row, id, &runs).ok()?;
        if let Some(episode) = &mut episode {
            episode.page_link = endpoint
                .and_then(|endpoint| endpoint.get("browseEndpoint"))
                .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, title.clone()))
                .filter(|link| link.id.strip_prefix("MPED") == Some(id));
        }
        let visible = &metadata[..column_count.max(1)];
        let credits = Credits::parse(visible, false);
        let artist = if let Some(episode) = &episode {
            episode
                .show_id
                .as_deref()
                .and_then(|id| {
                    runs.iter()
                        .filter(|run| run_browse_id(run) == Some(id))
                        .find_map(|run| run["text"].as_str())
                })
                .unwrap_or("Podcast")
                .to_owned()
        } else if credits.has_artist_link() {
            credits.artist_text()
        } else {
            // A secondary field can name the artist for menus and queue labels
            // without giving a plain occurrence in the visible row a destination.
            let secondary = Credits::parse(&metadata[visible.len()..], false);
            if secondary.has_artist_link() {
                secondary.artist_text()
            } else {
                metadata
                    .iter()
                    .map(|v| text(v))
                    .find(|s| !s.is_empty() && !s.starts_with("Song") && !s.starts_with("Video"))
                    .unwrap_or_else(|| "YouTube Music".into())
            }
        };
        // A duration is never a link, but an album such as JAY-Z's "4:44" can look like one.
        let linked = |run: &Value| run.get("navigationEndpoint").is_some();
        let duration = runs
            .iter()
            .filter(|r| !linked(r))
            .find_map(|r| r["text"].as_str().and_then(duration))
            .or_else(|| {
                metadata
                    .iter()
                    .filter(|value| !entries(&value["runs"]).any(linked))
                    .find_map(|value| duration(&text(value)))
            })
            .or_else(|| duration(&text(&row["lengthText"])))
            .or_else(|| {
                episode
                    .as_ref()
                    .and_then(|episode| duration(&episode.duration_text))
            });
        let mut details = track_details(row, &runs, id, Some(credits));
        if column_count > 1 {
            let columns: Vec<_> = visible
                .iter()
                .map(|column| credits::column_runs(column))
                .filter(|runs| !runs.is_empty())
                .collect();
            if columns.len() > 1 {
                details.byline_columns = Some(columns.into_boxed_slice());
            }
        }
        details.episode = episode;
        details.explicit = explicit(row);
        details.wide_thumbnail = wide_thumbnail(row);
        details.rank = ChartRank::from_row(row);
        details.unavailable =
            row["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT";
        return Some(Item::Track(Track {
            id: id.to_owned(),
            title,
            artist,
            album: details.album_link().map(|link| link.title.clone()),
            duration,
            thumbnail: thumbnail(row),
            details,
        }));
    }
    let id = endpoint?.pointer("/browseEndpoint/browseId")?.as_str()?;
    let mut details = collection_details(row, id);
    let subtitle = metadata.into_iter().find_map(|value| {
        let label = text(value);
        (!label.is_empty()).then_some((value, label))
    });
    if let Some((value, _)) = &subtitle
        && !value["simpleText"].is_string()
        && (id.starts_with("MPRE") || id.starts_with("VL"))
    {
        details.subtitle_runs = entries(&value["runs"])
            .filter_map(|run| {
                let label = run["text"].as_str()?.to_owned();
                let link = run
                    .pointer("/navigationEndpoint/browseEndpoint")
                    .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, label.clone()));
                Some(link.map_or(CreditRun::Plain(label), CreditRun::Link))
            })
            .collect();
        if details.subtitle_runs.iter().all(|run| run.link().is_none()) {
            details.subtitle_runs.clear();
        }
    }
    Some(Item::Collection(Collection {
        id: id.to_owned(),
        title,
        subtitle: subtitle.map(|(_, label)| label).unwrap_or_default(),
        thumbnail: thumbnail(row.get("thumbnailRenderer").unwrap_or(row)),
        details,
    }))
}

pub(crate) fn explicit(row: &Value) -> bool {
    ["badges", "subtitleBadges", "subtitleBadge"]
        .into_iter()
        .filter_map(|key| row[key].as_array())
        .flatten()
        .any(|badge| {
            badge.pointer("/musicInlineBadgeRenderer/icon/iconType")
                == Some(&json!("MUSIC_EXPLICIT_BADGE"))
        })
}

fn pinned(row: &Value) -> bool {
    let inline = ["badges", "subtitleBadges", "subtitleBadge"]
        .into_iter()
        .filter_map(|key| row[key].as_array())
        .flatten()
        .any(|badge| {
            matches!(
                badge
                    .pointer("/musicInlineBadgeRenderer/icon/iconType")
                    .and_then(Value::as_str),
                Some("KEEP" | "KEEP_FILLED")
            )
        });
    inline
        || entries(&row["additionalIcons"])
            .any(|icon| matches!(icon["iconType"].as_str(), Some("KEEP" | "KEEP_FILLED")))
}

pub(crate) fn wide_thumbnail(row: &Value) -> bool {
    find(row, "thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| thumbnails.last())
        .is_some_and(|thumbnail| {
            let width = thumbnail["width"].as_u64().unwrap_or(0);
            let height = thumbnail["height"].as_u64().unwrap_or(0);
            height > 0 && width * 10 > height * 13
        })
}

fn item_rating(row: &Value) -> Option<Rating> {
    let menu = row.pointer("/menu/menuRenderer")?;
    if let Some(rating) = entries(&menu["topLevelButtons"])
        .find_map(|button| button.pointer("/likeButtonRenderer/likeStatus"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
    {
        return Some(rating);
    }
    menu["items"]
        .as_array()?
        .iter()
        .filter_map(|item| item.get("toggleMenuServiceItemRenderer"))
        .find_map(|toggle| {
            let status = toggle
                .pointer("/defaultServiceEndpoint/likeEndpoint/status")?
                .as_str()?;
            match status {
                "LIKE" if toggle["isToggled"] == true => Some(Rating::Like),
                "LIKE" => Some(Rating::Indifferent),
                "INDIFFERENT" => Some(Rating::Like),
                _ => None,
            }
        })
}

fn collection_details(row: &Value, browse_id: &str) -> CollectionDetails {
    let menu = &row["menu"]["menuRenderer"];
    let playlist_id = browse_id.strip_prefix("VL").or_else(|| {
        entries(&menu["items"])
            .filter_map(|item| item.get("toggleMenuServiceItemRenderer"))
            .find_map(|toggle| {
                toggle
                    .pointer("/defaultServiceEndpoint/likeEndpoint/target/playlistId")?
                    .as_str()
            })
    });
    let subscribed = if browse_id.starts_with("UC") {
        row.pointer("/subscriptionButton/subscribeButtonRenderer")
            .into_iter()
            .chain(
                entries(&menu["topLevelButtons"])
                    .filter_map(|button| button.get("subscribeButtonRenderer")),
            )
            .find_map(|button| ArtistSubscription::from_button(button).ok())
            .map(|subscription| subscription.subscribed)
    } else {
        None
    };
    CollectionDetails {
        play: row.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint")
            .or_else(|| row.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint"))
            .or_else(|| find(&row["buttons"], "musicPlayButtonRenderer").and_then(|button| button.get("playNavigationEndpoint")))
            .and_then(PlaylistTarget::from_navigation)
            .or_else(|| card_action(row, "PLAY_ARROW"))
            .map(Arc::new),
        shuffle: collection_action(row, "MUSIC_SHUFFLE")
            .or_else(|| card_action(row, "MUSIC_SHUFFLE").map(Arc::new)),
        playlist_shuffle: None,
        mix: collection_action(row, "MIX").or_else(|| card_action(row, "MIX").map(Arc::new)),
        playlist_id: playlist_id.map(str::to_owned),
        saved: subscribed.or_else(|| item_rating(row).map(|rating| rating == Rating::Like)),
        explicit: explicit(row),
        pinned: pinned(row),
        new_release: entries(&row["badges"]).any(|badge| {
            badge.pointer("/textBadgeRenderer/label/runs/0/text").and_then(Value::as_str)
                == Some("NEW")
        }),
        rank: ChartRank::from_row(row),
        subtitle_runs: Vec::new(),
        thumbnail_corner: row.pointer("/thumbnailCornerOverlay/musicThumbnailRenderer").and_then(|overlay| {
            let title = overlay.pointer("/accessibilityData/accessibilityData/label")?.as_str()?;
            let owner = BrowseLink::from_endpoint(overlay.pointer("/onTap/browseEndpoint")?, title.to_owned())?;
            Some(Arc::new((thumbnail(&overlay["thumbnail"])?, owner)))
        }),
        editable: browse_id.strip_prefix("VL").filter(|id| !id.is_empty()).is_some_and(|id| {
            entries(&menu["items"])
                .any(|item| {
                    item.pointer("/menuNavigationItemRenderer/navigationEndpoint/playlistEditorEndpoint/playlistId")
                        .and_then(Value::as_str) == Some(id)
                })
        }),
        card: CardControls {
            actions: entries(&row["buttons"])
                .filter_map(|button| {
                    match button.pointer("/buttonRenderer/icon/iconType")?.as_str()? {
                        "PLAY_ARROW" => Some(CardAction::Play),
                        "MUSIC_SHUFFLE" => Some(CardAction::Shuffle),
                        "MIX" => Some(CardAction::Mix),
                        _ => None,
                    }
                })
                .collect(),
            chevron: row.get("endIcon").is_some(),
        },
    }
}

/// A top search result's own Play, Shuffle or Mix button.
fn card_action(row: &Value, icon: &str) -> Option<PlaylistTarget> {
    row["buttons"]
        .as_array()?
        .iter()
        .filter_map(|button| button.get("buttonRenderer"))
        .find(|button| button.pointer("/icon/iconType").and_then(Value::as_str) == Some(icon))
        .and_then(|button| PlaylistTarget::from_navigation(&button["command"]))
}

fn collection_action(row: &Value, icon: &str) -> Option<Arc<PlaylistTarget>> {
    let menu = row
        .pointer("/menu/menuRenderer")
        .or_else(|| find(&row["buttons"], "menuRenderer"))?;
    menu["items"]
        .as_array()?
        .iter()
        .filter_map(|item| item.get("menuNavigationItemRenderer"))
        .find(|item| item.pointer("/icon/iconType").and_then(Value::as_str) == Some(icon))
        .and_then(|item| PlaylistTarget::from_navigation(&item["navigationEndpoint"]))
        .map(Arc::new)
}

pub(crate) fn track_details(
    row: &Value,
    runs: &[&Value],
    video_id: &str,
    credits: Option<Credits>,
) -> TrackDetails {
    let byline_ids = runs.iter().filter_map(|run| run_browse_id(run));
    let watch = WatchTarget::from_row(row, video_id);
    let mut details = TrackDetails {
        plays: flex_columns(row)
            .skip(1)
            .flatten()
            .map(text)
            .find(|label| {
                label.starts_with(|c: char| c.is_ascii_digit())
                    && (label.ends_with(" plays") || label.ends_with(" views"))
            })
            .or_else(|| {
                ["viewCountText", "shortViewCountText"]
                    .into_iter()
                    .map(|key| text(&row[key]))
                    .find(|label| !label.is_empty())
            }),
        video: watch.as_ref().is_some_and(WatchTarget::is_video),
        watch: watch.map(Arc::new),
        rating: item_rating(row),
        resume_seconds: crate::listening::account_progress(row),
        set_video_id: row
            .pointer("/playlistItemData/playlistSetVideoId")
            .and_then(Value::as_str)
            .or_else(|| row["playlistItemData"]["setVideoId"].as_str())
            .map(str::to_owned),
        artist_id: byline_ids
            .clone()
            .find(|id| valid_artist_id(id))
            .map(str::to_owned),
        album_id: byline_ids
            .clone()
            .find(|id| id.starts_with("MPRE"))
            .map(str::to_owned),
        year: runs
            .iter()
            .filter(|run| run.get("navigationEndpoint").is_none())
            .filter_map(|run| run["text"].as_str())
            .find(|text| text.len() == 4 && text.bytes().all(|byte| byte.is_ascii_digit()))
            .map(str::to_owned),
        ..Default::default()
    };
    details.links = runs
        .iter()
        .filter_map(|run| credits::run_link(run))
        .collect();
    if let Some(credits) = credits {
        let text: String = credits.visible().map(CreditRun::label).collect();
        details.byline = (!text.is_empty()).then_some(text);
        details.credits = Some(credits);
    }
    for item in entries(&row["menu"]["menuRenderer"]["items"]) {
        let navigation = &item["menuNavigationItemRenderer"];
        let endpoint = &navigation["navigationEndpoint"]["browseEndpoint"];
        let menu_browse_id = endpoint["browseId"].as_str();
        if let Some(id) = menu_browse_id.filter(|id| id.starts_with("MPTC")) {
            details.credits_id = Some(id.to_owned());
        }
        // Search rows name the album only in their menu's Go to album.
        if details.album_id.is_none()
            && let Some(id) = menu_browse_id.filter(|id| id.starts_with("MPRE"))
        {
            details.album_id = Some(id.to_owned());
        }
        if details.artist_id.is_none()
            && navigation["icon"]["iconType"] == "ARTIST"
            && let Some(artist) = BrowseLink::from_endpoint(endpoint, text(&navigation["text"]))
            && valid_artist_id(&artist.id)
        {
            details.artist_id = Some(artist.id);
        }
        let Some(menu) = item
            .get("toggleMenuServiceItemRenderer")
            .or_else(|| item.get("menuServiceItemRenderer"))
        else {
            continue;
        };
        let icon = menu
            .pointer("/defaultIcon/iconType")
            .or_else(|| menu.pointer("/icon/iconType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let token = |key: &str| {
            menu.get(key)
                .and_then(|v| v.pointer("/feedbackEndpoint/feedbackToken"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        if let Some(action) = menu
            .pointer("/serviceEndpoint/playlistEditEndpoint/actions")
            .and_then(Value::as_array)
            .and_then(|actions| {
                actions
                    .iter()
                    .find(|action| action["action"] == "ACTION_REMOVE_VIDEO")
            })
        {
            details.set_video_id = action["setVideoId"].as_str().map(str::to_owned);
        }
        match icon {
            "BOOKMARK_BORDER" => {
                details.in_library = Some(menu["isToggled"].as_bool().unwrap_or(false));
                details.add_library = token("defaultServiceEndpoint");
                details.remove_library = token("toggledServiceEndpoint");
            }
            "BOOKMARK" => {
                details.in_library = Some(true);
                details.add_library = token("toggledServiceEndpoint");
                details.remove_library = token("defaultServiceEndpoint");
            }
            "REMOVE_FROM_HISTORY" => details.remove_history = token("serviceEndpoint"),
            _ => {}
        }
    }
    details
}

fn parse_shelf(wrapper: &Value, kind: &str, shelf: &Value) -> Option<Shelf> {
    let contents = shelf.get("contents").unwrap_or(&shelf["items"]);
    let contents = contents.as_array().map(Vec::as_slice).unwrap_or_default();
    let carousel = &shelf["header"]["musicCarouselShelfBasicHeaderRenderer"];
    let mut items = Vec::new();
    if kind == "musicCardShelfRenderer" {
        items.extend(parse_item(wrapper));
    }
    items.extend(contents.iter().filter_map(parse_item));
    if items.is_empty() {
        return None;
    }
    let title = match kind {
        "musicCarouselShelfRenderer" => text(&carousel["title"]),
        "gridRenderer" => text(&shelf["header"]["gridHeaderRenderer"]["title"]),
        "musicCardShelfRenderer" => {
            let card_title = text(&shelf["title"]);
            for item in &mut items {
                if let Item::Track(track) = item
                    && (track.artist == "YouTube Music" || track.artist.ends_with(" plays"))
                {
                    track.artist.clone_from(&card_title);
                }
            }
            // The card names its related songs in a message above the rows.
            contents
                .iter()
                .find_map(|item| item.pointer("/messageRenderer/text"))
                .map(text)
                .unwrap_or_default()
        }
        _ => text(&shelf["title"]),
    };
    let layout = match kind {
        "musicCardShelfRenderer" => ShelfLayout::Featured,
        _ => match shelf_layout(contents) {
            ShelfLayout::Cards if shelf["itemSize"] == "COLLECTION_STYLE_ITEM_SIZE_SMALL" => {
                ShelfLayout::SmallCards
            }
            ShelfLayout::Cards if matches!(kind, "gridRenderer" | "musicGridRenderer") => {
                ShelfLayout::Grid
            }
            layout => layout,
        },
    };
    let more = BrowseLink::from_endpoint(
        &shelf["bottomEndpoint"]["browseEndpoint"],
        text(&shelf["bottomText"]),
    )
    .map(ShelfMore::Browse)
    .or_else(|| {
        let button = carousel.pointer("/moreContentButton/buttonRenderer")?;
        let title = text(&button["text"]);
        let endpoint = &button["navigationEndpoint"];
        let Some(watch) = endpoint.get("watchEndpoint") else {
            return BrowseLink::from_endpoint(&endpoint["browseEndpoint"], title)
                .map(ShelfMore::Browse);
        };
        // Play all starts from one of the shelf's own songs.
        let watch = WatchTarget::from_endpoint(watch)?;
        let first = watch.video_id()?;
        let playable = items
            .iter()
            .any(|item| item.playable_track().is_some_and(|track| track.id == first));
        (playable && !title.is_empty()).then(|| ShelfMore::Play {
            title,
            watch: Arc::new(watch),
        })
    });
    let header_thumbnail = carousel
        .pointer("/thumbnail/musicThumbnailRenderer")
        .and_then(|renderer| {
            let url = thumbnail(renderer)?;
            let circle = renderer["thumbnailCrop"].as_str() == Some("MUSIC_THUMBNAIL_CROP_CIRCLE")
                || url.contains("googleusercontent.com/a/");
            Some(ShelfThumbnail { url, circle })
        });
    Some(Shelf {
        title,
        thumbnail: header_thumbnail,
        items,
        layout,
        rows_per_column: shelf["numItemsPerColumn"]
            .as_str()
            .and_then(|rows| rows.parse().ok()),
        more,
        strapline: text(&carousel["strapline"]).to_uppercase(),
    })
}

fn parse_shelves(value: &Value, shelves: &mut Vec<Shelf>) {
    match value {
        Value::Object(map) => {
            for key in [
                "musicCarouselShelfRenderer",
                "musicShelfRenderer",
                "musicPlaylistShelfRenderer",
                "musicCardShelfRenderer",
                "itemSectionRenderer",
                "musicPlaylistShelfContinuation",
                "musicShelfContinuation",
                "musicGridRenderer",
                "gridRenderer",
            ] {
                if let Some(shelf) = map.get(key) {
                    shelves.extend(parse_shelf(value, key, shelf));
                    return;
                }
            }
            for child in map.values() {
                parse_shelves(child, shelves);
            }
        }
        Value::Array(items) => {
            let mut rows = Vec::new();
            let mut start = 0;
            let flush = |shelves: &mut Vec<Shelf>, rows: &mut Vec<Item>, contents: &[Value]| {
                if !rows.is_empty() {
                    shelves.push(Shelf {
                        items: std::mem::take(rows),
                        layout: shelf_layout(contents),
                        ..Default::default()
                    });
                }
            };
            for (index, item) in items.iter().enumerate() {
                if item.get("musicCardShelfRenderer").is_none()
                    && let Some(row) = parse_item(item)
                {
                    rows.push(row);
                    continue;
                }
                flush(shelves, &mut rows, &items[start..index]);
                parse_shelves(item, shelves);
                start = index + 1;
            }
            flush(shelves, &mut rows, &items[start..]);
        }
        _ => {}
    }
}

fn shelf_layout(items: &[Value]) -> ShelfLayout {
    let mut two_row = items
        .iter()
        .filter_map(|item| item.get("musicTwoRowItemRenderer"));
    if let Some(first) = two_row.next()
        && std::iter::once(first).chain(two_row).all(|item| {
            item["aspectRatio"].as_str()
                == Some("MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9")
        })
    {
        return ShelfLayout::Videos;
    }
    if items
        .iter()
        .any(|item| item.get("musicMultiRowListItemRenderer").is_some())
    {
        return ShelfLayout::Episodes;
    }
    if items
        .iter()
        .any(|item| item.get("musicResponsiveListItemRenderer").is_some())
    {
        return ShelfLayout::Songs;
    }
    ShelfLayout::Cards
}

fn owned_continuation(owner: &Value) -> Option<Continuation> {
    entries(&owner["continuations"])
        .find_map(|entry| {
            entry
                .pointer("/nextContinuationData/continuation")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            owner["contents"].as_array()?.iter().find_map(|entry| {
                entry
                    .pointer(
                        "/continuationItemRenderer/continuationEndpoint/continuationCommand/token",
                    )
                    .and_then(Value::as_str)
            })
        })
        .filter(|token| !token.is_empty())
        .map(Continuation::new)
}

fn parse_playlist_suggestions(
    response: &Value,
    playlist_id: &str,
    previous: &Continuation,
) -> Result<PlaylistSuggestions> {
    let payload = &response["continuationContents"];
    let (shelf, related) = if let Some(sections) = payload
        .pointer("/sectionListContinuation/contents")
        .and_then(Value::as_array)
    {
        let mut related = Vec::new();
        for section in sections {
            if section.get("musicCarouselShelfRenderer").is_some() {
                parse_shelves(section, &mut related);
            }
        }
        let shelf = sections
            .iter()
            .find_map(|section| section.get("musicShelfRenderer"))
            .unwrap_or(&Value::Null);
        (shelf, Some(related))
    } else if let Some(shelf) = payload
        .get("musicShelfContinuation")
        .filter(|shelf| shelf.is_object())
    {
        (shelf, None)
    } else {
        bail!("YouTube Music returned an unrecognized playlist Suggestions response");
    };
    let playlist_id = playlist_id.strip_prefix("VL").unwrap_or(playlist_id);
    let tracks = entries(&shelf["contents"])
        .filter_map(|entry| {
            let row = entry.get("musicResponsiveListItemRenderer")?;
            let Item::Track(track) = parse_item(entry)? else {
                return None;
            };
            let addable = suggestion_addable(row, playlist_id, &track.id);
            Some(PlaylistSuggestion { track, addable })
        })
        .collect();
    let reload = entries(&shelf["continuations"]).find_map(|entry| {
        let token = entry
            .pointer("/reloadContinuationData/continuation")?
            .as_str()?;
        Continuation::from_page(token, response, previous.session.clone(), Some(previous)).ok()
    });
    Ok(PlaylistSuggestions {
        tracks,
        reload,
        related,
        auto_reload_when_empty: shelf["autoReloadWhenEmpty"].as_bool().unwrap_or(false),
    })
}

fn suggestion_addable(row: &Value, playlist_id: &str, video_id: &str) -> bool {
    let Some(endpoint) = row.pointer(
        "/fixedColumns/1/musicResponsiveListItemFixedColumnRenderer/button/buttonRenderer/command/playlistEditEndpoint",
    ) else {
        return false;
    };
    let Some(target) = endpoint["playlistId"].as_str() else {
        return false;
    };
    let Some([action]) = endpoint["actions"].as_array().map(Vec::as_slice) else {
        return false;
    };
    !playlist_id.is_empty()
        && target.strip_prefix("VL").unwrap_or(target) == playlist_id
        && action["action"] == "ACTION_ADD_VIDEO"
        && action["addedVideoId"] == video_id
}

pub fn parse_page(data: &Value, fallback_title: &str) -> Result<Page> {
    parse_browse_page(data, fallback_title, false)
}

fn parse_browse_page(data: &Value, fallback_title: &str, append: bool) -> Result<Page> {
    let mut shelves = Vec::new();
    parse_shelves(data, &mut shelves);
    let editable_header = find(data, "musicEditablePlaylistDetailHeaderRenderer");
    let edit_metadata = editable_header
        .and_then(|header| header.pointer("/editHeader/musicPlaylistEditHeaderRenderer"));
    let header = [
        "musicResponsiveHeaderRenderer",
        "musicDetailHeaderRenderer",
        "musicImmersiveHeaderRenderer",
    ]
    .iter()
    .find_map(|key| find(editable_header.unwrap_or(data), key));
    // A user's channel names itself beside its photo, with Subscribe but no artist hero.
    let profile_header = data
        .pointer("/header/musicVisualHeaderRenderer")
        .filter(|_| header.is_none());
    let header = header.or(profile_header);
    let artist_header = data
        .pointer("/header/musicImmersiveHeaderRenderer")
        .or(profile_header);
    let subscription_button = artist_header
        .and_then(|header| header.pointer("/subscriptionButton/subscribeButtonRenderer"))
        .filter(|button| ArtistSubscription::from_button(button).is_ok());
    let artist_action = |button: &str, icon: &str| {
        let button = &artist_header?[button]["buttonRenderer"];
        if button["icon"]["iconType"] != icon {
            return None;
        }
        PlaylistTarget::from_navigation(&button["navigationEndpoint"]).map(Arc::new)
    };
    let subscribed = subscription_button.and_then(|button| button["subscribed"].as_bool());
    // Pages behind a shelf's More button name the shelf only in a plain title header.
    let title = header
        .or_else(|| data.pointer("/header/musicHeaderRenderer"))
        .map(|header| text(&header["title"]))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.to_owned());
    let description_value = edit_metadata
        .and_then(|header| header.get("description"))
        .or_else(|| {
            let description = header?.get("description")?;
            description
                .pointer("/musicDescriptionShelfRenderer/description")
                .or(Some(description))
        });
    let description = description_value.map(text).unwrap_or_default();
    let playlist_shelf = find(data, "musicPlaylistShelfRenderer")
        .or_else(|| find(data, "musicPlaylistShelfContinuation"));
    let continuation = match playlist_shelf
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))
        .or_else(|| data.get("sectionListContinuation"))
    {
        Some(owner) => owned_continuation(owner),
        None if editable_header.is_some() => None,
        None => find(data, "nextContinuationData")
            .and_then(|v| v["continuation"].as_str())
            .or_else(|| find(data, "continuationCommand").and_then(|v| v["token"].as_str()))
            .filter(|token| !token.is_empty())
            .map(Continuation::new),
    };
    if shelves.is_empty()
        && find(data, "contents").is_none()
        && !(append && data["responseContext"].is_object())
    {
        bail!("YouTube Music returned no music. Try again or open a different collection.");
    }
    let (playlist_sort, podcast) = podcast_controls(data).map_or_else(
        || (playlist_sort(data, playlist_shelf), None),
        |(sort, filters)| (sort, Some(filters)),
    );
    let about = entries(&data["contents"]["sectionListRenderer"]["contents"])
        .find_map(|section| section.get("musicDescriptionShelfRenderer"))
        .and_then(|shelf| {
            let description = text(&shelf["description"]);
            if description.trim().is_empty() {
                return None;
            }
            let title = text(&shelf["header"]);
            let subheader = Some(text(&shelf["subheader"])).filter(|s| !s.trim().is_empty());
            let footer = Some(text(&shelf["footer"])).filter(|s| !s.trim().is_empty());
            Some(DescriptionSection {
                title,
                subheader,
                description,
                footer,
            })
        });
    let mut page = Page {
        title,
        header: header.map(|header| PageHeader {
            collection: {
                let mut details = collection_details(header, "");
                if editable_header.is_none()
                    && let Some((shuffled, play, shuffle)) = playlist_header_playback(data, header)
                {
                    details.play = Some(Arc::new(play));
                    details.shuffle = Some(Arc::new(shuffle));
                    details.playlist_shuffle = Some(shuffled);
                }
                let save_button = entries(&header["buttons"])
                    .filter_map(|button| button.get("toggleButtonRenderer"))
                    .find(|button| {
                        matches!(
                            button
                                .pointer("/defaultIcon/iconType")
                                .and_then(Value::as_str),
                            Some("BOOKMARK" | "BOOKMARK_BORDER")
                        )
                    });
                details.saved = details
                    .saved
                    .or_else(|| save_button.and_then(|button| button["isToggled"].as_bool()));
                details.playlist_id = details
                    .playlist_id
                    .or_else(|| {
                        details
                            .play
                            .as_ref()
                            .and_then(|target| target.0.playlist_id.clone())
                    })
                    .or_else(|| {
                        save_button
                            .and_then(|button| {
                                button.pointer(
                                    "/defaultServiceEndpoint/likeEndpoint/target/playlistId",
                                )
                            })
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                details
            },
            thumbnail: thumbnail(&header["thumbnail"])
                .or_else(|| thumbnail(&header["foregroundThumbnail"])),
            wide_thumbnail: wide_thumbnail(&header["thumbnail"]),
            profile: profile_header.is_some(),
            artist: {
                let artist = text(&header["straplineTextOne"]);
                (!artist.is_empty()).then(|| {
                    entries(&header["straplineTextOne"]["runs"])
                        .find_map(|run| {
                            BrowseLink::from_endpoint(
                                &run["navigationEndpoint"]["browseEndpoint"],
                                artist.clone(),
                            )
                        })
                        .map_or(HeaderArtist::Text(artist), HeaderArtist::Link)
                })
            },
            artist_thumbnail: thumbnail(&header["straplineThumbnail"]),
            owner: header
                .pointer("/facepile/avatarStackViewModel/text/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            owner_thumbnail: header
                .pointer(
                    "/facepile/avatarStackViewModel/avatars/0/avatarViewModel/image/sources/0/url",
                )
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("https://"))
                .map(str::to_owned),
            stats: text(&header["secondSubtitle"]),
            subtitle: ["subtitle", "monthlyListenerCount"]
                .into_iter()
                .map(|key| text(&header[key]))
                .filter(|part| !part.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" • "),
            shuffle: artist_action("playButton", "MUSIC_SHUFFLE"),
            mix: artist_action("startRadioButton", "MIX"),
            suggestions: None,
            related_playlists: None,
            subscribed,
            subscription_label: subscription_button
                .map(|button| {
                    text(
                        &button[if subscribed == Some(true) {
                            "subscribedButtonText"
                        } else {
                            "unsubscribedButtonText"
                        }],
                    )
                })
                .unwrap_or_default(),
            subscriber_count: subscription_button
                .and_then(|button| {
                    [
                        "shortSubscriberCountText",
                        "longSubscriberCountText",
                        "subscriberCountText",
                    ]
                    .into_iter()
                    .map(|key| text(&button[key]))
                    .find(|text| !text.trim().is_empty())
                })
                .unwrap_or_default(),
            about_views: artist_header
                .and_then(|_| find(data, "musicDescriptionShelfRenderer"))
                .map(|shelf| text(&shelf["subheader"]))
                .unwrap_or_default(),
            description_links: description_value.map(description_links).unwrap_or_default(),
        }),
        shelves,
        about,
        continuation,
        editable: editable_header.is_some(),
        description,
        privacy: edit_metadata
            .and_then(|v| v["privacy"].as_str())
            .filter(|privacy| matches!(*privacy, "PRIVATE" | "UNLISTED" | "PUBLIC"))
            .map(str::to_owned),
        library: library_filters(data),
        playlist_sort,
        podcast,
        ..Default::default()
    };
    if let Some((raw, header)) = header.zip(page.header.as_ref())
        && matches!(
            text(&raw["subtitle"]).split(" • ").next(),
            Some("Album" | "Single" | "EP")
        )
    {
        let (artist, artist_id) = match &header.artist {
            Some(HeaderArtist::Link(link)) => (Some(link.title.clone()), Some(link.id.clone())),
            Some(HeaderArtist::Text(name)) => (Some(name.clone()), None),
            None => (None, None),
        };
        AlbumMetadata {
            title: page.title.clone(),
            artist,
            artist_id,
            thumbnail: header.thumbnail.clone(),
        }
        .apply(&mut page);
    }
    Ok(page)
}

#[derive(Clone)]
struct AlbumMetadata {
    title: String,
    artist: Option<String>,
    artist_id: Option<String>,
    thumbnail: Option<String>,
}

impl AlbumMetadata {
    fn apply(&self, page: &mut Page) {
        for item in page.shelves.iter_mut().flat_map(|shelf| &mut shelf.items) {
            let Item::Track(track) = item else { continue };
            if track.details.episode.is_some() {
                continue;
            }
            // A row that names no artist shows its play count instead, even
            // when its menu's Go to artist links one.
            let named = track
                .details
                .credits
                .as_ref()
                .is_some_and(Credits::has_artist_link);
            if !named && let Some(artist) = &self.artist {
                track.artist.clone_from(artist);
            }
            if track.details.artist_id.is_none() {
                track.details.artist_id.clone_from(&self.artist_id);
            }
            if track.album.is_none() {
                track.album = Some(self.title.clone());
            }
            if track.thumbnail.is_none() {
                track.thumbnail.clone_from(&self.thumbnail);
            }
        }
        if let Some(continuation) = &mut page.continuation {
            continuation.album = Some(self.clone());
        }
    }
}

/// Reads the chips and sort menu above a library page or its sorted reload.
fn library_filters(data: &Value) -> Option<LibraryFilters> {
    let list = data
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))?;
    let header = list.pointer("/header/musicSideAlignedItemRenderer")?;
    let chips = header["startItems"]
        .as_array()?
        .iter()
        .find_map(|item| item.pointer("/chipCloudRenderer/chips")?.as_array())?;
    // Chips wrap their browse in a command list beside a client-side persist command.
    fn browse(command: &Value) -> Option<&Value> {
        command.get("browseEndpoint").or_else(|| {
            command
                .pointer("/commandExecutorCommand/commands")?
                .as_array()?
                .iter()
                .find_map(|command| command.get("browseEndpoint"))
        })
    }
    let mut filters = LibraryFilters::default();
    for chip in chips
        .iter()
        .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    {
        let selected = chip["isSelected"].as_bool().unwrap_or(false);
        let label = text(&chip["text"]);
        if label.trim().is_empty() {
            if chip.pointer("/icon/iconType").and_then(Value::as_str) == Some("CLOSE") {
                filters.clear = browse(&chip["navigationEndpoint"])
                    .and_then(|endpoint| BrowseLink::from_endpoint(endpoint, "Library".into()));
            }
            continue;
        }
        let command = &chip[if selected {
            "onDeselectedCommand"
        } else {
            "navigationEndpoint"
        }];
        if let Some(target) =
            browse(command).and_then(|endpoint| BrowseLink::from_endpoint(endpoint, label.clone()))
        {
            filters.chips.push(BrowseChoice {
                label,
                selected,
                target,
            });
        } else if let Some(token) = command
            .pointer(
                "/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation",
            )
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        {
            filters.reload_chips.push(SortChoice {
                label,
                selected,
                reload: Continuation::new(token),
            });
        }
    }
    if let Some(button) =
        entries(&header["endItems"]).find_map(|item| item.get("musicSortFilterButtonRenderer"))
    {
        let current = text(&button["title"]);
        for option in entries(&button["menu"]["musicMultiSelectMenuRenderer"]["options"])
            .filter_map(|option| option.get("musicMultiSelectMenuItemRenderer"))
        {
            let label = text(&option["title"]);
            let token = entries(&option["selectedCommand"]["commandExecutorCommand"]["commands"])
                .find_map(|command| {
                    command
                        .pointer("/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation")?
                        .as_str()
                })
                .filter(|token| !token.is_empty());
            if let Some(token) = token
                && !label.trim().is_empty()
            {
                filters.sort.push(SortChoice {
                    selected: label == current,
                    label,
                    reload: Continuation::new(token),
                });
            }
        }
    }
    filters.empty = find(list, "messageRenderer").map(|message| {
        (
            text(&message["text"]),
            text(&message["subtext"]["messageSubtextRenderer"]["text"]),
        )
    });
    Some(filters)
}

fn command_entities(update: &Value) -> HashMap<&str, &Value> {
    entries(&update["entityBatchUpdate"]["mutations"])
        .filter_map(|mutation| {
            Some((
                mutation["entityKey"].as_str()?,
                mutation.pointer("/payload/commandEntity/command")?,
            ))
        })
        .collect()
}

fn playlist_header_playback(
    data: &Value,
    header: &Value,
) -> Option<(bool, PlaylistTarget, PlaylistTarget)> {
    let buttons = &header["buttons"];
    let play_key = find(buttons, "musicPlayButtonRenderer")?["onTapCommandEntityKey"].as_str()?;
    let toggle = entries(buttons)
        .filter_map(|button| button.get("toggleButtonRenderer"))
        .find(|button| {
            button
                .pointer("/defaultIcon/iconType")
                .and_then(Value::as_str)
                == Some("MUSIC_SHUFFLE")
        })?;
    let shuffled = toggle["isToggled"].as_bool()?;
    let change = &toggle[if shuffled {
        "toggledServiceEndpoint"
    } else {
        "defaultServiceEndpoint"
    }];
    let toggle_key =
        entries(&change["commandExecutorCommand"]["commands"]).find_map(|command| {
            command
                .pointer("/executeEntityCommand/commandEntityKey")?
                .as_str()
        })?;
    let commands = command_entities(&data["frameworkUpdates"]);
    let normal = PlaylistTarget::from_navigation(commands.get(play_key)?)?;
    let mutations = command_entities(commands.get(toggle_key)?.get("entityUpdateCommand")?);
    let alternate = PlaylistTarget::from_navigation(mutations.get(play_key)?)?;
    if normal.0.playlist_id.is_none() || normal.0.playlist_id != alternate.0.playlist_id {
        return None;
    }
    Some(if shuffled {
        (shuffled, alternate, normal)
    } else {
        (shuffled, normal, alternate)
    })
}

/// A playlist's Sort options. Each one names a command entity sent alongside
/// the page, and that entity holds the continuation that reloads the songs.
fn playlist_sort(data: &Value, playlist_shelf: Option<&Value>) -> Vec<SortChoice> {
    let Some(menu) = playlist_shelf
        .and_then(|shelf| shelf.pointer("/header/musicSideAlignedItemRenderer/startItems"))
        .and_then(|items| find(items, "sortFilterSubMenuRenderer"))
    else {
        return Vec::new();
    };
    let commands = command_entities(&data["frameworkUpdates"]);
    entries(&menu["subMenuItems"])
        .filter_map(|item| {
            let label = item["title"].as_str()?.trim();
            let endpoint = &item["navigationEndpoint"];
            let command = endpoint
                .pointer("/executeEntityCommand/commandEntityKey")
                .and_then(Value::as_str)
                .and_then(|key| commands.get(key).copied())
                .unwrap_or(endpoint);
            let token = command
                .pointer("/browseSectionListReloadEndpoint/continuation/reloadContinuationData/continuation")?
                .as_str()
                .filter(|token| !token.is_empty())?;
            (!label.is_empty()).then(|| SortChoice {
                label: label.to_owned(),
                selected: item["selected"].as_bool().unwrap_or(false),
                reload: Continuation::new(token),
            })
        })
        .collect()
}

fn secondary_sections(data: &Value) -> Option<&Value> {
    data.pointer(SECONDARY_SECTIONS)
        .or_else(|| data.pointer("/continuationContents/sectionListContinuation"))
}

fn podcast_controls(data: &Value) -> Option<(Vec<SortChoice>, PodcastFilters)> {
    let section = secondary_sections(data)?;
    let chips = || {
        entries(&section["header"]["chipCloudRenderer"]["chips"])
            .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    };
    let reload = |command: &Value| {
        let endpoint = command.get("browseSectionListReloadEndpoint")?;
        if !valid_show_id(endpoint["targetId"].as_str()?.strip_prefix("browse-feed")?) {
            return None;
        }
        let token = endpoint
            .pointer("/continuation/reloadContinuationData/continuation")?
            .as_str()?;
        (!token.is_empty()).then(|| Continuation::new(token))
    };
    let (sort, menu) = chips().find_map(|chip| {
        Some((
            text(&chip["text"]),
            chip.pointer("/navigationEndpoint/openPopupAction/popup/menuPopupRenderer/items")?,
        ))
    })?;
    let sort_choices = entries(menu)
        .filter_map(|entry| {
            let item = entry.get("menuNavigationItemRenderer")?;
            let label = text(&item["text"]);
            (!label.is_empty()).then_some(SortChoice {
                selected: label == sort,
                label,
                reload: reload(&item["navigationEndpoint"])?,
            })
        })
        .collect::<Vec<_>>();
    if sort_choices.is_empty() {
        return None;
    }
    let chips = chips()
        .filter_map(|chip| {
            let selected = chip["isSelected"].as_bool()?;
            let label = text(&chip["text"]);
            let command = if selected {
                "onDeselectedCommand"
            } else {
                "navigationEndpoint"
            };
            (!label.is_empty()).then_some(SortChoice {
                label,
                selected,
                reload: reload(&chip[command])?,
            })
        })
        .collect();
    let contents = data
        .pointer("/continuationContents/musicShelfContinuation/contents")
        .unwrap_or(&section["contents"]);
    let empty = find(contents, "messageRenderer")
        .map(|message| text(&message["text"]))
        .filter(|message| !message.is_empty());
    Some((
        sort_choices,
        PodcastFilters {
            chips,
            empty,
            reload: None,
        },
    ))
}

pub(crate) fn parse_home(data: &Value, title: &str) -> Result<Page> {
    let mut page = parse_page(data, title)?;
    page.background = thumbnail(&data["background"]);
    page.chips = home_choices(data)?;
    Ok(page)
}

fn home_choices(data: &Value) -> Result<Vec<BrowseChoice>> {
    let Some(chips) = data.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/header/chipCloudRenderer/chips").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut choices = Vec::new();
    let mut reset: Option<BrowseLink> = None;
    let mut selected_count = 0;
    for chip in chips
        .iter()
        .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    {
        let label = text(&chip["text"]);
        ensure!(
            !label.trim().is_empty(),
            "YouTube Music returned an unreadable Home filter"
        );
        let selected = chip["isSelected"]
            .as_bool()
            .context("YouTube Music did not identify the selected Home filter")?;
        let target =
            BrowseLink::from_endpoint(&chip["navigationEndpoint"]["browseEndpoint"], "Home".into())
                .context("YouTube Music returned an invalid Home filter")?;
        let deselect = BrowseLink::from_endpoint(
            &chip["onDeselectedCommand"]["browseEndpoint"],
            "Home".into(),
        )
        .context("YouTube Music returned an invalid Home reset filter")?;
        ensure!(
            target.id == "FEmusic_home" && deselect.id == "FEmusic_home",
            "YouTube Music returned an invalid Home filter destination"
        );
        ensure!(
            reset.as_ref().is_none_or(|reset| reset == &deselect),
            "YouTube Music returned conflicting Home reset filters"
        );
        reset = Some(deselect.clone());
        selected_count += usize::from(selected);
        choices.push(BrowseChoice {
            label,
            selected,
            target: if selected { deselect } else { target },
        });
    }
    ensure!(
        selected_count <= 1,
        "YouTube Music returned conflicting selected Home filters"
    );
    Ok(choices)
}

fn valid_chart_country(country: &str) -> bool {
    country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn chart_choices(data: &Value, current: &BrowseLink) -> Result<(Vec<BrowseChoice>, Option<usize>)> {
    let mutations = data
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")
        .and_then(Value::as_array)
        .context("YouTube Music did not return chart country state")?;
    let entities = |kind: &str| -> HashMap<&str, &Value> {
        mutations
            .iter()
            .filter_map(|mutation| {
                let entity = mutation["payload"].get(kind)?;
                Some((entity["id"].as_str()?, entity))
            })
            .collect()
    };
    let forms = entities("musicForm");
    let states = entities("musicFormBooleanChoice");
    let sections = data.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents").and_then(Value::as_array)
        .context("YouTube Music did not return chart country choices")?;
    let options = sections
        .iter()
        .filter_map(|section| {
            section
                .pointer("/musicShelfRenderer/subheaders")
                .and_then(Value::as_array)
        })
        .flatten()
        .filter_map(|header| {
            header
                .pointer("/musicSideAlignedItemRenderer/startItems")
                .and_then(Value::as_array)
        })
        .flatten()
        .find_map(|item| {
            item.pointer("/musicSortFilterButtonRenderer/menu/musicMultiSelectMenuRenderer/options")
                .and_then(Value::as_array)
        })
        .context("YouTube Music did not return chart country choices")?;
    let mut choices = Vec::new();
    let mut countries = HashSet::new();
    let mut divider = None;
    for option in options {
        if option.get("musicMenuItemDividerRenderer").is_some() {
            divider = divider.or((!choices.is_empty()).then_some(choices.len()));
            continue;
        }
        let Some(option) = option.get("musicMultiSelectMenuItemRenderer") else {
            continue;
        };
        let parsed = (|| {
            let key = option["formItemEntityKey"].as_str()?;
            let state = states.get(key)?;
            let parent = state["parentFormEntityKey"].as_str()?;
            let form = forms.get(parent)?;
            if !form["booleanChoiceEntityKeys"]
                .as_array()?
                .iter()
                .any(|value| value.as_str() == Some(key))
            {
                return None;
            }
            let country = state["opaqueToken"].as_str()?;
            if !valid_chart_country(country) {
                return None;
            }
            let selected = state["selected"].as_bool()?;
            let label = text(&option["title"]);
            if label.trim().is_empty() {
                return None;
            }
            let mut target = match option.get("selectedCommand") {
                Some(command) => {
                    let commands = command
                        .pointer("/commandExecutorCommand/commands")?
                        .as_array()?;
                    let mut checked = commands
                        .iter()
                        .filter_map(|command| command.get("musicCheckboxFormItemMutatedCommand"))
                        .filter(|command| command["newCheckedState"] == true);
                    if checked.next()?["formItemEntityKey"].as_str() != Some(key)
                        || checked.next().is_some()
                    {
                        return None;
                    }
                    let mut binders = commands
                        .iter()
                        .filter_map(|command| command.get("musicBrowseFormBinderCommand"));
                    let binder = binders.next()?;
                    if binders.next().is_some() || binder["formEntityKey"].as_str() != Some(parent)
                    {
                        return None;
                    }
                    BrowseLink::from_endpoint(&binder["browseEndpoint"], "Charts".into())?
                }
                None if selected => BrowseLink {
                    title: "Charts".into(),
                    ..current.clone()
                },
                None => return None,
            };
            if target.id != "FEmusic_charts" {
                return None;
            }
            target.chart_country = Some(country.to_owned());
            target.validate().ok()?;
            Some(BrowseChoice {
                label,
                selected,
                target,
            })
        })();
        if let Some(choice) = parsed
            && countries.insert(choice.target.chart_country.clone())
        {
            choices.push(choice);
        }
    }
    let selected: Vec<_> = choices.iter().filter(|choice| choice.selected).collect();
    ensure!(
        selected.len() == 1,
        "YouTube Music did not identify one selected chart country"
    );
    ensure!(
        current
            .chart_country
            .as_ref()
            .is_none_or(|country| selected[0].target.chart_country.as_ref() == Some(country)),
        "YouTube Music did not return the requested chart country"
    );
    Ok((choices, divider))
}

pub(crate) fn playlist_metadata_visible(
    page: &Page,
    additions: &[String],
    removals: &[String],
) -> bool {
    playlist_occurrences_visible(
        page,
        if page.continuation.is_some() {
            &[]
        } else {
            additions
        },
        removals,
    )
}

fn playlist_occurrences(page: &Page) -> impl Iterator<Item = &str> {
    page.shelves
        .iter()
        .flat_map(|shelf| &shelf.items)
        .filter_map(|item| match item {
            Item::Track(track) => track.details.set_video_id.as_deref(),
            _ => None,
        })
}

pub(crate) fn playlist_occurrences_visible(
    page: &Page,
    additions: &[String],
    removals: &[String],
) -> bool {
    let occurrences: HashSet<_> = playlist_occurrences(page).collect();
    !removals
        .iter()
        .any(|removed| occurrences.contains(removed.as_str()))
        && additions
            .iter()
            .all(|added| occurrences.contains(added.as_str()))
}

/// Compare retained row order. A matching short prefix cannot verify the loaded order.
pub(crate) fn playlist_order_visible(page: &Page, order: &Page) -> Option<bool> {
    let expected: Vec<_> = playlist_occurrences(order).collect();
    let known: HashSet<_> = expected.iter().copied().collect();
    let mut matched = 0;
    for id in playlist_occurrences(page).filter(|id| known.contains(id)) {
        if expected.get(matched) != Some(&id) {
            return Some(false);
        }
        matched += 1;
    }
    (matched != 0 && matched == expected.len()).then_some(true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn catalog_response_stops_reading_at_its_size_limit() {
        let data = br#"{"contents":[]}"#;
        assert_eq!(
            read_response(data.as_slice()).unwrap(),
            json!({"contents": []})
        );

        let mut padding = std::io::repeat(b' ').take(MAX_RESPONSE_BYTES * 2);
        let response = data.as_slice().chain(&mut padding);
        let error = read_response(response).unwrap_err();
        assert_eq!(
            error.to_string(),
            "YouTube Music returned an oversized response"
        );
        assert_eq!(padding.limit(), MAX_RESPONSE_BYTES + data.len() as u64 - 1);
    }

    fn responsive_song(video_id: &str, title: &str) -> Value {
        json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":video_id},
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{
                "text":{"runs":[{"text":title,"navigationEndpoint":{"watchEndpoint":{"videoId":video_id}}}]}
            }}]
        }})
    }

    fn playlist_page(occurrences: &[&str], partial: bool) -> Page {
        let video_id = "abcdefghijk";
        let mut rows: Vec<_> = occurrences
            .iter()
            .map(|occurrence| {
                let mut row = responsive_song(video_id, "Repeated song");
                row["musicResponsiveListItemRenderer"]["menu"] = json!({"menuRenderer":{"items":[{
                    "menuServiceItemRenderer":{"serviceEndpoint":{"playlistEditEndpoint":{
                        "playlistId":"PLsynthetic","actions":[{
                            "action":"ACTION_REMOVE_VIDEO","removedVideoId":video_id,"setVideoId":occurrence
                        }]
                    }}}
                }]}});
                row
            })
            .collect();
        if partial {
            rows.push(json!({"continuationItemRenderer":{
                "continuationEndpoint":{"continuationCommand":{"token":"tail"}}
            }}));
        }
        parse_page(
            &json!({"contents":{"twoColumnBrowseResultsRenderer":{
                "secondaryContents":{"sectionListRenderer":{"contents":[
                    {"musicPlaylistShelfRenderer":{"playlistId":"PLsynthetic","contents":rows}}
                ]}}
            }}}),
            "Playlist",
        )
        .unwrap()
    }

    #[test]
    fn collection_tracks_reaches_songs_after_an_empty_page() {
        let tracks = collect_collection_tracks(
            playlist_page(&["first"], true),
            || true,
            |next| {
                Ok(match next.token() {
                    "tail" => Page {
                        continuation: Some(Continuation::new("after-empty-page")),
                        ..Default::default()
                    },
                    "after-empty-page" => playlist_page(&["last"], false),
                    token => panic!("Unexpected page cursor {token}"),
                })
            },
        )
        .unwrap();

        assert_eq!(
            tracks
                .iter()
                .filter_map(|track| track.details.set_video_id.as_deref())
                .collect::<Vec<_>>(),
            ["first", "last"]
        );
    }

    #[test]
    fn an_empty_browse_continuation_keeps_the_loaded_playlist() {
        let end = json!({"responseContext": {}, "trackingParams": "tracking"});
        let tracks = collect_collection_tracks(
            playlist_page(&["first"], true),
            || true,
            |_| parse_browse_page(&end, "More music", true),
        )
        .unwrap();

        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].details.set_video_id.as_deref(), Some("first"));
        assert!(parse_page(&end, "Playlist").is_err());
    }

    #[test]
    fn collection_tracks_stop_requesting_pages_after_sign_out() {
        let signed_in = std::cell::Cell::new(true);
        let mut calls = 0;
        let error = collect_collection_tracks(
            playlist_page(&["first"], true),
            || signed_in.get(),
            |_| {
                calls += 1;
                signed_in.set(false);
                Ok(playlist_page(&["second"], true))
            },
        )
        .unwrap_err();

        assert_eq!(calls, 1);
        assert!(error.to_string().contains("Signed out"));
    }

    #[test]
    fn collection_tracks_errors_when_a_page_repeats_its_cursor() {
        let mut calls = 0;
        let error = collect_collection_tracks(
            playlist_page(&["first"], true),
            || true,
            |_| {
                calls += 1;
                ensure!(calls == 1, "Request repeated");
                Ok(playlist_page(&["second"], true))
            },
        )
        .unwrap_err();

        assert_eq!(calls, 1);
        assert!(error.to_string().contains("repeated a collection page"));
    }

    #[test]
    fn playlist_order_evidence_uses_the_final_acknowledged_prefix() {
        // From 2,0,1: moving 0 before 1, then 1 before 2, ends at 1,2,0.
        // Replaying both commands on that final order would incorrectly produce 0,1,2.
        let order = playlist_page(&["1", "2", "0"], false);
        assert_eq!(playlist_order_visible(&order, &order), Some(true));
        assert_eq!(
            playlist_order_visible(&playlist_page(&["2", "0", "1"], false), &order),
            Some(false)
        );
        let order = playlist_page(&["450", "0", "1", "2"], false);
        for (occurrences, partial, expected) in [
            // The moved row must lead the known prefix.
            (&["0", "1"][..], true, Some(false)),
            // A matching short prefix stays inconclusive, even with unrelated rows.
            (&["450", "0"], true, None),
            (&["999", "450", "0"], true, None),
            (&["999", "450", "0", "1", "2"], false, Some(true)),
            (&["450", "0", "1", "2", "450"], false, Some(false)),
            (&["998", "999"], true, None),
        ] {
            let page = playlist_page(occurrences, partial);
            assert_eq!(
                playlist_order_visible(&page, &order),
                expected,
                "{occurrences:?}"
            );
        }
    }

    #[test]
    fn playlist_metadata_waits_for_the_edited_occurrences_without_scanning_the_tail() {
        let old = ["old".into()];
        let new = ["new".into()];
        let tail = ["tail-occurrence".into()];
        let already_gone_and_old = ["already-gone".into(), "old".into()];
        for (occurrences, partial, additions, removals, expected) in [
            (&["old"][..], false, &[][..], &old[..], false),
            (&["old"], false, &[], &already_gone_and_old, false),
            (&["old"], false, &new, &[], false),
            (&[], false, &[], &old, true),
            (&["old"], true, &tail, &[], true),
            (&["old"], true, &[], &old, false),
            (&["new"], true, &new, &[], true),
        ] {
            let page = playlist_page(occurrences, partial);
            assert_eq!(
                playlist_metadata_visible(&page, additions, removals),
                expected,
                "{occurrences:?}, partial={partial}, additions={additions:?}, removals={removals:?}"
            );
        }
    }

    #[test]
    fn page_heroes_use_the_page_header_and_never_a_song_cover() {
        for renderer in [
            "musicResponsiveHeaderRenderer",
            "musicDetailHeaderRenderer",
            "musicImmersiveHeaderRenderer",
        ] {
            let response = json!({
                "header": {renderer: {
                    "title":{"simpleText":"Collection"},
                    "straplineTextOne":{"simpleText":"Artist"},
                    "subtitle":{"runs":[{"text":"Album"},{"text":" • 2026"}]},
                    "secondSubtitle":{"simpleText":"10 songs"},
                    "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                        "url":"https://lh3.googleusercontent.com/collection","width":360,"height":360
                    }]}}}
                }},
                "contents":[]
            });
            let page = parse_page(&response, "Fallback").unwrap();
            assert_eq!(page.title, "Collection");
            let header = page.header.unwrap();
            assert_eq!(
                header.thumbnail.as_deref(),
                Some("https://lh3.googleusercontent.com/collection")
            );
            assert_eq!(header.subtitle, "Album • 2026");
            assert_eq!(header.stats, "10 songs");
            assert!(
                matches!(header.artist, Some(HeaderArtist::Text(artist)) if artist == "Artist")
            );
        }
        let page = parse_page(
            &json!({"contents":[{"musicShelfRenderer":{"contents":[{
                "musicResponsiveListItemRenderer":{
                    "title":{"simpleText":"Song"},
                    "playlistItemData":{"videoId":"abcdefghijk"},
                    "thumbnail":{"thumbnails":[{"url":"https://i.ytimg.com/song","width":360}]}
                }
            }]}}]}),
            "Playlist",
        )
        .unwrap();
        assert_eq!(
            page.tracks()[0].thumbnail.as_deref(),
            Some("https://i.ytimg.com/song")
        );
        assert!(page.header.is_none());
    }

    #[test]
    fn album_description_keeps_its_attribution_links() -> Result<()> {
        let response = json!({
            "contents":{"twoColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
                {"musicResponsiveHeaderRenderer":{
                    "title":{"runs":[{"text":"Thriller"}]},
                    "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[
                        {"text":"Thriller is an album.\n\nFrom Wikipedia ("},
                        {"text":"https://en.wikipedia.org/wiki/Thrille...","navigationEndpoint":{"urlEndpoint":{"url":"https://en.wikipedia.org/wiki/Thriller_(album)"}}},
                        {"text":")"}
                    ]}}}
                }}
            ]}}}}]}}
        });
        let page = parse_page(&response, "Album")?;
        let header = page.header.context("missing album header")?;
        let links: Vec<_> = header
            .description_links
            .iter()
            .map(|(range, url)| (page.description.get(range.clone()), url.as_str()))
            .collect();
        assert_eq!(
            links,
            [(
                Some("https://en.wikipedia.org/wiki/Thrille..."),
                "https://en.wikipedia.org/wiki/Thriller_(album)"
            )]
        );
        Ok(())
    }

    #[test]
    fn album_rows_inherit_artist_and_cover_before_reaching_the_queue() {
        let response = json!({
            "contents":{"twoColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
                {"musicResponsiveHeaderRenderer":{
                    "title":{"runs":[{"text":"A LA SALA"}]},
                    "subtitle":{"runs":[{"text":"Album"},{"text":" • "},{"text":"2024"}]},
                    "straplineTextOne":{"runs":[{"text":"Khruangbin","navigationEndpoint":{"browseEndpoint":{"browseId":"UCu_artist"}}}]},
                    "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/album=w544-h544-l90-rj","width":544,"height":544}]}}}
                }},
                {"musicPlaylistShelfRenderer":{"contents":[{"musicResponsiveListItemRenderer":{
                    "playlistItemData":{"videoId":"csILUDfmtqM"},
                    "flexColumns":[
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Hold Me Up (Thank You)","navigationEndpoint":{"watchEndpoint":{"videoId":"csILUDfmtqM"}}}]}}},
                        {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"171K plays"}]}}}
                    ],
                    "fixedColumns":[{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:52"}}}],
                    "menu":{"menuRenderer":{"items":[{"menuNavigationItemRenderer":{
                        "text":{"runs":[{"text":"Go to artist"}]},"icon":{"iconType":"ARTIST"},
                        "navigationEndpoint":{"browseEndpoint":{"browseId":"UCu_artist"}}
                    }}]}}
                }}],"continuations":[{"nextContinuationData":{"continuation":"album-tail"}}]}}
            ]}}}}]}}
        });
        let page = parse_page(&response, "Album").unwrap();
        let track = &page.tracks()[0];
        assert_eq!(track.artist, "Khruangbin");
        assert_eq!(track.details.artist_id.as_deref(), Some("UCu_artist"));
        assert_eq!(track.details.plays.as_deref(), Some("171K plays"));
        assert_eq!(track.album.as_deref(), Some("A LA SALA"));
        assert_eq!(track.duration, Some(232));
        assert_eq!(
            track.thumbnail.as_deref(),
            Some("https://lh3.googleusercontent.com/album=w544-h544-l90-rj")
        );
        let catalog = Catalog::new().unwrap();
        let mut tail = parse_page(&json!({"contents":[{"musicPlaylistShelfRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"abcdefghijk"},"title":{"simpleText":"Tail song"}}
        }]}}]}), "More music").unwrap();
        tail = catalog
            .bind_page(tail, &json!({}), page.continuation.as_ref())
            .unwrap();
        assert_eq!(tail.tracks()[0].artist, "Khruangbin");
        assert_eq!(tail.tracks()[0].thumbnail, track.thumbnail);
    }

    #[test]
    fn artist_header_uses_issued_shuffle_mix_and_subscription_state() {
        let mut response = json!({"header":{"musicImmersiveHeaderRenderer":{
            "title":{"simpleText":"Artist"},
            "monthlyListenerCount":{"simpleText":"1.2M monthly listeners"},
            "playButton":{"buttonRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchEndpoint":{
                "videoId":"abcdefghijk", "playlistId":"RDAOartist", "params":"wAEB8gECGAE%3D", "index":2
            }}}},
            "startRadioButton":{"buttonRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":{"watchEndpoint":{
                "videoId":"lmnopqrstuv", "playlistId":"RDEMartist", "params":"wAEB"
            }}}},
            "subscriptionButton":{"subscribeButtonRenderer":{
                "channelId":"UCUDVBtnOQi4c7E8jebpjc9Q", "subscribed":false,
                "subscribedButtonText":{"simpleText":"Subscribed"},
                "unsubscribedButtonText":{"simpleText":"Subscribe"},
                "shortSubscriberCountText":{"simpleText":"7M"},
                "longSubscriberCountText":{"simpleText":"7M subscribers"}
            }}
        }},"contents":[]});
        for subscribed in [false, true] {
            response["header"]["musicImmersiveHeaderRenderer"]["subscriptionButton"]["subscribeButtonRenderer"]
                ["subscribed"] = json!(subscribed);
            let header = parse_page(&response, "Artist").unwrap().header.unwrap();
            assert_eq!(header.subtitle, "1.2M monthly listeners");
            assert_eq!(header.subscribed, Some(subscribed));
            assert_eq!(
                header.subscription_label,
                if subscribed {
                    "Subscribed"
                } else {
                    "Subscribe"
                }
            );
            assert_eq!(header.subscriber_count, "7M");
            let shuffle = header.shuffle.unwrap().request();
            assert_eq!(
                shuffle,
                json!({"videoId":"abcdefghijk", "playlistId":"RDAOartist", "params":"wAEB8gECGAE%3D", "index":2})
            );
            let mix = header.mix.unwrap().request();
            assert_eq!(mix["playlistId"], "RDEMartist");
            assert_eq!(mix["videoId"], "lmnopqrstuv");
        }
        let header = response["header"].take();
        response["frameworkUpdates"] = header;
        let header = parse_page(&response, "Artist").unwrap().header.unwrap();
        assert!(header.shuffle.is_none() && header.mix.is_none() && header.subscribed.is_none());
    }

    #[test]
    fn collection_play_uses_only_its_thumbnail_control_and_is_not_persisted() {
        let mut row = json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Playlist"},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}},
            "thumbnailOverlay":{"musicItemThumbnailOverlayRenderer":{"content":{"musicPlayButtonRenderer":{
                "playNavigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"playlist", "params":"wAEB", "index":3}}
            }}}},
            "menu":{"watchPlaylistEndpoint":{"playlistId":"unrelated-menu-playlist"}}
        }});
        let Some(Item::Collection(collection)) = parse_item(&row) else {
            panic!("expected a collection")
        };
        let play = collection.details.play.as_ref().unwrap();
        assert_eq!(
            play.request(),
            json!({"playlistId":"playlist", "params":"wAEB", "index":3})
        );
        assert!(!format!("{play:?}").contains("wAEB"));
        let restored: Collection =
            serde_json::from_value(serde_json::to_value(collection).unwrap()).unwrap();
        assert!(restored.details.play.is_none());
        row["musicTwoRowItemRenderer"]["thumbnailOverlay"] = Value::Null;
        let Some(Item::Collection(collection)) = parse_item(&row) else {
            panic!("expected a collection")
        };
        assert!(collection.details.play.is_none());
    }

    #[test]
    fn playlist_targets_require_an_unambiguous_valid_issued_playlist() {
        for navigation in [
            json!({"watchPlaylistEndpoint":{}}),
            json!({"watchPlaylistEndpoint":{"playlistId":""}}),
            json!({"watchPlaylistEndpoint":{"playlistId":"../other"}}),
            json!({"watchPlaylistEndpoint":{"playlistId":"valid", "params":"bad%XX"}}),
            json!({"watchPlaylistEndpoint":{"playlistId":"valid", "index":-1}}),
            json!({"watchEndpoint":{"videoId":"invalid", "playlistId":"valid"}}),
            json!({"watchEndpoint":{"videoId":"abcdefghijk"}}),
            json!({"watchEndpoint":{"videoId":"abcdefghijk", "playlistId":"valid"}, "watchPlaylistEndpoint":{"playlistId":"another"}}),
        ] {
            assert!(PlaylistTarget::from_navigation(&navigation).is_none());
        }
    }

    #[test]
    fn video_cards_keep_their_view_counts() {
        // An artist page's Videos card as the service returned it on 2026-11-21.
        let card = json!({"musicTwoRowItemRenderer":{
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9",
            "title":{"runs":[{"text":"Everywhere"}]},
            "subtitle":{"runs":[
                {"text":"Fleetwood Mac","navigationEndpoint":{"browseEndpoint":{"browseId":"UCCzULu3prrEaPvM2ZtkJlYQ"}}},
                {"text":" • "},
                {"text":"144M views"}
            ]},
            "navigationEndpoint":{"watchEndpoint":{"videoId":"YF1R0hc5Q2I"}}
        }});
        let item = parse_item(&card).unwrap();
        assert_eq!(item.card_subtitle(), "Fleetwood Mac • 144M views");
        let Item::Track(track) = item else {
            panic!("A video card plays as a track")
        };
        assert_eq!(track.artist, "Fleetwood Mac");
    }

    #[test]
    fn shelf_layouts_keep_responsive_songs_and_wide_video_carousels() {
        let cards = json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Album"},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}},
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
        }});
        let videos = json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Video"},
            "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}},
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9"
        }});
        let songs = json!({"musicResponsiveListItemRenderer":{
            "title":{"simpleText":"Song"},
            "playlistItemData":{"videoId":"abcdefghijk"}
        }});
        for (item, layout) in [
            (cards, ShelfLayout::Cards),
            (videos, ShelfLayout::Videos),
            (songs.clone(), ShelfLayout::Songs),
            (episode_row(), ShelfLayout::Episodes),
        ] {
            let page = parse_page(&json!({"contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"simpleText":"Shelf"}}},
                "contents":[item]
            }}]}), "Home").unwrap();
            assert_eq!(page.shelves.len(), 1);
            assert_eq!(page.shelves[0].layout, layout);
            assert_eq!(page.shelves[0].items.len(), 1);
        }
        for (hint, layout) in [
            ("COLLECTION_STYLE_ITEM_SIZE_MEDIUM", ShelfLayout::Cards),
            ("COLLECTION_STYLE_ITEM_SIZE_SMALL", ShelfLayout::SmallCards),
        ] {
            let page = parse_page(
                &json!({"contents":[{"musicCarouselShelfRenderer":{
                    "contents":[{"musicTwoRowItemRenderer":{
                        "title":{"simpleText":"Alternate album"},
                        "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalternate"}}
                    }}],
                    "itemSize":hint
                }}]}),
                "Album",
            )
            .unwrap();
            assert_eq!(page.shelves[0].layout, layout);
        }
        let list = parse_page(
            &json!({"contents":[{"musicShelfRenderer":{"contents":[songs]}}]}),
            "Songs",
        )
        .unwrap();
        assert_eq!(list.shelves[0].layout, ShelfLayout::Songs);
    }

    #[test]
    fn mixed_listen_again_shelf_stays_square_and_parses_header_avatar_and_pins() {
        let playlist = json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Real"},
            "subtitle":{"runs":[{"text":"nymadeap"},{"text":" • "},{"text":"346 tracks"}]},
            "subtitleBadges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"KEEP"}}}],
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLreal"}},
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
        }});
        let video = json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Music Video"},
            "subtitle":{"runs":[{"text":"Artist"}]},
            "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}},
            "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_RECTANGLE_16_9"
        }});
        let page = parse_page(
            &json!({"contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{
                    "strapline":{"simpleText":"nymadeap"},
                    "title":{"simpleText":"Listen again"},
                    "thumbnail":{"musicThumbnailRenderer":{
                        "thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/a/avatar=s120","width":120,"height":120}]},
                        "thumbnailCrop":"MUSIC_THUMBNAIL_CROP_UNSPECIFIED"
                    }}
                }},
                "contents":[playlist, video]
            }}]}),
            "Home",
        )
        .unwrap();
        assert_eq!(page.shelves.len(), 1);
        let shelf = &page.shelves[0];
        assert_eq!(
            shelf.layout,
            ShelfLayout::Cards,
            "a mixed Listen again shelf must stay square instead of stretching playlists to 16:9"
        );
        assert_eq!(
            shelf.thumbnail,
            Some(ShelfThumbnail {
                url: "https://lh3.googleusercontent.com/a/avatar=s120".into(),
                circle: true,
            })
        );
        let Item::Collection(collection) = &shelf.items[0] else {
            panic!("first item must be a collection");
        };
        assert!(collection.details.pinned);

        let album_header = parse_page(
            &json!({"contents":[{"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{
                    "strapline":{"simpleText":"BECAUSE YOU LISTENED TO"},
                    "title":{"simpleText":"Album"},
                    "thumbnail":{"musicThumbnailRenderer":{
                        "thumbnail":{"thumbnails":[{"url":"https://lh3.googleusercontent.com/album-cover=w120-h120","width":120,"height":120}]},
                        "thumbnailCrop":"MUSIC_THUMBNAIL_CROP_UNSPECIFIED"
                    }}
                }},
                "contents":[{"musicTwoRowItemRenderer":{
                    "title":{"simpleText":"Related"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"MPRErelated"}},
                    "aspectRatio":"MUSIC_TWO_ROW_ITEM_THUMBNAIL_ASPECT_RATIO_SQUARE"
                }}]
            }}]}),
            "Home",
        )
        .unwrap();
        assert_eq!(
            album_header.shelves[0].thumbnail,
            Some(ShelfThumbnail {
                url: "https://lh3.googleusercontent.com/album-cover=w120-h120".into(),
                circle: false,
            })
        );
    }

    #[test]
    fn carousel_keeps_the_service_column_height() {
        let page = parse_page(
            &json!({"contents":[{"musicCarouselShelfRenderer":{
                "numItemsPerColumn":"5",
                "contents":[{"musicResponsiveListItemRenderer":{
                    "title":{"simpleText":"Song"},
                    "playlistItemData":{"videoId":"abcdefghijk"}
                }}]
            }}]}),
            "Bollywood & Indian",
        )
        .unwrap();
        assert_eq!(
            page.shelves[0].rows_per_column.map(NonZeroUsize::get),
            Some(5)
        );
    }

    #[test]
    fn home_shelves_keep_their_straplines() {
        // Headers as the Energize filter returned them on 2026-11-21.
        let shelf = |header: Value| {
            json!({"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":header},
                "contents":[{"musicTwoRowItemRenderer":{"title":{"simpleText":"Mix"},"navigationEndpoint":{"browseEndpoint":{"browseId":"VLRDmix"}}}}]
            }})
        };
        let response = json!({"contents":[
            shelf(json!({"title":{"runs":[{"text":"Motivation"}]},"strapline":{"runs":[{"text":"Boosting your energy"}]}})),
            shelf(json!({"title":{"runs":[{"text":"Pop bangers"}]}})),
        ]});
        let page = parse_page(&response, "Home").unwrap();
        assert_eq!(page.shelves[0].strapline, "BOOSTING YOUR ENERGY");
        assert_eq!(page.shelves[0].title, "Motivation");
        assert!(page.shelves[1].strapline.is_empty());
    }

    #[test]
    fn shelf_more_controls_preserve_scoped_labels_and_parameterized_destinations() {
        let mut response = json!({"contents":[
            {"musicShelfRenderer":{
                "title":{"simpleText":"Top songs"},
                "bottomText":{"simpleText":"Show all"},
                "bottomEndpoint":{"browseEndpoint":{"browseId":"VLOLAKartist", "params":"ggMCCAI%3D"}},
                "contents":[{"musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"}}}]
            }},
            {"musicCarouselShelfRenderer":{
                "header":{"musicCarouselShelfBasicHeaderRenderer":{
                    "title":{"runs":[{"text":"Albums", "navigationEndpoint":{"browseEndpoint":{"browseId":"MPADartist", "params":"title-only"}}}]},
                    "moreContentButton":{"buttonRenderer":{"text":{"simpleText":"More"},"navigationEndpoint":{"browseEndpoint":{"browseId":"MPADartist", "params":"ggMIegYIARoCAQI%3D"}}}}
                }},
                "contents":[{"musicTwoRowItemRenderer":{"title":{"simpleText":"Album"}, "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}}]
            }}
        ]});
        let page = parse_page(&response, "Artist").unwrap();
        let Some(ShelfMore::Browse(songs)) = &page.shelves[0].more else {
            panic!("Top songs must open Show all");
        };
        assert_eq!(songs.title, "Show all");
        assert_eq!(songs.id, "VLOLAKartist");
        assert_eq!(songs.params.as_deref(), Some("ggMCCAI%3D"));
        let Some(ShelfMore::Browse(albums)) = &page.shelves[1].more else {
            panic!("Albums must open More");
        };
        assert_eq!(albums.title, "More");
        assert_eq!(albums.id, "MPADartist");
        assert_eq!(albums.params.as_deref(), Some("ggMIegYIARoCAQI%3D"));

        response["contents"][0]["musicShelfRenderer"]["bottomEndpoint"]["browseEndpoint"]["params"] =
            json!("bad%XX");
        response["contents"][1]["musicCarouselShelfRenderer"]["header"]["musicCarouselShelfBasicHeaderRenderer"]
            ["moreContentButton"] = Value::Null;
        let page = parse_page(&response, "Artist").unwrap();
        assert!(page.shelves[0].more.is_none());
        assert!(
            page.shelves[1].more.is_none(),
            "A title link must not fabricate a More control"
        );
        response["contents"][0]["musicShelfRenderer"]["bottomEndpoint"]["browseEndpoint"]["params"] =
            json!("valid");
        response["contents"][0]["musicShelfRenderer"]["bottomText"] = json!({"simpleText":""});
        assert!(
            parse_page(&response, "Artist").unwrap().shelves[0]
                .more
                .is_none()
        );
    }

    #[test]
    fn song_mixes_play_all_starts_the_issued_queue_from_its_first_song() {
        let mut response = json!({"contents":[{"musicCarouselShelfRenderer":{
            "header":{"musicCarouselShelfBasicHeaderRenderer":{
                "title":{"runs":[{"text":"Song mixes"}]},
                "moreContentButton":{"buttonRenderer":{"text":{"runs":[{"text":"Play all"}]},
                    "navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","params":"KgtzaGVsZg%3D%3D"}}}}
            }},
            "contents":[{"musicResponsiveListItemRenderer":{"title":{"simpleText":"Song"},"playlistItemData":{"videoId":"abcdefghijk"}}}]
        }}]});
        let page = parse_page(&response, "Home").unwrap();
        let Some(ShelfMore::Play { title, watch }) = &page.shelves[0].more else {
            panic!("Song mixes must offer Play all");
        };
        assert_eq!(title, "Play all");
        assert_eq!(
            watch.request("abcdefghijk").unwrap()["params"],
            "KgtzaGVsZg%3D%3D",
            "Play all must keep the service's queue of the shelf's songs"
        );

        response["contents"][0]["musicCarouselShelfRenderer"]["header"]["musicCarouselShelfBasicHeaderRenderer"]
            ["moreContentButton"]["buttonRenderer"]["navigationEndpoint"]["watchEndpoint"]["videoId"] =
            json!("zyxwvutsrqp");
        assert!(
            parse_page(&response, "Home").unwrap().shelves[0]
                .more
                .is_none(),
            "Play all must not start from a song the shelf doesn't show"
        );
    }

    #[test]
    fn collections_keep_the_links_in_their_visible_subtitles() -> Result<()> {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("fixtures/collections/linked-subtitles.json"))?;
        assert_eq!(rows.len(), 3);
        for (row, (label, artist, id)) in rows.iter().zip([
            (
                "Single • Diane Butler",
                "Diane Butler",
                "UCAp2cMJvNFn6Bw9vzyB-2pg",
            ),
            (
                "Album • Daft Punk • 2013",
                "Daft Punk",
                "UCRr1xG_2WIDs18a6cIiCxeA",
            ),
            (
                "Playlist • The Vinci Town • 104 views",
                "The Vinci Town",
                "UCQ8VT9iC4nEJKnDq_qSK5QQ",
            ),
        ]) {
            let Some(Item::Collection(collection)) = parse_item(row) else {
                bail!("missing collection");
            };
            assert_eq!(collection.subtitle, label);
            let runs = collection.details.subtitle_runs;
            assert_eq!(runs.iter().map(CreditRun::label).collect::<String>(), label);
            assert_eq!(
                runs.iter()
                    .filter_map(CreditRun::link)
                    .map(|link| (link.title.as_str(), link.id.as_str()))
                    .collect::<Vec<_>>(),
                [(artist, id)],
            );
        }
        Ok(())
    }

    #[test]
    fn album_header_keeps_explicit_badge_from_its_subtitle() {
        let page = parse_page(
            &json!({
                "header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Explicit album"},
                    "subtitleBadge":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}}}]
                }},
                "contents":[]
            }),
            "Album",
        )
        .unwrap();
        assert!(page.header.unwrap().collection.explicit);
    }

    #[test]
    fn playlist_card_keeps_its_cover_and_linked_creator_avatar() {
        let Item::Collection(card) = parse_item(&json!({"musicTwoRowItemRenderer":{
            "title":{"simpleText":"Community playlist"},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLplaylist"}},
            "thumbnailRenderer":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                {"url":"https://example.com/cover","width":360}
            ]}}},
            "thumbnailCornerOverlay":{"musicThumbnailRenderer":{
                "thumbnail":{"thumbnails":[{"url":"https://example.com/avatar","width":96}]},
                "accessibilityData":{"accessibilityData":{"label":"Playlist creator"}},
                "onTap":{"browseEndpoint":{"browseId":"UCcreator","params":"issued%3D"}}
            }}
        }}))
        .unwrap() else {
            panic!("Expected a playlist card");
        };
        assert_eq!(card.thumbnail.as_deref(), Some("https://example.com/cover"));
        let (url, owner) = card.details.thumbnail_corner.as_deref().unwrap();
        assert_eq!(url, "https://example.com/avatar");
        assert_eq!(owner.title, "Playlist creator");
        assert_eq!(owner.id, "UCcreator");
        assert_eq!(owner.params.as_deref(), Some("issued%3D"));
    }

    #[test]
    fn creator_columns_keep_collaborators_and_separate_play_counts() {
        let row = json!({"musicResponsiveListItemRenderer":{
            "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                    {"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCfirst"}}},
                    {"text":" & "},
                    {"text":"Artist B","navigationEndpoint":{"browseEndpoint":{"browseId":"UCsecond"}}}
                ]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"1.2B plays"}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"The album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}]}}}
            ]
        }});
        let track = parsed_track(&row);
        assert_eq!(track.artist, "Artist A & Artist B");
        assert_eq!(track.details.plays.as_deref(), Some("1.2B plays"));
        assert_eq!(track.album.as_deref(), Some("The album"));
        assert_eq!(track.details.artist_id.as_deref(), Some("UCfirst"));
        let restored: Track =
            serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
        assert!(restored.details.plays.is_none());
        assert_eq!(restored.artist, track.artist);

        let mixed = json!({"musicResponsiveListItemRenderer":{
            "title":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]},
            "subtitle":{"runs":[
                {"text":"Song • "},
                {"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCfirst"}}},
                {"text":" & "},
                {"text":"Artist B","navigationEndpoint":{"browseEndpoint":{"browseId":"UCsecond"}}},
                {"text":" • "},
                {"text":"The album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}},
                {"text":" • 1.2B plays"}
            ]}
        }});
        let track = parsed_track(&mixed);
        assert_eq!(track.artist, "Artist A & Artist B");
        assert!(
            track.details.plays.is_none(),
            "A mixed subtitle is not a dedicated play-count column"
        );
    }

    #[test]
    fn rows_keep_the_services_byline_explicit_badge_and_frame_shape() {
        let row = json!({"musicResponsiveListItemRenderer":{
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                {"url":"https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg","width":400,"height":225}
            ]}}},
            "badges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}}}],
            "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                    {"text":"Song"},{"text":" • "},
                    {"text":"Artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}
                ]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"28M plays"}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{}}}
            ]
        }});
        let track = parsed_track(&row);
        assert_eq!(
            track.details.byline.as_deref(),
            Some("Song • Artist • 28M plays")
        );
        assert!(track.details.explicit);
        assert!(track.details.wide_thumbnail);
        let restored: Track =
            serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
        assert!(restored.details.byline.is_none());
        assert!(
            restored.details.explicit,
            "a saved queue keeps the explicit badge"
        );

        let mut mood = navigation("Chill", "ggMPOg1uX1JOQWZFeDByc2Jm");
        mood["musicNavigationButtonRenderer"]["solid"] = json!({"leftStripeColor": 4288988671u64});
        let Some(Item::Navigation(link)) = parse_item(&mood) else {
            panic!("expected a mood link");
        };
        assert_eq!(link.accent, Some(0xa4c5ff));
    }

    #[test]
    fn top_result_cards_keep_their_own_play_shuffle_and_mix() {
        let button = |icon: &str, playlist: &str| {
            json!({"buttonRenderer":{
                "icon":{"iconType":icon},
                "command":{"watchPlaylistEndpoint":{"playlistId":playlist}}
            }})
        };
        let card = json!({"musicCardShelfRenderer":{
            "title":{"runs":[{"text":"An artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
            "buttons":[
                button("MUSIC_SHUFFLE", "RDAOshuffle"),
                button("MIX", "RDEMmix")
            ]
        }});
        let Some(Item::Collection(artist)) = parse_item(&card) else {
            panic!("expected an artist");
        };
        let playlist = |target: &Option<Arc<PlaylistTarget>>| {
            target
                .as_ref()
                .and_then(|target| target.0.playlist_id.clone())
        };
        assert_eq!(
            playlist(&artist.details.shuffle).as_deref(),
            Some("RDAOshuffle")
        );
        assert_eq!(playlist(&artist.details.mix).as_deref(), Some("RDEMmix"));
        assert!(artist.details.play.is_none());

        let card = json!({"musicCardShelfRenderer":{
            "title":{"runs":[{"text":"An album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}]},
            "buttons":[button("PLAY_ARROW", "OLAKalbum")]
        }});
        let Some(Item::Collection(album)) = parse_item(&card) else {
            panic!("expected an album");
        };
        assert_eq!(playlist(&album.details.play).as_deref(), Some("OLAKalbum"));
    }

    #[test]
    fn top_results_show_the_buttons_and_heading_the_service_gives_each_kind() {
        // Captured from signed-out searches for "lofi", "ado うっせぇわ" and
        // "random access memories".
        let cards: Value =
            serde_json::from_str(include_str!("fixtures/search/top_results.json")).unwrap();
        let top = |kind: &str| {
            let page = parse_page(&json!({"contents":[cards[kind]]}), "Search").unwrap();
            page.shelves.into_iter().next().unwrap()
        };
        let controls = |shelf: &Shelf| match &shelf.items[0] {
            Item::Collection(collection) => collection.details.card.clone(),
            _ => panic!("expected a collection"),
        };
        // A radio offers only Play, then its menu rather than a page chevron.
        let radio = top("radio");
        assert_eq!(
            controls(&radio),
            CardControls {
                actions: vec![CardAction::Play],
                chevron: false
            }
        );
        let album = top("album");
        assert_eq!(
            controls(&album),
            CardControls {
                actions: vec![CardAction::Play, CardAction::Shuffle],
                chevron: true
            }
        );
        // A video's related items sit under the service's heading.
        let video = top("video");
        assert_eq!(video.title, "More from YouTube");
        assert!(matches!(&video.items[0], Item::Track(track) if track.details.wide_thumbnail));
        assert_eq!(video.items.len(), 2);
    }

    #[test]
    fn collection_header_keeps_save_state_and_distinct_issued_actions() {
        for saved in [false, true] {
            let page = parse_page(&json!({
                "header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Album"},
                    "facepile":{"avatarStackViewModel":{"text":{"content":"YouTube Music"}}},
                    "buttons":[
                        {"toggleButtonRenderer":{"defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":saved}},
                        {"musicPlayButtonRenderer":{"playNavigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"OLAKalbum"}}}},
                        {"menuRenderer":{"items":[
                            {"menuNavigationItemRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"OLAKalbum","params":"shuffle%3D"}}}},
                            {"menuNavigationItemRenderer":{"icon":{"iconType":"MIX"},"navigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"RDmix","params":"mix%3D"}}}}
                        ]}}
                    ]
                }},"contents":[]
            }), "Album").unwrap();
            let header = page.header.unwrap();
            assert_eq!(header.owner, "YouTube Music");
            let details = header.collection;
            assert_eq!(details.saved, Some(saved));
            assert_eq!(details.playlist_id.as_deref(), Some("OLAKalbum"));
            assert_eq!(
                details.play.as_ref().unwrap().request(),
                json!({"playlistId":"OLAKalbum"})
            );
            assert_eq!(
                details.shuffle.as_ref().unwrap().request(),
                json!({"playlistId":"OLAKalbum","params":"shuffle%3D"})
            );
            assert_eq!(
                details.mix.as_ref().unwrap().request(),
                json!({"playlistId":"RDmix","params":"mix%3D"})
            );
            let restored: CollectionDetails =
                serde_json::from_value(serde_json::to_value(details).unwrap()).unwrap();
            assert!(
                restored.play.is_none() && restored.shuffle.is_none() && restored.mix.is_none()
            );
        }
    }

    #[test]
    fn podcast_header_uses_the_save_buttons_library_id_without_a_play_button() {
        let page = parse_page(
            &json!({"header":{"musicResponsiveHeaderRenderer":{
            "title":{"simpleText":"Podcast"},
            "buttons":[{"toggleButtonRenderer":{
                "defaultIcon":{"iconType":"BOOKMARK_BORDER"}, "isToggled":false,
                "defaultServiceEndpoint":{"likeEndpoint":{"target":{"playlistId":"PLpodcast"}}}
            }}]
        }},"contents":[]}),
            "Podcast",
        )
        .unwrap();
        let details = page.header.unwrap().collection;
        assert_eq!(details.playlist_id.as_deref(), Some("PLpodcast"));
        assert_eq!(details.saved, Some(false));
        assert!(details.play.is_none());
    }

    #[test]
    fn playlist_header_art_keeps_its_shape() {
        for (dims, wide) in [([544, 544], false), ([853, 479], true)] {
            let page = parse_page(
                &json!({"header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Disco Songs"},
                    "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                        "url":"https://i.ytimg.com/art.jpg", "width":dims[0], "height":dims[1]
                    }]}}}
                }},"contents":[]}),
                "Disco Songs",
            )
            .unwrap();
            assert_eq!(page.header.unwrap().wide_thumbnail, wide);
        }
    }

    #[test]
    fn responsive_header_keeps_linked_artist_and_stats_on_separate_lines() {
        let page = parse_page(&json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"An album"},
                "straplineTextOne":{"runs":[{"text":"The artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist", "params":"issued%3D"}}}]},
                "subtitle":{"simpleText":"Album • 2013"},
                "secondSubtitle":{"simpleText":"13 songs • 1 hour, 14 minutes"}
            }},
            "contents":[]
        }), "Album").unwrap();
        let header = page.header.unwrap();
        assert_eq!(header.subtitle, "Album • 2013");
        assert_eq!(header.stats, "13 songs • 1 hour, 14 minutes");
        let Some(HeaderArtist::Link(artist)) = header.artist else {
            panic!("expected linked artist");
        };
        assert_eq!(artist.title, "The artist");
        assert_eq!(artist.id, "UCartist");
        assert_eq!(artist.params.as_deref(), Some("issued%3D"));
    }

    #[test]
    fn featured_search_result_keeps_its_own_item_before_associated_tracks() {
        let page = parse_page(&json!({"contents":[
            {"musicCardShelfRenderer":{
                "title":{"runs":[{"text":"The artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
                "subtitle":{"simpleText":"Artist • 67M monthly audience"},
                "contents":[
                    {"musicResponsiveListItemRenderer":{"title":{"simpleText":"First song"},"playlistItemData":{"videoId":"abcdefghijk"}}},
                    {"musicResponsiveListItemRenderer":{"title":{"simpleText":"Second song"},"playlistItemData":{"videoId":"lmnopqrstuv"}}}
                ]
            }},
            {"itemSectionRenderer":{"contents":[
                {"musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"Another artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCanother"}}}]}}}
            ]}}
        ]}), "Search").unwrap();
        assert_eq!(page.shelves[0].layout, ShelfLayout::Featured);
        assert_eq!(
            page.shelves[0]
                .items
                .iter()
                .map(Item::title)
                .collect::<Vec<_>>(),
            ["The artist", "First song", "Second song"]
        );
        assert_eq!(
            page.shelves[0].items[0].subtitle(),
            "Artist • 67M monthly audience"
        );
        assert_eq!(page.shelves[1].items[0].title(), "Another artist");
        assert!(
            page.shelves[1].title.is_empty(),
            "Untitled service sections must not invent headings"
        );
    }

    #[test]
    fn shared_transport_keeps_guest_and_account_requests_separate() {
        let session = |cookie, authuser, identity, delegated, version| {
            let mut session = json!({
                "cookie": cookie,
                "playback_cookie": "# Netscape HTTP Cookie File\n",
                "authuser": authuser,
                "data_sync_id": identity,
                "delegated_session_id": delegated,
                "client_version": version
            });
            if version == "client-b" {
                session["country"] = json!("DE");
            }
            Arc::new(serde_json::from_value::<Session>(session).unwrap())
        };
        let first = Catalog::with_session(Some(session(
            "SAPISID=synthetic-a",
            "1",
            "user-a||",
            None::<&str>,
            "client-a",
        )))
        .unwrap();
        let second = Catalog::with_session(Some(session(
            "SAPISID=synthetic-b",
            "2",
            "brand-b||user-b",
            Some("brand-b"),
            "client-b",
        )))
        .unwrap();
        let request = |catalog: &Catalog| {
            catalog
                .page_request("browse", json!({"browseId":"FEmusic_home"}), None)
                .unwrap()
                .build()
                .unwrap()
        };
        // Guests keep their first visitor, so YouTube's layout trials stay put.
        let visitor = |id| json!({"responseContext":{"visitorData":id}});
        remember_guest_visitor(&visitor("guest-visitor"));
        let first = request(&first);
        let guest = request(&Catalog::new().unwrap());
        remember_guest_visitor(&visitor("later-guest-visitor"));
        let second = request(&second);
        let next_guest = request(&Catalog::new().unwrap());
        for guest in [&guest, &next_guest] {
            for header in [
                "Cookie",
                "Authorization",
                "X-Goog-AuthUser",
                "X-Goog-PageId",
            ] {
                assert!(guest.headers().get(header).is_none());
            }
            assert_eq!(guest.headers()["X-Goog-Visitor-Id"], "guest-visitor");
            let body: Value =
                serde_json::from_slice(guest.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["context"]["client"]["clientVersion"], CLIENT_VERSION);
            assert_eq!(body["context"]["client"]["hl"], "en");
            assert!(body["context"]["client"]["utcOffsetMinutes"].is_i64());
            assert!(body["context"]["client"].get("gl").is_none());
            assert!(body["context"].get("user").is_none());
        }
        assert_eq!(first.headers()["Cookie"], "SAPISID=synthetic-a");
        assert_eq!(second.headers()["Cookie"], "SAPISID=synthetic-b");
        assert_eq!(first.headers()["X-Goog-AuthUser"], "1");
        assert_eq!(second.headers()["X-Goog-AuthUser"], "2");
        assert_ne!(
            first.headers()["Authorization"],
            second.headers()["Authorization"]
        );
        for request in [&first, &second] {
            assert!(request.headers().get("X-Goog-Visitor-Id").is_none());
            assert!(request.headers()["Cookie"].is_sensitive());
            assert!(request.headers()["Authorization"].is_sensitive());
        }
        let first_body: Value =
            serde_json::from_slice(first.body().unwrap().as_bytes().unwrap()).unwrap();
        let second_body: Value =
            serde_json::from_slice(second.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(first_body["context"]["client"]["clientVersion"], "client-a");
        assert_eq!(
            second_body["context"]["client"]["clientVersion"],
            "client-b"
        );
        assert!(
            first_body["context"]["client"].get("gl").is_none(),
            "A session saved before its country was captured lets YouTube choose"
        );
        assert_eq!(second_body["context"]["client"]["gl"], "DE");
        assert!(first_body["context"].get("user").is_none());
        assert_eq!(second_body["context"]["user"]["onBehalfOfUser"], "brand-b");
    }

    #[test]
    fn suggestions_have_a_short_deadline_without_limiting_catalog_pages() {
        let catalog = Catalog::new().unwrap();
        let suggestions = catalog
            .page_request(
                "music/get_search_suggestions",
                json!({"input":"Song"}),
                None,
            )
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(suggestions.timeout(), Some(&Duration::from_secs(4)));
        let browse = catalog
            .page_request("browse", json!({"browseId":"FEmusic_home"}), None)
            .unwrap()
            .build()
            .unwrap();
        assert!(browse.timeout().is_none());
    }

    #[test]
    fn page_selection_keeps_duplicate_occurrences_across_mixed_shelves() {
        let ids = ["abcdefghijk", "lmnopqrstuv", "abcdefghijk", "00000000000"];
        let songs = ids.map(|id| responsive_song(id, "Song"));
        for gap in 0..=songs.len() {
            let mut mixed = vec![navigation("Chill", "filter%3D")];
            mixed.extend_from_slice(&songs[gap..]);
            let page = parse_page(
                &json!({"contents":{"sectionListRenderer":{"contents":[
                    {"musicShelfRenderer":{"contents":&songs[..gap]}},
                    {"itemSectionRenderer":{"contents":mixed}}
                ]}}}),
                "Mixed results",
            )
            .unwrap();
            let tracks = page.tracks();
            assert!(tracks.iter().map(|track| track.id.as_str()).eq(ids));
            assert_eq!(page.track_index(gap), None);
            assert_eq!(page.track_index(songs.len() + 1), None);
            for (index, id) in ids.iter().enumerate() {
                // The navigation tile occupies one page position and no queue position.
                let position = index + usize::from(index >= gap);
                let selected = page.track_index(position);
                assert_eq!(selected, Some(index), "row {position}, tile {gap}");
                let mut queue = crate::library::Queue::default();
                queue.replace(tracks.clone(), selected.unwrap());
                assert_eq!(&queue.current().unwrap().id, id);
                if let Some(next) = ids.get(index + 1) {
                    assert!(queue.advance(crate::library::Repeat::Off, false));
                    assert_eq!(&queue.current().unwrap().id, next);
                }
            }
        }
    }

    #[test]
    fn artist_subscription_uses_its_header_channel_and_current_state() {
        let browse_id = "UCmMUZbaYdNH0bEd1PAlAqsA";
        let channel_id = "UCUDVBtnOQi4c7E8jebpjc9Q";
        for subscribed in [false, true] {
            let button = json!({"channelId":channel_id,"subscribed":subscribed});
            let mut response = json!({
                "header":{"musicImmersiveHeaderRenderer":{
                    "title":{"simpleText":"Oasis"},
                    "subscriptionButton":{"subscribeButtonRenderer":button}
                }},
                "contents":{"subscriptionButton":{"subscribeButtonRenderer":{
                    "channelId":browse_id,"subscribed":!subscribed
                }}}
            });
            let subscription = ArtistSubscription::from_response(&response).unwrap();
            assert_eq!(subscription.channel_id, channel_id);
            assert_ne!(subscription.channel_id, browse_id);
            assert_eq!(subscription.subscribed, subscribed);

            for row in [
                json!({"subscriptionButton":{"subscribeButtonRenderer":button}}),
                json!({"menu":{"menuRenderer":{"topLevelButtons":[{
                    "subscribeButtonRenderer":button
                }]}}}),
            ] {
                assert_eq!(collection_details(&row, browse_id).saved, Some(subscribed));
            }
            response.as_object_mut().unwrap().remove("header");
            assert!(ArtistSubscription::from_response(&response).is_err());
        }
    }

    #[test]
    fn profile_header_keeps_its_photo_and_subscription() {
        let channel_id = "UCSlnsQUBikORRV_P0W9pf2A";
        let response = json!({"header":{"musicVisualHeaderRenderer":{
            "title":{"runs":[{"text":"taylor swift lyrics"}]},
            "foregroundThumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                {"url":"https://yt3.googleusercontent.com/photo=w226","width":226,"height":226}
            ]}}},
            "subscriptionButton":{"subscribeButtonRenderer":{
                "channelId":channel_id, "subscribed":false,
                "unsubscribedButtonText":{"runs":[{"text":"Subscribe"}]},
                "subscribedButtonText":{"runs":[{"text":"Subscribed"}]},
                "shortSubscriberCountText":{"runs":[{"text":"21"}]}
            }}
        }},"contents":[]});
        let page = parse_page(&response, "").unwrap();
        assert_eq!(page.title, "taylor swift lyrics");
        let header = page.header.unwrap();
        assert!(header.profile);
        assert_eq!(
            header.thumbnail.as_deref(),
            Some("https://yt3.googleusercontent.com/photo=w226")
        );
        assert_eq!(header.subscribed, Some(false));
        assert_eq!(header.subscriber_count, "21");
        let subscription = ArtistSubscription::from_response(&response).unwrap();
        assert_eq!(subscription.channel_id, channel_id);
    }

    #[test]
    fn artist_subscription_rejects_invalid_channels_and_missing_state() {
        for button in [
            json!({"channelId":"UCshort","subscribed":false}),
            json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9/","subscribed":false}),
            json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9Q"}),
            json!({"channelId":"UCUDVBtnOQi4c7E8jebpjc9Q","subscribed":"false"}),
        ] {
            let response = json!({"header":{"musicImmersiveHeaderRenderer":{
                "subscriptionButton":{"subscribeButtonRenderer":button}
            }}});
            assert!(ArtistSubscription::from_response(&response).is_err());
        }
    }

    #[test]
    fn expanded_artist_biography_keeps_the_services_attribution_links() -> Result<()> {
        let value =
            serde_json::from_str(include_str!("fixtures/artists/daft-punk-attribution.json"))?;
        let page = parse_page(&value, "Artist")?;
        let header = page.header.context("missing artist header")?;
        let links: Vec<_> = header
            .description_links
            .iter()
            .map(|(range, url)| (page.description.get(range.clone()), url.as_str()))
            .collect();
        assert_eq!(
            links,
            [
                (
                    Some("https://en.wikipedia.org/wiki/Daft_Punk"),
                    "https://en.wikipedia.org/wiki/Daft_Punk"
                ),
                (
                    Some("http://creativecommons.org/licenses/b..."),
                    "http://creativecommons.org/licenses/by-sa/3.0/legalcode"
                ),
            ]
        );
        let mut response = value;
        response["header"]["musicImmersiveHeaderRenderer"]["description"]["runs"][1]["navigationEndpoint"]
            ["urlEndpoint"]["url"] = json!("https://name:password@example.com");
        let header = parse_page(&response, "Artist")?
            .header
            .context("missing artist header")?;
        assert_eq!(header.description_links.len(), 1);
        assert_eq!(
            header.description_links[0].1.as_str(),
            "http://creativecommons.org/licenses/by-sa/3.0/legalcode"
        );
        Ok(())
    }

    #[test]
    fn artist_page_parses_about_views_from_description_shelf() -> Result<()> {
        let response = json!({
            "header": {
                "musicImmersiveHeaderRenderer": {
                    "title": {"runs": [{"text": "Dua Lipa"}]},
                    "description": {"runs": [{"text": "English singer."}]}
                }
            },
            "contents": {
                "singleColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicDescriptionShelfRenderer": {
                                            "header": {"runs": [{"text": "About"}]},
                                            "subheader": {"runs": [{"text": "16,978,076,061 views"}]},
                                            "description": {"runs": [{"text": "English singer."}]}
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let page = parse_page(&response, "Artist")?;
        let header = page.header.context("missing artist header")?;
        assert_eq!(header.about_views, "16,978,076,061 views");
        Ok(())
    }

    #[test]
    fn account_name_requires_a_signed_in_header() {
        let mut response = json!({"activeAccountHeaderRenderer":{
            "accountName":{"simpleText":"Test account"},
            "channelHandle":{"simpleText":"@test"},
            "accountPhoto":{"thumbnails":[{"url":"https://yt3.ggpht.com/test-account", "width":88}]}
        }});
        let account = Account::from_response(&response).unwrap();
        assert_eq!(account.name, "Test account");
        assert_eq!(account.handle, "@test");
        assert_eq!(
            account.thumbnail.as_deref(),
            Some("https://yt3.ggpht.com/test-account")
        );
        response["activeAccountHeaderRenderer"]
            .as_object_mut()
            .unwrap()
            .remove("accountPhoto");
        assert!(
            Account::from_response(&response)
                .unwrap()
                .thumbnail
                .is_none()
        );
        response["activeAccountHeaderRenderer"]["accountName"] = json!({});
        assert!(Account::from_response(&response).is_err());
        assert!(Account::from_response(&json!({})).is_err());
    }

    #[test]
    fn explore_episode_has_distinct_page_show_and_play_destinations() {
        let value =
            serde_json::from_str(include_str!("fixtures/explore/popular-episode.json")).unwrap();
        let track = parsed_track(&value);
        let episode = track.details.episode.unwrap();
        let page = episode.page_link.unwrap();
        let show = episode.show_link.unwrap();
        assert_eq!(track.id, "9c1NuAj_vxg");
        assert_eq!(page.id, "MPED9c1NuAj_vxg");
        assert_eq!(page.title, track.title);
        assert_eq!(show.id, "MPSPPLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E");
        assert_eq!(show.title, "The No Jumper Show");
        assert_eq!(episode.show_id.as_deref(), Some(show.id.as_str()));
    }

    #[test]
    fn explore_episode_keeps_show_identity_when_browse_params_are_invalid() {
        let mut value: Value =
            serde_json::from_str(include_str!("fixtures/explore/popular-episode.json")).unwrap();
        value["musicMultiRowListItemRenderer"]["secondTitle"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
            ["params"] = json!("%");
        let track = parsed_track(&value);
        assert_eq!(track.artist, "The No Jumper Show");
        let episode = track.details.episode.unwrap();
        assert_eq!(
            episode.show_id.as_deref(),
            Some("MPSPPLCqGc7uWCn7ug7v2c-3O3OJLYTmdoeh-E")
        );
        assert!(episode.show_link.is_none());
    }

    pub(crate) fn episode_row() -> Value {
        episode("abcdefghijk", "An episode")
    }

    pub(crate) fn episode(id: &str, title: &str) -> Value {
        json!({"musicMultiRowListItemRenderer":{
            "title":{"runs":[{"text":title,"navigationEndpoint":{
                "browseEndpoint":{"browseId":format!("MPED{id}")}
            }}]},
            "onTap":{"watchEndpoint":{
                "videoId":id,"params":"issued-params%3D",
                "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}}
            }},
            "subtitle":{"runs":[{"text":"42K views"},{"text":" • "},{"text":"2d ago"}]},
            "description":{"runs":[{"text":"Episode summary"}]},
            "playbackProgress":{"musicPlaybackProgressRenderer":{
                "durationText":{"runs":[{"text":" • "},{"text":"2 hr 32 min"}]},
                "playbackProgressPercentage":37,
                "videoPlaybackPositionFeedbackToken":"synthetic-progress-secret"
            }}
        }})
    }

    #[test]
    fn episode_notes_bind_the_same_episode_timestamp_to_its_text_range() -> Result<()> {
        let response =
            serde_json::from_str(include_str!("fixtures/podcasts/timestamp-notes.json"))?;
        let track = episode_header(&response, "9c1NuAj_vxg")?;
        let notes = track.details.episode.context("missing episode notes")?;
        let timestamps: Vec<_> = notes
            .description_timestamps
            .iter()
            .map(|(range, seconds)| (notes.description.get(range.clone()), *seconds))
            .collect();
        assert_eq!(timestamps, [(Some("00:00"), 0), (Some("07:16"), 436)]);
        Ok(())
    }

    fn episode_response() -> Value {
        json!({"contents":{"twoColumnBrowseResultsRenderer":{
            "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
                "musicResponsiveHeaderRenderer":{
                    "title":{"runs":[{"text":"An episode"}]},
                    "straplineTextOne":{"runs":[{"text":"The show","navigationEndpoint":{
                        "browseEndpoint":{"browseId":"MPSPPLshow"}
                    }}]},
                    "subtitle":{"runs":[{"text":"42K views • 2d ago"}]},
                    "progress":{"musicPlaybackProgressRenderer":{
                        "durationText":{"runs":[{"text":" • "},{"text":"2 hr 32 min"}]},
                        "playbackProgressPercentage":37
                    }},
                    "buttons":[{"musicPlayButtonRenderer":{"playNavigationEndpoint":{
                        "watchEndpoint":{
                            "videoId":"abcdefghijk","params":"issued-params%3D",
                            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}}
                        }
                    }}}]
                }
            }]}}}}],
            "secondaryContents":{"sectionListRenderer":{"contents":[{
                "musicDescriptionShelfRenderer":{"description":{"runs":[
                    {"text":"The full episode description.\n"},
                    {"text":"04:05","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","startTimeSeconds":245}}},
                    {"text":" First topic"}
                ]}}
            }]}}
        }},"frameworkUpdates":{"musicDescriptionShelfRenderer":{"description":{"runs":[
            {"text":"00:00","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}},
            {"text":" Unrelated description"}
        ]}}}})
    }

    #[test]
    fn episodes_keep_public_metadata_and_known_show_association() {
        let row = episode_row();
        let mut page = parse_page(
            &json!({"contents":[{"musicShelfRenderer":{"contents":[row.clone()]}}]}),
            "The show",
        )
        .unwrap();
        apply_episode_page(&mut page, &json!({}), "MPSPPLshow").unwrap();
        let track = page.tracks().pop().unwrap();
        let episode = track.details.episode.as_ref().unwrap();
        assert_eq!(track.id, "abcdefghijk");
        assert_eq!(track.artist, "The show");
        assert_eq!(track.duration, None);
        assert_eq!(episode.show_id.as_deref(), Some("MPSPPLshow"));
        assert_eq!(episode.description, "Episode summary");
        assert_eq!(episode.subtitle, "42K views • 2d ago");
        assert_eq!(episode.duration_text, "2 hr 32 min");
        assert_eq!(episode.watch_params.as_deref(), Some("issued-params%3D"));
        assert_eq!(track.credits_id(), None);

        let mut linked = row;
        linked["musicMultiRowListItemRenderer"]["secondTitle"] = json!({"runs":[{
            "text":"A different show","navigationEndpoint":{"browseEndpoint":{"browseId":"MPSPPLother"}}
        }]});
        let track = parsed_track(&linked);
        assert_eq!(track.artist, "A different show");
        assert_eq!(
            track.details.episode.unwrap().show_id.as_deref(),
            Some("MPSPPLother")
        );
    }

    #[test]
    fn episode_notes_link_the_service_url_from_the_correct_text() {
        let description = json!({"runs":[
            {"text":"Café "},
            {"text":"local file", "navigationEndpoint":{"urlEndpoint":{"url":"file:///home/example"}}},
            {"text":" · "},
            {"text":"show...", "navigationEndpoint":{"urlEndpoint":{"url":"https://example.com/show/episode"}}}
        ]});
        let links = description_links(&description);
        assert_eq!(links.len(), 1);
        let (range, url) = &links[0];
        assert_eq!(text(&description).get(range.clone()), Some("show..."));
        assert_eq!(url.as_str(), "https://example.com/show/episode");
    }

    #[test]
    fn episode_pages_use_the_matching_header_and_scoped_description() {
        let response = episode_response();
        let mut page = parse_page(&response, "Episode").unwrap();
        apply_episode_page(&mut page, &response, "MPEDabcdefghijk").unwrap();
        assert_eq!(page.title, "An episode");
        assert_eq!(page.tracks().len(), 1);
        assert_eq!(page.tracks()[0].artist, "The show");
        assert_eq!(
            page.description,
            "The full episode description.\n04:05 First topic"
        );
        assert_eq!(
            page.tracks()[0]
                .details
                .episode
                .as_ref()
                .unwrap()
                .description,
            page.description
        );
        assert_eq!(
            page.tracks()[0].details.episode.as_ref().unwrap().chapters,
            [Chapter {
                title: "First topic".into(),
                start_seconds: 245,
            }]
        );
        assert!(!page.editable && page.continuation.is_none());
        assert!(episode_header(&response, "lmnopqrstuv").is_err());

        let mut unrelated = response.clone();
        unrelated["contents"]["twoColumnBrowseResultsRenderer"]["secondaryContents"] = json!({});
        assert!(
            episode_header(&unrelated, "abcdefghijk")
                .unwrap()
                .details
                .episode
                .unwrap()
                .description
                .is_empty()
        );
        assert!(
            episode_header(&unrelated, "abcdefghijk")
                .unwrap()
                .details
                .episode
                .unwrap()
                .chapters
                .is_empty()
        );
        assert!(BrowseLink::new("MPEDinvalid", "Episode").body().is_err());
    }

    fn chapter_link(label: &str, start: Option<Value>, video_id: &str) -> Value {
        let mut endpoint = json!({"videoId":video_id});
        if let Some(start) = start {
            endpoint["startTimeSeconds"] = start;
        }
        json!({"text":label,"navigationEndpoint":{"watchEndpoint":endpoint}})
    }

    #[test]
    fn chapter_offsets_are_authoritative_with_narrow_zero_defaults_and_stable_deduplication() {
        let video = "abcdefghijk";
        let description = json!({"runs":[
            chapter_link("00:00",None,video), {"text":" - Introduction\n"},
            chapter_link("99:59",Some(json!(15)),video), {"text":" - "}, {"text":"A service offset\n"},
            chapter_link("0:00",None,video), {"text":" Duplicate introduction\n"},
            chapter_link("00:03",Some(json!(3)),video), {"text":" Earlier in service order\n"},
            chapter_link("00:15",Some(json!(15)),video), {"text":" Duplicate offset\n"}
        ]});
        assert_eq!(
            episode_chapters(&description, video),
            [
                Chapter {
                    title: "Introduction".into(),
                    start_seconds: 0
                },
                Chapter {
                    title: "A service offset".into(),
                    start_seconds: 15
                },
                Chapter {
                    title: "Earlier in service order".into(),
                    start_seconds: 3
                },
            ]
        );
        for label in ["0:00", "00:00", "0:00:00"] {
            let description =
                json!({"runs":[chapter_link(label,None,video),{"text":" Beginning"}]});
            assert_eq!(episode_chapters(&description, video)[0].start_seconds, 0);
        }
    }

    #[test]
    fn chapter_links_require_matching_video_valid_offsets_and_plain_same_line_titles() {
        let video = "abcdefghijk";
        for offset in [
            json!(-1),
            json!(1.5),
            json!("12"),
            json!(true),
            Value::Null,
            json!(u64::from(u32::MAX) + 1),
        ] {
            let description = json!({"runs":[chapter_link("00:00",Some(offset),video),{"text":" Invalid offset"}]});
            assert!(episode_chapters(&description, video).is_empty());
        }
        for label in ["00:15", "00:00:00", "Watch this episode"] {
            let description =
                json!({"runs":[chapter_link(label,None,video),{"text":" No issued position"}]});
            assert!(episode_chapters(&description, video).is_empty());
        }
        let description = json!({"runs":[
            chapter_link("00:15",Some(json!(15)),"lmnopqrstuv"),{"text":" Wrong video\n"},
            chapter_link("00:20",Some(json!(20)),video),{"text":"\nTitle on another line\n"},
            chapter_link("00:25\n",Some(json!(25)),video),{"text":" Split timestamp line\n"},
            chapter_link("00:30",Some(json!(30)),video),{"text":"Linked title","navigationEndpoint":{"urlEndpoint":{"url":"https://example.invalid"}}},
            {"text":"00:45 - Plain text is not a chapter\n"},
            chapter_link("An explicit zero",Some(json!(0)),video),{"text":" A valid title"}
        ]});
        assert_eq!(
            episode_chapters(&description, video),
            [Chapter {
                title: "A valid title".into(),
                start_seconds: 0
            }]
        );
        assert!(episode_chapters(&json!({"nested":{"runs":[chapter_link("00:00",None,video),{"text":" Unrelated"}]}}),video).is_empty());
    }

    #[test]
    fn malformed_episode_playback_is_not_downgraded_to_music() {
        for params in [
            json!("untrusted\nparams"),
            json!("%XY"),
            json!(42),
            json!("A".repeat(8193)),
        ] {
            let mut row = episode_row();
            row["musicMultiRowListItemRenderer"]["onTap"]["watchEndpoint"]["params"] = params;
            assert!(parse_item(&row).is_none());
        }
        let mut row = episode_row();
        row["musicMultiRowListItemRenderer"]["playlistItemData"] = json!({"videoId":"lmnopqrstuv"});
        assert!(parse_item(&row).is_none());
        let mut response = episode_response();
        *response.pointer_mut("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/buttons/0/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType").unwrap() = json!("MUSIC_VIDEO_TYPE_ATV");
        assert!(episode_header(&response, "abcdefghijk").is_err());
    }

    #[test]
    fn episode_metadata_persists_without_playback_params_or_account_progress() {
        let mut track = parsed_track(&episode_row());
        let serialized = serde_json::to_value(&track).unwrap();
        let encoded = serialized.to_string();
        assert!(
            !encoded.contains("issued-params") && !encoded.contains("synthetic-progress-secret")
        );
        assert!(!encoded.contains("playbackProgressPercentage"));
        assert!(!format!("{:?}", track).contains("issued-params"));
        let restored: Track = serde_json::from_value(serialized).unwrap();
        let episode = restored.details.episode.as_ref().unwrap();
        assert!(episode.watch_params.is_none());
        assert!(episode.page_link.is_none());
        assert!(episode.show_link.is_none());
        assert_eq!(episode.description, "Episode summary");
        track.details.clear_account_state();
        // Display links come from the live row.
        let episode = track.details.episode.as_mut().unwrap();
        assert!(episode.page_link.is_some());
        episode.page_link = None;
        track.details.byline = None;
        track.details.credits = Some(Credits::default());
        assert_eq!(track, restored);
    }

    #[test]
    fn show_continuations_inherit_association_without_overwriting_linked_shows() {
        let catalog = Catalog::new().unwrap();
        let first = json!({"contents":[{"musicShelfRenderer":{
            "contents":[episode_row()],
            "continuations":[{"nextContinuationData":{"continuation":"first-show-page"}}]
        }}]});
        let mut page = parse_page(&first, "The show").unwrap();
        apply_episode_page(&mut page, &first, "MPSPPLshow").unwrap();
        let first = catalog
            .bind_page(page, &first, None)
            .unwrap()
            .continuation
            .unwrap();
        assert_eq!(first.show, Some(("MPSPPLshow".into(), "The show".into())));
        let mut linked = episode_row();
        linked["musicMultiRowListItemRenderer"]["secondTitle"] = json!({"runs":[{
            "text":"A linked show","navigationEndpoint":{"browseEndpoint":{"browseId":"MPSPPLother"}}
        }]});
        let response = json!({"continuationContents":{"musicShelfContinuation":{
            "contents":[episode_row(), linked],
            "continuations":[{"nextContinuationData":{"continuation":"next-show-page"}}]
        }}});
        let continued = catalog
            .bind_page(
                parse_page(&response, "More music").unwrap(),
                &response,
                Some(&first),
            )
            .unwrap();
        let shows = |page: &Page| {
            page.tracks()
                .into_iter()
                .map(|track| {
                    (
                        track.artist,
                        track.details.episode.unwrap().show_id.unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let inherited = ("The show".to_owned(), "MPSPPLshow".to_owned());
        assert_eq!(
            shows(&continued),
            [
                inherited.clone(),
                ("A linked show".into(), "MPSPPLother".into())
            ]
        );
        let next = continued.continuation.unwrap();
        assert_eq!(next.show, first.show);
        assert_eq!(next.token(), "next-show-page");
        let terminal = json!({"continuationContents":{"musicShelfContinuation":{
            "contents":[episode_row()]
        }}});
        let final_page = catalog
            .bind_page(
                parse_page(&terminal, "More music").unwrap(),
                &terminal,
                Some(&next),
            )
            .unwrap();
        assert!(final_page.continuation.is_none());
        assert_eq!(shows(&final_page), [inherited]);
    }

    #[track_caller]
    fn bind_first_page(catalog: &Catalog, response: &Value, title: &str) -> Result<Page> {
        catalog.bind_page(parse_page(response, title).unwrap(), response, None)
    }

    fn synthetic_session(authuser: &str, data_sync_id: &str) -> Arc<Session> {
        let data = json!({
            "cookie":"SAPISID=synthetic", "playback_cookie":"# Netscape HTTP Cookie File\n",
            "authuser":authuser, "delegated_session_id":null, "data_sync_id":data_sync_id,
            "client_version":"test"
        });
        Arc::new(serde_json::from_value(data).unwrap())
    }

    fn continued_page(visitor: Value, token: &str) -> Value {
        json!({
            "responseContext":{"visitorData":visitor},
            "continuationContents":{"sectionListContinuation":{
                "contents":[{"musicCarouselShelfRenderer":{
                    "header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"simpleText":"More"}}},
                    "contents":[{"musicTwoRowItemRenderer":{
                        "title":{"simpleText":"A collection"},
                        "navigationEndpoint":{"browseEndpoint":{"browseId":"VLcollection"}}
                    }}],
                    "continuations":[{"nextContinuationData":{"continuation":"shelf-token"}}]
                }}],
                "continuations":[{"nextContinuationData":{"continuation":token}}]
            }}
        })
    }

    #[test]
    fn continuation_keeps_its_page_token_and_originating_visitor() {
        let catalog = Catalog::new().unwrap();
        let response = continued_page(json!("original-visitor"), "page-token");
        let page = bind_first_page(&catalog, &response, "More").unwrap();
        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.shelves[0].items.len(), 1);
        let first = page.continuation.unwrap();
        assert_eq!(first.token(), "page-token");
        let response = continued_page(json!("later-visitor"), "next-page-token");
        let next = catalog
            .bind_page(
                parse_page(&response, "More").unwrap(),
                &response,
                Some(&first),
            )
            .unwrap()
            .continuation
            .unwrap();
        let request = catalog
            .page_request("browse", json!({"continuation":next.token()}), Some(&next))
            .unwrap()
            .build()
            .unwrap();
        let visitor = &request.headers()["X-Goog-Visitor-Id"];
        assert_eq!(visitor, "original-visitor");
        assert!(visitor.is_sensitive());
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["continuation"], "next-page-token");
        assert_eq!(request.url().host_str(), Some("music.youtube.com"));
        assert_eq!(request.url().path(), "/youtubei/v1/browse");
        let debug = format!("{next:?}");
        assert!(!debug.contains("visitor") && !debug.contains("token"));
    }

    #[test]
    fn playlist_pagination_is_independent_of_recommendation_tokens() {
        let row = json!({"musicResponsiveListItemRenderer":{
            "title":{"simpleText":"A song"},"playlistItemData":{"videoId":"abcdefghijk"}
        }});
        for token in [None, Some("playlist-tail")] {
            let mut shelf = json!({"contents":[row]});
            let mut continued = shelf.clone();
            if let Some(token) = token {
                shelf["contents"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"continuationItemRenderer":{
                        "continuationEndpoint":{"continuationCommand":{"token":token}}
                    }}));
                continued["continuations"] =
                    json!([{"nextContinuationData":{"continuation":token}}]);
            }
            let more = parse_page(
                &json!({"continuationContents":{"musicPlaylistShelfContinuation":continued}}),
                "More",
            )
            .unwrap();
            assert_eq!(more.continuation.as_ref().map(Continuation::token), token);
            assert_eq!(more.tracks().len(), 1);
            for other in [
                Value::Null,
                json!([]),
                json!([{"nextContinuationData":{"continuation":"recommendations"}}]),
            ] {
                let initial = parse_page(
                    &json!({"contents":{"twoColumnBrowseResultsRenderer":{
                        "secondaryContents":{"sectionListRenderer":{
                            "contents":[{"musicPlaylistShelfRenderer":shelf}],"continuations":other
                        }}
                    }}}),
                    "Playlist",
                )
                .unwrap();
                assert_eq!(initial.tracks(), more.tracks());
                assert_eq!(
                    initial.continuation.as_ref().map(Continuation::token),
                    token
                );
            }
        }
    }

    #[test]
    fn greyed_out_playlist_songs_stay_visible_but_out_of_queues() -> Result<()> {
        let response: Value =
            serde_json::from_str(include_str!("fixtures/playlists/unavailable-song.json"))?;
        let page = parse_page(&response, "Playlist")?;
        let rows: Vec<_> = page.shelves.iter().flat_map(|shelf| &shelf.items).collect();
        let [Item::Track(available), Item::Track(greyed)] = rows[..] else {
            panic!("expected two song rows");
        };
        assert!(!available.details.unavailable);
        assert_eq!(greyed.title, "Since U Been Gone (Official Video)");
        assert!(greyed.details.unavailable);
        assert_eq!(
            page.tracks().iter().map(|t| &t.id).collect::<Vec<_>>(),
            [&available.id]
        );
        assert_eq!(page.track_index(0), Some(0));
        assert_eq!(page.track_index(1), None);
        Ok(())
    }

    #[test]
    fn sorted_playlists_keep_both_song_and_related_continuations() -> Result<()> {
        let response = json!({
            "header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Playlist"}}},
            "continuationContents":{"sectionListContinuation":{
                "contents":[{"musicPlaylistShelfRenderer":{"contents":[{
                    "continuationItemRenderer":{"continuationEndpoint":{
                        "continuationCommand":{"token":"songs"}
                    }}
                }]}}],
                "continuations":[{"nextContinuationData":{"continuation":"related"}}]
            }}
        });
        let page = bind_first_page(&Catalog::new()?, &response, "Playlist")?;
        assert_eq!(page.continuation.unwrap().token(), "songs");
        let related = page.header.unwrap().related_playlists;
        assert_eq!(related.context("missing related seed")?.token(), "related");
        Ok(())
    }

    #[test]
    fn public_playlist_related_shelf_is_separate_from_song_pagination() -> Result<()> {
        let seed: Value =
            serde_json::from_str(include_str!("fixtures/playlists/related-seed.json"))?;
        let response: Value =
            serde_json::from_str(include_str!("fixtures/playlists/related-shelf.json"))?;
        let catalog = Catalog::new()?;
        let page = catalog.bind_page(parse_page(&seed, "Playlist")?, &seed, None)?;
        assert_eq!(page.title, "Mellow Pop Classics");
        assert!(!page.editable);
        assert_eq!(page.tracks().len(), 1);
        assert!(page.continuation.is_none());
        let header = page.header.context("missing playlist header")?;
        assert!(header.suggestions.is_none());
        let token = header.related_playlists.context("missing related seed")?;
        token.require_session(None)?;
        let batch = parse_playlist_suggestions(
            &response,
            "RDCLAK5uy_nDL8KeBrUagwyISwNmyEiSfYgz1gVCesg",
            &token,
        )?;
        assert!(batch.tracks.is_empty());
        let shelves = batch.related.context("missing related playlists")?;
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0].title, "Related playlists");
        assert_eq!(shelves[0].layout, ShelfLayout::Cards);
        assert_eq!(shelves[0].items.len(), 2);
        assert!(
            shelves[0]
                .items
                .iter()
                .all(|item| item.id().starts_with("VL"))
        );
        Ok(())
    }

    fn playlist_suggestions_seed() -> Value {
        json!({
            "responseContext":{"visitorData":"synthetic-visitor"},
            "contents":{"twoColumnBrowseResultsRenderer":{
                "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
                    "musicEditablePlaylistDetailHeaderRenderer":{
                        "playlistId":"PLsynthetic",
                        "header":{"musicResponsiveHeaderRenderer":{
                            "title":{"simpleText":"Synthetic playlist"},
                            "secondSubtitle":{"simpleText":"1 song"}
                        }}
                    }
                }]}}}}],
                "secondaryContents":{"sectionListRenderer":{
                    "contents":[{"musicPlaylistShelfRenderer":{
                        "contents":[
                            {"musicResponsiveListItemRenderer":{
                                "playlistItemData":{"videoId":"aaaaaaaaaaa"},
                                "title":{"simpleText":"Playlist song"}
                            }},
                            {"continuationItemRenderer":{"continuationEndpoint":{
                                "continuationCommand":{"token":"playlist-tail"}
                            }}}
                        ]
                    }}],
                    "continuations":[{"nextContinuationData":{"continuation":"suggestions-seed"}}]
                }}
            }}
        })
    }

    fn suggestion_row(video_id: &str, target: &str, actions: Value) -> Value {
        json!({"musicResponsiveListItemRenderer":{
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{
                "text":{"runs":[{"text":"Synthetic suggestion","navigationEndpoint":{
                    "watchEndpoint":{"videoId":video_id}
                }}]}
            }}],
            "fixedColumns":[
                {"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:21"}}},
                {"musicResponsiveListItemFixedColumnRenderer":{"button":{"buttonRenderer":{
                    "command":{"playlistEditEndpoint":{"playlistId":target,"actions":actions}}
                }}}}
            ]
        }})
    }

    fn suggestion_shelf() -> Value {
        let mut contents = (0..7)
            .map(|index| {
                let id = format!("song{index:07}");
                suggestion_row(
                    &id,
                    "PLsynthetic",
                    json!([{"action":"ACTION_ADD_VIDEO","addedVideoId":id}]),
                )
            })
            .collect::<Vec<_>>();
        // A row nested in an Add response command is not another recommendation.
        contents[0]["musicResponsiveListItemRenderer"]["fixedColumns"][1]["musicResponsiveListItemFixedColumnRenderer"]
            ["button"]["buttonRenderer"]["command"]["onAddCommands"] = json!([{"appendContinuationItemsAction":{
            "continuationItems":[suggestion_row("bbbbbbbbbbb", "PLsynthetic", json!([]))]
        }}]);
        json!({
            "title":{"simpleText":"Suggestions"},
            "contents":contents,
            "autoReloadWhenEmpty":true,
            "continuations":[{"reloadContinuationData":{"continuation":"suggestions-reload"}}]
        })
    }

    #[test]
    fn playlist_suggestions_keep_tracks_count_and_play_all_separate() {
        let catalog = Catalog::new().unwrap();
        let response = playlist_suggestions_seed();
        let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
        let header = page.header.as_ref().unwrap();
        let seed = header.suggestions.as_ref().unwrap();
        assert_eq!(seed.token(), "suggestions-seed");
        assert_eq!(page.continuation.as_ref().unwrap().token(), "playlist-tail");

        let response = json!({"continuationContents":{"sectionListContinuation":{
            "contents":[
                {"musicShelfRenderer":suggestion_shelf()},
                {"musicCarouselShelfRenderer":{
                    "header":{"musicCarouselShelfBasicHeaderRenderer":{
                        "title":{"simpleText":"Related playlists"}
                    }},
                    "contents":[{"musicTwoRowItemRenderer":{
                        "title":{"simpleText":"Synthetic related playlist"},
                        "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPLrelated"}}
                    }}]
                }}
            ]
        }}});
        let suggestions = parse_playlist_suggestions(&response, "VLPLsynthetic", seed).unwrap();
        assert_eq!(suggestions.tracks.len(), 7);
        assert_eq!(suggestions.tracks[0].track.id, "song0000000");
        assert!(suggestions.tracks.iter().all(|row| row.addable));
        assert!(suggestions.auto_reload_when_empty);
        assert_eq!(suggestions.related.unwrap()[0].items[0].id(), "VLPLrelated");
        let reload = suggestions.reload.unwrap();
        assert_eq!(reload.token(), "suggestions-reload");

        let mut refresh = suggestion_shelf();
        refresh["continuations"][0]["reloadContinuationData"]["continuation"] =
            json!("suggestions-next");
        let response = json!({"continuationContents":{"musicShelfContinuation":refresh}});
        let refreshed = parse_playlist_suggestions(&response, "PLsynthetic", &reload).unwrap();
        assert_eq!(refreshed.tracks.len(), 7);
        assert!(refreshed.related.is_none());
        assert_eq!(refreshed.reload.unwrap().token(), "suggestions-next");

        assert_eq!(header.track_count(), Some("1 song"));
        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.tracks()[0].id, "aaaaaaaaaaa");
        let mut queue = crate::library::Queue::default();
        let (mut worker, _events) = crate::queue_source::Worker::start();
        worker.replace_queue(
            &mut queue,
            &page,
            0,
            crate::queue_source::PageRequest::Collection("VLPLsynthetic".into()),
            None,
        );
        assert_eq!(queue.tracks.len(), 1);
        assert_eq!(queue.tracks[0].id, "aaaaaaaaaaa");
    }

    #[test]
    fn an_empty_playlist_can_offer_suggestions_without_a_track_continuation() {
        let catalog = Catalog::new().unwrap();
        let mut response = playlist_suggestions_seed();
        response.pointer_mut(SECONDARY_SECTIONS).unwrap()["contents"] = json!([]);
        let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
        assert!(page.tracks().is_empty());
        assert!(page.continuation.is_none());
        assert!(page.header.unwrap().suggestions.is_some());

        response.pointer_mut(SECONDARY_SECTIONS).unwrap()["continuations"][0]["nextContinuationData"]
            ["continuation"] = json!("invalid seed");
        let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
        assert!(page.header.unwrap().suggestions.is_none());
    }

    #[test]
    fn a_noneditable_playlist_does_not_offer_suggestions() {
        let catalog = Catalog::new().unwrap();
        let mut response = playlist_suggestions_seed();
        response["contents"]["twoColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]["content"]
            ["sectionListRenderer"]["contents"][0] = json!({"musicResponsiveHeaderRenderer":{
            "title":{"simpleText":"Someone else's playlist"}
        }});
        let page = bind_first_page(&catalog, &response, "Playlist").unwrap();
        assert!(!page.editable);
        assert!(page.header.unwrap().suggestions.is_none());
    }

    #[test]
    fn invalid_suggestion_add_actions_keep_the_rows_playable() {
        let id = "song0000000";
        let add = json!({"action":"ACTION_ADD_VIDEO","addedVideoId":id});
        let remove = json!({"action":"ACTION_REMOVE_VIDEO","removedVideoId":id});
        let mut shelf = suggestion_shelf();
        shelf["contents"] = json!([
            suggestion_row(id, "VLPLsynthetic", json!([add])),
            suggestion_row(id, "PLwrong", json!([add])),
            suggestion_row(
                id,
                "PLsynthetic",
                json!([{"action":"ACTION_ADD_VIDEO","addedVideoId":"bbbbbbbbbbb"}])
            ),
            suggestion_row(id, "PLsynthetic", json!([remove])),
            suggestion_row(id, "PLsynthetic", json!([add, remove])),
            suggestion_row(id, "PLsynthetic", json!([]))
        ]);
        let response = json!({"continuationContents":{"musicShelfContinuation":shelf}});
        let parsed =
            parse_playlist_suggestions(&response, "PLsynthetic", &Continuation::new("seed"))
                .unwrap();
        assert!(parsed.tracks.iter().all(|row| row.track.id == id));
        assert_eq!(
            parsed
                .tracks
                .iter()
                .map(|row| row.addable)
                .collect::<Vec<_>>(),
            [true, false, false, false, false, false]
        );
    }

    #[test]
    fn suggestion_continuations_keep_the_originating_session_and_visitor() {
        let session = synthetic_session("2", "synthetic-account||");
        let catalog = Catalog::with_session(Some(session.clone())).unwrap();
        let response = playlist_suggestions_seed();
        let seed = bind_first_page(&catalog, &response, "Playlist")
            .unwrap()
            .header
            .unwrap()
            .suggestions
            .unwrap();
        let response = json!({
            "responseContext":{"visitorData":"new-visitor"},
            "continuationContents":{"musicShelfContinuation":suggestion_shelf()}
        });
        let reload = parse_playlist_suggestions(&response, "PLsynthetic", &seed)
            .unwrap()
            .reload
            .unwrap();
        let replacement = catalog.for_session(Some(Arc::new((*session).clone())));
        let signed_out = catalog.for_session(None);
        for continuation in [&seed, &reload] {
            let request = catalog
                .page_request("browse", json!({}), Some(continuation))
                .unwrap()
                .build()
                .unwrap();
            let visitor = &request.headers()["X-Goog-Visitor-Id"];
            assert_eq!(visitor, "synthetic-visitor");
            assert!(visitor.is_sensitive());
            for other in [&replacement, &signed_out] {
                let error = other
                    .page_request("browse", json!({}), Some(continuation))
                    .err()
                    .unwrap();
                assert!(error.to_string().contains("account changed"));
            }
        }
    }

    #[test]
    fn a_finished_section_list_does_not_use_a_nested_shelf_continuation() {
        let mut response = continued_page(json!("visitor"), "page-token");
        response["continuationContents"]["sectionListContinuation"]
            .as_object_mut()
            .unwrap()
            .remove("continuations");
        assert!(
            parse_page(&response, "More")
                .unwrap()
                .continuation
                .is_none()
        );
        assert!(
            owned_continuation(&response["continuationContents"]["sectionListContinuation"])
                .is_none()
        );
        let shelf = json!({"continuationContents":{"musicShelfContinuation":{
            "contents":[],"continuations":[{"nextContinuationData":{"continuation":"library-token"}}]
        }}});
        assert_eq!(
            parse_page(&shelf, "Library")
                .unwrap()
                .continuation
                .as_ref()
                .map(Continuation::token),
            Some("library-token")
        );
    }

    #[test]
    fn continuation_requires_the_exact_account_snapshot_before_preparing_a_request() {
        let session = || synthetic_session("2", "user||");
        let expected = session();
        let catalog = Catalog::with_session(Some(expected.clone())).unwrap();
        let response = continued_page(json!("visitor"), "token");
        let continuation = bind_first_page(&catalog, &response, "More")
            .unwrap()
            .continuation
            .unwrap();
        assert!(
            catalog
                .page_request("browse", json!({}), Some(&continuation))
                .is_ok()
        );
        for current in [None, Some(session())] {
            let other = catalog.for_session(current);
            assert!(
                other
                    .page_request("browse", json!({}), Some(&continuation))
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("account changed")
            );
        }
        let guest = Catalog::new().unwrap();
        let guest_context = bind_first_page(&guest, &response, "More")
            .unwrap()
            .continuation
            .unwrap();
        assert!(
            catalog
                .page_request("browse", json!({}), Some(&guest_context))
                .is_err()
        );
    }

    /// A library page shaped like the web's: chips and a sort menu above a grid.
    pub(crate) fn library_page(categories: &[(&str, &str)], selected: Option<&str>) -> Value {
        let browse = |id: &str| {
            json!({"commandExecutorCommand":{"commands":[
                {"browseEndpoint":{"browseId":id}},
                {"musicLibraryPersistLaunchNavigationCommand":{"command":{"browseEndpoint":{"browseId":id}}}}
            ]}})
        };
        let mut chips = Vec::new();
        if selected.is_some() {
            chips.push(json!({"chipCloudChipRenderer":{
                "icon":{"iconType":"CLOSE"},"isSelected":true,
                "navigationEndpoint":browse("FEmusic_library_landing"),
                "onDeselectedCommand":browse("FEmusic_library_landing")
            }}));
        }
        for &(label, id) in categories {
            if selected.is_some_and(|selected| selected != label) {
                continue;
            }
            chips.push(json!({"chipCloudChipRenderer":{
                "text":{"runs":[{"text":label}]},
                "isSelected":selected == Some(label),
                "navigationEndpoint":browse(id),
                "onDeselectedCommand":browse("FEmusic_library_landing")
            }}));
        }
        let option = |label: &str, token: &str| {
            json!({"musicMultiSelectMenuItemRenderer":{
                "title":{"runs":[{"text":label}]},
                "selectedCommand":{"commandExecutorCommand":{"commands":[
                    {"musicCheckboxFormItemMutatedCommand":{"newCheckedState":true}},
                    {"browseSectionListReloadEndpoint":{"continuation":{"reloadContinuationData":{"continuation":token}}}}
                ]}}
            }})
        };
        json!({"responseContext":{"visitorData":"visitor"},"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{
            "header":{"musicSideAlignedItemRenderer":{
                "startItems":[{"chipCloudRenderer":{"chips":chips}}],
                "endItems":[{"musicSortFilterButtonRenderer":{
                    "title":{"runs":[{"text":"Recently saved"}]},
                    "menu":{"musicMultiSelectMenuRenderer":{"options":[
                        option("Recent activity", "activity-token"),
                        option("Recently saved", "saved-token")
                    ]}}
                }}]
            }},
            "contents":[{"gridRenderer":{"items":[{"musicTwoRowItemRenderer":{
                "title":{"runs":[{"text":"Liked Music"}]},
                "subtitle":{"runs":[{"text":"Auto playlist"}]},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"VLLM"}}
            }}],"itemSize":"COLLECTION_STYLE_ITEM_SIZE_SMALL"}}]
        }}}}]}}})
    }

    #[test]
    fn playlist_header_uses_the_play_command_bound_to_its_shuffle_toggle() {
        let entity = |key: &str, command: Value| {
            json!({
                "entityKey":key,"payload":{"commandEntity":{"command":command}}
            })
        };
        let change = |params: &str| {
            json!({"entityUpdateCommand":{"entityBatchUpdate":{"mutations":[
                entity("unrelated", json!({"watchPlaylistEndpoint":{"playlistId":"PLwrong"}})),
                entity("play", json!({"watchPlaylistEndpoint":{"playlistId":"PLplaylist","params":params}}))
            ]}}})
        };
        let mut header = json!({"buttons":[
            {"musicPlayButtonRenderer":{"onTapCommandEntityKey":"play"}},
            {"toggleButtonRenderer":{
                "defaultIcon":{"iconType":"MUSIC_SHUFFLE"},
                "isToggled":false,
                "defaultServiceEndpoint":{"commandExecutorCommand":{"commands":[
                    {"executeEntityCommand":{"commandEntityKey":"shuffle"}}
                ]}}
            }}
        ]});
        let data = json!({"frameworkUpdates":{"entityBatchUpdate":{"mutations":[
            entity("play", json!({"watchEndpoint":{"videoId":"abcdefghijk","playlistId":"PLplaylist"}})),
            entity("shuffle", change("shuffled"))
        ]}}});

        let (shuffled, play, shuffle) = playlist_header_playback(&data, &header).unwrap();
        assert!(!shuffled);
        assert_eq!(play.request()["videoId"], "abcdefghijk");
        assert_eq!(shuffle.request()["playlistId"], "PLplaylist");
        assert_eq!(shuffle.request()["params"], "shuffled");

        header["buttons"][0]["musicPlayButtonRenderer"]["onTapCommandEntityKey"] = json!("wrong");
        assert!(playlist_header_playback(&data, &header).is_none());
    }

    pub(crate) fn podcast_reload_fixture(sort: &str, selected: bool) -> Value {
        let reload = |token: &str| {
            json!({
                "browseSectionListReloadEndpoint":{
                    "targetId":"browse-feedMPSPPLshow",
                    "continuation":{"reloadContinuationData":{"continuation":token}}
                }
            })
        };
        json!({"continuationContents":{"sectionListContinuation":{
            "header":{"chipCloudRenderer":{"chips":[
                {"chipCloudChipRenderer":{
                    "text":{"simpleText":sort},
                    "navigationEndpoint":{"openPopupAction":{"popup":{"menuPopupRenderer":{"items":[
                        {"menuNavigationItemRenderer":{
                            "text":{"runs":[{"text":sort}]},
                            "navigationEndpoint":reload("oldest")
                        }}
                    ]}}}}
                }},
                {"chipCloudChipRenderer":{
                    "text":{"simpleText":"In progress"},
                    "isSelected":selected,
                    "navigationEndpoint":reload("apply-filter"),
                    "onDeselectedCommand":reload("clear-filter")
                }}
            ]}}
        },
        "musicShelfContinuation":{"contents":[
            {"messageRenderer":{"text":{"runs":[{"text":"No episodes match the filters you applied."}]}}}
        ]}}})
    }

    #[test]
    fn podcast_reload_keeps_sort_and_can_clear_an_empty_filter() {
        let page = parse_page(&podcast_reload_fixture("Oldest", true), "More music").unwrap();

        assert!(page.playlist_sort[0].selected);
        assert_eq!(page.playlist_sort[0].label, "Oldest");
        let podcast = page.podcast.unwrap();
        assert_eq!(
            podcast.empty.as_deref(),
            Some("No episodes match the filters you applied.")
        );
        assert!(podcast.chips[0].selected);
        assert_eq!(podcast.chips[0].reload.token(), "clear-filter");
    }

    #[test]
    fn playlist_sort_and_owner_come_from_the_captured_chart_page() {
        // A signed-out chart playlist captured from music.youtube.com.
        let data: Value =
            serde_json::from_str(include_str!("fixtures/charts/chart_playlist.json")).unwrap();
        let page = parse_page(&data, "Chart").unwrap();
        let header = page.header.as_ref().unwrap();
        assert_eq!(header.owner, "YouTube Charts");
        assert!(
            header
                .owner_thumbnail
                .as_deref()
                .is_some_and(|url| url.starts_with("https://yt3.ggpht.com/"))
        );
        let sort = page
            .playlist_sort
            .iter()
            .map(|choice| (choice.label.as_str(), choice.selected))
            .collect::<Vec<_>>();
        assert_eq!(
            sort,
            [
                ("Top voted", false),
                ("Default ordering", true),
                ("Newest first", false),
                ("Oldest first", false),
                ("Title", false),
                ("Artist", false),
                ("Album", false),
            ]
        );
        // Each option reloads through the command entity its item names.
        let tokens = page
            .playlist_sort
            .iter()
            .map(|choice| choice.reload.token())
            .collect::<HashSet<_>>();
        assert_eq!(tokens.len(), sort.len());
        assert!(tokens.iter().all(|token| token.starts_with("4qmFsgI")));
        assert!(
            parse_page(&json!({"contents":[]}), "Album")
                .unwrap()
                .playlist_sort
                .is_empty()
        );
    }

    #[test]
    fn library_chips_and_sort_follow_the_service_and_stay_with_the_account() {
        let session = synthetic_session("0", "user||");
        let catalog = Catalog::with_session(Some(session)).unwrap();
        let categories = [
            ("Playlists", "FEmusic_liked_playlists"),
            ("Songs", "FEmusic_liked_videos"),
        ];
        let response = library_page(&categories, None);
        let page = bind_first_page(&catalog, &response, "Library").unwrap();
        assert_eq!(page.shelves[0].items[0].id(), "VLLM");
        let filters = page.library.unwrap();
        assert!(filters.clear.is_none());
        let chips: Vec<_> = filters
            .chips
            .iter()
            .map(|chip| (chip.label.as_str(), chip.selected, chip.target.id.as_str()))
            .collect();
        assert_eq!(
            chips,
            [
                ("Playlists", false, "FEmusic_liked_playlists"),
                ("Songs", false, "FEmusic_liked_videos")
            ]
        );
        let sort: Vec<_> = filters
            .sort
            .iter()
            .map(|choice| {
                (
                    choice.label.as_str(),
                    choice.selected,
                    choice.reload.token(),
                )
            })
            .collect();
        assert_eq!(
            sort,
            [
                ("Recent activity", false, "activity-token"),
                ("Recently saved", true, "saved-token")
            ]
        );
        // A sorted reload is a continuation of this account's page, never a guest's.
        let reload = &filters.sort[0].reload;
        assert!(
            catalog
                .page_request("browse", json!({}), Some(reload))
                .is_ok()
        );
        assert!(
            Catalog::new()
                .unwrap()
                .page_request("browse", json!({}), Some(reload))
                .is_err()
        );

        let filters = parse_page(&library_page(&categories, Some("Songs")), "Songs")
            .unwrap()
            .library
            .unwrap();
        assert_eq!(filters.clear.unwrap().id, "FEmusic_library_landing");
        assert_eq!(filters.chips.len(), 1);
        assert!(filters.chips[0].selected);
        assert_eq!(filters.chips[0].target.id, "FEmusic_library_landing");
        assert!(
            parse_page(&continued_page(json!("visitor"), "token"), "More")
                .unwrap()
                .library
                .is_none()
        );
    }

    #[test]
    fn discography_reload_chips_parse_and_bind_visitor() {
        let chip = |label, selected, nav, deselect| {
            json!({
                "chipCloudChipRenderer": {
                    "text": {"runs": [{"text": label}]},
                    "isSelected": selected,
                    "navigationEndpoint": {
                        "browseSectionListReloadEndpoint": {
                            "continuation": {"reloadContinuationData": {"continuation": nav}}
                        }
                    },
                    "onDeselectedCommand": {
                        "browseSectionListReloadEndpoint": {
                            "continuation": {"reloadContinuationData": {"continuation": deselect}}
                        }
                    }
                }
            })
        };
        let response = json!({
            "responseContext": {"visitorData": "discog-visitor"},
            "contents": {
                "singleColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "header": {
                                        "musicSideAlignedItemRenderer": {
                                            "startItems": [{
                                                "chipCloudRenderer": {
                                                    "chips": [
                                                        chip("Albums", true, "albums-token", "all-token"),
                                                        chip("Singles & EPs", false, "singles-token", "all-token"),
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    "contents": []
                                }
                            }
                        }
                    }]
                }
            }
        });
        let catalog = Catalog::new().unwrap();
        let filters = bind_first_page(&catalog, &response, "Daft Punk")
            .unwrap()
            .library
            .unwrap();
        assert!(filters.chips.is_empty());
        assert_eq!(filters.reload_chips.len(), 2);
        assert_eq!(filters.reload_chips[0].label, "Albums");
        assert!(filters.reload_chips[0].selected);
        assert_eq!(filters.reload_chips[0].reload.token(), "all-token");
        assert_eq!(filters.reload_chips[1].label, "Singles & EPs");
        assert!(!filters.reload_chips[1].selected);
        assert_eq!(filters.reload_chips[1].reload.token(), "singles-token");
        assert!(
            catalog
                .page_request("browse", json!({}), Some(&filters.reload_chips[1].reload))
                .is_ok()
        );
    }

    #[test]
    fn invalid_page_visitors_fail_without_disclosing_the_value() {
        let catalog = Catalog::new().unwrap();
        for visitor in [
            json!(null),
            json!(42),
            json!("private-visitor\r\ninjected:value"),
        ] {
            let response = continued_page(visitor, "token");
            let error = bind_first_page(&catalog, &response, "More").unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("invalid page visitor"));
            assert!(!message.contains("private-visitor") && !message.contains("injected"));
        }
    }

    #[test]
    fn home_background_uses_only_the_page_artwork() {
        let mut response = json!({
            "background":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                "url":"https://yt3.googleusercontent.com/home=w1440-h810-l90-rj",
                "width":1440,"height":810
            }]}}},
            "contents":[{"musicCarouselShelfRenderer":{"contents":[{"musicTwoRowItemRenderer":{
                "title":{"simpleText":"A playlist"},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}},
                "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                    "url":"https://yt3.googleusercontent.com/card=w226-h226-l90-rj","width":226,"height":226
                }]}}},
                "thumbnailOverlay":{"musicItemThumbnailOverlayRenderer":{"background":{
                    "verticalGradient":{"gradientLayerColors":["2147483648","0","0"]}
                }}}
            }}]}}]
        });
        let page = parse_home(&response, "Home").unwrap();
        assert_eq!(
            page.background.as_deref(),
            Some("https://yt3.googleusercontent.com/home=w1440-h810-l90-rj")
        );
        assert_eq!(
            page.shelves[0].items[0].thumbnail(),
            Some("https://yt3.googleusercontent.com/card=w226-h226-l90-rj")
        );
        response.as_object_mut().unwrap().remove("background");
        assert!(parse_home(&response, "Home").unwrap().background.is_none());
    }

    fn home_filter_fixture(selected: bool) -> Value {
        let chip = |label, selected, params| {
            json!({"chipCloudChipRenderer":{
                "text":{"simpleText":label},"isSelected":selected,
                "navigationEndpoint":{"browseEndpoint":{"browseId":"FEmusic_home","params":params}},
                "onDeselectedCommand":{"browseEndpoint":{"browseId":"FEmusic_home","params":"all-filter"}}
            }})
        };
        json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
            "sectionListRenderer":{"contents":[],"header":{"chipCloudRenderer":{"chips":[
                chip("Relax", selected, "relax-filter"), chip("Focus", false, "focus-filter")
            ]}}}
        }}}]}}})
    }

    fn chart_filter_fixture() -> Value {
        let option = |label, key, selected: bool| {
            let mut option = json!({"title":{"simpleText":label},"formItemEntityKey":key});
            if !selected {
                option["selectedCommand"] = json!({"commandExecutorCommand":{"commands":[
                    {"musicCheckboxFormItemMutatedCommand":{"formItemEntityKey":key,"newCheckedState":true}},
                    {"musicCheckboxFormItemMutatedCommand":{"formItemEntityKey":"us-choice","newCheckedState":false}},
                    {"musicBrowseFormBinderCommand":{"formEntityKey":"country-form","browseEndpoint":{
                        "browseId":"FEmusic_charts","params":"issued-chart-params"
                    }}}
                ]}});
            }
            json!({"musicMultiSelectMenuItemRenderer":option})
        };
        let state = |key, token, selected| {
            json!({"payload":{"musicFormBooleanChoice":{
                "id":key,"parentFormEntityKey":"country-form","opaqueToken":token,"selected":selected
            }}})
        };
        json!({
            "contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
                "sectionListRenderer":{"contents":[{"musicShelfRenderer":{"subheaders":[{
                    "musicSideAlignedItemRenderer":{"startItems":[{"musicSortFilterButtonRenderer":{
                        "title":{"simpleText":"Misleading display label"},"menu":{"musicMultiSelectMenuRenderer":{"options":[
                            option("United States","us-choice",true), option("Canada","ca-choice",false),
                            json!({"musicMenuItemDividerRenderer":{"hack":true}}),
                            option("Global","global-choice",false), option("United States","us-choice",true)
                        ]}}
                    }}]}
                }]}}]}
            }}}]}},
            "frameworkUpdates":{"entityBatchUpdate":{"mutations":[
                {"payload":{"musicForm":{"id":"country-form","booleanChoiceEntityKeys":["us-choice","ca-choice","global-choice"]}}},
                state("us-choice","US",true), state("ca-choice","CA",false), state("global-choice","ZZ",false)
            ]}}
        })
    }

    #[test]
    fn home_filters_use_service_selection_and_reset_actions() {
        let response = home_filter_fixture(true);
        let choices = home_choices(&response).unwrap();
        assert_eq!(
            choices
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            // The web keeps the service's row as is, with no "All" chip.
            ["Relax", "Focus"]
        );
        assert!(choices[0].selected);
        // The selected chip deselects back to the unfiltered Home.
        assert_eq!(choices[0].target.params.as_deref(), Some("all-filter"));
        assert!(!choices[1].selected);
        assert_eq!(choices[1].target.params.as_deref(), Some("focus-filter"));
        assert!(choices.iter().all(|choice| choice.target.title == "Home"));
        let reset = home_choices(&home_filter_fixture(false)).unwrap();
        assert!(reset.iter().all(|choice| !choice.selected));
        assert_eq!(reset[0].target.params.as_deref(), Some("relax-filter"));
        let parsed = parse_page(&response, "Unscoped parser").unwrap();
        assert!(parsed.chips.is_empty() && parsed.countries.is_empty());

        let chips = "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/header/chipCloudRenderer/chips";
        for (suffix, value) in [
            ("/0/chipCloudChipRenderer/onDeselectedCommand", Value::Null),
            (
                "/1/chipCloudChipRenderer/onDeselectedCommand/browseEndpoint/params",
                json!("conflicting-reset"),
            ),
            (
                "/1/chipCloudChipRenderer/navigationEndpoint/browseEndpoint/browseId",
                json!("FEmusic_radio_builder"),
            ),
            ("/1/chipCloudChipRenderer/isSelected", json!(true)),
        ] {
            let mut invalid = response.clone();
            *invalid.pointer_mut(&format!("{chips}{suffix}")).unwrap() = value;
            assert!(home_choices(&invalid).is_err());
        }
    }

    #[test]
    fn chart_choices_bind_entities_commands_and_current_request_context() {
        let current = BrowseLink {
            params: Some("current-chart-params".into()),
            ..BrowseLink::new("FEmusic_charts", "Charts")
        };
        let response = chart_filter_fixture();
        let (choices, divider) = chart_choices(&response, &current).unwrap();
        assert_eq!(choices.len(), 3);
        assert_eq!(
            divider,
            Some(2),
            "The menu's divider follows the second country"
        );
        assert!(choices[0].selected);
        assert_eq!(choices[0].label, "United States");
        assert_eq!(choices[0].target.chart_country.as_deref(), Some("US"));
        assert_eq!(choices[0].target.params, current.params);
        let canada = &choices[1].target;
        assert_eq!(canada.title, "Charts");
        assert_eq!(
            canada.body().unwrap(),
            json!({"browseId":"FEmusic_charts","params":"issued-chart-params","formData":{"selectedValues":["CA"]}})
        );
        assert_ne!(canada, &choices[2].target);
        assert!(chart_choices(&response, canada).is_err());

        let option = "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicShelfRenderer/subheaders/0/musicSideAlignedItemRenderer/startItems/0/musicSortFilterButtonRenderer/menu/musicMultiSelectMenuRenderer/options";
        for (path, value) in [
            (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/0/musicCheckboxFormItemMutatedCommand/formItemEntityKey"), json!("global-choice")),
            (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/2/musicBrowseFormBinderCommand/formEntityKey"), json!("other-form")),
            (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/2/musicBrowseFormBinderCommand/browseEndpoint/browseId"), json!("FEmusic_radio_builder")),
            ("/frameworkUpdates/entityBatchUpdate/mutations/2/payload/musicFormBooleanChoice/parentFormEntityKey".into(), json!("other-form")),
            ("/frameworkUpdates/entityBatchUpdate/mutations/2/payload/musicFormBooleanChoice/opaqueToken".into(), json!("../")),
        ] {
            let mut invalid = response.clone();
            *invalid.pointer_mut(&path).unwrap() = value;
            let (choices, _) = chart_choices(&invalid, &current).unwrap();
            assert!(choices.iter().all(|choice| choice.label != "Canada"));
        }
        let mut missing_action = response.clone();
        missing_action
            .pointer_mut(&format!("{option}/1/musicMultiSelectMenuItemRenderer"))
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("selectedCommand");
        assert!(
            chart_choices(&missing_action, &current)
                .unwrap()
                .0
                .iter()
                .all(|choice| choice.label != "Canada")
        );
        let mut malformed_selected = response;
        for index in [0, 4] {
            malformed_selected
                .pointer_mut(&format!(
                    "{option}/{index}/musicMultiSelectMenuItemRenderer"
                ))
                .unwrap()["selectedCommand"] = Value::Null;
        }
        assert!(chart_choices(&malformed_selected, &current).is_err());
    }

    #[test]
    fn chart_form_values_are_narrowly_typed() {
        for id in ["FEmusic_home", "FEmusic_radio_builder"] {
            let target = BrowseLink {
                chart_country: Some("CA".into()),
                ..BrowseLink::new(id, "Not charts")
            };
            assert!(target.body().is_err());
        }
        for country in ["", "ca", "CAN", "C1", "../"] {
            let target = BrowseLink {
                chart_country: Some(country.into()),
                ..BrowseLink::new("FEmusic_charts", "Charts")
            };
            assert!(target.body().is_err());
        }
    }

    fn navigation(title: &str, params: &str) -> Value {
        json!({"musicNavigationButtonRenderer":{
            "buttonText":{"runs":[{"text":title}]},
            "clickCommand":{"browseEndpoint":{
                "browseId":"FEmusic_moods_and_genres_category", "params":params
            }}
        }})
    }

    /// Signed-out responses captured from music.youtube.com, trimmed to a few rows.
    fn chart_fixture(name: &str) -> Value {
        serde_json::from_str(match name {
            "charts" => include_str!("fixtures/charts/charts.json"),
            "chart_playlist" => include_str!("fixtures/charts/chart_playlist.json"),
            _ => panic!("no chart fixture named {name}"),
        })
        .unwrap()
    }

    #[test]
    fn chart_rows_keep_their_rank_and_movement() {
        use ChartMovement::{Down, Same, Up};
        let ranks = |shelf: &Shelf| {
            shelf
                .items
                .iter()
                .map(|item| {
                    let rank = item.rank().expect("every chart row is ranked");
                    (rank.position.clone(), rank.movement)
                })
                .collect::<Vec<_>>()
        };
        let charts = parse_page(&chart_fixture("charts"), "Charts").unwrap();
        let [albums, artists] = charts.shelves.as_slice() else {
            panic!("expected Top albums and Top artists");
        };
        assert_eq!(albums.title, "Top albums");
        assert!(
            albums
                .items
                .iter()
                .all(|item| matches!(item, Item::Collection(_)))
        );
        assert_eq!(
            ranks(albums),
            [
                ("1".into(), Some(Up)),
                ("2".into(), Some(Same)),
                ("3".into(), Some(Down))
            ]
        );
        assert_eq!(artists.title, "Top artists");
        assert_eq!(
            ranks(artists),
            [
                ("1".into(), Some(Same)),
                ("3".into(), Some(Up)),
                ("4".into(), Some(Down))
            ]
        );

        let playlist = parse_page(&chart_fixture("chart_playlist"), "Chart").unwrap();
        assert!(
            playlist.shelves[0]
                .items
                .iter()
                .all(|item| matches!(item, Item::Track(_)))
        );
        assert_eq!(
            ranks(&playlist.shelves[0]),
            [("1".into(), Some(Up)), ("7".into(), Some(Down))]
        );
        assert!(
            parse_item(&json!({"musicResponsiveListItemRenderer":{
                "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Unranked"}]}}}],
                "playlistItemData":{"videoId":"abcdefghijk"}
            }}))
            .unwrap()
            .rank()
            .is_none(),
            "Rows outside charts have no rank"
        );
    }

    #[test]
    fn navigation_grids_preserve_parameter_identity_and_server_order() {
        let data = json!({"contents":{"sectionListRenderer":{"contents":[{
            "gridRenderer":{
                "header":{"gridHeaderRenderer":{"title":{"simpleText":"Moods & moments"}}},
                "items":[navigation("Chill", "first%3D%3D"), navigation("Commute", "second_-/+=")]
            }
        }]}}});
        let page = parse_page(&data, "Moods & genres").unwrap();
        assert_eq!(page.title, "Moods & genres");
        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.shelves[0].title, "Moods & moments");
        assert_eq!(
            page.shelves[0].layout,
            ShelfLayout::Grid,
            "Like the web, the service's grid wraps instead of scrolling sideways"
        );
        let [Item::Navigation(first), Item::Navigation(second)] = page.shelves[0].items.as_slice()
        else {
            panic!("expected two navigation links")
        };
        assert_eq!(first.id, second.id);
        assert_eq!(first.title, "Chill");
        assert_eq!(second.title, "Commute");
        assert_eq!(first.params.as_deref(), Some("first%3D%3D"));
        assert_eq!(second.params.as_deref(), Some("second_-/+="));
        let different_params = BrowseLink {
            title: first.title.clone(),
            ..second.clone()
        };
        assert_ne!(first, &different_params);
        assert!(page.tracks().is_empty());
        assert_eq!(page.shelves[0].items[0].subtitle(), "");
        assert_eq!(page.shelves[0].items[0].thumbnail(), None);
    }

    #[test]
    fn malformed_navigation_is_not_actionable() {
        let valid = navigation("Chill", "filter%3D");
        for (path, value) in [
            ("/musicNavigationButtonRenderer/buttonText", Value::Null),
            (
                "/musicNavigationButtonRenderer/buttonText",
                json!({"simpleText":"  "}),
            ),
            ("/musicNavigationButtonRenderer/clickCommand", Value::Null),
            (
                "/musicNavigationButtonRenderer/clickCommand/browseEndpoint",
                json!({"url":"https://example.invalid"}),
            ),
            (
                "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/browseId",
                json!("https://example.invalid"),
            ),
            (
                "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
                json!({"filter":"not a string"}),
            ),
            (
                "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
                json!("filter&other=value"),
            ),
            (
                "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
                json!("filter%3"),
            ),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(parse_item(&invalid).is_none());
        }
        let without_params = json!({"musicNavigationButtonRenderer":{
            "buttonText":{"simpleText":"New releases"},
            "clickCommand":{"browseEndpoint":{"browseId":"FEmusic_new_releases"}}
        }});
        assert!(
            matches!(parse_item(&without_params), Some(Item::Navigation(link)) if link.params.is_none())
        );

        let catalog = Catalog::new().unwrap();
        for link in [
            BrowseLink::new("https://example.invalid", "Invalid"),
            BrowseLink::new("A".repeat(257), "Invalid"),
            BrowseLink {
                params: Some("A".repeat(8193)),
                ..BrowseLink::new("FEmusic_home", "Invalid")
            },
            BrowseLink {
                params: Some("filter\nvalue".into()),
                ..BrowseLink::new("FEmusic_home", "Invalid")
            },
        ] {
            assert!(
                catalog
                    .browse(&link)
                    .unwrap_err()
                    .to_string()
                    .contains("invalid")
            );
        }
    }

    #[test]
    fn parses_durations_without_accepting_metadata() {
        assert_eq!(duration("4:27"), Some(267));
        assert_eq!(duration("1:02:03"), Some(3723));
        assert_eq!(duration("17M views"), None);
        assert_eq!(duration("2:75"), None);
    }

    #[test]
    fn song_requires_a_real_video_id_and_title() {
        let row = json!({"musicResponsiveListItemRenderer": {
            "playlistItemData":{"videoId":"abcdefghijk"},
            "flexColumns":[
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A song"}]}}},
                {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"An artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}},{"text":" • "},{"text":"3:42"}]}}}
            ]
        }});
        let track = parsed_track(&row);
        assert_eq!(track.artist, "An artist");
        assert_eq!(track.duration, Some(222));
        let mut invalid = row.clone();
        invalid["musicResponsiveListItemRenderer"]["playlistItemData"]["videoId"] =
            json!("invalid-video-id");
        assert!(parse_item(&invalid).is_none());
        assert!(parse_item(&json!({})).is_none());
    }

    #[track_caller]
    fn parsed_track(row: &Value) -> Track {
        let Some(Item::Track(track)) = parse_item(row) else {
            panic!("expected a track")
        };
        track
    }

    #[test]
    fn renaming_a_linked_album_changes_neither_duration_nor_release_year() {
        let column = |runs: Vec<Value>| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        for (label, seconds) in [
            ("3:27", Some(207)),
            ("1:02:03", Some(3723)),
            ("2M views", None),
        ] {
            for source in ["byline", "fixed", "length"] {
                let parse = |album: &str| {
                    let album = json!({"text":album,"navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}});
                    let artist = json!({"text":"JAY-Z","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}});
                    let mut columns = vec![column(vec![json!({"text":"Caught Their Eyes"})])];
                    let mut row = json!({"playlistItemData":{"videoId":"abcdefghijk"}});
                    if source == "byline" {
                        columns.push(column(vec![
                            artist,
                            json!({"text":" • "}),
                            album,
                            json!({"text":" • "}),
                            json!({"text":label}),
                        ]));
                    } else {
                        columns.extend([column(vec![artist]), column(vec![album])]);
                        if source == "fixed" {
                            row["fixedColumns"] = json!([{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":label}}}]);
                        } else {
                            row["lengthText"] = json!({"simpleText":label});
                        }
                    }
                    row["flexColumns"] = json!(columns);
                    parsed_track(&json!({"musicResponsiveListItemRenderer":row}))
                };
                let baseline = parse("An album");
                assert_eq!(baseline.duration, seconds);
                assert_eq!(baseline.details.year, None);
                for title in ["4:44", "1999", "1:02:03"] {
                    let renamed = parse(title);
                    assert_eq!(renamed.album.as_deref(), Some(title));
                    assert_eq!(
                        (renamed.duration, &renamed.details.year),
                        (baseline.duration, &baseline.details.year)
                    );
                }
            }
        }
    }

    #[test]
    fn shelf_more_pages_take_the_shelf_title_from_their_header() {
        let page = parse_page(
            &json!({
                "header":{"musicHeaderRenderer":{"title":{"runs":[{"text":"Coffee shop blends"}]}}},
                "contents":[{"gridRenderer":{"items":[{"musicTwoRowItemRenderer":{
                    "title":{"runs":[{"text":"A playlist"}]},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}}
                }}]}}]
            }),
            "More",
        )
        .unwrap();
        assert_eq!(page.title, "Coffee shop blends");
        assert!(
            page.header.is_none(),
            "A titled grid is not an album-style page"
        );
    }

    #[test]
    fn issued_watch_targets_reject_malformed_and_conflicting_clicks() {
        let endpoint = json!({
            "videoId":"abcdefghijk", "playlistId":"OLAKplaylist", "params":"issued%3D", "index":2,
            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":"MUSIC_VIDEO_TYPE_ATV"}}
        });
        let row = json!({"musicResponsiveListItemRenderer":{
            "title":{"runs":[{"text":"Song","navigationEndpoint":{"watchEndpoint":endpoint}}]},
            "playlistItemData":{"videoId":"abcdefghijk"},
            "menu":{"menuRenderer":{"items":[{"menuNavigationItemRenderer":{"navigationEndpoint":{
                "watchEndpoint":{"videoId":"lmnopqrstuv", "playlistId":"RDAMVMlmnopqrstuv", "params":"wAEB"}
            }}}]}}
        }});
        let valid = parsed_track(&row);
        assert!(
            valid.details.watch.is_some(),
            "Menu destinations are not the row's click target"
        );
        for (field, value) in [
            ("videoId", json!("lmnopqrstuv")),
            ("playlistId", json!("https://example.invalid/playlist")),
            ("playlistId", json!("x".repeat(257))),
            ("playlistId", json!("")),
            ("playlistId", json!(7)),
            ("params", json!("invalid%XX")),
            ("params", json!("unsafe\nvalue")),
            ("params", json!("x".repeat(8193))),
            ("params", json!(7)),
            ("index", json!(-1)),
            ("index", json!(u64::from(u32::MAX) + 1)),
            ("index", json!("2")),
            (
                "watchEndpointMusicSupportedConfigs",
                json!({"watchEndpointMusicConfig":{"musicVideoType":"MUSIC_VIDEO_TYPE_ATV\n"}}),
            ),
        ] {
            let mut invalid = row.clone();
            invalid["musicResponsiveListItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]
                ["watchEndpoint"][field] = value;
            let track = parsed_track(&invalid);
            assert!(
                track.details.watch.is_none(),
                "Invalid {field} must not become a destination"
            );
        }
        let mut conflicting = row.clone();
        conflicting["musicResponsiveListItemRenderer"]["overlay"] = json!({"musicItemThumbnailOverlayRenderer":{"content":{"musicPlayButtonRenderer":{
            "playNavigationEndpoint":{"watchEndpoint":{"videoId":"lmnopqrstuv"}}
        }}}});
        let track = parsed_track(&conflicting);
        assert!(track.details.watch.is_none());
        let mut menu_only = row;
        menu_only["musicResponsiveListItemRenderer"]["title"] = json!({"simpleText":"Song"});
        let track = parsed_track(&menu_only);
        assert!(
            track.details.watch.is_none(),
            "An unrelated menu must never supply a click destination"
        );
    }

    #[test]
    fn playlist_navigation_is_not_its_shuffle_endpoint() {
        let item = json!({"musicTwoRowItemRenderer": {
            "title":{"runs":[{"text":"My mix","navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}}}]},
            "menu":{"menuRenderer":{"items":[
                {"menuNavigationItemRenderer":{"navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk","playlistId":"RDwrong"}}}},
                {"toggleMenuServiceItemRenderer":{"defaultServiceEndpoint":{"likeEndpoint":{"status":"INDIFFERENT","target":{"playlistId":"playlist"}}}}}
            ]}}
        }});
        let Some(Item::Collection(collection)) = parse_item(&item) else {
            panic!("expected a collection")
        };
        assert_eq!(collection.id, "VLplaylist");
        assert_eq!(collection.details.playlist_id.as_deref(), Some("playlist"));
        assert_eq!(collection.details.saved, Some(true));

        let mut album = item;
        album["musicTwoRowItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
            ["browseId"] = json!("MPREalbum");
        album["musicTwoRowItemRenderer"]["menu"]["menuRenderer"]["items"][1]["toggleMenuServiceItemRenderer"]
            ["defaultServiceEndpoint"]["likeEndpoint"]["target"]["playlistId"] = json!("OLAKalbum");
        assert!(
            matches!(parse_item(&album), Some(Item::Collection(c)) if c.details.playlist_id.as_deref() == Some("OLAKalbum"))
        );
    }

    #[test]
    fn playlist_editability_requires_its_own_editor_and_is_not_persisted() {
        let row = |editor_id| {
            json!({"musicTwoRowItemRenderer":{
                "title":{"runs":[{"text":"Saved playlist","navigationEndpoint":{
                    "browseEndpoint":{"browseId":"VLPLsaved"}
                }}]},
                "menu":{"menuRenderer":{"items":[{
                    "menuNavigationItemRenderer":{"navigationEndpoint":{
                        "playlistEditorEndpoint":{"playlistId":editor_id}
                    }}
                }]}}
            }})
        };
        for (editor_id, editable) in [
            (Some("PLsaved"), true),
            (Some("PLother"), false),
            (None, false),
        ] {
            let Some(Item::Collection(collection)) = parse_item(&row(editor_id)) else {
                panic!("expected a playlist");
            };
            assert_eq!(collection.details.editable, editable);
            let mut stored = serde_json::to_value(&collection).unwrap();
            assert!(stored["details"].get("editable").is_none());
            stored["details"]["editable"] = json!(true);
            let restored: Collection = serde_json::from_value(stored).unwrap();
            assert!(!restored.details.editable);
        }
        let mut unrelated = row(Some("PLsaved"));
        unrelated["musicTwoRowItemRenderer"]["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]
            ["browseId"] = json!("MPREalbum");
        assert!(
            matches!(parse_item(&unrelated), Some(Item::Collection(collection)) if !collection.details.editable)
        );
    }

    #[test]
    fn duplicate_playlist_occurrences_keep_their_own_ids() {
        for ids in [
            ["occurrence-1", "occurrence-2"],
            ["occurrence-2", "occurrence-1"],
        ] {
            let tracks = playlist_page(&ids, false).tracks();
            let [first, second] = tracks.as_slice() else {
                panic!("expected both copies of the song");
            };
            assert_eq!(first.id, second.id);
            assert_eq!(
                [first, second].map(|track| track.details.set_video_id.as_deref()),
                ids.map(Some)
            );
        }
    }

    #[test]
    fn playback_distinguishes_occurrences_only_within_the_same_playlist() {
        let song = |playlist: &str, occurrence: Option<&str>| {
            let mut row = responsive_song("abcdefghijk", "Song");
            let item = &mut row["musicResponsiveListItemRenderer"];
            item["playlistItemData"]["setVideoId"] = json!(occurrence);
            item["flexColumns"][0]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"]
                [0]["navigationEndpoint"]["watchEndpoint"]["playlistId"] = json!(playlist);
            parse_item(&row).unwrap().playable_track().unwrap().clone()
        };
        let row = song("PLone", Some("first"));
        assert!(row.matches_playback(&song("PLone", Some("first"))));
        assert!(!row.matches_playback(&song("PLone", Some("second"))));
        assert!(row.matches_playback(&song("PLtwo", Some("second"))));
        assert!(row.matches_playback(&song("RDmix", None)));
    }

    #[test]
    fn owned_playlist_metadata_comes_from_its_editable_header() {
        let mut response = json!({"contents":{"twoColumnBrowseResultsRenderer":{
            "tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{
                "musicEditablePlaylistDetailHeaderRenderer":{
                    "playlistId":"owned-playlist",
                    "header":{"musicResponsiveHeaderRenderer":{
                        "title":{"runs":[{"text":"My playlist"}]},
                        "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[{"text":"Display description"}]}}}
                    }},
                    "editHeader":{"musicPlaylistEditHeaderRenderer":{
                        "title":{"runs":[{"text":"My playlist"}]},
                        "description":{"runs":[{"text":"Full editable description"}]},
                        "privacy":"UNLISTED"
                    }}
                }
            }]}}}}],
            "secondaryContents":{"sectionListRenderer":{"contents":[]}}
        }}});
        let page = parse_page(&response, "Playlist").unwrap();
        assert!(page.editable);
        assert_eq!(page.title, "My playlist");
        assert_eq!(page.description, "Full editable description");
        assert_eq!(page.privacy.as_deref(), Some("UNLISTED"));

        let section = &mut response["contents"]["twoColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]
            ["content"]["sectionListRenderer"]["contents"][0];
        *section = json!({"musicResponsiveHeaderRenderer":{
            "title":{"runs":[{"text":"Someone else's playlist"}]},
            "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[{"text":"Public description"}]}}},
            "menu":{"editablePlaylistId":"an-unrelated-playlist"}
        }});
        let page = parse_page(&response, "Playlist").unwrap();
        assert!(!page.editable);
        assert_eq!(page.description, "Public description");
        assert_eq!(page.privacy, None);
    }

    #[test]
    fn library_feedback_is_separate_from_song_rating() {
        let mut row = json!({"menu":{"menuRenderer":{
            "topLevelButtons":[{"likeButtonRenderer":{"likeStatus":"DISLIKE"}}],
            "items":[
                {"toggleMenuServiceItemRenderer":{
                    "defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":true,
                    "defaultServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"add-song"}},
                    "toggledServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":"remove-song"}}
                }},
                {"menuServiceItemRenderer":{
                    "icon":{"iconType":"REMOVE_FROM_HISTORY"},
                    "serviceEndpoint":{"feedbackEndpoint":{"feedbackToken":"remove-history"}}
                }}
            ]
        }}});
        let details = track_details(&row, &[], "abcdefghijk", None);
        assert_eq!(details.rating, Some(Rating::Dislike));
        assert_eq!(details.in_library, Some(true));
        assert_eq!(details.add_library.as_deref(), Some("add-song"));
        assert_eq!(details.remove_library.as_deref(), Some("remove-song"));
        assert_eq!(details.remove_history.as_deref(), Some("remove-history"));

        let toggle = &mut row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"];
        toggle["defaultIcon"]["iconType"] = json!("BOOKMARK");
        toggle["defaultServiceEndpoint"]["feedbackEndpoint"]["feedbackToken"] =
            json!("remove-song");
        toggle["toggledServiceEndpoint"]["feedbackEndpoint"]["feedbackToken"] = json!("add-song");
        let details = track_details(&row, &[], "abcdefghijk", None);
        assert_eq!(details.add_library.as_deref(), Some("add-song"));
        assert_eq!(details.remove_library.as_deref(), Some("remove-song"));
    }

    #[test]
    fn a_search_rows_album_comes_from_its_go_to_album_action() {
        let row = json!({"menu":{"menuRenderer":{"items":[
            {"menuNavigationItemRenderer":{"text":{"runs":[{"text":"Go to album"}]},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREb_stay"}}}},
            {"menuNavigationItemRenderer":{"text":{"runs":[{"text":"Go to artist"}]},
                "navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}}
        ]}}});
        let details = track_details(&row, &[], "kTJczUoc26U", None);
        assert_eq!(details.album_id.as_deref(), Some("MPREb_stay"));
    }

    #[test]
    fn byline_artists_take_precedence_over_the_menu() {
        let artist = |id: &str| json!({"text": id, "navigationEndpoint": {"browseEndpoint": {"browseId": id, "params":"byline"}}});
        for (runs, expected) in [
            (vec![json!({"text":"Song • 3:48"})], vec![]),
            (vec![artist("UC")], vec![]),
            (vec![artist("UC/")], vec![]),
            (vec![artist("UCa"), artist("UCb")], vec!["UCa", "UCb"]),
            (vec![artist("UC/"), artist("UCb")], vec!["UCb"]),
            (vec![artist("UCb"), artist("UCa")], vec!["UCb", "UCa"]),
        ] {
            let mut row = json!({"musicResponsiveListItemRenderer":{
                "playlistItemData":{"videoId":"OWiVJMgms9E"}, "flexColumns":[
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"simpleText":"Voyager"}}},
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}}]
            }});
            let baseline = parsed_track(&row);
            assert_eq!(
                baseline.details.artist_id.as_deref(),
                expected.first().copied()
            );
            let ids: Vec<_> = baseline
                .details
                .links
                .iter()
                .map(|link| link.id.as_str())
                .collect();
            assert_eq!(ids, expected);
            assert!(
                baseline
                    .details
                    .links
                    .iter()
                    .all(|link| link.params.as_deref() == Some("byline"))
            );
            for (icon, menu_id, fallback) in [
                ("ARTIST", "UCmenu", Some("UCmenu")),
                ("SHARE", "UCmenu", None),
                ("ARTIST", "UC/", None),
                ("ARTIST", "UC", None),
                ("ARTIST", "MPREalbum", None),
            ] {
                row["musicResponsiveListItemRenderer"]["menu"] = json!({"menuRenderer":{"items":[{"menuNavigationItemRenderer":{
                    "icon":{"iconType":icon}, "text":{"simpleText":"Go to artist"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":menu_id}}
                }}]}});
                let with_menu = parsed_track(&row);
                assert_eq!(with_menu.details.links, baseline.details.links);
                assert_eq!(
                    with_menu.details.artist_id.as_deref(),
                    baseline.details.artist_id.as_deref().or(fallback)
                );
            }
        }
    }

    #[test]
    fn partial_rows_cannot_promote_the_byline_to_a_song_title() {
        let column = |label: &str| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"simpleText":label}}});
        let row = |first: Value| {
            json!({"musicResponsiveListItemRenderer":{
                "flexColumns":[first, column("Artist")], "playlistItemData":{"videoId":"abcdefghijk"}
            }})
        };
        let tracks = |rows: &[Value]| {
            parse_page(
                &json!({"contents":[{"musicShelfRenderer":{"contents":rows}}]}),
                "Songs",
            )
            .unwrap()
            .tracks()
        };
        let intact = vec![row(column("First")), row(column("Second"))];
        let baseline = tracks(&intact);
        assert_eq!(baseline.len(), 2);
        for first in [
            Value::Null,
            json!({}),
            json!({"musicResponsiveListItemFlexColumnRenderer":{}}),
        ] {
            for at in 0..=2 {
                let mut rows = intact.clone();
                rows.insert(at, row(first.clone()));
                assert_eq!(tracks(&rows), baseline);
            }
        }
    }

    #[test]
    fn toggle_actions_are_not_current_ratings() {
        let mut row = json!({"menu":{"menuRenderer":{"items":[{
            "toggleMenuServiceItemRenderer":{
                "defaultIcon":{"iconType":"FAVORITE"},
                "defaultServiceEndpoint":{"likeEndpoint":{"status":"LIKE","target":{"videoId":"abcdefghijk"}}},
                "toggledServiceEndpoint":{"likeEndpoint":{"status":"INDIFFERENT","target":{"videoId":"abcdefghijk"}}}
            }
        }]}}});
        assert_eq!(
            track_details(&row, &[], "abcdefghijk", None).rating,
            Some(Rating::Indifferent)
        );
        row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"]["isToggled"] =
            json!(true);
        assert_eq!(
            track_details(&row, &[], "abcdefghijk", None).rating,
            Some(Rating::Like)
        );
        let toggle = &mut row["menu"]["menuRenderer"]["items"][0]["toggleMenuServiceItemRenderer"];
        toggle["isToggled"] = json!(false);
        toggle["defaultServiceEndpoint"]["likeEndpoint"]["status"] = json!("INDIFFERENT");
        assert_eq!(
            track_details(&row, &[], "abcdefghijk", None).rating,
            Some(Rating::Like)
        );
    }

    #[test]
    fn account_state_is_cleared_on_disk_and_in_memory() {
        let mut details = TrackDetails {
            rating: Some(Rating::Like),
            in_library: Some(true),
            add_library: Some("add-song".into()),
            remove_library: Some("remove-song".into()),
            remove_history: Some("remove-history".into()),
            set_video_id: Some("occurrence-1".into()),
            artist_id: Some("UCartist".into()),
            album_id: Some("MPREalbum".into()),
            credits_id: Some("MPTCabcdefghijk".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&details).unwrap(),
            json!({
                "artist_id":"UCartist","album_id":"MPREalbum","credits_id":"MPTCabcdefghijk"
            })
        );
        let restored: TrackDetails = serde_json::from_value(json!({
            "rating":"LIKE","in_library":true,"add_library":"stale-add-song",
            "remove_library":"stale-remove-song","remove_history":"stale-history",
            "set_video_id":"stale-occurrence","artist_id":"UCartist","album_id":"MPREalbum","credits_id":"MPTCabcdefghijk"
        }))
        .unwrap();
        assert_eq!(
            restored,
            TrackDetails {
                artist_id: Some("UCartist".into()),
                album_id: Some("MPREalbum".into()),
                credits_id: Some("MPTCabcdefghijk".into()),
                ..Default::default()
            }
        );
        details.clear_account_state();
        assert_eq!(details, restored);
    }

    #[test]
    fn parses_current_search_item_sections() {
        let data = json!({"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"A song","navigationEndpoint":{"watchEndpoint":{"videoId":"abcdefghijk"}}}]},
                "menu":{"menuRenderer":{"items":[
                    {"menuNavigationItemRenderer":{"navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}},
                    {"menuNavigationItemRenderer":{"navigationEndpoint":{"browseEndpoint":{"browseId":"MPTCcanonical"}}}}
                ]}}}
        }]}}]}}});
        let mut tracks = parse_page(&data, "Search").unwrap().tracks();
        assert_eq!(tracks.len(), 1);
        assert_eq!(
            tracks[0].details.credits_id.as_deref(),
            Some("MPTCcanonical")
        );
        assert_eq!(tracks[0].credits_id().as_deref(), Some("MPTCcanonical"));
        tracks[0].details.credits_id = None;
        assert_eq!(tracks[0].credits_id().as_deref(), Some("MPTCabcdefghijk"));
    }

    #[test]
    fn search_collection_rows_keep_the_services_new_release_badge() {
        let row = json!({"musicResponsiveListItemRenderer":{
            "title":{"runs":[{"text":"The Daily"}]},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"MPREsingle"}},
            "badges":[{"textBadgeRenderer":{"label":{"runs":[{"text":"NEW"}]}}}]
        }});
        assert!(
            matches!(parse_item(&row), Some(Item::Collection(item)) if item.details.new_release)
        );
    }

    #[test]
    fn music_videos_offer_no_song_credits() {
        let row = |kind: &str| {
            json!({"contents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[{
                "musicResponsiveListItemRenderer":{"title":{"runs":[{"text":"A video","navigationEndpoint":{"watchEndpoint":{
                    "videoId":"abcdefghijk",
                    "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":kind}}
                }}}]}}
            }]}}]}}})
        };
        let credits =
            |kind: &str| parse_page(&row(kind), "Search").unwrap().tracks()[0].credits_id();
        assert_eq!(credits("MUSIC_VIDEO_TYPE_OMV"), None);
        assert_eq!(credits("MUSIC_VIDEO_TYPE_UGC"), None);
        assert_eq!(
            credits("MUSIC_VIDEO_TYPE_ATV").as_deref(),
            Some("MPTCabcdefghijk")
        );
    }

    #[test]
    #[ignore = "reads public artist, album and search display metadata without an account"]
    fn live_public_visual_metadata() {
        let catalog = Catalog::new().unwrap();
        let artist = catalog
            .browse(&BrowseLink::new("UCRr1xG_2WIDs18a6cIiCxeA", "Daft Punk"))
            .unwrap();
        assert!(
            artist
                .tracks()
                .iter()
                .any(|track| track.details.plays.is_some())
        );
        let banner = artist.header.as_ref().unwrap().thumbnail.as_ref().unwrap();
        let bytes = reqwest::blocking::get(banner)
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .unwrap();
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert!(
            width > 2 * height,
            "artist headers use the web's wide banner crop"
        );
        println!("artist_banner_pixels={width}x{height}");
        let album = catalog
            .browse(&BrowseLink::new(
                "MPREb_K8qWMWVqXGi",
                "Random Access Memories",
            ))
            .unwrap();
        let tracks = album.tracks();
        assert!(!tracks.is_empty());
        assert!(
            tracks
                .iter()
                .all(|track| track.thumbnail.is_some() && !track.artist.contains(" plays"))
        );
        println!(
            "album_tracks={} first_artist={} cover_present={}",
            tracks.len(),
            tracks[0].artist,
            tracks[0].thumbnail.is_some()
        );
        let header = album.header.unwrap();
        assert!(
            matches!(header.artist, Some(HeaderArtist::Link(artist)) if artist.id == "UCRr1xG_2WIDs18a6cIiCxeA")
        );
        assert!(header.subtitle.contains("Album"));
        assert!(!header.stats.is_empty());
        let search = catalog
            .search_filtered(
                "Daft Punk",
                crate::search::SearchFilter::All,
                crate::search::SearchScope::Catalog,
            )
            .unwrap();
        let featured = search
            .shelves
            .iter()
            .find(|shelf| shelf.layout == ShelfLayout::Featured)
            .expect("Public search must retain its featured result");
        assert!(
            matches!(featured.items.first(), Some(Item::Collection(collection)) if collection.id == "UCRr1xG_2WIDs18a6cIiCxeA")
        );
        assert!(
            featured
                .items
                .iter()
                .skip(1)
                .any(|item| matches!(item, Item::Track(_)))
        );
        println!("Public artist counts, album artist/stats and featured-search metadata passed");
    }

    #[test]
    #[ignore = "uses the live YouTube Music service"]
    fn live_catalog() {
        let api = Catalog::new().unwrap();
        let home = api.home().unwrap();
        assert!(!home.shelves.is_empty());
        let results = api
            .search_filtered(
                "Khruangbin",
                crate::search::SearchFilter::All,
                crate::search::SearchScope::Catalog,
            )
            .unwrap();
        assert!(!results.tracks().is_empty());
        let collection = home
            .shelves
            .iter()
            .flat_map(|s| &s.items)
            .find_map(|i| {
                if let Item::Collection(c) = i {
                    Some(c)
                } else {
                    None
                }
            })
            .unwrap();
        let page = api
            .browse(&BrowseLink::new(
                collection.id.clone(),
                collection.title.clone(),
            ))
            .unwrap();
        assert!(!page.tracks().is_empty());
        println!(
            "Home: {} shelves; search: {} tracks; {}: {} tracks",
            home.shelves.len(),
            results.tracks().len(),
            page.title,
            page.tracks().len()
        );
    }

    #[test]
    #[ignore = "reads an explicitly selected owned playlist and refreshes Suggestions using the saved account; no account writes"]
    fn live_owned_playlist_suggestions() -> Result<()> {
        let id = std::env::var("YT_MUSIC_LIVE_PLAYLIST")
            .context("Set YT_MUSIC_LIVE_PLAYLIST to an owned playlist")?;
        ensure!(id.starts_with("VLPL"), "Select a playlist browse ID");
        let operation = auth::Operation::default();
        let session = auth::Session::load(&operation)?
            .context("Sign in before running the Suggestions read check")?;
        let session = Arc::new(session);
        let mut catalog = Catalog::with_session(Some(session.clone()))?;
        let playlist = BrowseLink::new(&id, "Playlist");
        let page = match catalog.browse(&playlist) {
            Err(error) if auth::session_was_rejected(&error) => {
                let profile = session.source_profile.as_ref().context(
                    "The saved session expired and has no browser profile. Reconnect in the app.",
                )?;
                let refreshed = profile.read_session(&operation)?;
                session.require_same_account(&refreshed)?;
                catalog = catalog.for_session(Some(Arc::new(refreshed)));
                catalog.browse(&playlist)?
            }
            result => result?,
        };
        ensure!(page.editable, "Select an owned editable playlist");
        let count = page.tracks().len();
        let seed = page
            .header
            .as_ref()
            .and_then(|header| header.suggestions.as_ref())
            .context("Playlist has no Suggestions seed")?;
        let batch = catalog.playlist_suggestions(seed, &id)?;
        ensure!(!batch.tracks.is_empty(), "Suggestions returned no rows");
        ensure!(
            batch.tracks.iter().all(|row| row.addable),
            "Suggestions returned an unusable Add action"
        );
        let reload = batch
            .reload
            .as_ref()
            .context("Suggestions returned no Refresh token")?;
        let next = catalog.playlist_suggestions(reload, &id)?;
        ensure!(!next.tracks.is_empty(), "Refresh returned no rows");
        ensure!(
            next.tracks.iter().all(|row| row.addable),
            "Refresh returned an unusable Add action"
        );
        ensure!(next.reload.is_some(), "Refresh returned no next token");
        ensure!(
            page.tracks().len() == count,
            "Suggestions changed playlist rows"
        );
        println!(
            "Suggestions rows={}, refreshed rows={}, playlist rows={count}, batch changed={}; read only",
            batch.tracks.len(),
            next.tracks.len(),
            !batch
                .tracks
                .iter()
                .map(|row| &row.track.id)
                .eq(next.tracks.iter().map(|row| &row.track.id)),
        );
        Ok(())
    }

    #[test]
    #[ignore = "reads a public playlist and its continuation without an account"]
    fn live_public_playlist_continuation() {
        let api = Catalog::new().unwrap();
        let first = api
            .browse(&BrowseLink::new(
                "VLPL_yH9Q5syvqggJSHEZsd4itCiA42Q6vJr",
                "LAS 1000 MEJORES CANCIONES DE LA HISTORIA",
            ))
            .unwrap();
        let second = api.more(first.continuation.as_ref().unwrap()).unwrap();
        assert!(!first.tracks().is_empty());
        assert!(!second.tracks().is_empty());
        assert!(second.continuation.is_some());
        println!(
            "Playlist: {} initial tracks, {} continued tracks with another page",
            first.tracks().len(),
            second.tracks().len()
        );
    }

    #[test]
    #[ignore = "reads a public podcast episode description with issued chapter links"]
    fn live_public_episode_chapters() {
        let catalog = Catalog::new().unwrap();
        let page = catalog
            .browse(&BrowseLink::new("MPEDK5LhnIlxN4g", "Episode"))
            .unwrap();
        let track = page.tracks().pop().unwrap();
        let chapters = &track.details.episode.as_ref().unwrap().chapters;
        assert_eq!(track.id, "K5LhnIlxN4g");
        assert!(chapters.len() >= 2);
        assert_eq!(chapters[0].start_seconds, 0);
        assert!(chapters.iter().all(|chapter| !chapter.title.is_empty()));
        let starts: Vec<_> = chapters
            .iter()
            .map(|chapter| chapter.start_seconds)
            .collect();
        assert_eq!(starts.iter().collect::<HashSet<_>>().len(), starts.len());
        println!("Public episode chapter offsets: {starts:?}");
    }

    #[test]
    #[ignore = "uses public YouTube Music discovery pages without an account"]
    fn live_public_discovery_navigation() {
        let catalog = Catalog::new().unwrap();
        let explore = catalog.explore().unwrap();
        let links: Vec<_> = explore
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .filter_map(|item| {
                if let Item::Navigation(link) = item {
                    Some(link)
                } else {
                    None
                }
            })
            .collect();
        for id in [
            "FEmusic_new_releases",
            "FEmusic_charts",
            "FEmusic_moods_and_genres",
        ] {
            let link = links
                .iter()
                .find(|link| link.id == id)
                .expect("Explore must expose the destination");
            let page = catalog.browse(link).unwrap();
            if id != "FEmusic_moods_and_genres" {
                assert!(
                    page.shelves
                        .iter()
                        .flat_map(|shelf| &shelf.items)
                        .any(|item| matches!(item, Item::Track(_) | Item::Collection(_)))
                );
                println!("{}: {} shelves", link.title, page.shelves.len());
                continue;
            }
            let category = page
                .shelves
                .iter()
                .flat_map(|shelf| &shelf.items)
                .find_map(|item| {
                    if let Item::Navigation(link) = item {
                        (link.id == "FEmusic_moods_and_genres_category" && link.params.is_some())
                            .then_some(link)
                    } else {
                        None
                    }
                })
                .expect("Moods must expose a category with its own parameters");
            let playlists = catalog.browse(category).unwrap();
            assert!(
                playlists
                    .shelves
                    .iter()
                    .flat_map(|shelf| &shelf.items)
                    .any(|item| matches!(item, Item::Collection(_)))
            );
            println!(
                "{}: {} category shelves; {}: {} playlist shelves",
                link.title,
                page.shelves.len(),
                category.title,
                playlists.shelves.len()
            );
        }
    }

    #[test]
    #[ignore = "uses two public Home continuation reads without an account"]
    fn live_public_home_continuation() {
        let catalog = Catalog::new().unwrap();
        let mut page = catalog.home().unwrap();
        assert!(!page.shelves.is_empty());
        for _ in 0..2 {
            page = catalog
                .more(page.continuation.as_ref().expect("Home must paginate"))
                .unwrap();
            assert!(
                !page.shelves.is_empty(),
                "Home continuation must contain shelves"
            );
            assert!(page.shelves.iter().all(|shelf| !shelf.items.is_empty()));
        }
    }

    #[test]
    #[ignore = "uses public Home filter and Charts country reads without an account"]
    fn live_public_browse_filters() {
        let catalog = Catalog::new().unwrap();
        let home = catalog.home().unwrap();
        assert!(home.chips.iter().all(|choice| !choice.selected));
        let relax = &home
            .chips
            .iter()
            .find(|choice| choice.label == "Relax")
            .expect("Home must expose Relax")
            .target;
        let filtered = catalog.browse(relax).unwrap();
        assert!(
            filtered
                .chips
                .iter()
                .any(|choice| choice.label == "Relax" && choice.selected)
        );
        assert_eq!(filtered.chips.len(), home.chips.len());
        let deselect = &filtered
            .chips
            .iter()
            .find(|choice| choice.label == "Relax" && choice.selected)
            .unwrap()
            .target;
        let reset = catalog.browse(deselect).unwrap();
        assert!(reset.chips.iter().all(|choice| !choice.selected));
        assert_eq!(reset.title, "Home");

        let explore = catalog.explore().unwrap();
        let charts = explore
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .find_map(|item| {
                if let Item::Navigation(link) = item {
                    (link.id == "FEmusic_charts").then_some(link)
                } else {
                    None
                }
            })
            .expect("Explore must expose Charts");
        let countries = catalog.browse(charts).unwrap();
        for label in ["Canada", "United Kingdom", "Global"] {
            let target = &countries
                .countries
                .iter()
                .find(|choice| choice.label == label)
                .expect("Charts must expose the country")
                .target;
            let selected = catalog.browse(target).unwrap();
            assert_eq!(selected.title, "Charts");
            assert_eq!(selected.countries.len(), countries.countries.len());
            assert!(selected.countries.iter().any(
                |choice| choice.selected && choice.target.chart_country == target.chart_country
            ));
            assert!(!selected.shelves.is_empty());
            println!(
                "{label}: service-confirmed selection, {} country choices",
                selected.countries.len()
            );
        }
        println!(
            "Home: {} chips; select and reset confirmed",
            home.chips.len()
        );
    }

    #[test]
    fn related_page_keeps_about_the_artist_description_section() {
        let response = json!({
            "contents": {
                "sectionListRenderer": {
                    "contents": [
                        {
                            "musicDescriptionShelfRenderer": {
                                "header": {"runs": [{"text": "About the artist"}]},
                                "subheader": {"runs": [{"text": "80M monthly audience"}]},
                                "description": {"runs": [{"text": "Biography text."}]},
                                "footer": {"runs": [{"text": "Source: Wikipedia"}]}
                            }
                        }
                    ]
                }
            }
        });
        let page = parse_page(&response, "Related").unwrap();
        assert_eq!(
            page.about,
            Some(DescriptionSection {
                title: "About the artist".into(),
                subheader: Some("80M monthly audience".into()),
                description: "Biography text.".into(),
                footer: Some("Source: Wikipedia".into()),
            })
        );
    }

    #[test]
    fn local_timezone_is_cached_across_calls() {
        let expected = iana_time_zone::get_timezone().ok();
        let first = local_timezone();
        let second = local_timezone();
        assert_eq!(first, expected.as_deref());
        assert_eq!(first.map(str::as_ptr), second.map(str::as_ptr));
    }
}
