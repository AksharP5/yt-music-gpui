//! Links to YouTube Music pages, as pasted into search or passed by another app.

use super::{
    BrowseLink, Catalog, PlaylistTarget, Track,
    client::ORIGIN,
    json::{valid_browse_id, valid_video_id},
};
use anyhow::{Context as _, Result};
use reqwest::Url;
use serde_json::{Value, json};

/// A link pasted into search or passed by another app.
#[derive(Clone, Debug, PartialEq)]
pub enum PastedLink {
    /// A page's link, rebuilt from its ID or name alone.
    Page(Url),
    /// The words a link to search results looks for.
    Search(String),
    /// A song or video, and the second it was shared to start at.
    Song {
        video_id: String,
        start: Option<f64>,
    },
    /// A song or video in the playlist it was shared from.
    Queue(PlaylistTarget),
}

impl PastedLink {
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text.trim()).ok()?;
        let host = url.host_str()?;
        let music = host == "music.youtube.com";
        let trusted = url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && (music
                || matches!(
                    host,
                    "www.youtube.com" | "youtube.com" | "m.youtube.com" | "youtu.be"
                ));
        if !trusted {
            return None;
        }
        let parameter = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
        };
        let play = |video_id: &str| {
            if !valid_video_id(video_id) {
                return None;
            }
            let in_playlist = parameter("list").and_then(|list| {
                PlaylistTarget::from_navigation(
                    &json!({"watchEndpoint": {"videoId": video_id, "playlistId": list}}),
                )
            });
            Some(in_playlist.map_or_else(
                || {
                    Self::Song {
                        video_id: video_id.to_owned(),
                        start: parameter("t")
                            .and_then(|start| start_seconds(&start))
                            .map(f64::from),
                    }
                },
                Self::Queue,
            ))
        };
        let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
        let mut page = Url::parse(ORIGIN).ok()?;
        match (segments.next()?, segments.next()) {
            (video_id, None) if host == "youtu.be" => return play(video_id),
            _ if host == "youtu.be" => return None,
            ("watch", None) => return play(&parameter("v")?),
            ("shorts" | "live", Some(video_id)) => return play(video_id),
            ("playlist", None) => {
                let list = parameter("list")?;
                if !valid_browse_id(&list) {
                    return None;
                }
                page.set_path("playlist");
                page.query_pairs_mut().append_pair("list", &list);
            }
            (kind @ ("channel" | "browse" | "podcast"), Some(id)) if valid_browse_id(id) => {
                page.set_path(&format!("{kind}/{id}"));
            }
            (handle, _) if handle.len() > 1 && handle.starts_with('@') => page.set_path(handle),
            ("search", None) if music => {
                let words = parameter("q")?;
                let words = words.trim();
                return (!words.is_empty()).then(|| Self::Search(words.to_owned()));
            }
            (
                "explore" | "charts" | "new_releases" | "moods_and_genres" | "podcasts" | "library"
                | "history",
                _,
            ) if music => page.set_path(url.path()),
            _ => return None,
        }
        Some(Self::Page(page))
    }
}

/// The start a link asks for: plain seconds, or a time such as `1h2m3s`.
fn start_seconds(mut time: &str) -> Option<u32> {
    let mut seconds = 0_u32;
    let mut parsed = false;
    for (unit, length) in [('h', 3600), ('m', 60)] {
        if let Some((count, rest)) = time.split_once(unit) {
            seconds = seconds.checked_add(count.parse::<u32>().ok()?.checked_mul(length)?)?;
            time = rest;
            parsed = true;
        }
    }
    if time.is_empty() {
        return parsed.then_some(seconds);
    }
    let rest = time.strip_suffix('s').unwrap_or(time);
    if rest.is_empty() {
        return None;
    }
    seconds.checked_add(rest.parse().ok()?)
}

impl Catalog {
    /// Where a page link leads, or nothing when YouTube Music has no such page.
    pub fn resolve_link(&self, page: &Url) -> Result<Option<BrowseLink>> {
        let data = self.request("navigation/resolve_url", json!({"url": page.as_str()}))?;
        Ok(resolved_page(&data))
    }

    pub fn resolve_song(&self, video_id: &str) -> Result<Track> {
        let mut song = self
            .watch_target(&json!({"videoId": video_id}).try_into()?)?
            .current
            .context("YouTube Music has no such song")?;
        // Without a playlist, the target it came with brings no lyrics or related songs.
        song.details.watch = None;
        Ok(song)
    }
}

fn resolved_page(data: &Value) -> Option<BrowseLink> {
    let endpoint = data.pointer("/endpoint/browseEndpoint")?;
    // YouTube Music answers an unknown link with Home.
    BrowseLink::from_endpoint(endpoint, "YouTube Music".into())
        .filter(|link| link.id != "FEmusic_home")
}

#[cfg(test)]
mod tests {
    use super::{PastedLink, resolved_page};
    use serde_json::json;

    fn page(text: &str) -> Option<String> {
        match PastedLink::parse(text)? {
            PastedLink::Page(page) => Some(page.into()),
            other => panic!("{text} became {other:?}"),
        }
    }

    #[test]
    fn page_links_from_youtube_and_youtube_music_open_the_same_page() {
        for (pasted, expected) in [
            (
                " https://music.youtube.com/playlist?list=PLabc_-1&si=tracking\n",
                "https://music.youtube.com/playlist?list=PLabc_-1",
            ),
            (
                "https://www.youtube.com/playlist?list=PLabc_-1",
                "https://music.youtube.com/playlist?list=PLabc_-1",
            ),
            (
                "https://m.youtube.com/channel/UC-J-KZfRV8c13fOCkhXdLiQ/videos",
                "https://music.youtube.com/channel/UC-J-KZfRV8c13fOCkhXdLiQ",
            ),
            (
                "https://youtube.com/@jackrhysider/podcasts?app=desktop#top",
                "https://music.youtube.com/@jackrhysider",
            ),
            (
                "https://music.youtube.com/browse/MPREb_tuSfUInIkS4",
                "https://music.youtube.com/browse/MPREb_tuSfUInIkS4",
            ),
            (
                "https://music.youtube.com/podcast/abcdefghijk",
                "https://music.youtube.com/podcast/abcdefghijk",
            ),
            (
                "https://music.youtube.com/charts?si=tracking",
                "https://music.youtube.com/charts",
            ),
            (
                "https://music.youtube.com/library/playlists",
                "https://music.youtube.com/library/playlists",
            ),
        ] {
            assert_eq!(page(pasted).as_deref(), Some(expected), "{pasted}");
        }
    }

    #[test]
    fn a_search_link_looks_for_its_words() {
        assert_eq!(
            PastedLink::parse("https://music.youtube.com/search?q=daft+punk%20live&si=tracking"),
            Some(PastedLink::Search("daft punk live".into()))
        );
    }

    #[test]
    fn a_song_link_plays_its_song() {
        for (pasted, start) in [
            ("https://music.youtube.com/watch?v=kTJczUoc26U&si=x", None),
            (
                "https://www.youtube.com/watch?v=kTJczUoc26U&t=90s",
                Some(90.),
            ),
            ("https://youtu.be/kTJczUoc26U?si=x&t=90", Some(90.)),
            ("https://youtu.be/kTJczUoc26U?t=45s", Some(45.)),
            ("https://youtu.be/kTJczUoc26U?t=0", Some(0.)),
            ("https://youtu.be/kTJczUoc26U?t=0s", Some(0.)),
            ("https://youtu.be/kTJczUoc26U?t=1m30s", Some(90.)),
            ("https://youtu.be/kTJczUoc26U?t=1h2m", Some(3720.)),
            ("https://youtu.be/kTJczUoc26U?t=1h2m3s", Some(3723.)),
            ("https://youtu.be/kTJczUoc26U?t=", None),
            ("https://youtu.be/kTJczUoc26U?t=s", None),
            ("https://youtu.be/kTJczUoc26U?t=ssss", None),
            ("https://youtu.be/kTJczUoc26U?t=30ss", None),
            ("https://youtu.be/kTJczUoc26U?t=1ms", None),
            ("https://youtu.be/kTJczUoc26U?t=4000000000h", None),
            ("https://youtu.be/kTJczUoc26U?t=soon", None),
            (
                "https://www.youtube.com/shorts/kTJczUoc26U?feature=share",
                None,
            ),
            ("https://www.youtube.com/live/kTJczUoc26U?t=90", Some(90.)),
            ("https://youtu.be/kTJczUoc26U?list=../account", None),
        ] {
            let song = PastedLink::Song {
                video_id: "kTJczUoc26U".into(),
                start,
            };
            assert_eq!(PastedLink::parse(pasted), Some(song), "{pasted}");
        }
    }

    #[test]
    fn a_song_shared_from_a_playlist_plays_in_it() {
        let link = "https://www.youtube.com/watch?v=kTJczUoc26U&list=PLabc&index=3";
        let Some(PastedLink::Queue(target)) = PastedLink::parse(link) else {
            panic!("the playlist was dropped");
        };
        assert_eq!(
            target.request(),
            json!({"videoId": "kTJczUoc26U", "playlistId": "PLabc"})
        );
    }

    #[test]
    fn words_broken_links_and_other_sites_stay_a_search() {
        for text in [
            "playlist",
            "@jackrhysider",
            "https://music.youtube.com/",
            "https://music.youtube.com/search?q=+",
            "https://www.youtube.com/charts",
            "https://music.youtube.com/watch?list=PLabc",
            "https://music.youtube.com/watch?v=short",
            "https://www.youtube.com/shorts/",
            "https://youtu.be/",
            "https://youtu.be/playlist?list=PLabc",
            "https://music.youtube.com/playlist",
            "https://music.youtube.com/playlist?list=../account",
            "https://music.youtube.com/browse/a%2Fb",
            "http://music.youtube.com/playlist?list=PLabc",
            "https://user@music.youtube.com/playlist?list=PLabc",
            "https://music.youtube.com:8443/playlist?list=PLabc",
            "https://music.youtube.com.example.com/playlist?list=PLabc",
            "https://example.com/playlist?list=PLabc",
        ] {
            assert_eq!(page(text), None, "{text}");
        }
    }

    #[test]
    fn an_unknown_link_does_not_open_home() {
        let answer = |id: &str| json!({"endpoint": {"browseEndpoint": {"browseId": id}}});
        assert_eq!(
            resolved_page(&answer("MPREb_tuSfUInIkS4")).map(|link| link.id),
            Some("MPREb_tuSfUInIkS4".into())
        );
        assert_eq!(resolved_page(&answer("FEmusic_home")), None);
        assert_eq!(
            resolved_page(&json!({"endpoint": {"urlEndpoint": {}}})),
            None
        );
    }
}
