use super::{
    browse::AlbumMetadata,
    client::page_visitor,
    credits::{CreditRun, Credits},
    home::valid_chart_country,
    json::{entries, find, text, thumbnail, valid_browse_id, valid_service_params, valid_video_id},
    podcast::PODCAST_EPISODE,
};
use crate::{auth::Session, watch::MediaPair};
use anyhow::{Context, Result, ensure};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fmt, num::NonZeroUsize, sync::Arc};

#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub handle: String,
    pub thumbnail: Option<String>,
}

impl Account {
    pub(super) fn from_response(data: &Value) -> Result<Self> {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub details: TrackDetails,
}

impl Track {
    pub(crate) fn same_playlist_entry(&self, other: &Track) -> bool {
        self.id == other.id
            && match (&self.details.set_video_id, &other.details.set_video_id) {
                (Some(a), Some(b)) => a == b,
                _ => self.details.playlist_row == other.details.playlist_row,
            }
    }

    pub(crate) fn matches_playback(&self, current: &Track) -> bool {
        if self.version(false).id != current.id && self.version(true).id != current.id {
            return false;
        }
        let (Some(row), Some(playing)) =
            (&self.details.set_video_id, &current.details.set_video_id)
        else {
            return match (&self.details.playlist_row, &current.details.playlist_row) {
                (Some((a, row)), Some((b, playing))) => a != b || row == playing,
                _ => true,
            };
        };
        fn playlist(track: &Track) -> Option<&str> {
            track.details.watch.as_ref()?.playlist_id()
        }
        row == playing
            || matches!((playlist(self), playlist(current)), (Some(a), Some(b)) if a != b)
    }

    /// This song, playing the mix YouTube Music starts from it.
    /// This track as a song or a video, where its queue row offers both.
    pub(crate) fn version(&self, video: bool) -> &Self {
        self.details
            .pair
            .as_ref()
            .and_then(|pair| pair.target(&self.id, video))
            .unwrap_or(self)
    }

    /// Becomes [`Self::version`], and can still switch back.
    pub(crate) fn switch_version(&mut self, video: bool) {
        let mut version = self.version(video).clone();
        version.details.playlist_row = self.details.playlist_row.take();
        version.details.set_video_id = self.details.set_video_id.take();
        version.details.pair = self.details.pair.take();
        *self = version;
    }

    /// Signed out, YouTube Music lists most album songs as their music videos, though
    /// each row's credits still name the song. Becomes that song, and keeps the video.
    pub(crate) fn prefer_credited_song(self: &mut Arc<Self>) -> bool {
        let Some(song) = self
            .details
            .credits_id
            .as_deref()
            .and_then(|id| id.strip_prefix("MPTC"))
            .filter(|id| self.details.video && *id != self.id && valid_video_id(id))
            .map(str::to_owned)
        else {
            return false;
        };
        let video = self.as_ref().clone();
        let track = Arc::make_mut(self);
        track.id = song;
        track.details.video = false;
        track.details.wide_thumbnail = false;
        track.details.pair = Some(Arc::new(MediaPair {
            song: track.clone(),
            video,
        }));
        true
    }

    pub(crate) fn mix(&self) -> Self {
        let mut song = self.clone();
        song.details.watch = Some(Arc::new(WatchTarget {
            video_id: Some(self.id.clone()),
            playlist_id: Some(format!("RDAMVM{}", self.id)),
            params: Some("wAEB".into()),
            index: None,
            music_video_type: None,
        }));
        song
    }

    pub fn credits_id(&self) -> Option<String> {
        if self.details.episode.is_some() {
            return None;
        }
        // Music videos and uploads have no credits, so the web's menus leave the entry out.
        let watch = self.details.watch.as_deref();
        let has_credits = !self.details.video && !watch.is_some_and(WatchTarget::is_upload);
        self.details.credits_id.clone().or_else(|| {
            (has_credits && valid_video_id(&self.id)).then(|| format!("MPTC{}", self.id))
        })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub struct WatchTarget {
    video_id: Option<String>,
    pub(super) playlist_id: Option<String>,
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
            || self.is_newest_first()
    }

    /// Liked Music and Episodes for Later list the newest save first.
    pub(crate) fn is_newest_first(&self) -> bool {
        matches!(self.playlist_id.as_deref(), Some("LM" | "SE"))
    }

    pub(crate) fn playlist_id(&self) -> Option<&str> {
        self.playlist_id.as_deref()
    }

    /// The album or playlist this plays, rather than a mix.
    pub(crate) fn playlist(&self) -> Option<&str> {
        self.playlist_id.as_deref().filter(|id| {
            *id == "LM"
                || ["PL", "OLAK5uy", "RDCLAK5uy"]
                    .iter()
                    .any(|prefix| id.starts_with(prefix))
        })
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

    fn is_upload(&self) -> bool {
        self.music_video_type.as_deref() == Some("MUSIC_VIDEO_TYPE_PRIVATELY_OWNED_TRACK")
    }

    pub(super) fn is_video(&self) -> bool {
        matches!(
            self.music_video_type.as_deref(),
            Some("MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC")
        )
    }

    pub fn is_single_video(&self) -> bool {
        self.playlist_id.is_none() && self.params.is_none() && self.index.is_none()
    }

    pub(super) fn from_row(row: &Value, video_id: &str) -> Option<Self> {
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

    pub(super) fn from_endpoint(endpoint: &Value) -> Option<Self> {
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
pub struct PlaylistTarget(pub(super) WatchTarget);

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

    pub(crate) fn video_id(&self) -> Option<&str> {
        self.0.video_id()
    }

    pub(crate) fn playlist(&self) -> Option<&str> {
        self.0.playlist()
    }

    pub(super) fn playlist_id(&self) -> Option<&str> {
        self.0.playlist_id()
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EpisodeNoteLink {
    External(reqwest::Url),
    Timestamp(u32),
    /// What a hashtag searches for.
    Search(String),
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeContext {
    pub show_id: Option<String>,
    pub description: String,
    pub subtitle: String,
    pub duration_text: String,
    pub chapters: Vec<Chapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_for_later: Option<bool>,
    #[serde(skip)]
    pub(crate) description_links: Vec<(std::ops::Range<usize>, EpisodeNoteLink)>,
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
            .field("saved_for_later", &self.saved_for_later)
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
    pub dismissals: Arc<[Dismissal]>,
    #[serde(skip)]
    pub set_video_id: Option<String>,
    /// Match a cached row to its live copy even when only the latter has an edit ID.
    /// This is the unfiltered position and is never sent to YouTube.
    #[serde(skip)]
    pub(crate) playlist_row: Option<(Arc<str>, usize)>,
    /// The song and video of a queue row YouTube Music offers as both.
    #[serde(skip)]
    pub(crate) pair: Option<Arc<MediaPair>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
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
    #[serde(skip_serializing_if = "<[BrowseLink]>::is_empty")]
    pub links: Box<[BrowseLink]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) credits: Option<Credits>,
    /// Saved with the queue, so a restored queue keeps its badges.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explicit: bool,
    /// Wide frames also identify tracks that offer Song and Video before details load.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wide_thumbnail: bool,
    #[serde(skip)]
    pub rank: Option<ChartRank>,
    /// YouTube greys out a song it won't play here, such as a removed or
    /// blocked video. The row stays visible but never joins a queue.
    #[serde(skip)]
    pub unavailable: bool,
    /// A video that is streaming live now.
    #[serde(skip)]
    pub live: bool,
}

impl TrackDetails {
    pub(crate) fn set_library_from(&mut self, source: &Self, saved: Option<bool>) {
        self.in_library = saved;
        self.add_library.clone_from(&source.add_library);
        self.remove_library.clone_from(&source.remove_library);
    }

    /// Rows restored from disk usually have nothing to clear. Check before
    /// detaching a song shared with the library writer.
    pub(crate) fn has_account_state(&self) -> bool {
        self.watch.is_some()
            || self.rating.is_some()
            || self.resume_seconds.is_some()
            || self.in_library.is_some()
            || self.add_library.is_some()
            || self.remove_library.is_some()
            || self.remove_history.is_some()
            || !self.dismissals.is_empty()
            || self.set_video_id.is_some()
            || self.playlist_row.is_some()
            || self.pair.is_some()
            || self.episode.as_ref().is_some_and(|episode| {
                episode.watch_params.is_some() || episode.saved_for_later.is_some()
            })
    }

    pub fn clear_account_state(&mut self) {
        self.watch = None;
        self.rating = None;
        self.resume_seconds = None;
        self.in_library = None;
        self.add_library = None;
        self.remove_library = None;
        self.remove_history = None;
        self.dismissals = Arc::default();
        self.set_video_id = None;
        self.playlist_row = None;
        self.pair = None;
        if let Some(episode) = &mut self.episode {
            episode.watch_params = None;
            episode.saved_for_later = None;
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
    /// An album that isn't out yet, of which only a mix plays.
    #[serde(skip)]
    pub upcoming: bool,
    #[serde(skip)]
    pub wide_thumbnail: bool,
    #[serde(skip)]
    pub(crate) thumbnail_corner: Option<Arc<(String, BrowseLink)>>,
    #[serde(skip)]
    pub card: CardControls,
    #[serde(skip)]
    pub rank: Option<ChartRank>,
    #[serde(skip)]
    pub(crate) subtitle_runs: Vec<CreditRun>,
    #[serde(skip)]
    pub dismissals: Arc<[Dismissal]>,
}

/// A menu item that takes a card off Home, such as "Not interested" or "Hide artist
/// recommendations", in YouTube Music's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dismissal {
    pub label: String,
    pub kind: DismissalKind,
    pub token: String,
    /// What the toast says once the card is gone.
    pub confirmation: String,
    pub undo: Option<DismissalUndo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DismissalKind {
    NotInterested,
    HideCreator,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DismissalUndo {
    pub token: String,
    pub confirmation: Option<String>,
}

impl Dismissal {
    pub(super) fn from_menu(menu: &Value) -> Arc<[Self]> {
        entries(&menu["menuRenderer"]["items"])
            .filter_map(Self::from_menu_item)
            .collect()
    }

    fn from_menu_item(item: &Value) -> Option<Self> {
        let toggle = &item["toggleMenuServiceItemRenderer"];
        let (icon, label, endpoint) = if toggle.is_object() {
            (
                &toggle["defaultIcon"],
                &toggle["defaultText"],
                &toggle["defaultServiceEndpoint"],
            )
        } else {
            let service = &item["menuServiceItemRenderer"];
            (
                &service["icon"],
                &service["text"],
                &service["serviceEndpoint"],
            )
        };
        let kind = match icon["iconType"].as_str() {
            Some("NOT_INTERESTED") => DismissalKind::NotInterested,
            Some("VISIBILITY_OFF") => DismissalKind::HideCreator,
            Some("REMOVE_FROM_HISTORY") => return None,
            _ => DismissalKind::Other,
        };
        let feedback = &endpoint["feedbackEndpoint"];
        entries(&feedback["actions"]).find(|action| action.get("hideEnclosingAction").is_some())?;
        let notice = feedback_notice(feedback)?;
        let undo = notice.pointer("/actionButton/buttonRenderer/command/feedbackEndpoint");
        Some(Self {
            label: Some(text(label)).filter(|label| !label.trim().is_empty())?,
            kind,
            token: feedback_token(feedback)?,
            confirmation: text(&notice["responseText"]),
            undo: undo.and_then(|undo| {
                Some(DismissalUndo {
                    token: feedback_token(undo)?,
                    confirmation: feedback_notice(undo).map(|notice| text(&notice["responseText"])),
                })
            }),
        })
    }
}

fn feedback_token(feedback: &Value) -> Option<String> {
    feedback["feedbackToken"]
        .as_str()
        .filter(|token| !token.is_empty() && valid_service_params(token))
        .map(str::to_owned)
}

fn feedback_notice(feedback: &Value) -> Option<&Value> {
    entries(&feedback["actions"])
        .find_map(|action| action.pointer("/openPopupAction/popup/notificationActionRenderer"))
}

/// The buttons on a top search result, which vary by kind on the web.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardControls {
    /// The service's buttons in order; the first is filled.
    pub actions: Vec<CardAction>,
    /// Artists, albums and playlists end in a chevron to their page; radios
    /// end in a menu instead.
    pub chevron: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CardAction {
    Play,
    Shuffle,
    Mix,
}

/// A chart row's position and how it moved since the previous chart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartRank {
    pub position: String,
    pub movement: Option<ChartMovement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChartMovement {
    Up,
    Down,
    Same,
}

impl ChartRank {
    pub(super) fn from_row(row: &Value) -> Option<Self> {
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

    pub(super) fn from_button(button: &Value) -> Result<Self> {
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

    pub(crate) fn validate(&self) -> Result<()> {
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

    pub(super) fn from_endpoint(endpoint: &Value, title: String) -> Option<Self> {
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

    pub(super) fn body(&self) -> Result<Value> {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowseChoice {
    pub label: String,
    pub selected: bool,
    pub target: BrowseLink,
}

#[derive(Clone, Copy, Debug)]
pub enum PageItem<T, C, L> {
    Track(T),
    Collection(C),
    Navigation(L),
}

pub type Item = PageItem<Arc<Track>, Arc<Collection>, Arc<BrowseLink>>;
/// A visible row can borrow a song directly from the guest library.
pub(crate) type Row<'a> = PageItem<&'a Arc<Track>, &'a Arc<Collection>, &'a Arc<BrowseLink>>;

impl From<Track> for Item {
    fn from(track: Track) -> Self {
        Self::Track(Arc::new(track))
    }
}

impl From<Collection> for Item {
    fn from(collection: Collection) -> Self {
        Self::Collection(Arc::new(collection))
    }
}

impl From<BrowseLink> for Item {
    fn from(link: BrowseLink) -> Self {
        Self::Navigation(Arc::new(link))
    }
}

impl<'a> From<&'a Item> for Row<'a> {
    fn from(item: &'a Item) -> Self {
        match item {
            Item::Track(track) => Self::Track(track),
            Item::Collection(collection) => Self::Collection(collection),
            Item::Navigation(link) => Self::Navigation(link),
        }
    }
}

impl<'a> Row<'a> {
    /// Queue position for a row, excluding navigation tiles and unavailable songs.
    pub(crate) fn track_index(mut rows: impl Iterator<Item = Self>, index: usize) -> Option<usize> {
        let preceding = rows
            .by_ref()
            .take(index)
            .filter_map(Self::playable_track)
            .count();
        rows.next()?.playable_track().map(|_| preceding)
    }

    pub fn playable_track(self) -> Option<&'a Arc<Track>> {
        match self {
            Self::Track(track) if !track.details.unavailable => Some(track),
            _ => None,
        }
    }
    pub fn id(self) -> &'a str {
        match self {
            Self::Track(t) => &t.id,
            Self::Collection(c) => &c.id,
            Self::Navigation(link) => &link.id,
        }
    }
    pub fn title(self) -> &'a str {
        match self {
            Self::Track(t) => &t.title,
            Self::Collection(c) => &c.title,
            Self::Navigation(link) => &link.title,
        }
    }

    pub(crate) fn into_item(self) -> Item {
        match self {
            Self::Track(t) => Item::Track(t.clone()),
            Self::Collection(c) => Item::Collection(c.clone()),
            Self::Navigation(l) => Item::Navigation(l.clone()),
        }
    }

    pub(crate) fn track(self) -> Option<&'a Track> {
        match self {
            Self::Track(track) => Some(track),
            _ => None,
        }
    }
}

impl Item {
    pub(crate) fn set_playlist_row(&mut self, id: &Arc<str>, row: usize) {
        if let Self::Track(track) = self
            && !track
                .details
                .playlist_row
                .as_ref()
                .is_some_and(|(playlist, index)| playlist == id && *index == row)
        {
            Arc::make_mut(track).details.playlist_row = Some((id.clone(), row));
        }
    }

    pub fn playable_track(&self) -> Option<&Arc<Track>> {
        Row::from(self).playable_track()
    }

    pub(crate) fn track_mut(&mut self) -> Option<&mut Track> {
        match self {
            Self::Track(track) => Some(Arc::make_mut(track)),
            _ => None,
        }
    }

    pub fn id(&self) -> &str {
        Row::from(self).id()
    }
    pub fn title(&self) -> &str {
        Row::from(self).title()
    }
    pub fn dismissals(&self) -> &[Dismissal] {
        match self {
            Self::Track(t) => &t.details.dismissals,
            Self::Collection(c) => &c.details.dismissals,
            Self::Navigation(_) => &[],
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
    pub fn wide_thumbnail(&self) -> bool {
        match self {
            Self::Track(t) => t.details.wide_thumbnail,
            Self::Collection(c) => c.details.wide_thumbnail,
            Self::Navigation(_) => false,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfThumbnail {
    pub url: String,
    pub circle: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Shelf {
    /// The small caps line the web prints above some titles, such as "JUST UPDATED".
    pub strapline: String,
    pub title: String,
    /// The page a title such as an artist's name opens.
    pub link: Option<BrowseLink>,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Home's invitation to name favorite artists: a picture, a title with a
    /// line under it (the shelf's strapline), and no items.
    TasteBuilder,
}

/// An artist header's "Hide artist recommendations" toggle. Its feedback tokens act for
/// the visitor or account that read the page, so each keeps that binding.
#[derive(Clone)]
pub struct ArtistRecommendations {
    pub hidden: bool,
    hide: String,
    unhide: String,
    pub(super) visitor: Option<HeaderValue>,
    pub(super) session: Option<Arc<Session>>,
}

impl ArtistRecommendations {
    pub(super) fn from_menu(menu: &Value) -> Option<Self> {
        let item = entries(&menu["menuRenderer"]["items"])
            .filter_map(|item| item.get("toggleMenuServiceItemRenderer"))
            .find(|item| item["defaultIcon"]["iconType"] == "VISIBILITY_OFF")?;
        let token = |endpoint: &str| feedback_token(&item[endpoint]["feedbackEndpoint"]);
        Some(Self {
            hidden: item["isToggled"].as_bool().unwrap_or(false),
            hide: token("defaultServiceEndpoint")?,
            unhide: token("toggledServiceEndpoint")?,
            visitor: None,
            session: None,
        })
    }

    pub(super) fn token(&self, hide: bool) -> &str {
        if hide { &self.hide } else { &self.unhide }
    }

    fn renew_session(&mut self, expected: &Arc<Session>, next: &Arc<Session>) -> bool {
        let current = self
            .session
            .as_ref()
            .is_some_and(|session| Arc::ptr_eq(session, expected))
            && expected.require_same_account(next).is_ok();
        if current {
            self.session = Some(next.clone());
        }
        current
    }
}

impl fmt::Debug for ArtistRecommendations {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArtistRecommendations")
            .field("hidden", &self.hidden)
            .finish_non_exhaustive()
    }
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
    /// The picture a user's channel can have across the top, as an artist's photo is.
    pub banner: Option<String>,
    /// Who an album or show is by, each with their own link.
    pub(crate) artist: Vec<CreditRun>,
    pub artist_thumbnail: Option<String>,
    /// The playlist owner the web prints under the title, such as "YouTube Music".
    pub owner: String,
    pub owner_link: Option<BrowseLink>,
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
    pub recommendations: Option<ArtistRecommendations>,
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
    pub(super) visitor: Option<HeaderValue>,
    pub(crate) search_params: Option<Arc<String>>,
    pub(super) session: Option<Arc<Session>>,
    pub(super) show: Option<(String, String)>,
    pub(super) album: Option<AlbumMetadata>,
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

    pub(super) fn from_page(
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

    pub(super) fn new(token: &str) -> Self {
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

    pub(super) fn require_session(&self, session: Option<&Arc<Session>>) -> Result<()> {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptionSection {
    pub title: String,
    pub subheader: Option<String>,
    pub description: String,
    /// The cache keeps no web links, as for a page's own description.
    #[serde(skip)]
    pub(crate) links: Vec<(std::ops::Range<usize>, reqwest::Url)>,
    pub footer: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    /// A disk snapshot lives only as long as a view or history entry uses it.
    pub(crate) disk_source: Option<Arc<crate::page_cache::BrowseSource>>,
    pub title: String,
    pub header: Option<PageHeader>,
    pub background: Option<String>,
    pub shelves: Vec<Shelf>,
    /// Standalone text section, such as "About the artist" on the player page's Related tab.
    pub about: Option<DescriptionSection>,
    pub continuation: Option<Continuation>,
    /// A copy saved to disk, where the rest of the list can't be: YouTube has more of it.
    pub(crate) saved_without_rest: bool,
    /// A revalidation kept a tail from an earlier browse. It may have moved or missing rows.
    pub(crate) retained_previous_tail: bool,
    /// Loaded from a custom `Query::Reload` (sort or filter chip), so mutations must
    /// not persist this page over the route's default disk cache entry.
    pub(crate) custom_reload: bool,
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
    pub results_notice: Option<crate::search::ResultsNotice>,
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
    /// The request that opened a `reload_chips` filter view. A selected chip's
    /// own token is `onDeselectedCommand` and would clear that filter.
    pub(crate) reload: Option<Continuation>,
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
    /// Reloads the same page in this order. A page opened from disk has none until its
    /// refresh arrives.
    pub reload: Option<Continuation>,
}

impl Page {
    pub(crate) fn with_reload(mut self, token: &Continuation) -> Self {
        if let Some(podcast) = &mut self.podcast {
            podcast.reload = Some(token.clone());
        }
        if let Some(library) = &mut self.library
            && !library.reload_chips.is_empty()
        {
            library.reload = Some(token.clone());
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
        let renews = |choice: &mut SortChoice| {
            choice
                .reload
                .as_mut()
                .is_none_or(|reload| reload.renew_session(expected, next).is_ok())
        };
        Continuation::renew_optional(&mut self.continuation, expected, next);
        if let Some(header) = &mut self.header {
            Continuation::renew_optional(&mut header.suggestions, expected, next);
            Continuation::renew_optional(&mut header.related_playlists, expected, next);
            if header
                .recommendations
                .as_mut()
                .is_some_and(|toggle| !toggle.renew_session(expected, next))
            {
                header.recommendations = None;
            }
        }
        if let Some(library) = &mut self.library {
            Continuation::renew_optional(&mut library.reload, expected, next);
            library.reload_chips.retain_mut(renews);
            library.sort.retain_mut(renews);
        }
        self.playlist_sort.retain_mut(renews);
        if let Some(podcast) = &mut self.podcast {
            Continuation::renew_optional(&mut podcast.reload, expected, next);
            podcast.chips.retain_mut(renews);
        }
    }

    #[cfg(test)]
    pub fn track_index(&self, item_index: usize) -> Option<usize> {
        Row::track_index(
            self.shelves.iter().flat_map(|s| &s.items).map(Row::from),
            item_index,
        )
    }

    /// The songs a queue built from this page plays, without greyed-out ones.
    pub fn playable_tracks(&self) -> impl Iterator<Item = &Arc<Track>> {
        self.shelves
            .iter()
            .flat_map(|s| &s.items)
            .filter_map(Item::playable_track)
    }

    pub fn tracks(&self) -> Vec<Track> {
        self.playable_tracks()
            .map(|track| track.as_ref().clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Continuation, LibraryFilters, Page, SortChoice};
    use crate::auth::Session;
    use serde_json::json;
    use std::sync::Arc;

    fn test_session(identity: &str, client_version: &str) -> Arc<Session> {
        Arc::new(
            serde_json::from_value(json!({
                "cookie": "synthetic",
                "playback_cookie": "synthetic",
                "authuser": "0",
                "data_sync_id": identity,
                "client_version": client_version
            }))
            .unwrap(),
        )
    }

    #[test]
    fn renew_read_continuations_renews_and_prunes_library_reload_chips() {
        let expected = test_session("acct-a||", "v1");
        let next = test_session("acct-a||", "v2");
        let stale = test_session("acct-b||", "v1");

        let chip = |label: &str, token: &str, session: Option<Arc<Session>>| SortChoice {
            label: label.into(),
            selected: false,
            reload: Some(Continuation::from_response(token, &json!({}), session).unwrap()),
        };

        let mut page = Page {
            library: Some(LibraryFilters {
                reload_chips: vec![
                    chip("Albums", "albums-reload", Some(expected.clone())),
                    chip("Singles", "singles-stale", Some(stale)),
                ],
                ..Default::default()
            }),
            ..Default::default()
        }
        .with_reload(
            &Continuation::from_response("applied-chip", &json!({}), Some(expected.clone()))
                .unwrap(),
        );

        assert_eq!(
            page.library
                .as_ref()
                .unwrap()
                .reload
                .as_ref()
                .unwrap()
                .token(),
            "applied-chip"
        );

        page.renew_read_continuations(&expected, &next);

        let library = page.library.as_ref().unwrap();
        let chips = &library.reload_chips;
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].label, "Albums");
        assert!(
            chips[0]
                .reload
                .as_ref()
                .unwrap()
                .require_session(Some(&next))
                .is_ok()
        );
        assert!(
            chips[0]
                .reload
                .as_ref()
                .unwrap()
                .require_session(Some(&expected))
                .is_err()
        );
        let reload = library.reload.as_ref().unwrap();
        assert_eq!(reload.token(), "applied-chip");
        assert!(reload.require_session(Some(&next)).is_ok());
        assert!(reload.require_session(Some(&expected)).is_err());
    }
}
