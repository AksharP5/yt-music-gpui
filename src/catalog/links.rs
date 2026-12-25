//! Links to YouTube Music pages, as pasted into search.

use super::{BrowseLink, Catalog, client::ORIGIN, json::valid_browse_id};
use anyhow::Result;
use reqwest::Url;
use serde_json::{Value, json};

/// A link pasted into search. Song and video links are left to search, which finds
/// them by their link.
#[derive(Clone, Debug, PartialEq)]
pub enum PastedLink {
    /// A page's link, rebuilt from its ID or name alone.
    Page(Url),
    /// The words a link to search results looks for.
    Search(String),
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
            && (music || matches!(host, "www.youtube.com" | "youtube.com" | "m.youtube.com"));
        if !trusted {
            return None;
        }
        let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
        let mut page = Url::parse(ORIGIN).ok()?;
        match (segments.next()?, segments.next()) {
            ("playlist", None) => {
                let (_, list) = url.query_pairs().find(|(key, _)| key == "list")?;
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
                let (_, words) = url.query_pairs().find(|(key, _)| key == "q")?;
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

impl Catalog {
    /// Where a page link leads, or nothing when YouTube Music has no such page.
    pub fn resolve_link(&self, page: &Url) -> Result<Option<BrowseLink>> {
        let data = self.request("navigation/resolve_url", json!({"url": page.as_str()}))?;
        Ok(resolved_page(&data))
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
            PastedLink::Search(words) => panic!("{text} searched for {words}"),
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
    fn songs_words_and_other_sites_stay_a_search() {
        for text in [
            "playlist",
            "@jackrhysider",
            "https://music.youtube.com/",
            "https://music.youtube.com/search?q=+",
            "https://www.youtube.com/charts",
            "https://music.youtube.com/watch?v=kTJczUoc26U&list=PLabc",
            "https://youtu.be/kTJczUoc26U",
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
