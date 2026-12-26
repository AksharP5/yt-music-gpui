//! Save destinations returned by YouTube Music, reduced to actions the app owns.

use crate::{
    account::Privacy,
    catalog::{Catalog, Collection, Track, find, text, thumbnail, valid_video_id},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{ops::Range, sync::Arc};

pub(crate) const LIKED_MUSIC_ART: &str =
    "https://www.gstatic.com/youtube/media/ytm/images/pbg/liked-songs-delhi-192.png";

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Destination {
    Playlist(String),
    LikedMusic,
}

#[derive(Clone)]
pub(crate) struct Choice {
    pub target: Destination,
    pub title: String,
    pub byline: String,
    pub thumbnail: Option<String>,
    pub privacy: Option<Privacy>,
    pub pinned: bool,
}

#[derive(Clone)]
pub(crate) struct Empty {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Default)]
pub(crate) struct Choices {
    pub recent_title: Option<String>,
    pub recent: Vec<Choice>,
    pub playlists_title: Option<String>,
    pub destinations: Vec<Choice>,
    pub empty: Option<Empty>,
}

pub(crate) enum ChoiceList<'a> {
    Server(&'a Choices),
    Library {
        playlists: &'a [Collection],
        tracks: &'a [Arc<Track>],
        recent_ids: &'a [String],
    },
}

impl ChoiceList<'_> {
    pub fn recent(&self) -> Vec<Choice> {
        match self {
            Self::Server(choices) => choices.recent.clone(),
            Self::Library {
                playlists,
                recent_ids,
                ..
            } => {
                let mut seen = std::collections::HashSet::new();
                recent_ids
                    .iter()
                    .filter_map(|target| {
                        let target = playlist_id(target).filter(|id| *id != "LM")?;
                        if !seen.insert(target) {
                            return None;
                        }
                        let playlist = playlists.iter().find(|playlist| {
                            playlist.details.editable && playlist_id(&playlist.id) == Some(target)
                        })?;
                        Some(Choice::from(ProvisionalChoice::Playlist(playlist, target)))
                    })
                    .collect()
            }
        }
    }

    pub fn recent_title(&self) -> &str {
        match self {
            Self::Server(choices) => choices.recent_title.as_deref().unwrap_or("Recent"),
            Self::Library { .. } => "Recent",
        }
    }

    pub fn playlists_title(&self) -> &str {
        match self {
            Self::Server(choices) => choices
                .playlists_title
                .as_deref()
                .unwrap_or("All playlists"),
            Self::Library { .. } => "All playlists",
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Server(choices) => choices.destinations.len(),
            Self::Library {
                playlists, tracks, ..
            } => provisional(playlists, tracks).count(),
        }
    }

    pub fn empty_message(&self) -> Option<&Empty> {
        match self {
            Self::Server(choices) => choices.empty.as_ref(),
            Self::Library { .. } => None,
        }
    }

    pub fn index_of(&self, target: &Destination) -> Option<usize> {
        match self {
            Self::Server(choices) => choices
                .destinations
                .iter()
                .position(|choice| &choice.target == target),
            Self::Library {
                playlists, tracks, ..
            } => provisional(playlists, tracks).position(|choice| match (choice, target) {
                (ProvisionalChoice::LikedMusic, Destination::LikedMusic) => true,
                (ProvisionalChoice::Playlist(_, id), Destination::Playlist(target)) => id == target,
                _ => false,
            }),
        }
    }

    pub fn rows(&self, range: Range<usize>) -> Vec<Choice> {
        match self {
            Self::Server(choices) => choices
                .destinations
                .iter()
                .skip(range.start)
                .take(range.len())
                .cloned()
                .collect(),
            Self::Library {
                playlists, tracks, ..
            } => provisional(playlists, tracks)
                .skip(range.start)
                .take(range.len())
                .map(Choice::from)
                .collect(),
        }
    }
}

impl Choices {
    /// Promote playlists the user saved to in this session ahead of lagging server replies.
    /// Returns `true` when the server already leads with the latest local save.
    pub(crate) fn merge_recent_saves(&mut self, recent_saves: &[String]) -> bool {
        let Some(latest) = recent_saves.first() else {
            return false;
        };
        if matches!(
            self.recent.first().map(|choice| &choice.target),
            Some(Destination::Playlist(id)) if id == latest
        ) {
            return true;
        }
        let mut merged = Vec::with_capacity(self.recent.len() + recent_saves.len());
        let mut seen = std::collections::HashSet::new();
        for id in recent_saves {
            let target = Destination::Playlist(id.clone());
            if !seen.insert(target.clone()) {
                continue;
            }
            if let Some(choice) = self
                .recent
                .iter()
                .chain(&self.destinations)
                .find(|choice| choice.target == target)
                .cloned()
            {
                merged.push(choice);
            }
        }
        for choice in std::mem::take(&mut self.recent) {
            if seen.insert(choice.target.clone()) {
                merged.push(choice);
            }
        }
        self.recent = merged;
        false
    }
}

impl Catalog {
    pub(crate) fn playlist_choices(&self, video_ids: &[&str]) -> Result<Choices> {
        ensure!(self.session.is_some(), "Sign in to load your playlists");
        let response = self.request("playlist/get_add_to_playlist", request_body(video_ids)?)?;
        parse(&response, video_ids)
    }
}

fn request_body(video_ids: &[&str]) -> Result<Value> {
    ensure!(
        !video_ids.is_empty() && video_ids.iter().all(|id| valid_video_id(id)),
        "Refresh the songs before choosing a playlist"
    );
    Ok(json!({"videoIds":video_ids,"excludeWatchLater":false}))
}

fn playlist_id(id: &str) -> Option<&str> {
    let id = id.strip_prefix("VL").unwrap_or(id);
    (!id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)))
    .then_some(id)
}

enum ProvisionalChoice<'a> {
    LikedMusic,
    Playlist(&'a Collection, &'a str),
}

impl From<ProvisionalChoice<'_>> for Choice {
    fn from(row: ProvisionalChoice<'_>) -> Self {
        match row {
            ProvisionalChoice::LikedMusic => Self {
                target: Destination::LikedMusic,
                title: "Liked Music".into(),
                byline: String::new(),
                thumbnail: Some(LIKED_MUSIC_ART.into()),
                privacy: None,
                pinned: false,
            },
            ProvisionalChoice::Playlist(playlist, id) => Self {
                target: Destination::Playlist(id.into()),
                title: playlist.title.clone(),
                byline: playlist.subtitle.clone(),
                thumbnail: playlist.thumbnail.clone(),
                privacy: None,
                pinned: false,
            },
        }
    }
}

fn provisional<'a>(
    playlists: &'a [Collection],
    tracks: &[Arc<Track>],
) -> impl Iterator<Item = ProvisionalChoice<'a>> + use<'a> {
    let liked = matches!(tracks, [track] if track.details.episode.is_none())
        .then_some(ProvisionalChoice::LikedMusic);
    liked.into_iter().chain(
        playlists
            .iter()
            .filter(|playlist| playlist.details.editable)
            .filter_map(|playlist| {
                let id = playlist_id(&playlist.id).filter(|id| *id != "LM")?;
                Some(ProvisionalChoice::Playlist(playlist, id))
            }),
    )
}

fn parse_option(row: &Value, video_ids: &[&str]) -> Result<Choice> {
    let row = row["playlistAddToOptionRenderer"]
        .as_object()
        .context("YouTube Music returned an unreadable playlist")?;
    let id = row
        .get("playlistId")
        .and_then(Value::as_str)
        .and_then(playlist_id)
        .context("YouTube Music returned an invalid playlist")?;
    let target = if id == "LM" {
        let [video_id] = video_ids else {
            anyhow::bail!("YouTube Music returned Liked Music for multiple songs")
        };
        let like = &row
            .get("addToPlaylistServiceEndpoint")
            .unwrap_or(&Value::Null)["likeEndpoint"];
        ensure!(
            like["status"] == "LIKE"
                && like.pointer("/target/videoId").and_then(Value::as_str) == Some(*video_id),
            "YouTube Music returned a mismatched Liked Music action"
        );
        Destination::LikedMusic
    } else {
        Destination::Playlist(id.into())
    };
    let title = text(row.get("title").unwrap_or(&Value::Null));
    ensure!(
        !title.is_empty(),
        "YouTube Music returned an unnamed playlist"
    );
    let privacy = row
        .get("privacy")
        .map(|privacy| match privacy.as_str() {
            Some("PRIVATE") => Ok(Privacy::Private),
            Some("PUBLIC") => Ok(Privacy::Public),
            Some("UNLISTED") => Ok(Privacy::Unlisted),
            _ => anyhow::bail!("YouTube Music returned unreadable playlist privacy"),
        })
        .transpose()?;
    Ok(Choice {
        target,
        title,
        byline: text(row.get("shortBylineText").unwrap_or(&Value::Null)),
        thumbnail: row.get("thumbnailRenderer").and_then(thumbnail),
        privacy,
        pinned: row
            .get("additionalIcons")
            .and_then(Value::as_array)
            .is_some_and(|icons| icons.iter().any(|icon| icon["iconType"] == "KEEP")),
    })
}

fn parse_recent_item(item: &Value, video_ids: &[&str]) -> Option<Choice> {
    if item.get("playlistAddToOptionRenderer").is_some() {
        return parse_option(item, video_ids).ok();
    }
    let row = item.get("musicTwoRowItemRenderer")?;
    let endpoint = row
        .get("navigationEndpoint")
        .or_else(|| row.get("serviceEndpoint"))
        .or_else(|| row.get("addToPlaylistServiceEndpoint"))?;
    let target = if let Some(id) = endpoint
        .pointer("/playlistEditEndpoint/playlistId")
        .and_then(Value::as_str)
        .and_then(playlist_id)
        .filter(|id| *id != "LM")
    {
        Destination::Playlist(id.into())
    } else if let Some(like) = endpoint.get("likeEndpoint") {
        let [video_id] = video_ids else {
            return None;
        };
        if like["status"] != "LIKE"
            || like.pointer("/target/videoId").and_then(Value::as_str) != Some(*video_id)
        {
            return None;
        }
        Destination::LikedMusic
    } else {
        let id = endpoint
            .pointer("/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .and_then(playlist_id)
            .filter(|id| *id != "LM")?;
        Destination::Playlist(id.into())
    };
    let title = text(row.get("title").unwrap_or(&Value::Null));
    if title.is_empty() {
        return None;
    }
    Some(Choice {
        target,
        title,
        byline: text(row.get("subtitle").unwrap_or(&Value::Null)),
        thumbnail: row.get("thumbnailRenderer").and_then(thumbnail),
        privacy: None,
        pinned: false,
    })
}

fn parse_recent_shelf(renderer: &Value, video_ids: &[&str]) -> (Option<String>, Vec<Choice>) {
    let Some(shelf) = renderer
        .get("topShelf")
        .and_then(|top| find(top, "musicCarouselShelfRenderer"))
    else {
        return (None, Vec::new());
    };
    let title = shelf
        .pointer("/header/musicCarouselShelfBasicHeaderRenderer/title")
        .map(text)
        .filter(|title| !title.is_empty());
    let mut seen = std::collections::HashSet::new();
    let recent = shelf
        .get("contents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| parse_recent_item(item, video_ids))
        .filter(|choice| seen.insert(choice.target.clone()))
        .collect();
    (title, recent)
}

pub(crate) fn parse(response: &Value, video_ids: &[&str]) -> Result<Choices> {
    let renderer = find(response, "addToPlaylistRenderer")
        .or_else(|| {
            (response.get("playlists").is_some() || response.get("topShelf").is_some())
                .then_some(response)
        })
        .context("YouTube Music did not return playlist choices")?;
    let rows = match renderer.get("playlists") {
        Some(rows) => rows
            .as_array()
            .context("YouTube Music returned unreadable playlist choices")?
            .as_slice(),
        None if renderer.get("topShelf").is_some() && renderer["actions"].is_array() => &[],
        None => anyhow::bail!("YouTube Music did not return playlist choices"),
    };
    let (recent_title, recent) = parse_recent_shelf(renderer, video_ids);
    let playlists_title = renderer
        .get("playlistsTitle")
        .map(text)
        .filter(|title| !title.is_empty());
    let destinations = rows
        .iter()
        .map(|row| parse_option(row, video_ids))
        .collect::<Result<Vec<_>>>()?;
    let empty = if destinations.is_empty() && recent.is_empty() {
        find(&renderer["topShelf"], "messageRenderer").map(|message| Empty {
            title: text(&message["text"]),
            detail: text(&message["subtext"]["messageSubtextRenderer"]["text"]),
        })
    } else {
        None
    };
    Ok(Choices {
        recent_title,
        recent,
        playlists_title,
        destinations,
        empty,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response() -> Value {
        json!({"contents":[{"addToPlaylistRenderer":{
            "playlists":[{"playlistAddToOptionRenderer":{
                "playlistId":"LM", "title":{"runs":[{"text":"Liked Music"}]},
                "shortBylineText":{"simpleText":"4 songs"},
                "thumbnailRenderer":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":LIKED_MUSIC_ART}]}}},
                "additionalIcons":[{"iconType":"KEEP"}],
                "addToPlaylistServiceEndpoint":{"likeEndpoint":{"status":"LIKE","target":{"videoId":"abcdefghijk"}}}
            }}]
        }}]})
    }

    #[test]
    fn requests_preserve_the_selected_songs_and_include_watch_later() {
        let ids = ["abcdefghijk", "lmnopqrstuv", "abcdefghijk"];
        assert_eq!(
            request_body(&ids).unwrap(),
            json!({
                "videoIds":["abcdefghijk","lmnopqrstuv","abcdefghijk"],"excludeWatchLater":false
            })
        );
        assert!(request_body(&[]).is_err());
        assert!(request_body(&["abcdefghijk", "invalid"]).is_err());
    }

    #[test]
    fn provisional_liked_music_is_only_for_one_song_and_has_no_invented_count() {
        let song: Track = serde_json::from_value(json!({
            "id":"abcdefghijk", "title":"A song", "artist":"An artist"
        }))
        .unwrap();
        let mut song = Arc::new(song);
        let choice = Choice::from(
            provisional(&[], std::slice::from_ref(&song))
                .next()
                .unwrap(),
        );
        assert_eq!(choice.target, Destination::LikedMusic);
        assert!(choice.byline.is_empty());
        assert!(!choice.pinned);
        assert!(
            provisional(&[], &[song.clone(), song.clone()])
                .next()
                .is_none()
        );
        Arc::make_mut(&mut song).details.episode = Some(Box::default());
        assert!(provisional(&[], &[song]).next().is_none());
    }

    #[test]
    fn provisional_ranges_count_only_editable_destinations() {
        let playlist = |id: &str, editable| Collection {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            thumbnail: None,
            details: crate::catalog::CollectionDetails {
                editable,
                ..Default::default()
            },
        };
        let playlists = [
            playlist("VLfirst", true),
            playlist("VLnot-editable", false),
            playlist("VL/invalid", true),
            playlist("VLLM", true),
            playlist("VLlast", true),
        ];
        let choices = ChoiceList::Library {
            playlists: &playlists,
            tracks: &[],
            recent_ids: &["last".into(), "not-editable".into(), "last".into()],
        };
        assert_eq!(choices.len(), 2);
        let rows = choices.rows(1..3);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, Destination::Playlist("last".into()));
        let recent = choices.recent();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].target, Destination::Playlist("last".into()));
    }

    #[test]
    fn parses_recent_top_shelf_and_promotes_local_saves_ahead_of_stale_replies() {
        let ids = ["abcdefghijk"];
        let mut response = response();
        response["contents"][0]["addToPlaylistRenderer"]["topShelf"] = json!({
            "musicCarouselShelfRenderer": {
                "header": {"musicCarouselShelfBasicHeaderRenderer": {"title": {"runs": [{"text": "Recent"}]}}},
                "contents": [
                    {"musicTwoRowItemRenderer": {
                        "title": {"runs": [{"text": "new fye"}]},
                        "subtitle": {"runs": [{"text": "2,538 songs"}]},
                        "navigationEndpoint": {"playlistEditEndpoint": {"playlistId": "PLnewfye"}}
                    }},
                    {"musicTwoRowItemRenderer": {
                        "title": {"runs": [{"text": "boogie"}]},
                        "subtitle": {"runs": [{"text": "122 songs"}]},
                        "navigationEndpoint": {"playlistEditEndpoint": {"playlistId": "PLboogie"}}
                    }}
                ]
            }
        });
        response["contents"][0]["addToPlaylistRenderer"]["playlists"]
            .as_array_mut()
            .unwrap()
            .push(json!({"playlistAddToOptionRenderer": {
                "playlistId": "PLbapa", "title": {"simpleText": "bapa"},
                "shortBylineText": {"simpleText": "30 tracks"}
            }}));
        let mut choices = parse(&response, &ids).unwrap();
        assert_eq!(choices.recent_title.as_deref(), Some("Recent"));
        assert_eq!(
            choices
                .recent
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            vec!["new fye", "boogie"]
        );

        // Saving locally to "bapa" (not yet in stale server topShelf) promotes it to #1.
        assert!(!choices.merge_recent_saves(&["PLbapa".into(), "PLboogie".into()]));
        assert_eq!(
            choices
                .recent
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            vec!["bapa", "boogie", "new fye"]
        );

        // Once the server leads with the latest save, merge reports caught up.
        let mut caught_up = parse(&response, &ids).unwrap();
        assert!(caught_up.merge_recent_saves(&["PLnewfye".into()]));
    }

    #[test]
    fn parses_liked_music_and_typed_playlists_without_storing_endpoints() {
        let ids = ["abcdefghijk"];
        let mut response = response();
        response["contents"][0]["addToPlaylistRenderer"]["playlists"]
            .as_array_mut().unwrap().push(json!({"playlistAddToOptionRenderer":{
                "playlistId":"PLsynthetic", "title":{"simpleText":"Road trip"},
                "shortBylineText":{"simpleText":"8 songs"}, "privacy":"PRIVATE",
                "addToPlaylistServiceEndpoint":{"playlistEditEndpoint":{"playlistId":"PLsynthetic","actions":[{"action":"ACTION_ADD_VIDEO","addedVideoId":"abcdefghijk"}]}}
            }}));
        let choices = parse(&response, &ids).unwrap();
        assert_eq!(choices.destinations.len(), 2);
        assert_eq!(choices.destinations[0].target, Destination::LikedMusic);
        assert_eq!(choices.destinations[0].byline, "4 songs");
        assert!(choices.destinations[0].pinned);
        assert_eq!(
            choices.destinations[0].thumbnail.as_deref(),
            Some(LIKED_MUSIC_ART)
        );
        assert_eq!(
            choices.destinations[1].target,
            Destination::Playlist("PLsynthetic".into())
        );
        assert!(choices.destinations[1].privacy == Some(Privacy::Private));
        let minimal = parse(
            &json!({"playlists":[{"playlistAddToOptionRenderer":{
                "playlistId":"PLminimal", "title":{"simpleText":"Another playlist"}
            }}]}),
            &ids,
        )
        .unwrap();
        assert_eq!(
            minimal.destinations[0].target,
            Destination::Playlist("PLminimal".into())
        );
        let empty = parse(&json!({"topShelf":{"messageRenderer":{
            "text":{"simpleText":"No playlists yet"},
            "subtext":{"messageSubtextRenderer":{"text":{"simpleText":"Your playlists appear here"}}}
        }},"actions":[]}), &ids).unwrap();
        assert!(empty.destinations.is_empty());
        assert_eq!(empty.empty.unwrap().title, "No playlists yet");
    }

    #[test]
    fn rejects_mismatched_liked_music_and_unreadable_responses() {
        for endpoint in [
            json!({"likeEndpoint":{"status":"INDIFFERENT","target":{"videoId":"abcdefghijk"}}}),
            json!({"likeEndpoint":{"status":"LIKE","target":{"videoId":"lmnopqrstuv"}}}),
            json!({}),
        ] {
            let mut response = response();
            response["contents"][0]["addToPlaylistRenderer"]["playlists"][0]["playlistAddToOptionRenderer"]
                ["addToPlaylistServiceEndpoint"] = endpoint;
            assert!(parse(&response, &["abcdefghijk"]).is_err());
        }
        assert!(parse(&response(), &["abcdefghijk", "lmnopqrstuv"]).is_err());
        assert!(parse(&json!({}), &["abcdefghijk"]).is_err());
        assert!(parse(&json!({"playlists":[{}]}), &["abcdefghijk"]).is_err());
    }
}
