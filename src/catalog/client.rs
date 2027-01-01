use super::{
    Location,
    browse::{parse_browse_page, parse_page},
    home::{chart_choices, parse_home},
    items::owned_continuation,
    json::{entries, secondary_sections},
    playlist::{parse_playlist_suggestions, playlist_metadata_visible, playlist_order_visible},
    podcast::{apply_episode_page, associate_show},
    types::{
        Account, ArtistRecommendations, BrowseLink, Continuation, Item, Page, PlaylistSuggestions,
        Track,
    },
};
use crate::auth::{self, Session};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::HeaderValue,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Read,
    sync::{
        Arc, LazyLock, OnceLock, PoisonError, RwLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(crate) const ORIGIN: &str = "https://music.youtube.com";
pub(crate) const SUGGESTIONS_ENDPOINT: &str = "music/get_search_suggestions";
/// Starts a chosen song. Settings that filter what YouTube lists never apply to it.
pub(crate) const PLAYER_ENDPOINT: &str = "player";
pub(super) const CLIENT_VERSION: &str = "1.20261014.01.00";
pub(super) const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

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

/// The Settings choices that change what YouTube lists, for every catalog read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ContentSettings {
    pub(crate) restricted: bool,
    /// The country YouTube lists music for, instead of the account's or the IP address's.
    pub(crate) location: Option<Location>,
}

static CONTENT_SETTINGS: RwLock<ContentSettings> = RwLock::new(ContentSettings {
    restricted: false,
    location: None,
});

/// Applies to catalogs made from now on. The caller drops pages read with the old settings.
pub(crate) fn set_content_settings(settings: ContentSettings) {
    *CONTENT_SETTINGS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = settings;
}

pub(crate) fn content_settings() -> ContentSettings {
    *CONTENT_SETTINGS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

static LOCAL_TIMEZONE: OnceLock<Option<String>> = OnceLock::new();

pub(super) fn local_timezone() -> Option<&'static str> {
    LOCAL_TIMEZONE
        .get_or_init(|| iana_time_zone::get_timezone().ok())
        .as_deref()
}

// Share only transport; account and continuation authority belongs to each request.
static CLIENT: LazyLock<Result<Client, String>> = LazyLock::new(page_client);

/// Asks again for late replies. Its own connection still works when the shared one is silently dead.
static SECOND_CLIENT: LazyLock<Result<Client, String>> = LazyLock::new(page_client);

fn page_client() -> Result<Client, String> {
    client_builder()
        .user_agent(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36",
        )
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("{error:#}"))
}

/// How long replies of one kind usually take, to tell when one is late.
pub(crate) struct Replies {
    /// No reply is late before this.
    pub(crate) least: Duration,
    /// Milliseconds until recent replies began, so a slow connection isn't asked twice.
    usual: AtomicU64,
}

impl Replies {
    pub(crate) const fn new(least: Duration) -> Self {
        Self {
            least,
            usual: AtomicU64::new(0),
        }
    }

    fn late(&self) -> Duration {
        self.least
            .max(Duration::from_millis(self.usual.load(Ordering::Relaxed)) * 2)
    }

    fn began(&self, waited: Duration) {
        let waited = waited.min(self.least * 2).as_millis() as u64;
        let usual = self.usual.load(Ordering::Relaxed);
        self.usual
            .store((usual * 3 + waited) / 4, Ordering::Relaxed);
    }
}

/// YouTube holds some pages, Home most often, for about 3 s. A second request usually gets
/// them in the normal time.
static PAGES: Replies = Replies::new(Duration::from_millis(700));

/// Sends a request that changes nothing, asks again if the reply is late, and returns the
/// first reply.
pub(crate) fn send_read(request: RequestBuilder, usual: &Replies) -> Result<Response> {
    let (client, request) = request.build_split();
    let request = request?;
    let Some(again) = request.try_clone() else {
        return Ok(client.execute(request)?);
    };
    let (replies, reply) = mpsc::channel();
    let send = |client: Client, request| {
        let replies = replies.clone();
        std::thread::spawn(move || {
            let sent = Instant::now();
            let response = client.execute(request);
            let _ = replies.send((response, sent.elapsed()));
        });
    };
    send(client, request);
    let (response, waited) = match reply.recv_timeout(usual.late()) {
        Ok(first) => first,
        Err(_) => {
            if let Ok(second) = SECOND_CLIENT.as_ref() {
                send(second.clone(), again);
            }
            drop(replies);
            let first = reply.recv()?;
            if first.0.is_ok() {
                first
            } else {
                reply.recv().unwrap_or(first)
            }
        }
    };
    let response = response.map_err(reqwest::Error::without_url)?;
    usual.began(waited);
    Ok(response)
}

/// Shared blocking HTTP client for YouTube Music hosts.
pub(crate) fn shared_client() -> Result<&'static Client> {
    CLIENT.as_ref().map_err(|error| anyhow::anyhow!("{error}"))
}

/// A Wi-Fi sign-in page or a server error can answer while music is still unreachable.
pub(super) fn answers(client: &Client, origin: &str) -> bool {
    client
        .get(format!("{origin}/generate_204"))
        .send()
        .is_ok_and(|reply| reply.status() == reqwest::StatusCode::NO_CONTENT)
}

/// Opens the shared connection again if it closed, so the next read doesn't wait for it.
pub(crate) fn warm_up() {
    if let Ok(client) = CLIENT.as_ref() {
        answers(client, ORIGIN);
    }
}

/// Whether YouTube Music can be reached now. Each check opens its own connection, as the
/// shared one can be silently dead.
pub(crate) fn reachable() -> bool {
    Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .is_ok_and(|client| answers(&client, ORIGIN))
}

#[derive(Clone)]
pub struct Catalog {
    pub(crate) client: Client,
    pub(crate) session: Option<Arc<Session>>,
    pub(crate) content: ContentSettings,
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
        Ok(Self {
            session,
            client,
            content: content_settings(),
        })
    }

    pub fn for_session(&self, session: Option<Arc<Session>>) -> Self {
        Self {
            client: self.client.clone(),
            session,
            content: content_settings(),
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

    #[cfg(ytm_perf)]
    pub fn home_from_perf_fixture() -> Option<Result<Page>> {
        let path = std::env::var_os("YTM_PERF_HOME")?;
        Some((|| {
            let data: Value = serde_json::from_slice(&std::fs::read(path)?)?;
            let mut page = parse_home(&data, "Home")?;
            page.continuation = data
                .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
                .and_then(owned_continuation);
            Ok(page)
        })())
    }

    pub fn home(&self) -> Result<Page> {
        // bin/check-performance measures startup against a fixed Home response.
        #[cfg(ytm_perf)]
        if let Some(result) = Self::home_from_perf_fixture() {
            return result;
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
    ) -> Result<Vec<Arc<Track>>> {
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
            .chain(sorts.filter_map(|sort| sort.reload.as_mut()))
            .peekable();
        if tokens.peek().is_some() {
            let visitor = page_visitor(response, previous)?;
            for continuation in tokens {
                continuation.session = self.session.clone();
                continuation.visitor = visitor.clone();
            }
        }
        if let Some(header) = page.header.as_mut() {
            header.recommendations = header.recommendations.take().and_then(|mut toggle| {
                toggle.visitor = page_visitor(response, previous).ok()?;
                toggle.session = self.session.clone();
                Some(toggle)
            });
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
        if self.session.is_none() {
            for item in page.shelves.iter_mut().flat_map(|shelf| &mut shelf.items) {
                if let Item::Track(track) = item {
                    track.prefer_credited_song();
                }
            }
        }
        Ok(page)
    }

    /// Hides an artist from this visitor's or account's recommendations, or brings it
    /// back, once YouTube confirms the change.
    pub fn hide_artist(&self, toggle: &ArtistRecommendations, hide: bool) -> Result<()> {
        confirm_feedback(&self.read(self.hide_artist_request(toggle, hide)?)?)
    }

    pub(super) fn hide_artist_request(
        &self,
        toggle: &ArtistRecommendations,
        hide: bool,
    ) -> Result<RequestBuilder> {
        ensure!(
            match (toggle.session.as_ref(), self.session.as_ref()) {
                (None, None) => true,
                (Some(page), Some(current)) => Arc::ptr_eq(page, current),
                _ => false,
            },
            "The account changed. Open the artist again."
        );
        let body = json!({"feedbackTokens": [toggle.token(hide)]});
        self.visitor_request("feedback", body, toggle.visitor.as_ref())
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
        let request = self.page_request(endpoint, body, continuation)?;
        // Edits come through here too, and must never be sent twice.
        if matches!(endpoint, "browse" | "search" | "next" | "music/get_queue") {
            self.finish_read(send_read(request, &PAGES))
        } else {
            self.read(request)
        }
    }

    fn read(&self, request: RequestBuilder) -> Result<Value> {
        self.finish_read(request.send().map_err(|error| error.without_url().into()))
    }

    fn finish_read(&self, response: Result<Response>) -> Result<Value> {
        let response = response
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

    pub(super) fn page_request(
        &self,
        endpoint: &str,
        body: Value,
        continuation: Option<&Continuation>,
    ) -> Result<RequestBuilder> {
        if let Some(continuation) = continuation {
            continuation.require_session(self.session.as_ref())?;
        }
        let visitor = continuation
            .and_then(|continuation| continuation.visitor.as_ref())
            .or_else(|| GUEST_VISITOR.get().filter(|_| self.session.is_none()));
        self.visitor_request(endpoint, body, visitor)
    }

    fn visitor_request(
        &self,
        endpoint: &str,
        mut body: Value,
        visitor: Option<&HeaderValue>,
    ) -> Result<RequestBuilder> {
        // Parsers read English text, so hl stays fixed. Without a chosen location or an
        // account's country, YouTube picks the country from the IP address, as the website
        // does for guests.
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
        let country = match self.content.location {
            Some(location) => Some(location.code),
            None => session
                .as_ref()
                .and_then(|session| session.country.as_deref()),
        };
        if let Some(country) = country {
            body["context"]["client"]["gl"] = json!(country);
        }
        if let Some(session) = session.as_ref() {
            body["context"]["client"]["clientVersion"] = json!(session.client_version);
            if let Some(delegated) = &session.delegated_session_id {
                body["context"]["user"]["onBehalfOfUser"] = json!(delegated);
            }
        }
        if self.content.restricted && endpoint != PLAYER_ENDPOINT {
            body["context"]["user"]["enableSafetyMode"] = json!(true);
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
        let request = match visitor {
            Some(visitor) => request.header("X-Goog-Visitor-Id", visitor),
            None => request,
        };
        let request = match session.as_ref() {
            Some(session) => session.apply(request)?,
            None => request,
        };
        let request = if endpoint == SUGGESTIONS_ENDPOINT {
            request.timeout(Duration::from_secs(4))
        } else {
            request
        };
        Ok(request)
    }
}

pub(super) fn collect_collection_tracks(
    page: Page,
    signed_in: impl Fn() -> bool,
    mut more: impl FnMut(&Continuation) -> Result<Page>,
) -> Result<Vec<Arc<Track>>> {
    let mut tracks: Vec<_> = page.playable_tracks().cloned().collect();
    let mut continuation = page.continuation;
    let mut seen = HashSet::new();
    while let Some(next) = continuation {
        ensure!(signed_in(), "Signed out while the collection was loading.");
        ensure!(
            seen.insert(next.token().to_owned()),
            "YouTube Music repeated a collection page. Open the collection again to retry."
        );
        let page = more(&next)?;
        tracks.extend(page.playable_tracks().cloned());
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

/// Whether the same request may succeed when sent again: it never reached the server, the reply
/// broke off, or the server was too busy to answer.
pub(crate) fn temporary_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        // A reply that breaks off fails its read with an IO error around reqwest's own.
        let broke_off = cause
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            .is_some_and(|inner| inner.is::<reqwest::Error>());
        broke_off
            || cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
                error.status().map_or_else(
                    || !error.is_builder() && !error.is_decode(),
                    |status| status.is_server_error() || matches!(status.as_u16(), 408 | 429),
                )
            })
    })
}

/// Whether YouTube processed every feedback token it was sent.
pub(crate) fn confirm_feedback(response: &Value) -> Result<()> {
    let feedback = response["feedbackResponses"]
        .as_array()
        .context("YouTube did not confirm the change. Refresh and try again.")?;
    ensure!(
        !feedback.is_empty() && feedback.iter().all(|v| v["isProcessed"] == true),
        "YouTube rejected the change. Refresh and try again."
    );
    Ok(())
}

pub(super) fn remember_guest_visitor(response: &Value) {
    if GUEST_VISITOR.get().is_none()
        && let Ok(Some(visitor)) = page_visitor(response, None)
    {
        let _ = GUEST_VISITOR.set(visitor);
    }
}

pub(super) fn page_visitor(
    response: &Value,
    previous: Option<&Continuation>,
) -> Result<Option<HeaderValue>> {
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
