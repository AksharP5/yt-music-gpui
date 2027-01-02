use crate::{
    auth::Session,
    catalog::{
        BrowseLink, Catalog, PODCAST_EPISODE, Page, PlaybackActions, PlaylistTarget, Track,
        WatchTarget, duration, entries, episode_context, episode_header, explicit, live, text,
        thumbnail, track_details, valid_service_params, valid_video_id, wide_thumbnail,
    },
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone)]
#[cfg_attr(test, derive(Default))]
pub struct Watch {
    pub current: Option<Track>,
    pub current_index: Option<usize>,
    pub queue: Vec<Track>,
    /// What the queue plays from, such as an album or "Song Mix", shown as "Playing from".
    pub source: Option<String>,
    pub lyrics: Option<String>,
    pub related: Option<String>,
    pub comments: Option<crate::catalog::Continuation>,
    pub alternatives: Option<Box<MediaPair>>,
    pub continuation: Option<WatchContinuation>,
    pub source_target: Option<crate::catalog::WatchTarget>,
    pub(crate) shuffle: Option<QueueShuffle>,
    /// A mix's filters (All, Popular, Discover, moods…), shown in Up next.
    pub chips: Vec<QueueChip>,
}

/// One of a mix's filters. Choosing it reloads the mix from the playing song.
/// It holds only public request fields, so a saved queue keeps its filters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueChip {
    pub label: String,
    pub target: WatchTarget,
    pub selected: bool,
}

impl QueueChip {
    fn parse(chip: &Value) -> Option<Self> {
        let chip = chip.get("chipCloudChipRenderer")?;
        let endpoint = chip
            .pointer("/navigationEndpoint/queueUpdateCommand/fetchContentsCommand/watchEndpoint")?;
        let target = WatchTarget::try_from(endpoint.clone()).ok()?;
        // The request adds the playing song, so a filter names only its mix.
        if !target.is_generated() || target.video_id().is_some() {
            return None;
        }
        Some(Self {
            label: Some(text(&chip["text"])).filter(|label| !label.trim().is_empty())?,
            target,
            selected: chip["isSelected"] == true,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct QueueShuffle {
    pub shuffled: bool,
    pub actions: Arc<PlaybackActions>,
}

impl QueueShuffle {
    fn parse(panel: &Value) -> Option<Self> {
        let toggle = panel.pointer("/shuffleToggleButton/toggleButtonRenderer")?;
        Some(Self {
            shuffled: toggle
                .get("isToggled")
                .map_or(Some(false), Value::as_bool)?,
            actions: Arc::new(PlaybackActions {
                play: Arc::new(PlaylistTarget::from_navigation(
                    &toggle["toggledServiceEndpoint"],
                )?),
                shuffle: Arc::new(PlaylistTarget::from_navigation(
                    &toggle["defaultServiceEndpoint"],
                )?),
            }),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaPair {
    pub song: Track,
    pub video: Track,
}

impl MediaPair {
    pub fn target(&self, current: &str, video: bool) -> Option<&Track> {
        if current != self.song.id && current != self.video.id {
            return None;
        }
        Some(if video { &self.video } else { &self.song })
    }
}

#[derive(Clone)]
pub struct WatchContinuation {
    request: Value,
    session: Option<Arc<Session>>,
}

impl WatchContinuation {
    /// The songs YouTube Music adds after an album or playlist ends.
    pub(crate) fn after_playlist(id: &str, session: Option<Arc<Session>>) -> Self {
        Self {
            request: json!({
                "playlistId": format!("RDAMPL{id}"),
                "params": "wAEB8gECeAE%3D",
                "enablePersistentPlaylistPanel": true,
                "isAudioOnly": true,
            }),
            session,
        }
    }

    /// Whether this asks for a mix's first songs rather than for more of them.
    pub(crate) fn starts_mix(&self) -> bool {
        self.request.get("continuation").is_none()
    }

    pub(crate) fn token(&self) -> &str {
        self.request["continuation"].as_str().unwrap_or_default()
    }

    pub(crate) fn renew_session(
        &mut self,
        expected: &Arc<Session>,
        next: &Arc<Session>,
    ) -> Result<()> {
        ensure!(
            self.session
                .as_ref()
                .is_some_and(|session| Arc::ptr_eq(session, expected)),
            "The account changed before this radio queue could continue"
        );
        expected.require_same_account(next)?;
        self.session = Some(next.clone());
        Ok(())
    }
}

#[cfg_attr(test, derive(Default))]
pub struct WatchPage {
    pub queue: Vec<Track>,
    /// A mix's filters, which only its first page lists.
    pub chips: Vec<QueueChip>,
    pub continuation: Option<WatchContinuation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchMode {
    Details,
    Issued,
}

impl Catalog {
    pub(crate) fn watch_target(&self, target: &crate::catalog::WatchTarget) -> Result<Watch> {
        self.watch_issued(target.body())
    }

    pub fn watch_playlist(&self, target: &PlaylistTarget) -> Result<Watch> {
        self.watch_issued(target.request())
    }

    fn watch_issued(&self, mut request: Value) -> Result<Watch> {
        request["enablePersistentPlaylistPanel"] = json!(true);
        request["isAudioOnly"] = json!(true);
        let (response, songs) = self.request_queue(&request)?;
        let mut watch = parse_watch(
            &response,
            None,
            request,
            self.session.clone(),
            WatchMode::Issued,
            &songs,
        )?;
        for track in watch.queue.iter_mut().chain(&mut watch.current) {
            songs.prefer(track);
        }
        Ok(watch)
    }

    /// Signed out, YouTube Music queues an album as music videos and leaves the songs out.
    /// The album's own playlist still lists them, and is read at the same time.
    fn request_queue(&self, request: &Value) -> Result<(Value, AlbumSongs)> {
        let album = request["playlistId"]
            .as_str()
            .filter(|id| self.session.is_none() && id.starts_with("OLAK5uy"));
        std::thread::scope(|scope| {
            let songs = album.map(|id| {
                scope.spawn(move || {
                    self.browse(&BrowseLink::new(format!("VL{id}"), "Album"))
                        .map(|page| AlbumSongs::from_page(&page))
                })
            });
            let response = self.request("next", request.clone())?;
            // Without the list the album still plays, as the videos YouTube Music offers.
            let songs = songs
                .and_then(|songs| songs.join().ok()?.ok())
                .unwrap_or_default();
            Ok((response, songs))
        })
    }

    pub fn watch(&self, track: &Track, mode: WatchMode) -> Result<Watch> {
        ensure!(
            valid_video_id(&track.id),
            "This item has an invalid YouTube Music ID"
        );
        let refreshed;
        let track = if track
            .details
            .episode
            .as_ref()
            .is_some_and(|episode| episode.watch_params.is_none())
        {
            let response =
                self.request("browse", json!({"browseId":format!("MPED{}",track.id)}))?;
            refreshed = episode_header(&response, &track.id)?;
            &refreshed
        } else {
            track
        };
        let request = watch_request(track, mode)?;
        let response = self.request("next", request.clone())?;
        parse_watch(
            &response,
            Some(track),
            request,
            self.session.clone(),
            mode,
            &AlbumSongs::default(),
        )
    }

    /// The mix a chip filters to, continuing from `current` as on the web.
    pub fn watch_chip(&self, chip: &QueueChip, current: &Track) -> Result<Watch> {
        ensure!(
            valid_video_id(&current.id),
            "This song has an invalid YouTube Music ID"
        );
        let mut request = chip.target.body();
        request["videoId"] = json!(current.id);
        request["enablePersistentPlaylistPanel"] = json!(true);
        request["isAudioOnly"] = json!(true);
        let response = self.request("next", request.clone())?;
        parse_watch(
            &response,
            Some(current),
            request,
            self.session.clone(),
            WatchMode::Issued,
            &AlbumSongs::default(),
        )
    }

    /// Song lengths by video ID. Home and Search list songs without them.
    pub(crate) fn song_lengths(&self, ids: &[String]) -> Result<HashMap<String, u64>> {
        let response = self.request("music/get_queue", json!({"videoIds": ids}))?;
        Ok(parse_song_lengths(&response))
    }

    pub fn watch_more(&self, continuation: &WatchContinuation) -> Result<WatchPage> {
        let same_session = match (&self.session, &continuation.session) {
            (None, None) => true,
            (Some(current), Some(expected)) => Arc::ptr_eq(current, expected),
            _ => false,
        };
        ensure!(
            same_session,
            "The account changed before this radio queue could continue"
        );
        let (response, songs) = self.request_queue(&continuation.request)?;
        let mut page = parse_watch_more(&response, continuation, &songs)?;
        for track in &mut page.queue {
            songs.prefer(track);
        }
        Ok(page)
    }
}

/// An album's songs by their place in its playlist.
#[derive(Default)]
struct AlbumSongs(HashMap<String, Track>);

impl AlbumSongs {
    fn from_page(page: &Page) -> Self {
        Self(
            page.playable_tracks()
                .filter(|track| !track.details.video)
                .filter_map(|track| {
                    let mut song = track.as_ref().clone();
                    let entry = song.details.set_video_id.take()?;
                    song.details.clear_account_state();
                    Some((entry, song))
                })
                .collect(),
        )
    }

    fn pair(&self, row: &Value, video: &Track) -> Option<Box<MediaPair>> {
        let song = self.0.get(row["playlistSetVideoId"].as_str()?)?;
        (video.details.video && song.id != video.id).then(|| {
            Box::new(MediaPair {
                song: song.clone(),
                video: video.clone(),
            })
        })
    }

    fn prefer(&self, track: &mut Track) {
        if !self.0.is_empty() {
            track.switch_version(false);
        }
    }
}

fn playlist_row(item: &Value) -> Option<&Value> {
    item.get("playlistPanelVideoRenderer").or_else(|| {
        item.pointer(
            "/playlistPanelVideoWrapperRenderer/primaryRenderer/playlistPanelVideoRenderer",
        )
    })
}

fn parse_song_lengths(response: &Value) -> HashMap<String, u64> {
    entries(&response["queueDatas"])
        .filter_map(|queued| playlist_row(&queued["content"]))
        .filter_map(|row| {
            let length = duration(&text(&row["lengthText"]))?;
            Some((row["videoId"].as_str()?.to_owned(), length))
        })
        .collect()
}

fn counterpart_rows(wrapper: &Value) -> impl Iterator<Item = &Value> {
    entries(&wrapper["counterpart"])
        .filter_map(|entry| entry.pointer("/counterpartRenderer/playlistPanelVideoRenderer"))
}

#[cfg(test)]
pub(crate) fn parse_playlist_watch(
    response: &Value,
    request: Value,
    session: Option<Arc<Session>>,
) -> Result<Watch> {
    parse_watch(
        response,
        None,
        request,
        session,
        WatchMode::Issued,
        &AlbumSongs::default(),
    )
}

fn playlist_seed(contents: &[Value]) -> Option<Track> {
    let parse_seed = |row: &Value| parse_track(row, row["videoId"].as_str()?);
    contents
        .iter()
        .flat_map(|item| {
            playlist_row(item)
                .into_iter()
                .chain(counterpart_rows(&item["playlistPanelVideoWrapperRenderer"]))
        })
        .filter(|row| row["selected"] == true)
        .find_map(parse_seed)
        .or_else(|| {
            contents
                .iter()
                .filter_map(playlist_row)
                .find_map(parse_seed)
        })
}

fn watch_request(track: &Track, mode: WatchMode) -> Result<Value> {
    let video_id = &track.id;
    ensure!(
        valid_video_id(video_id),
        "This song has an invalid YouTube Music ID"
    );
    if let Some(episode) = track.details.episode.as_deref() {
        let params = episode
            .watch_params
            .as_deref()
            .filter(|params| !params.is_empty() && valid_service_params(params))
            .context("Refresh this episode before loading its playback details")?;
        return Ok(json!({
            "videoId":video_id,
            "params":params,
            "enablePersistentPlaylistPanel":true,
            "isAudioOnly":true,
            "watchEndpointMusicSupportedConfigs":{
                "watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}
            }
        }));
    }
    if mode == WatchMode::Issued {
        let mut body = track
            .details
            .watch
            .as_ref()
            .context("Refresh this song before starting its playback queue")?
            .request(video_id)?;
        body["enablePersistentPlaylistPanel"] = json!(true);
        body["isAudioOnly"] = json!(true);
        return Ok(body);
    }
    Ok(json!({
        "videoId": video_id,
        "playlistId": format!("RDAMVM{video_id}"),
        "enablePersistentPlaylistPanel": true,
        "isAudioOnly": true,
        "tunerSettingValue": "AUTOMIX_SETTING_NORMAL",
        "watchEndpointMusicSupportedConfigs": {
            "watchEndpointMusicConfig": {
                "hasPersistentPlaylistPanel": true,
                "musicVideoType": "MUSIC_VIDEO_TYPE_ATV"
            }
        }
    }))
}

fn parse_watch(
    response: &Value,
    seed: Option<&Track>,
    request: Value,
    session: Option<Arc<Session>>,
    mode: WatchMode,
    songs: &AlbumSongs,
) -> Result<Watch> {
    let tabs = watch_tabs(response)?;
    let panel = queue_panel(tabs)?;
    let contents = panel["contents"]
        .as_array()
        .context("YouTube Music returned an unreadable playback queue")?;
    let issued_seed;
    let seed = match seed {
        Some(seed) => seed,
        None => {
            issued_seed = playlist_seed(contents)
                .context("YouTube Music returned no playable songs in this playlist")?;
            &issued_seed
        }
    };
    let (mut queue, current_index, mut alternatives) = parse_queue(contents, &seed.id, songs);
    ensure!(
        !queue.is_empty(),
        "YouTube Music returned no playable songs"
    );
    ensure!(
        mode != WatchMode::Issued || current_index.is_some(),
        "YouTube Music did not include the requested song in its playback queue"
    );
    if let Some(episode) = &seed.details.episode {
        alternatives = None;
        let current = current_index
            .map(|index| &mut queue[index])
            .context("YouTube Music did not include the requested episode in its playback queue")?;
        current.details.episode = Some(episode.clone());
        current.details.resume_seconds = current
            .details
            .resume_seconds
            .or(seed.details.resume_seconds);
        if episode.show_id.is_some() {
            current.artist = seed.artist.clone();
        }
        current.duration = current.duration.or(seed.duration);
    }
    let source = tabs
        .iter()
        .find_map(|tab| {
            tab.pointer(
                "/tabRenderer/content/musicQueueRenderer/header/musicQueueHeaderRenderer/subtitle",
            )
        })
        .map(text)
        .filter(|source| !source.trim().is_empty());
    let mut lyrics = None;
    let mut related = None;
    for tab in tabs {
        let tab = &tab["tabRenderer"];
        if tab["unselectable"] == true {
            continue;
        }
        let Some(endpoint) = tab.pointer("/endpoint/browseEndpoint") else {
            continue;
        };
        let Some(id) = endpoint["browseId"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        match endpoint
            .pointer(
                "/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
            )
            .and_then(Value::as_str)
        {
            Some("MUSIC_PAGE_TYPE_TRACK_LYRICS") => lyrics = Some(id.to_owned()),
            Some("MUSIC_PAGE_TYPE_TRACK_RELATED") => related = Some(id.to_owned()),
            _ => {}
        }
    }
    Ok(Watch {
        source_target: crate::catalog::WatchTarget::try_from(request.clone())
            .ok()
            .filter(|target| {
                target.restorable() && (seed.details.episode.is_none() || !target.is_generated())
            }),
        current: current_index.map(|index| queue[index].clone()),
        current_index,
        queue,
        source,
        lyrics,
        related,
        comments: crate::comments::watch_comments(response, session.clone())?,
        alternatives,
        shuffle: QueueShuffle::parse(panel),
        continuation: watch_continuation(panel, request, session),
        chips: queue_chips(tabs),
    })
}

fn watch_tabs(response: &Value) -> Result<&Vec<Value>> {
    response
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs")
        .and_then(Value::as_array)
        .context("YouTube Music returned no playback details")
}

fn queue_panel(tabs: &[Value]) -> Result<&Value> {
    tabs.iter()
        .find_map(|tab| {
            tab.pointer("/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer")
        })
        .context("YouTube Music returned no playback queue")
}

fn queue_chips(tabs: &[Value]) -> Vec<QueueChip> {
    tabs.iter()
        .find_map(|tab| {
            tab.pointer("/tabRenderer/content/musicQueueRenderer/subHeaderChipCloud/chipCloudRenderer/chips")
        })
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(QueueChip::parse)
        .collect()
}

fn watch_continuation(
    panel: &Value,
    mut request: Value,
    session: Option<Arc<Session>>,
) -> Option<WatchContinuation> {
    let token = panel["continuations"]
        .as_array()?
        .iter()
        .find_map(|entry| {
            entry
                .get("nextRadioContinuationData")
                .or_else(|| entry.get("nextContinuationData"))?
                .get("continuation")?
                .as_str()
                .filter(|token| !token.is_empty())
        })?;
    request["continuation"] = json!(token);
    Some(WatchContinuation { request, session })
}

fn parse_watch_more(
    response: &Value,
    previous: &WatchContinuation,
    songs: &AlbumSongs,
) -> Result<WatchPage> {
    let (panel, chips) = if previous.starts_mix() {
        let tabs = watch_tabs(response)?;
        (queue_panel(tabs)?, queue_chips(tabs))
    } else {
        let panel = response
            .pointer("/continuationContents/playlistPanelContinuation")
            .context("YouTube Music returned no continued radio queue")?;
        (panel, Vec::new())
    };
    let contents = panel["contents"]
        .as_array()
        .context("YouTube Music returned an unreadable continued radio queue")?;
    // Continuation rows are recommendations, never authoritative metadata for the selected song.
    let (queue, _, _) = parse_queue(contents, "", songs);
    // Only a page without rows ends the queue. A page of unavailable rows can still continue.
    let continuation = if contents.is_empty() {
        None
    } else {
        watch_continuation(panel, previous.request.clone(), previous.session.clone())
    };
    Ok(WatchPage {
        queue,
        chips,
        continuation,
    })
}

fn parse_queue(
    contents: &[Value],
    current_id: &str,
    songs: &AlbumSongs,
) -> (Vec<Track>, Option<usize>, Option<Box<MediaPair>>) {
    let mut queue = Vec::new();
    let mut first_match = None;
    let mut selected_match = None;
    for item in contents {
        let Some(row) = playlist_row(item) else {
            continue;
        };
        let Some(mut track) = parse_track(row, current_id) else {
            continue;
        };
        let wrapper = &item["playlistPanelVideoWrapperRenderer"];
        let album_pair = songs.pair(row, &track);
        let pair = media_pair(wrapper, &track, current_id)
            .or_else(|| album_pair.clone().filter(|_| track.id == current_id));
        if track.id == current_id || pair.is_some() {
            let selected = row["selected"] == true
                || (pair.is_some()
                    && counterpart_rows(wrapper).any(|row| {
                        row["videoId"].as_str() == Some(current_id) && row["selected"] == true
                    }));
            if selected {
                selected_match.get_or_insert((queue.len(), pair));
            } else {
                first_match.get_or_insert((queue.len(), pair));
            }
        }
        track.details.pair = media_pair(wrapper, &track, &track.id)
            .or(album_pair)
            .map(Arc::from);
        queue.push(track);
    }
    let Some((index, alternatives)) = selected_match.or(first_match) else {
        return (queue, None, None);
    };
    if let Some(pair) = &alternatives
        && queue[index].id != current_id
    {
        let saved_pair = queue[index].details.pair.take();
        queue[index] = if pair.song.id == current_id {
            pair.song.clone()
        } else {
            pair.video.clone()
        };
        queue[index].details.pair = saved_pair.or_else(|| Some(Arc::from(pair.clone())));
    }
    (queue, Some(index), alternatives)
}

fn media_pair(wrapper: &Value, primary: &Track, current_id: &str) -> Option<Box<MediaPair>> {
    let primary_row = wrapper.pointer("/primaryRenderer/playlistPanelVideoRenderer")?;
    if primary_row["videoId"].as_str()? != primary.id {
        return None;
    }
    let primary_type = music_video_type(primary_row)?;
    let mut pairs = counterpart_rows(wrapper)
        .filter(|row| primary.id == current_id || row["videoId"].as_str() == Some(current_id))
        .filter_map(|row| {
            let counterpart_type = music_video_type(row)?;
            let counterpart = parse_track(row, current_id)?;
            if primary.id == counterpart.id
                || primary.details.episode.is_some()
                || counterpart.details.episode.is_some()
            {
                return None;
            }
            match (primary_type, counterpart_type) {
                ("MUSIC_VIDEO_TYPE_ATV", "MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC") => {
                    Some(MediaPair {
                        song: primary.clone(),
                        video: counterpart,
                    })
                }
                ("MUSIC_VIDEO_TYPE_OMV" | "MUSIC_VIDEO_TYPE_UGC", "MUSIC_VIDEO_TYPE_ATV") => {
                    Some(MediaPair {
                        song: counterpart,
                        video: primary.clone(),
                    })
                }
                _ => None,
            }
        });
    let pair = pairs.next()?;
    pairs.next().is_none().then(|| Box::new(pair))
}

fn music_video_type(row: &Value) -> Option<&str> {
    let endpoint = row.pointer("/navigationEndpoint/watchEndpoint")?;
    if endpoint["videoId"].as_str()? != row["videoId"].as_str()? {
        return None;
    }
    endpoint
        .pointer("/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType")?
        .as_str()
}

fn parse_track(row: &Value, current_id: &str) -> Option<Track> {
    if row.get("unplayableText").is_some() {
        return None;
    }
    let id = row["videoId"].as_str().filter(|id| valid_video_id(id))?;
    let title = text(&row["title"]);
    if title.is_empty() {
        return None;
    }
    let runs: Vec<_> = row["longBylineText"]["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let credits = crate::catalog::Credits::parse(&[&row["longBylineText"]], true);
    let artist = credits.artist_text();
    let artist = if artist.is_empty() {
        "YouTube Music".into()
    } else {
        artist
    };
    let mut details = track_details(row, &runs, id, Some(credits));
    details.episode = episode_context(row, id, &runs).ok()?;
    details.explicit = explicit(row);
    details.live = live(row);
    details.wide_thumbnail = wide_thumbnail(row);
    if id != current_id {
        details.clear_account_state();
    }
    Some(Track {
        id: id.to_owned(),
        title,
        artist,
        album: details.album_link().map(|link| link.title.clone()),
        duration: duration(&text(&row["lengthText"])),
        thumbnail: thumbnail(&row["thumbnail"]),
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{BrowseLink, EpisodeContext, Rating, parse_page};

    fn parse_watch(
        response: &Value,
        seed: Option<&Track>,
        request: Value,
        session: Option<Arc<Session>>,
        mode: WatchMode,
    ) -> Result<Watch> {
        super::parse_watch(
            response,
            seed,
            request,
            session,
            mode,
            &AlbumSongs::default(),
        )
    }

    fn parse_watch_more(response: &Value, previous: &WatchContinuation) -> Result<WatchPage> {
        super::parse_watch_more(response, previous, &AlbumSongs::default())
    }

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: "A song".into(),
            artist: "An artist".into(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        }
    }

    #[test]
    fn queue_shuffle_uses_both_issued_actions_and_the_returned_state() {
        let mut panel = json!({"shuffleToggleButton":{"toggleButtonRenderer":{
            "isToggled":true,
            "defaultServiceEndpoint":{"watchPlaylistEndpoint":{"playlistId":"RDAOartist","params":"shuffle%3D","index":7}},
            "toggledServiceEndpoint":{"watchPlaylistEndpoint":{"playlistId":"RDAOartist","params":"original%3D"}}
        }}});
        let parse = |panel: &Value| {
            let mut response = watch_response(json!([row("abcdefghijk", true)]));
            response["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]["watchNextTabbedResultsRenderer"]
                ["tabs"][1]["tabRenderer"]["content"]["musicQueueRenderer"]["content"]["playlistPanelRenderer"]
                ["shuffleToggleButton"] = panel["shuffleToggleButton"].clone();
            parse_playlist_watch(&response, json!({"playlistId":"RDAOartist"}), None)
                .unwrap()
                .shuffle
        };
        let shuffle = parse(&panel).unwrap();
        assert!(shuffle.shuffled);
        assert_eq!(
            shuffle.actions.play.request(),
            json!({"playlistId":"RDAOartist","params":"original%3D"})
        );
        assert_eq!(
            shuffle.actions.shuffle.request(),
            json!({"playlistId":"RDAOartist","params":"shuffle%3D","index":7})
        );
        let toggle = &mut panel["shuffleToggleButton"]["toggleButtonRenderer"];
        toggle.as_object_mut().unwrap().remove("isToggled");
        assert!(!parse(&panel).unwrap().shuffled);
        panel["shuffleToggleButton"]["toggleButtonRenderer"]["isToggled"] = json!("false");
        assert!(parse(&panel).is_none());
        panel["shuffleToggleButton"]["toggleButtonRenderer"]["isToggled"] = json!(false);
        panel["shuffleToggleButton"]["toggleButtonRenderer"]["toggledServiceEndpoint"] =
            json!({"watchEndpoint":{"videoId":"abcdefghijk"}});
        assert!(parse(&panel).is_none());
    }

    #[test]
    fn playback_requests_separate_track_details_from_a_mix() {
        let details = watch_request(&track("abcdefghijk"), WatchMode::Details).unwrap();
        assert_eq!(details["videoId"], "abcdefghijk");
        assert_eq!(details["playlistId"], "RDAMVMabcdefghijk");
        assert!(details.get("params").is_none());
        assert_eq!(details.pointer("/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/hasPersistentPlaylistPanel"), Some(&json!(true)));
        let mix = watch_request(&track("abcdefghijk").mix(), WatchMode::Issued).unwrap();
        assert_eq!(mix["videoId"], "abcdefghijk");
        assert_eq!(mix["playlistId"], "RDAMVMabcdefghijk");
        assert_eq!(mix["params"], "wAEB");
        assert!(mix.get("watchEndpointMusicSupportedConfigs").is_none());
        assert!(watch_request(&track("not a video ID"), WatchMode::Details).is_err());
    }

    #[test]
    fn generated_queues_keep_a_safe_restore_seed() {
        for (mode, request) in [
            (
                WatchMode::Issued,
                watch_request(&track("abcdefghijk").mix(), WatchMode::Issued).unwrap(),
            ),
            (
                WatchMode::Details,
                watch_request(&track("abcdefghijk"), WatchMode::Details).unwrap(),
            ),
            (WatchMode::Issued, json!({"videoId":"abcdefghijk"})),
            (
                WatchMode::Issued,
                json!({"playlistId":"RDAMVMabcdefghijk", "params":"wAEB"}),
            ),
        ] {
            let mut request = request;
            request["continuation"] = json!("private-token");
            request["context"] = json!({"user":{"authuser":"private-account"}});
            let watch = parse_watch(
                &watch_response(json!([row("abcdefghijk", true), row("lmnopqrstuv", false)])),
                Some(&track("abcdefghijk")),
                request,
                None,
                mode,
            )
            .unwrap();
            let saved = serde_json::to_string(
                &watch
                    .source_target
                    .expect("Generated queue must retain its seed"),
            )
            .unwrap();
            assert!(saved.contains("abcdefghijk"));
            assert!(!saved.contains("private"));
        }
    }

    fn issued_track(endpoint: Value) -> Track {
        parse_page(&json!({"contents":[{"musicShelfRenderer":{"contents":[{
            "musicResponsiveListItemRenderer":{
                "title":{"runs":[{"text":"Song","navigationEndpoint":{"watchEndpoint":endpoint}}]},
                "playlistItemData":{"videoId":"abcdefghijk"}
            }
        }]}}]}), "Results").unwrap().tracks().pop().unwrap()
    }

    #[test]
    fn issued_playback_preserves_single_video_radio_and_playlist_destinations() {
        let single = issued_track(json!({"videoId":"abcdefghijk",
            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":"MUSIC_VIDEO_TYPE_OMV"}}
        }));
        let request = watch_request(&single, WatchMode::Issued).unwrap();
        assert!(single.details.watch.as_ref().unwrap().is_single_video());
        assert_eq!(request["videoId"], "abcdefghijk");
        assert_eq!(
            request.pointer(
                "/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType"
            ),
            Some(&json!("MUSIC_VIDEO_TYPE_OMV"))
        );
        assert!(request.get("playlistId").is_none());
        assert!(request.get("params").is_none());
        assert!(request.get("tunerSettingValue").is_none());
        let quick_pick = issued_track(
            json!({"videoId":"abcdefghijk", "playlistId":"RDAMVMabcdefghijk", "params":"wAEB"}),
        );
        let request = watch_request(&quick_pick, WatchMode::Issued).unwrap();
        assert_eq!(request["playlistId"], "RDAMVMabcdefghijk");
        assert_eq!(request["params"], "wAEB");
        let playlist = issued_track(
            json!({"videoId":"abcdefghijk", "playlistId":"OLAKissued", "index":17, "params":"issued-private%3D"}),
        );
        let request = watch_request(&playlist, WatchMode::Issued).unwrap();
        assert_eq!(request["playlistId"], "OLAKissued");
        assert_eq!(request["index"], 17);
        assert_eq!(request["params"], "issued-private%3D");
        let mix = watch_request(&playlist.mix(), WatchMode::Issued).unwrap();
        assert_eq!(mix["playlistId"], "RDAMVMabcdefghijk");
        assert_eq!(mix["params"], "wAEB");
        assert!(mix.get("index").is_none());
        let details = watch_request(&playlist, WatchMode::Details).unwrap();
        assert_eq!(details["playlistId"], "RDAMVMabcdefghijk");
        assert!(details.get("params").is_none());
    }

    #[test]
    fn only_destinations_without_playlist_params_or_index_are_single_video() {
        for (extra, single) in [
            (json!({}), true),
            (json!({"playlistId":"OLAKissued"}), false),
            (json!({"params":"wAEB"}), false),
            (json!({"index":0}), false),
        ] {
            let mut endpoint = json!({"videoId":"abcdefghijk"});
            endpoint
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let track = issued_track(endpoint);
            assert_eq!(
                track.details.watch.as_ref().unwrap().is_single_video(),
                single
            );
        }
    }

    #[test]
    fn issued_context_cannot_survive_persistence_account_change_or_another_video() {
        let mut issued = issued_track(
            json!({"videoId":"abcdefghijk", "playlistId":"OLAKissued", "params":"issued-private%3D"}),
        );
        assert!(!format!("{:?}", issued.details.watch).contains("issued-private"));
        let restored: Track =
            serde_json::from_value(serde_json::to_value(&issued).unwrap()).unwrap();
        assert!(restored.details.watch.is_none());
        assert!(watch_request(&restored, WatchMode::Issued).is_err());
        issued.id = "lmnopqrstuv".into();
        assert!(watch_request(&issued, WatchMode::Issued).is_err());
        issued.id = "abcdefghijk".into();
        issued.details.clear_account_state();
        assert!(issued.details.watch.is_none());
        assert!(watch_request(&issued, WatchMode::Issued).is_err());
    }

    #[test]
    fn episode_requests_preserve_issued_params_without_music_radio_context() {
        let mut seed = track("abcdefghijk");
        seed.details.episode = Some(Box::new(EpisodeContext {
            watch_params: Some("issued-params%3D".into()),
            ..Default::default()
        }));
        let request = watch_request(&seed, WatchMode::Details).unwrap();
        assert_eq!(request["params"], "issued-params%3D");
        assert_eq!(
            request.pointer(
                "/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType"
            ),
            Some(&json!(PODCAST_EPISODE))
        );
        assert!(request.get("playlistId").is_none());
        assert!(request.get("tunerSettingValue").is_none());
        for params in [
            None,
            Some(String::new()),
            Some("%bad%XX".into()),
            Some("unsafe\nvalue".into()),
        ] {
            seed.details.episode.as_mut().unwrap().watch_params = params;
            assert!(watch_request(&seed, WatchMode::Details).is_err());
        }
    }

    #[track_caller]
    fn parse_requested_watch(response: &Value, seed: &Track, mode: WatchMode) -> Result<Watch> {
        let request = watch_request(seed, mode).unwrap();
        parse_watch(response, Some(seed), request, None, mode)
    }

    #[track_caller]
    fn parse_counterpart_watch(response: &Value, id: &str) -> Watch {
        parse_watch(
            response,
            Some(&track(id)),
            json!({}),
            None,
            WatchMode::Details,
        )
        .unwrap()
    }

    fn watch_response(rows: Value) -> Value {
        json!({"contents":{"singleColumnMusicWatchNextResultsRenderer":{"tabbedRenderer":{
            "watchNextTabbedResultsRenderer":{"tabs":[
                {"tabRenderer":{"endpoint":{"browseEndpoint":{
                    "browseId":"MPTRrelated","browseEndpointContextSupportedConfigs":{
                        "browseEndpointContextMusicConfig":{"pageType":"MUSIC_PAGE_TYPE_TRACK_RELATED"}
                    }
                }}}},
                {"tabRenderer":{"content":{"musicQueueRenderer":{
                    "header":{"musicQueueHeaderRenderer":{
                        "title":{"runs":[{"text":"Playing from"}]},
                        "subtitle":{"runs":[{"text":"The album"}]}
                    }},
                    "content":{"playlistPanelRenderer":{"contents":rows}}
                }}}},
                {"tabRenderer":{"endpoint":{"browseEndpoint":{
                    "browseId":"MPLYlyrics","browseEndpointContextSupportedConfigs":{
                        "browseEndpointContextMusicConfig":{"pageType":"MUSIC_PAGE_TYPE_TRACK_LYRICS"}
                    }
                }}}}
            ]}
        }}}})
    }

    fn row(id: &str, selected: bool) -> Value {
        json!({"playlistPanelVideoRenderer":{
            "videoId":id,"selected":selected,"title":{"runs":[{"text":"A song"}]},
            "longBylineText":{"runs":[
                {"text":"First artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}},
                {"text":" & "},
                {"text":"Second artist","navigationEndpoint":{"browseEndpoint":{"browseId":"UCother"}}},
                {"text":" • "},
                {"text":"The album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}},
                {"text":" • "},
                {"text":"2013"}
            ]},
            "lengthText":{"simpleText":"3:27"},
            "thumbnail":{"thumbnails":[{"url":"https://example.com/cover.jpg","width":320}]},
            "navigationEndpoint":{"watchEndpoint":{"videoId":id,"playlistId":"RDAMVMabcdefghijk"}},
            "menu":{"menuRenderer":{"items":[
                {"toggleMenuServiceItemRenderer":{
                    "defaultServiceEndpoint":{"likeEndpoint":{"status":"INDIFFERENT","target":{"videoId":id}}}
                }},
                {"toggleMenuServiceItemRenderer":{
                    "defaultIcon":{"iconType":"BOOKMARK_BORDER"},"isToggled":true,
                    "defaultServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":format!("add-{id}")}},
                    "toggledServiceEndpoint":{"feedbackEndpoint":{"feedbackToken":format!("remove-{id}")}}
                }}
            ]}}
        }})
    }

    fn media_row(id: &str, selected: bool, kind: &str) -> Value {
        let mut row = row(id, selected);
        row["playlistPanelVideoRenderer"]["navigationEndpoint"]["watchEndpoint"]["watchEndpointMusicSupportedConfigs"] = json!({
            "watchEndpointMusicConfig":{"musicVideoType":kind}
        });
        row
    }

    fn media_wrapper(primary: Value, counterpart: Value) -> Value {
        json!({"playlistPanelVideoWrapperRenderer":{
            "primaryRenderer":primary,
            "counterpart":[{"counterpartRenderer":counterpart}]
        }})
    }

    #[test]
    fn mix_filters_keep_their_mix_and_drop_chips_tied_to_another_song() {
        let chip = |label: &str, endpoint: Value, selected: bool| {
            json!({"chipCloudChipRenderer":{
                "text":{"runs":[{"text":label}]},
                "isSelected":selected,
                "navigationEndpoint":{"queueUpdateCommand":{
                    "queueUpdateSection":"QUEUE_UPDATE_SECTION_QUEUE",
                    "fetchContentsCommand":{"watchEndpoint":endpoint}
                }}
            }})
        };
        let mut response = watch_response(json!([row("abcdefghijk", true)]));
        response["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]["watchNextTabbedResultsRenderer"]
            ["tabs"][1]["tabRenderer"]["content"]["musicQueueRenderer"]["subHeaderChipCloud"] = json!({"chipCloudRenderer":{"chips":[
            chip("All", json!({"playlistId":"RDAMVMabcdefghijk","index":0}), true),
            chip("Popular", json!({"playlistId":"RDATpYabcdefghijk","params":"ggU4Q2hK%3D"}), false),
            chip("Another song", json!({"videoId":"zyxwvutsrqp","playlistId":"RDATzz"}), false),
            chip("A playlist", json!({"playlistId":"PLsomething"}), false),
            chip("", json!({"playlistId":"RDATiXabcdefghijk"}), false),
        ]}});
        let watch = parse_watch(
            &response,
            Some(&track("abcdefghijk")),
            json!({"videoId":"abcdefghijk"}),
            None,
            WatchMode::Details,
        )
        .unwrap();
        let chips: Vec<_> = watch
            .chips
            .iter()
            .map(|chip| (chip.label.as_str(), chip.selected, chip.target.body()))
            .collect();
        assert_eq!(
            chips,
            [
                (
                    "All",
                    true,
                    json!({"playlistId":"RDAMVMabcdefghijk","index":0})
                ),
                (
                    "Popular",
                    false,
                    json!({"playlistId":"RDATpYabcdefghijk","params":"ggU4Q2hK%3D"})
                ),
            ]
        );
        // A saved queue keeps its filters.
        let saved: Vec<QueueChip> =
            serde_json::from_value(serde_json::to_value(&watch.chips).unwrap()).unwrap();
        assert_eq!(saved[1].target, watch.chips[1].target);
    }

    #[test]
    fn playlist_starts_select_real_returned_rows_without_inventing_a_seed() {
        let mut response =
            watch_response(json!([row("abcdefghijk", false), row("lmnopqrstuv", true)]));
        let panel = response.pointer_mut("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs/1/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer").unwrap();
        panel["continuations"] = json!([{"nextRadioContinuationData":{"continuation":"more"}}]);
        let watch = parse_playlist_watch(
            &response,
            json!({"playlistId":"PLissued", "params":"wAEB"}),
            None,
        )
        .unwrap();
        assert_eq!(watch.current_index, Some(1));
        assert_eq!(watch.current.unwrap().id, "lmnopqrstuv");
        let continued = watch.continuation.unwrap().request;
        assert_eq!(continued["playlistId"], "PLissued");
        assert_eq!(continued["params"], "wAEB");
        assert!(continued.get("videoId").is_none());

        let mut unavailable = row("abcdefghijk", true);
        unavailable["playlistPanelVideoRenderer"]["unplayableText"] =
            json!({"simpleText":"Unavailable"});
        let watch = parse_playlist_watch(
            &watch_response(json!([
                unavailable.clone(),
                row("invalid", false),
                row("lmnopqrstuv", false)
            ])),
            json!({"playlistId":"PLissued"}),
            None,
        )
        .unwrap();
        assert_eq!(watch.current_index, Some(0));
        assert_eq!(watch.current.unwrap().id, "lmnopqrstuv");
        assert!(
            parse_playlist_watch(
                &watch_response(json!([unavailable])),
                json!({"playlistId":"PLissued"}),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn playlist_start_respects_a_selected_real_video_counterpart() {
        let response = watch_response(json!([media_wrapper(
            media_row("abcdefghijk", false, "MUSIC_VIDEO_TYPE_ATV"),
            media_row("lmnopqrstuv", true, "MUSIC_VIDEO_TYPE_OMV")
        )]));
        let watch =
            parse_playlist_watch(&response, json!({"playlistId":"PLissued"}), None).unwrap();
        assert_eq!(watch.current_index, Some(0));
        assert_eq!(watch.current.unwrap().id, "lmnopqrstuv");
        assert_eq!(watch.queue[0].id, "lmnopqrstuv");
        assert!(watch.alternatives.is_some());
    }

    #[test]
    fn a_later_row_can_play_as_the_song_or_the_video() {
        let response = watch_response(json!([
            row("abcdefghijk", true),
            media_wrapper(
                media_row("vwxyzABCDEF", false, "MUSIC_VIDEO_TYPE_ATV"),
                media_row("lmnopqrstuv", false, "MUSIC_VIDEO_TYPE_OMV"),
            ),
        ]));
        let watch = parse_counterpart_watch(&response, "abcdefghijk");
        assert!(watch.alternatives.is_none());
        let mut next = watch.queue[1].clone();
        for (video, id) in [
            (false, "vwxyzABCDEF"),
            (true, "lmnopqrstuv"),
            (false, "vwxyzABCDEF"),
        ] {
            next.switch_version(video);
            assert_eq!(next.id, id);
        }
    }

    #[test]
    fn up_next_videos_offer_no_song_credits() {
        let response = watch_response(json!([
            media_row("abcdefghijk", true, "MUSIC_VIDEO_TYPE_ATV"),
            media_row("lmnopqrstuv", false, "MUSIC_VIDEO_TYPE_OMV"),
        ]));
        let watch =
            parse_playlist_watch(&response, json!({"playlistId":"PLissued"}), None).unwrap();
        assert_eq!(
            watch.queue[0].credits_id().as_deref(),
            Some("MPTCabcdefghijk")
        );
        assert_eq!(watch.queue[1].id, "lmnopqrstuv");
        assert_eq!(watch.queue[1].credits_id(), None);
    }

    #[test]
    fn service_media_pairs_keep_each_recordings_own_identity_and_account_state() {
        for video_kind in ["MUSIC_VIDEO_TYPE_OMV", "MUSIC_VIDEO_TYPE_UGC"] {
            let song = media_row("abcdefghijk", true, "MUSIC_VIDEO_TYPE_ATV");
            let video = media_row("lmnopqrstuv", false, video_kind);
            for (primary, counterpart) in [(song.clone(), video.clone()), (video, song)] {
                let response = watch_response(json!([media_wrapper(primary, counterpart)]));
                for current in ["abcdefghijk", "lmnopqrstuv"] {
                    let watch = parse_counterpart_watch(&response, current);
                    assert_eq!(watch.current.as_ref().unwrap().id, current);
                    assert_eq!(watch.queue.len(), 1);
                    assert_eq!(watch.queue[0].id, current);
                    let pair = watch.alternatives.unwrap();
                    assert_eq!(pair.song.id, "abcdefghijk");
                    assert_eq!(pair.video.id, "lmnopqrstuv");
                    for member in ["abcdefghijk", "lmnopqrstuv"] {
                        assert_eq!(pair.target(member, false).unwrap().id, "abcdefghijk");
                        assert_eq!(pair.target(member, true).unwrap().id, "lmnopqrstuv");
                    }
                    assert!(pair.target("vwxyzABCDEF", false).is_none());
                    assert!(pair.target("vwxyzABCDEF", true).is_none());
                    for member in [&pair.song, &pair.video] {
                        if member.id == current {
                            assert_eq!(member.details.rating, Some(Rating::Like));
                            assert_eq!(
                                member.details.add_library.as_deref(),
                                Some(format!("add-{current}").as_str())
                            );
                        } else {
                            assert_eq!(member.details.rating, None);
                            assert_eq!(member.details.add_library, None);
                            assert_eq!(member.details.in_library, None);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_signed_out_album_queues_its_songs_and_keeps_their_videos() {
        let entry = |id: &str, selected, entry: &str| {
            let mut row = media_row(id, selected, "MUSIC_VIDEO_TYPE_OMV");
            row["playlistPanelVideoRenderer"]["playlistSetVideoId"] = json!(entry);
            row
        };
        let song = |id: &str, entry: &str| {
            json!({"musicResponsiveListItemRenderer":{
                "playlistItemData":{"videoId":id,"playlistSetVideoId":entry},
                "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                    {"text":id,"navigationEndpoint":{"watchEndpoint":{"videoId":id}}}
                ]}}}]
            }})
        };
        let album = json!({"contents":[{"musicPlaylistShelfRenderer":{"contents":[
            song("songAAAAAAA", "first"),
            song("songBBBBBBB", "second")
        ]}}]});
        let songs = parse_page(&album, "Album").unwrap();
        let songs = AlbumSongs::from_page(&songs);
        // Two songs can share one music video. The third row has no song to offer.
        let response = watch_response(json!([
            entry("videoAAAAAA", false, "first"),
            entry("videoAAAAAA", true, "second"),
            entry("videoCCCCCC", false, "third")
        ]));
        let mut watch = super::parse_watch(
            &response,
            None,
            json!({"playlistId":"OLAK5uy_album"}),
            None,
            WatchMode::Issued,
            &songs,
        )
        .unwrap();
        for track in watch.queue.iter_mut().chain(&mut watch.current) {
            songs.prefer(track);
        }
        let ids: Vec<_> = watch.queue.iter().map(|track| track.id.as_str()).collect();
        assert_eq!(ids, ["songAAAAAAA", "songBBBBBBB", "videoCCCCCC"]);
        assert_eq!(watch.current.unwrap().id, "songBBBBBBB");
        assert_eq!(watch.alternatives.unwrap().video.id, "videoAAAAAA");
        assert_eq!(watch.queue[0].version(true).id, "videoAAAAAA");
    }

    #[test]
    fn a_requested_counterpart_replaces_only_the_selected_duplicate_occurrence() {
        for primary_selected in [false, true] {
            let first = media_wrapper(
                media_row("abcdefghijk", false, "MUSIC_VIDEO_TYPE_ATV"),
                media_row("lmnopqrstuv", false, "MUSIC_VIDEO_TYPE_OMV"),
            );
            let mut current_video =
                media_row("lmnopqrstuv", !primary_selected, "MUSIC_VIDEO_TYPE_OMV");
            current_video["playlistPanelVideoRenderer"]["title"] =
                json!({"simpleText":"Selected video"});
            let selected = media_wrapper(
                media_row("abcdefghijk", primary_selected, "MUSIC_VIDEO_TYPE_ATV"),
                current_video,
            );
            let response = watch_response(json!([first, row("vwxyzABCDEF", false), selected]));
            let watch = parse_counterpart_watch(&response, "lmnopqrstuv");
            assert_eq!(watch.current_index, Some(2));
            assert_eq!(
                watch
                    .queue
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect::<Vec<_>>(),
                ["abcdefghijk", "vwxyzABCDEF", "lmnopqrstuv"]
            );
            assert_eq!(watch.current.unwrap().title, "Selected video");
            assert_eq!(watch.alternatives.unwrap().video.title, "Selected video");
        }
    }

    #[test]
    fn incomplete_ambiguous_and_unrelated_media_rows_do_not_create_switches() {
        let wrapper = media_wrapper(
            media_row("abcdefghijk", true, "MUSIC_VIDEO_TYPE_ATV"),
            media_row("lmnopqrstuv", false, "MUSIC_VIDEO_TYPE_OMV"),
        );
        for (path, value) in [
            (
                "/primaryRenderer/playlistPanelVideoRenderer/navigationEndpoint/watchEndpoint/videoId",
                json!("vwxyzABCDEF"),
            ),
            (
                "/counterpart/0/counterpartRenderer/playlistPanelVideoRenderer/navigationEndpoint/watchEndpoint/videoId",
                json!("vwxyzABCDEF"),
            ),
            (
                "/counterpart/0/counterpartRenderer/playlistPanelVideoRenderer/navigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType",
                json!("MUSIC_VIDEO_TYPE_ATV"),
            ),
            (
                "/counterpart/0/counterpartRenderer/playlistPanelVideoRenderer/navigationEndpoint/watchEndpoint/watchEndpointMusicSupportedConfigs/watchEndpointMusicConfig/musicVideoType",
                json!(PODCAST_EPISODE),
            ),
            (
                "/counterpart/0/counterpartRenderer/playlistPanelVideoRenderer/title",
                json!({}),
            ),
            ("/counterpart", json!([])),
        ] {
            let mut invalid = wrapper.clone();
            *invalid["playlistPanelVideoWrapperRenderer"]
                .pointer_mut(path)
                .unwrap() = value;
            let watch = parse_counterpart_watch(&watch_response(json!([invalid])), "abcdefghijk");
            assert!(watch.alternatives.is_none());
            assert_eq!(watch.current.unwrap().id, "abcdefghijk");
        }
        let mut unavailable = wrapper.clone();
        unavailable["playlistPanelVideoWrapperRenderer"]["counterpart"][0]["counterpartRenderer"]
            ["playlistPanelVideoRenderer"]["unplayableText"] = json!({"simpleText":"Unavailable"});
        let mut same_id = wrapper.clone();
        same_id["playlistPanelVideoWrapperRenderer"]["counterpart"][0]["counterpartRenderer"] =
            media_row("abcdefghijk", false, "MUSIC_VIDEO_TYPE_OMV");
        let mut ambiguous = wrapper.clone();
        ambiguous["playlistPanelVideoWrapperRenderer"]["counterpart"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "counterpartRenderer":media_row("vwxyzABCDEF",false,"MUSIC_VIDEO_TYPE_OMV")
            }));
        for invalid in [unavailable, same_id, ambiguous] {
            assert!(
                parse_counterpart_watch(&watch_response(json!([invalid])), "abcdefghijk")
                    .alternatives
                    .is_none()
            );
        }
        let response = watch_response(json!([wrapper.clone()]));
        let unrelated = parse_counterpart_watch(&response, "vwxyzABCDEF");
        assert!(unrelated.current.is_none() && unrelated.alternatives.is_none());
        let response = watch_response(json!([row("abcdefghijk", true), wrapper]));
        let selected = parse_counterpart_watch(&response, "abcdefghijk");
        assert_eq!(selected.current_index, Some(0));
        assert!(selected.alternatives.is_none());
    }

    #[test]
    fn song_lengths_cover_plain_and_paired_rows_and_skip_live_streams() {
        let mut song = row("abcdefghijk", false);
        song["playlistPanelVideoRenderer"]["lengthText"] = json!({"runs":[{"text":"3:43"}]});
        let mut paired = media_wrapper(row("lmnopqrstuv", false), row("bcdefghijkl", false));
        paired["playlistPanelVideoWrapperRenderer"]["primaryRenderer"]["playlistPanelVideoRenderer"]
            ["lengthText"] = json!({"runs":[{"text":"1:02:03"}]});
        let mut live = row("cdefghijklm", false);
        live["playlistPanelVideoRenderer"]
            .as_object_mut()
            .unwrap()
            .remove("lengthText");
        let response = json!({"queueDatas":[
            {"content":song}, {"content":paired}, {"content":live}
        ]});
        assert_eq!(
            parse_song_lengths(&response),
            HashMap::from([("abcdefghijk".into(), 223), ("lmnopqrstuv".into(), 3723)])
        );
    }

    #[test]
    fn queue_rows_keep_the_explicit_badge() {
        let mut explicit = row("lmnopqrstuv", false);
        explicit["playlistPanelVideoRenderer"]["badges"] = json!([{"musicInlineBadgeRenderer":{
            "icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}
        }}]);
        let response = watch_response(json!([row("abcdefghijk", true), explicit]));
        let watch =
            parse_requested_watch(&response, &track("abcdefghijk"), WatchMode::Details).unwrap();
        assert_eq!(
            watch
                .queue
                .iter()
                .map(|track| track.details.explicit)
                .collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn preserves_queue_order_and_selected_duplicate_metadata() {
        let mut second = row("abcdefghijk", true);
        second["playlistPanelVideoRenderer"]["title"] = json!({"simpleText":"Selected occurrence"});
        let response = watch_response(json!([
            row("abcdefghijk", false),
            row("lmnopqrstuv", false),
            {"playlistPanelVideoWrapperRenderer":{"primaryRenderer":second,"counterpart":[{
                "counterpartRenderer":row("vwxyzABCDEF",false)
            }]}}
        ]));
        let watch =
            parse_requested_watch(&response, &track("abcdefghijk"), WatchMode::Details).unwrap();
        assert_eq!(
            watch
                .queue
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["abcdefghijk", "lmnopqrstuv", "abcdefghijk"]
        );
        assert_eq!(watch.current_index, Some(2));
        let current = watch.current.unwrap();
        assert_eq!(current.title, "Selected occurrence");
        assert_eq!(current.artist, "First artist & Second artist");
        assert_eq!(current.album.as_deref(), Some("The album"));
        assert_eq!(current.details.year.as_deref(), Some("2013"));
        assert_eq!(current.duration, Some(207));
        assert_eq!(current.details.rating, Some(Rating::Like));
        assert_eq!(current.details.in_library, Some(true));
        assert_eq!(
            current.details.add_library.as_deref(),
            Some("add-abcdefghijk")
        );
        assert_eq!(watch.queue[1].details.rating, None);
        assert_eq!(watch.queue[1].details.add_library, None);
        assert_eq!(
            watch.queue[1].details.artist_id.as_deref(),
            Some("UCartist")
        );
        assert_eq!(watch.lyrics.as_deref(), Some("MPLYlyrics"));
        assert_eq!(watch.source.as_deref(), Some("The album"));
        assert_eq!(watch.related.as_deref(), Some("MPTRrelated"));
    }

    #[test]
    fn a_different_selected_song_never_becomes_the_requested_song() {
        let mut unavailable = row("abcdefghijk", true);
        unavailable["playlistPanelVideoRenderer"]["unplayableText"] =
            json!({"simpleText":"Unavailable"});
        let mut response = watch_response(json!([unavailable, row("lmnopqrstuv", true)]));
        let tabs = &mut response["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]
            ["watchNextTabbedResultsRenderer"]["tabs"];
        tabs[2]["tabRenderer"]["unselectable"] = json!(true);
        let watch =
            parse_requested_watch(&response, &track("abcdefghijk"), WatchMode::Details).unwrap();
        assert!(watch.current.is_none());
        assert_eq!(watch.current_index, None);
        assert_eq!(watch.queue.len(), 1);
        assert_eq!(watch.queue[0].details.rating, None);
        assert_eq!(watch.queue[0].details.add_library, None);
        assert_eq!(watch.lyrics, None);
    }

    #[test]
    fn issued_queues_require_the_requested_playable_occurrence() {
        let seed = issued_track(json!({"videoId":"abcdefghijk", "playlistId":"OLAKissued"}));
        let mut unavailable = row("abcdefghijk", true);
        unavailable["playlistPanelVideoRenderer"]["unplayableText"] =
            json!({"simpleText":"Unavailable"});
        for rows in [
            json!([row("lmnopqrstuv", true)]),
            json!([unavailable, row("lmnopqrstuv", true)]),
        ] {
            let error = parse_requested_watch(&watch_response(rows), &seed, WatchMode::Issued)
                .err()
                .unwrap();
            assert!(
                error
                    .to_string()
                    .contains("did not include the requested song")
            );
        }
        let watch = parse_requested_watch(
            &watch_response(json!([row("lmnopqrstuv", false), row("abcdefghijk", true)])),
            &seed,
            WatchMode::Issued,
        )
        .unwrap();
        assert_eq!(watch.current_index, Some(1));
        assert_eq!(watch.current.unwrap().id, "abcdefghijk");
    }

    #[test]
    fn current_episode_keeps_its_detail_metadata_without_copying_to_other_rows() {
        let mut seed = track("abcdefghijk");
        seed.artist = "The show".into();
        seed.details.episode = Some(Box::new(EpisodeContext {
            show_id: Some("MPSPPLshow".into()),
            description: "Complete episode description".into(),
            subtitle: "Yesterday".into(),
            duration_text: "2 hr 32 min".into(),
            watch_params: Some("issued-params".into()),
            ..Default::default()
        }));
        let mut episode_row = row("lmnopqrstuv", false);
        episode_row["playlistPanelVideoRenderer"]["navigationEndpoint"]["watchEndpoint"] = json!({
            "videoId":"lmnopqrstuv", "params":"other-params",
            "watchEndpointMusicSupportedConfigs":{"watchEndpointMusicConfig":{"musicVideoType":PODCAST_EPISODE}}
        });
        let response = watch_response(json!([
            row("abcdefghijk", false),
            episode_row,
            row("abcdefghijk", true)
        ]));
        let watch = parse_requested_watch(&response, &seed, WatchMode::Details).unwrap();
        assert_eq!(watch.current_index, Some(2));
        assert_eq!(watch.queue.len(), 3);
        let current = watch.current.unwrap();
        assert_eq!(current.details.episode, seed.details.episode);
        assert_eq!(current.artist, "The show");
        assert_eq!(current.duration, Some(207));
        assert_eq!(current.details.rating, Some(Rating::Like));
        assert!(watch.queue[0].details.episode.is_none());
        let other = watch.queue[1].details.episode.as_ref().unwrap();
        assert!(
            other.show_id.is_none() && other.description.is_empty() && other.watch_params.is_none()
        );
        let mismatch = watch_response(json!([row("lmnopqrstuv", true)]));
        assert!(parse_watch(&mismatch, Some(&seed), json!({}), None, WatchMode::Details).is_err());
    }

    #[test]
    fn the_mix_after_a_playlist_arrives_with_its_filters_and_continues() {
        let mut response = watch_response(json!([
            row("abcdefghijk", false),
            row("lmnopqrstuv", false)
        ]));
        let queue = &mut response["contents"]["singleColumnMusicWatchNextResultsRenderer"]["tabbedRenderer"]
            ["watchNextTabbedResultsRenderer"]["tabs"][1]["tabRenderer"]["content"]["musicQueueRenderer"];
        queue["content"]["playlistPanelRenderer"]["continuations"] =
            json!([{"nextRadioContinuationData":{"continuation":"more"}}]);
        queue["subHeaderChipCloud"] = json!({"chipCloudRenderer":{"chips":[{"chipCloudChipRenderer":{
            "text":{"runs":[{"text":"Popular"}]},
            "navigationEndpoint":{"queueUpdateCommand":{
                "queueUpdateSection":"QUEUE_UPDATE_SECTION_QUEUE",
                "fetchContentsCommand":{"watchEndpoint":{"playlistId":"RDATpPLalbum","params":"ggU4Q2hK%3D"}}
            }}
        }}]}});

        let first = WatchContinuation::after_playlist("PLalbum", None);
        assert_eq!(first.request["playlistId"], "RDAMPLPLalbum");
        let page = parse_watch_more(&response, &first).unwrap();
        let songs: Vec<_> = page.queue.iter().map(|track| track.id.as_str()).collect();
        assert_eq!(songs, ["abcdefghijk", "lmnopqrstuv"]);
        assert_eq!(page.chips[0].label, "Popular");

        let next = page.continuation.unwrap();
        assert_eq!(next.token(), "more");
        let response = json!({"continuationContents":{"playlistPanelContinuation":{
            "contents":[row("vwxyzABCDEF", false)]
        }}});
        assert_eq!(
            parse_watch_more(&response, &next).unwrap().queue[0].id,
            "vwxyzABCDEF"
        );
    }

    #[test]
    fn continuation_preserves_order_duplicates_and_request_context() {
        let mut response = watch_response(json!([row("abcdefghijk", true)]));
        let panel = response.pointer_mut("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs/1/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer").unwrap();
        panel["continuations"] =
            json!([{"nextRadioContinuationData":{"continuation":"first-token"}}]);
        let watch =
            parse_requested_watch(&response, &track("abcdefghijk").mix(), WatchMode::Issued)
                .unwrap();
        let continuation = watch.continuation.unwrap();
        assert_eq!(continuation.token(), "first-token");
        assert_eq!(continuation.request["playlistId"], "RDAMVMabcdefghijk");
        assert_eq!(continuation.request["params"], "wAEB");

        let mut unavailable = row("lmnopqrstuv", false);
        unavailable["playlistPanelVideoRenderer"]["unplayableText"] =
            json!({"simpleText":"Unavailable"});
        let response = json!({"continuationContents":{"playlistPanelContinuation":{
            "contents":[row("abcdefghijk",true),row("abcdefghijk",false),unavailable.clone(),
                {"playlistPanelVideoWrapperRenderer":{"primaryRenderer":row("vwxyzABCDEF",false)}}],
            "continuations":[{"nextRadioContinuationData":{"continuation":"second-token"}}]
        }}});
        let page = parse_watch_more(&response, &continuation).unwrap();
        assert_eq!(
            page.queue
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            ["abcdefghijk", "abcdefghijk", "vwxyzABCDEF"]
        );
        assert!(
            page.queue
                .iter()
                .all(|track| track.details.rating.is_none() && track.details.add_library.is_none())
        );
        let next = page.continuation.unwrap();
        assert_eq!(next.request["continuation"], "second-token");
        assert_eq!(
            next.request["playlistId"],
            continuation.request["playlistId"]
        );
        assert_eq!(next.request["params"], continuation.request["params"]);
        let terminal = parse_watch_more(&json!({"continuationContents":{"playlistPanelContinuation":{
            "contents":[], "continuations":[{"nextRadioContinuationData":{"continuation":"unusable"}}]
        }}}), &next).unwrap();
        assert!(terminal.queue.is_empty() && terminal.continuation.is_none());
        // A playlist can hold a run of removed or blocked songs; the rest of it still loads.
        let blocked = parse_watch_more(
            &json!({"continuationContents":{"playlistPanelContinuation":{
                "contents":[unavailable],
                "continuations":[{"nextContinuationData":{"continuation":"third-token"}}]
            }}}),
            &next,
        )
        .unwrap();
        assert!(blocked.queue.is_empty());
        assert_eq!(
            blocked.continuation.unwrap().request["continuation"],
            "third-token"
        );
        assert!(parse_watch_more(&json!({}), &next).is_err());
    }

    #[test]
    fn continuation_rejects_another_account_snapshot_before_requesting() {
        let session: Session = serde_json::from_value(json!({
            "cookie":"SAPISID=invented", "playback_cookie":"", "authuser":"0",
            "delegated_session_id":null, "data_sync_id":"synthetic-user||",
            // Invalid headers also keep a regression from issuing any network request.
            "client_version":"invalid\nclient"
        }))
        .unwrap();
        let current = Arc::new(session.clone());
        let catalog = Catalog::with_session(Some(current)).unwrap();
        for expected in [None, Some(Arc::new(session))] {
            let continuation = WatchContinuation {
                request: watch_request(&track("abcdefghijk").mix(), WatchMode::Issued).unwrap(),
                session: expected,
            };
            let error = catalog.watch_more(&continuation).err().unwrap();
            assert!(error.to_string().contains("account changed"));
        }
    }

    #[test]
    fn selected_counterpart_keeps_its_media_pair() {
        let mut song_row = row("abcdefghijk", false);
        song_row["playlistPanelVideoRenderer"]["navigationEndpoint"]["watchEndpoint"] = json!({
            "videoId": "abcdefghijk",
            "watchEndpointMusicSupportedConfigs": {
                "watchEndpointMusicConfig": { "musicVideoType": "MUSIC_VIDEO_TYPE_ATV" }
            }
        });
        let mut video_row = row("vwxyzABCDEF", true);
        video_row["playlistPanelVideoRenderer"]["navigationEndpoint"]["watchEndpoint"] = json!({
            "videoId": "vwxyzABCDEF",
            "watchEndpointMusicSupportedConfigs": {
                "watchEndpointMusicConfig": { "musicVideoType": "MUSIC_VIDEO_TYPE_OMV" }
            }
        });
        let response = watch_response(json!([{
            "playlistPanelVideoWrapperRenderer": {
                "primaryRenderer": song_row,
                "counterpart": [{ "counterpartRenderer": video_row }]
            }
        }]));
        let mut watch =
            parse_requested_watch(&response, &track("vwxyzABCDEF"), WatchMode::Details).unwrap();
        assert_eq!(watch.current_index, Some(0));
        assert_eq!(watch.queue[0].id, "vwxyzABCDEF");
        let pair = watch.queue[0]
            .details
            .pair
            .as_deref()
            .expect("selected counterpart should preserve its media pair");
        assert_eq!(pair.song.id, "abcdefghijk");
        assert_eq!(pair.video.id, "vwxyzABCDEF");
        assert_eq!(
            watch
                .current
                .as_ref()
                .and_then(|t| t.details.pair.as_deref()),
            Some(pair)
        );
        // Switching back to Song works directly on the parsed queue row.
        watch.queue[0].switch_version(false);
        assert_eq!(watch.queue[0].id, "abcdefghijk");
    }

    #[test]
    fn empty_watch_responses_are_reported() {
        assert!(
            parse_requested_watch(&json!({}), &track("abcdefghijk"), WatchMode::Details).is_err()
        );
    }

    #[test]
    #[ignore = "uses the public YouTube Music next and lyrics endpoints"]
    fn live_public_watch() {
        let catalog = Catalog::new().unwrap();
        let watch = catalog
            .watch(&track("dQw4w9WgXcQ"), WatchMode::Details)
            .unwrap();
        assert_eq!(
            watch.current.as_ref().map(|track| track.id.as_str()),
            Some("dQw4w9WgXcQ")
        );
        if let Some(id) = watch.lyrics {
            // Parsing rejects empty lyrics, timed or plain.
            catalog.lyrics(&id).unwrap();
        }
    }

    #[test]
    #[ignore = "reads public issued playback destinations without playback or an account"]
    fn live_public_issued_click_queues() {
        let catalog = Catalog::new().unwrap();
        let playlist = catalog
            .browse(&BrowseLink::new("VLPL979721712CED57BB", "Public songs"))
            .unwrap();
        let songs = catalog
            .search_filtered(
                "Khruangbin",
                crate::search::SearchFilter::Songs,
                crate::search::SearchScope::Catalog,
            )
            .unwrap();
        let videos = catalog
            .search_filtered(
                "Rick Astley Never Gonna Give You Up",
                crate::search::SearchFilter::Videos,
                crate::search::SearchScope::Catalog,
            )
            .unwrap();
        let examples = [
            ("Playlist song", playlist),
            ("Search song", songs),
            ("Search video", videos),
        ]
        .map(|(name, page)| {
            let seed = page
                .tracks()
                .into_iter()
                .find(|track| track.details.watch.is_some())
                .expect("Public song or video row must retain its issued destination");
            (name, seed)
        });
        for (name, seed) in examples {
            let watch = catalog.watch(&seed, WatchMode::Issued).unwrap();
            assert_eq!(
                watch.current.as_ref().map(|track| track.id.as_str()),
                Some(seed.id.as_str())
            );
            println!(
                "Public {name} issued destination: {} queue rows, continued: {}",
                watch.queue.len(),
                watch.continuation.is_some()
            );
        }
    }

    #[test]
    #[ignore = "reads issued public artist and collection playlist starts without playback or an account"]
    fn live_public_playlist_starts() {
        let catalog = Catalog::new().unwrap();
        let artists = catalog
            .search_filtered(
                "Daft Punk",
                crate::search::SearchFilter::Artists,
                crate::search::SearchScope::Catalog,
            )
            .unwrap();
        let artist = artists
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .find_map(|item| match item {
                crate::catalog::Item::Collection(collection) if collection.id.starts_with("UC") => {
                    Some(collection)
                }
                _ => None,
            })
            .expect("Artist search must provide a real artist page");
        let artist = catalog
            .browse(&BrowseLink::new(artist.id.clone(), artist.title.clone()))
            .unwrap();
        let top_songs = artist
            .shelves
            .iter()
            .find(|shelf| shelf.title == "Top songs")
            .and_then(|shelf| match &shelf.more {
                Some(crate::catalog::ShelfMore::Browse(link)) => Some(link),
                _ => None,
            })
            .expect("Artist Top songs must provide an issued Show all destination");
        let expanded = catalog.browse(top_songs).unwrap();
        assert!(!expanded.tracks().is_empty());
        println!("Public artist Show all: {} rows", expanded.tracks().len());
        let header = artist.header.unwrap();
        assert!(header.subscribed.is_some());
        assert!(!header.subtitle.is_empty());
        for (label, target) in [("Shuffle", header.shuffle), ("Mix", header.mix)] {
            let watch = catalog
                .watch_playlist(&target.expect("Artist must provide an issued playback button"))
                .unwrap();
            assert!(watch.current.is_some() && watch.current_index.is_some());
            println!("Public artist {label}: {} queue rows", watch.queue.len());
        }
        let home = catalog.home().unwrap();
        let target = home
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .find_map(|item| match item {
                crate::catalog::Item::Collection(collection) => collection.details.play.as_ref(),
                _ => None,
            })
            .expect("Home collection must provide an issued play control");
        let watch = catalog.watch_playlist(target).unwrap();
        assert!(watch.current.is_some() && watch.current_index.is_some());
        println!("Public collection play: {} queue rows", watch.queue.len());
    }

    #[test]
    #[ignore = "uses the public YouTube Music radio continuation endpoint"]
    fn live_public_radio_continuation() {
        let catalog = Catalog::new().unwrap();
        let watch = catalog
            .watch(&track("dQw4w9WgXcQ").mix(), WatchMode::Issued)
            .unwrap();
        let first = catalog.watch_more(&watch.continuation.unwrap()).unwrap();
        assert!(!first.queue.is_empty());
        let second = catalog.watch_more(&first.continuation.unwrap()).unwrap();
        assert!(!second.queue.is_empty());
    }

    #[test]
    #[ignore = "uses the public YouTube Music radio and its filters without an account"]
    fn live_public_mix_filter_continues_from_the_playing_song() {
        let catalog = Catalog::new().unwrap();
        let radio = catalog
            .watch(&track("dQw4w9WgXcQ").mix(), WatchMode::Issued)
            .unwrap();
        assert!(radio.chips.first().is_some_and(|chip| chip.selected));
        let playing = radio.queue[3].clone();
        let chip = radio.chips.iter().find(|chip| !chip.selected).unwrap();
        let filtered = catalog.watch_chip(chip, &playing).unwrap();
        assert_eq!(filtered.current.map(|track| track.id), Some(playing.id));
        assert!(filtered.queue.len() > 5 && filtered.continuation.is_some());
    }

    #[test]
    #[ignore = "uses public podcast discovery, episode/show browse and next without an account"]
    fn live_public_podcast_details_and_watch() {
        let catalog = Catalog::new().unwrap();
        let explore = catalog.explore().unwrap();
        let episode = explore
            .tracks()
            .into_iter()
            .find(|track| track.details.episode.is_some())
            .expect("Explore must expose a public episode");
        let page = catalog
            .browse(&BrowseLink::new(format!("MPED{}", episode.id), "Episode"))
            .unwrap();
        let selected = page
            .tracks()
            .pop()
            .expect("Episode header must be playable");
        assert_eq!(selected.id, episode.id);
        let details = selected.details.episode.as_ref().unwrap();
        assert!(!details.duration_text.is_empty() && !page.description.is_empty());
        assert_eq!(details.description, page.description);
        let show_id = details
            .show_id
            .as_ref()
            .expect("Episode must link to its show");
        let show = catalog
            .browse(&BrowseLink::new(show_id, "Podcast"))
            .unwrap();
        assert!(show.tracks().iter().any(|track| {
            track
                .details
                .episode
                .as_ref()
                .and_then(|episode| episode.show_id.as_ref())
                == Some(show_id)
        }));
        if let Some(continuation) = &show.continuation {
            let more = catalog.more(continuation).unwrap();
            let tracks = more.tracks();
            assert!(!tracks.is_empty());
            println!("Podcast show continuation: {} rows", tracks.len());
            assert!(tracks.iter().all(|track| {
                track
                    .details
                    .episode
                    .as_ref()
                    .and_then(|episode| episode.show_id.as_ref())
                    == Some(show_id)
            }));
        }
        let restored: Track =
            serde_json::from_value(serde_json::to_value(&selected).unwrap()).unwrap();
        assert!(
            restored
                .details
                .episode
                .as_ref()
                .unwrap()
                .watch_params
                .is_none()
        );
        let watch = catalog.watch(&restored, WatchMode::Details).unwrap();
        let current = watch.current.unwrap();
        assert_eq!(current.id, episode.id);
        assert_eq!(
            current.details.episode.as_ref().unwrap().show_id.as_ref(),
            Some(show_id)
        );
        assert_eq!(
            current.details.episode.as_ref().unwrap().description,
            page.description
        );
        println!(
            "Podcast browse/detail/restore passed; {} watch queue rows",
            watch.queue.len()
        );
    }
}
