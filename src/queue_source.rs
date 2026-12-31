use crate::{
    auth::{self, Session},
    catalog::{
        BrowseLink, Catalog, CollectionDetails, Continuation, Page, PlaybackActions,
        PlaylistTarget, Track, WatchTarget, temporary_failure,
    },
    latest_worker::LatestWorker,
    library::Queue,
    search::Search,
    watch::{Watch, WatchContinuation},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone)]
pub enum PageRequest {
    Browse,
    Collection(String),
    Search(Search),
}

impl PageRequest {
    /// Playlists, albums, podcast shows and the library's song lists keep their ID so a
    /// queue started from their page can load the rest after a restart.
    pub fn for_page(id: &str) -> Self {
        if reloadable_browse(id) {
            Self::Collection(id.to_owned())
        } else {
            Self::Browse
        }
    }
}

/// Lists one new like, save, upload or episode adds to at the top.
fn newest_first_browse(id: &str) -> bool {
    matches!(
        id,
        "VLLM" | "VLSE" | "FEmusic_liked_videos" | "FEmusic_library_privately_owned_tracks"
    ) || id.starts_with("MPSP")
}

fn reloadable_browse(id: &str) -> bool {
    newest_first_browse(id)
        || ["VLPL", "VLOLAK5uy", "VLRDCLAK5uy", "MPREb"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PlaybackOrder {
    Original,
    Shuffled,
}

/// Saved queues retain the public browse ID, chosen order and artist action,
/// never issued actions. Actions are refreshed under the current account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct CollectionPlayback {
    id: String,
    pub order: PlaybackOrder,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist_action: Option<ArtistAction>,
    #[serde(skip)]
    actions: Option<CollectionActions>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum ArtistAction {
    Shuffle,
    Mix,
}

impl ArtistAction {
    fn target(self, details: &CollectionDetails) -> Option<Arc<PlaylistTarget>> {
        match self {
            Self::Shuffle => &details.shuffle,
            Self::Mix => &details.mix,
        }
        .clone()
    }

    fn order(self) -> PlaybackOrder {
        match self {
            Self::Shuffle => PlaybackOrder::Shuffled,
            Self::Mix => PlaybackOrder::Original,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum CollectionActions {
    Initial(Arc<PlaylistTarget>),
    Pair(Arc<PlaybackActions>),
}

impl CollectionPlayback {
    pub fn new(id: &str, details: &CollectionDetails, order: PlaybackOrder) -> Option<Self> {
        if id.starts_with("UC") {
            return (order == PlaybackOrder::Shuffled)
                .then(|| Self::artist(id, details, ArtistAction::Shuffle))
                .flatten();
        }
        if !id.starts_with("VL") && !id.starts_with("MPREb") {
            return None;
        }
        Some(Self {
            id: id.to_owned(),
            order,
            artist_action: None,
            actions: Some(CollectionActions::Pair(Arc::new(PlaybackActions {
                play: details.play.clone()?,
                shuffle: details.shuffle.clone()?,
            }))),
        })
    }

    /// Plays an album or playlist whose actions aren't known, reading its page for them.
    pub fn from_page(id: &str) -> Option<Self> {
        (id.starts_with("VL") || id.starts_with("MPREb")).then(|| Self {
            id: id.to_owned(),
            order: PlaybackOrder::Original,
            artist_action: None,
            actions: None,
        })
    }

    pub fn mix(id: &str, details: &CollectionDetails) -> Option<Self> {
        if !id.starts_with("UC") {
            return None;
        }
        Self::artist(id, details, ArtistAction::Mix)
    }

    fn artist(id: &str, details: &CollectionDetails, action: ArtistAction) -> Option<Self> {
        Some(Self {
            id: id.to_owned(),
            order: action.order(),
            artist_action: Some(action),
            actions: Some(CollectionActions::Initial(action.target(details)?)),
        })
    }

    pub fn toggled(&self) -> Self {
        Self {
            order: match self.order {
                PlaybackOrder::Original => PlaybackOrder::Shuffled,
                PlaybackOrder::Shuffled => PlaybackOrder::Original,
            },
            ..self.clone()
        }
    }

    pub fn clear_actions(&mut self) {
        self.actions = None;
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The song the chosen action names to start with.
    pub fn first_song(&self) -> Option<&str> {
        self.target().ok()?.video_id()
    }

    pub fn watch(&mut self, catalog: &Catalog) -> Result<Watch> {
        if self.actions.is_none() {
            let page = catalog.browse(&BrowseLink::new(&self.id, "Queued collection"))?;
            if let Some(header) = page.header {
                self.actions = if let Some(action) = self.artist_action {
                    match action {
                        ArtistAction::Shuffle => header.shuffle,
                        ArtistAction::Mix => header.mix,
                    }
                    .map(CollectionActions::Initial)
                } else {
                    Self::new(&self.id, &header.collection, self.order)
                        .and_then(|source| source.actions)
                };
            }
        }
        self.watch_with(|target| catalog.watch_playlist(target))
    }

    fn watch_with(
        &mut self,
        mut watch: impl FnMut(&PlaylistTarget) -> Result<Watch>,
    ) -> Result<Watch> {
        if let (Some(action), Some(CollectionActions::Initial(target))) =
            (self.artist_action, &self.actions)
            && action.order() != self.order
        {
            let bootstrap = watch(target)?;
            let Some(shuffle) = &bootstrap.shuffle else {
                return Ok(bootstrap);
            };
            self.actions = Some(CollectionActions::Pair(shuffle.actions.clone()));
        }
        let mut response = watch(self.target()?)?;
        // Album actions can return video rows with views and likes in place of album credits.
        if self.id.starts_with("MPREb")
            && let Some(album) = &response.source
        {
            for track in response.queue.iter_mut().chain(&mut response.current) {
                track.album.get_or_insert_with(|| album.clone());
            }
        }
        Ok(response)
    }

    fn target(&self) -> Result<&PlaylistTarget> {
        let actions = self.actions.as_ref().ok_or_else(|| {
            anyhow::anyhow!("YouTube Music did not provide playback actions for this collection")
        })?;
        Ok(match actions {
            CollectionActions::Initial(target) => target,
            CollectionActions::Pair(actions) => match self.order {
                PlaybackOrder::Original => &actions.play,
                PlaybackOrder::Shuffled => &actions.shuffle,
            },
        })
    }

    pub fn apply_watch(&mut self, watch: &Watch) -> bool {
        if self.artist_action.is_none() {
            return true;
        }
        let Some(shuffle) = &watch.shuffle else {
            return false;
        };
        self.order = if shuffle.shuffled {
            PlaybackOrder::Shuffled
        } else {
            PlaybackOrder::Original
        };
        self.actions = Some(CollectionActions::Pair(shuffle.actions.clone()));
        true
    }
}

/// Only public request fields and consumed track IDs, never continuation tokens,
/// visitor data or credentials. Queue edits do not change the consumed source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedSource {
    target: SavedTarget,
    loaded: Arc<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shuffled: bool,
    /// The page was sorted or filtered, which its saved ID cannot reproduce, or its songs
    /// have moved since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reordered: bool,
}

impl SavedSource {
    /// The album or playlist page whose songs started this queue.
    pub fn browse_id(&self) -> Option<&str> {
        match &self.target {
            SavedTarget::Browse(id) => Some(id),
            SavedTarget::Watch(_) => None,
        }
    }

    /// Generated mixes and server-shuffled playlists can return a different order
    /// when reacquired after a restart, and one new like or episode moves every row of
    /// Liked Music or a show, so they deduplicate instead of checking a strict prefix.
    fn is_unordered(&self) -> bool {
        self.is_mixed() || self.reordered || self.target.is_newest_first()
    }

    /// YouTube already mixes these songs, and a generated mix never ends, so shuffling the
    /// queue does not load the rest first.
    fn is_mixed(&self) -> bool {
        self.shuffled || self.target.is_generated() || self.target.is_shuffled_watch()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum SavedTarget {
    Browse(String),
    Watch(WatchTarget),
}

impl SavedTarget {
    fn is_generated(&self) -> bool {
        matches!(self, Self::Watch(target) if target.is_generated())
    }

    fn is_newest_first(&self) -> bool {
        match self {
            Self::Browse(id) => newest_first_browse(id),
            Self::Watch(target) => target.is_newest_first(),
        }
    }

    fn is_shuffled_watch(&self) -> bool {
        matches!(
            self,
            Self::Watch(target)
                if target
                    .body()
                    .get("params")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(is_shuffle_params)
        )
    }

    fn load(&self, catalog: &Catalog) -> Result<QueuePage> {
        match self {
            Self::Browse(id) => {
                ensure!(
                    reloadable_browse(id),
                    "This saved queue has no reloadable collection"
                );
                let page = catalog.browse(&BrowseLink::new(id, "Saved queue"))?;
                Ok(QueuePage::from_page(page, &PageRequest::Browse))
            }
            Self::Watch(target) => {
                ensure!(
                    target.restorable(),
                    "This saved queue has no reloadable playlist"
                );
                let watch = catalog.watch_target(target)?;
                Ok(QueuePage::from_watch(watch.queue, watch.continuation))
            }
        }
    }
}

fn is_shuffle_params(params: &str) -> bool {
    let trimmed = params
        .strip_suffix("%3D")
        .or_else(|| params.strip_suffix("%3d"))
        .or_else(|| params.strip_suffix('='))
        .unwrap_or(params);
    matches!(
        trimmed,
        "wAEB8gECKAE" | "wAEB8gECGAE" | "8gECKAE" | "8gECGAE"
    )
}

#[derive(Clone)]
enum SourceContinuation {
    Restore(SavedSource),
    Page {
        page: PageRequest,
        continuation: Continuation,
    },
    Watch(WatchContinuation),
}

impl SourceContinuation {
    fn token(&self) -> &str {
        match self {
            Self::Restore(_) => "",
            Self::Page { continuation, .. } => continuation.token(),
            Self::Watch(continuation) => continuation.token(),
        }
    }

    fn renew_session(&mut self, expected: &Arc<Session>, next: &Arc<Session>) -> Result<()> {
        match self {
            Self::Restore(_) => expected.require_same_account(next),
            Self::Page { continuation, .. } => continuation.renew_session(expected, next),
            Self::Watch(continuation) => continuation.renew_session(expected, next),
        }
    }
}

fn load_page(catalog: &Catalog, continuation: &SourceContinuation) -> Result<QueuePage> {
    match continuation {
        SourceContinuation::Restore(saved) => saved.target.load(catalog),
        SourceContinuation::Page { page, continuation } => {
            let response = match page {
                PageRequest::Browse | PageRequest::Collection(_) => catalog.more(continuation),
                PageRequest::Search(search) => catalog.search_more(search, continuation),
            }?;
            Ok(QueuePage::from_page(response, page))
        }
        SourceContinuation::Watch(continuation) => {
            let response = catalog.watch_more(continuation)?;
            Ok(QueuePage::from_watch(response.queue, response.continuation))
        }
    }
}

/// The page that follows the songs already taken from this source. A list that has changed
/// since gives its first page that differs, or none of its songs when it got shorter.
fn resume_prefix(
    saved: &SavedSource,
    mut page: QueuePage,
    seen: &mut HashSet<String>,
    mut more: impl FnMut(&SourceContinuation) -> Result<QueuePage>,
) -> Result<QueuePage> {
    let mut consumed = 0;
    loop {
        let skip = page.tracks.len().min(saved.loaded.len() - consumed);
        let unmoved = page
            .tracks
            .iter()
            .take(skip)
            .map(|track| &track.id)
            .eq(&saved.loaded[consumed..consumed + skip]);
        if !unmoved {
            page.reordered = true;
            return Ok(page);
        }
        consumed += skip;
        if consumed == saved.loaded.len() {
            page.tracks.drain(..skip);
            return Ok(page);
        }
        let Some(next) = &page.continuation else {
            page.tracks.clear();
            return Ok(page);
        };
        ensure!(
            seen.insert(next.token().to_owned()),
            "YouTube Music repeated a saved queue page. Open the playlist again to continue."
        );
        page = more(next)?;
    }
}

struct QueuePage {
    tracks: Vec<Track>,
    continuation: Option<SourceContinuation>,
    /// Songs already taken from this source may come again, in other places.
    reordered: bool,
}

impl QueuePage {
    fn from_page(response: Page, page: &PageRequest) -> Self {
        Self {
            tracks: response.tracks(),
            continuation: response
                .continuation
                .map(|continuation| SourceContinuation::Page {
                    page: page.clone(),
                    continuation,
                }),
            reordered: false,
        }
    }

    fn from_watch(tracks: Vec<Track>, continuation: Option<WatchContinuation>) -> Self {
        Self {
            tracks,
            continuation: continuation.map(SourceContinuation::Watch),
            reordered: false,
        }
    }
}

struct Request {
    id: u64,
    /// Cursors fetched while replaying the prefix under this request's session.
    prefix_tokens: HashSet<String>,
    continuation: SourceContinuation,
    session: Option<Arc<Session>>,
}

impl Request {
    fn read(
        &mut self,
        mut fetch: impl FnMut(&SourceContinuation) -> Result<QueuePage>,
    ) -> Result<QueuePage> {
        let page = fetch(&self.continuation)?;
        match &self.continuation {
            SourceContinuation::Restore(saved) if !saved.is_unordered() => {
                resume_prefix(saved, page, &mut self.prefix_tokens, fetch)
            }
            _ => Ok(page),
        }
    }
}

pub struct Event {
    id: u64,
    prefix_tokens: HashSet<String>,
    result: Result<QueuePage, String>,
    session_rejected: bool,
    retryable: bool,
    session: Option<Arc<Session>>,
}
impl Event {
    pub fn order_changed(&self) -> bool {
        self.result.as_ref().is_ok_and(|page| page.reordered)
    }

    pub fn rejected_for(&self, session: Option<&Arc<Session>>) -> bool {
        self.session_rejected && same_session(self.session.as_ref(), session)
    }
}

const ACCOUNT_CHANGED: &str = "The account changed. Open the playlist again to continue its queue.";

enum State {
    Ready,
    Loading(u64),
    Failed { error: String, retryable: bool },
}

struct Source {
    id: Arc<()>,
    continuation: SourceContinuation,
    session: Option<Arc<Session>>,
    seen: HashSet<String>,
    state: State,
    retried: bool,
    /// Loading started over from the first page, so songs already in the queue come again.
    reacquired: bool,
}

impl Source {
    fn fail(&mut self, error: String, retryable: bool) -> String {
        self.state = State::Failed {
            error: error.clone(),
            retryable,
        };
        error
    }
}

pub struct Worker {
    requests: LatestWorker<(SourceContinuation, Option<Arc<Session>>)>,
    source: Option<Source>,
}

impl Worker {
    pub fn start() -> (Self, async_channel::Receiver<Event>) {
        let mut catalog = None;
        Self::spawn(move |request| {
            let catalog = catalog
                .get_or_insert_with(Catalog::new)
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?
                .for_session(request.session.clone());
            request.read(|next| load_page(&catalog, next))
        })
    }

    fn spawn(
        mut load: impl FnMut(&mut Request) -> Result<QueuePage> + Send + 'static,
    ) -> (Self, async_channel::Receiver<Event>) {
        let (events, completed) = async_channel::bounded(1);
        let requests = LatestWorker::new();
        requests.register("queue-source", events, move || {
            move |id, (continuation, session)| {
                let mut request = Request {
                    id,
                    prefix_tokens: HashSet::new(),
                    continuation,
                    session,
                };
                let result = load(&mut request);
                let session_rejected = result.as_ref().is_err_and(auth::session_was_rejected);
                Event {
                    id: request.id,
                    prefix_tokens: request.prefix_tokens,
                    retryable: !session_rejected && result.as_ref().is_err_and(temporary_failure),
                    result: result.map_err(|error| format!("{error:#}")),
                    session_rejected,
                    session: request.session,
                }
            }
        });
        (
            Self {
                requests,
                source: None,
            },
            completed,
        )
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_page_loader(
        mut load: impl FnMut() -> Result<Page> + Send + 'static,
    ) -> (Self, async_channel::Receiver<Event>) {
        Self::spawn(move |_| Ok(QueuePage::from_page(load()?, &PageRequest::Browse)))
    }

    /// Capture the page at Play all time, independently of later browsing.
    pub fn replace_queue(
        &mut self,
        queue: &mut Queue,
        page: &Page,
        selected: usize,
        request: PageRequest,
        session: Option<Arc<Session>>,
    ) {
        // Replaying the same page can keep the saved order and checkpoint
        // just the new selection. Matching IDs alone would miss edited rows.
        let tracks = if page
            .playable_tracks()
            .map(Arc::as_ptr)
            .eq(queue.tracks.iter().map(Arc::as_ptr))
        {
            queue.tracks.clone()
        } else {
            Arc::new(page.playable_tracks().cloned().collect())
        };
        let previous = queue.source.take();
        queue.replace_tracks(tracks, selected);
        queue.playing_from = Some(page.title.clone()).filter(|title| !title.is_empty());
        if let PageRequest::Collection(id) = &request
            && (page.continuation.is_some() || page.saved_without_rest)
        {
            let ids = || queue.tracks.iter().map(|track| &track.id);
            let loaded = match previous {
                Some(saved) if saved.loaded.iter().eq(ids()) => saved.loaded,
                _ => Arc::new(ids().cloned().collect()),
            };
            queue.source = Some(SavedSource {
                target: SavedTarget::Browse(id.clone()),
                loaded,
                shuffled: false,
                reordered: page.custom_reload,
            });
        }
        let continuation = match &page.continuation {
            Some(continuation) => Some(SourceContinuation::Page {
                page: request,
                continuation: continuation.clone(),
            }),
            None if page.saved_without_rest => {
                queue.source.clone().map(SourceContinuation::Restore)
            }
            None => None,
        };
        self.set_source(queue, continuation, session);
    }

    /// An issued playback queue continues independently of optional recommendations.
    pub fn attach_watch(
        &mut self,
        queue: &mut Queue,
        watch: &Watch,
        session: Option<Arc<Session>>,
    ) {
        let shuffled = watch.shuffle.as_ref().map_or_else(
            || {
                queue
                    .collection
                    .as_ref()
                    .is_some_and(|collection| collection.order == PlaybackOrder::Shuffled)
            },
            |shuffle| shuffle.shuffled,
        );
        queue.source = watch.source_target.clone().map(|target| SavedSource {
            target: SavedTarget::Watch(target),
            loaded: Arc::new(watch.queue.iter().map(|track| track.id.clone()).collect()),
            shuffled,
            reordered: false,
        });
        self.set_source(
            queue,
            watch
                .continuation
                .as_ref()
                .map(|continuation| SourceContinuation::Watch(continuation.clone())),
            session,
        );
    }

    /// Reacquire under the current session only when playback needs more tracks.
    /// Static collections continue after their saved songs; mixes append fresh recommendations.
    pub fn restore(&mut self, queue: &mut Queue, session: Option<&Arc<Session>>) {
        if self.source.is_none()
            && queue.incomplete
            && let Some(saved) = queue.source.clone()
        {
            self.set_source(
                queue,
                Some(SourceContinuation::Restore(saved)),
                session.cloned(),
            );
        }
    }

    fn set_source(
        &mut self,
        queue: &mut Queue,
        continuation: Option<SourceContinuation>,
        session: Option<Arc<Session>>,
    ) {
        self.cancel();
        queue.source_id = None;
        queue.incomplete = continuation.is_some();
        let Some(continuation) = continuation else {
            queue.source = None;
            return;
        };
        let id = Arc::new(());
        queue.source_id = Some(id.clone());
        self.source = Some(Source {
            id,
            seen: HashSet::from([continuation.token().to_owned()]),
            reacquired: matches!(continuation, SourceContinuation::Restore(_)),
            continuation,
            session,
            state: State::Ready,
            retried: false,
        });
    }

    /// True means a page is pending. A failed page needs a retry or queue advancement.
    pub fn load(&mut self, session: Option<&Arc<Session>>, retry: bool) -> Result<bool, String> {
        let Some(source) = &mut self.source else {
            return Ok(false);
        };
        if !same_session(source.session.as_ref(), session) {
            self.cancel();
            return Err(ACCOUNT_CHANGED.into());
        }
        match &source.state {
            State::Loading(_) => return Ok(true),
            State::Failed { error, .. } if !retry => return Err(error.clone()),
            _ => {}
        }
        let Some(id) = self
            .requests
            .submit((source.continuation.clone(), source.session.clone()))
        else {
            return Err(source.fail(
                "The queue connection stopped. Restart the app to reconnect.".into(),
                false,
            ));
        };
        source.state = State::Loading(id);
        Ok(true)
    }

    /// Append occurrences exactly once, rejecting replacements and account changes.
    /// A true result can contain no tracks but still advance the continuation.
    pub fn apply(
        &mut self,
        event: Event,
        queue: &mut Queue,
        session: Option<&Arc<Session>>,
    ) -> Result<bool, String> {
        let Some(source) = &mut self.source else {
            return Ok(false);
        };
        if !matches!(source.state, State::Loading(id) if id == event.id) {
            return Ok(false);
        }
        if !queue
            .source_id
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, &source.id))
        {
            self.cancel();
            return Ok(false);
        }
        if !same_session(source.session.as_ref(), session) {
            self.cancel();
            return Err(ACCOUNT_CHANGED.into());
        }
        let mut page = match event.result {
            Ok(page) => page,
            Err(error) => {
                if event.retryable && !source.retried {
                    source.retried = true;
                    source.state = State::Ready;
                    self.load(session, false)?;
                    return Ok(false);
                }
                return Err(source.fail(error, event.retryable));
            }
        };
        if matches!(source.continuation, SourceContinuation::Restore(_)) {
            source.seen = event.prefix_tokens;
        }
        if let Some(next) = &page.continuation
            && !source.seen.insert(next.token().to_owned())
        {
            return Err(source.fail(
                "YouTube Music repeated a queue page. Open the playlist again to continue.".into(),
                false,
            ));
        }
        if let Some(saved) = &mut queue.source {
            saved.reordered |= page.reordered;
            // Until a source starts over, a repeated song is one the playlist lists twice.
            if saved.target.is_generated() || source.reacquired && saved.is_unordered() {
                // Keep the set bounded by the page size even on large restored queues.
                let mut new_ids: HashSet<_> =
                    page.tracks.iter().map(|track| track.id.clone()).collect();
                for id in saved
                    .loaded
                    .iter()
                    .chain(queue.tracks.iter().map(|track| &track.id))
                {
                    new_ids.remove(id);
                    if new_ids.is_empty() {
                        break;
                    }
                }
                page.tracks.retain(|track| new_ids.remove(&track.id));
            }
            if !page.tracks.is_empty() {
                Arc::make_mut(&mut saved.loaded)
                    .extend(page.tracks.iter().map(|track| track.id.clone()));
            }
        }
        queue.append_source(page.tracks);
        queue.incomplete = page.continuation.is_some();
        match page.continuation {
            Some(continuation) => {
                source.continuation = continuation;
                source.state = State::Ready;
                source.retried = false;
            }
            None => {
                self.source = None;
                queue.source = None;
                queue.source_id = None;
            }
        }
        if queue.shuffled
            && queue.incomplete
            && !queue.source.as_ref().is_some_and(SavedSource::is_mixed)
        {
            self.load(session, false)?;
        }
        Ok(true)
    }

    /// Shuffle the entire source, including pages that have not arrived yet.
    pub fn shuffle(
        &mut self,
        queue: &mut Queue,
        session: Option<&Arc<Session>>,
    ) -> Result<(), String> {
        self.restore(queue, session);
        queue.shuffle_upcoming();
        self.load(session, true)?;
        Ok(())
    }

    pub fn loading(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| matches!(source.state, State::Loading(_)))
    }

    pub fn can_continue(&self) -> bool {
        self.source.is_some()
    }

    pub fn error(&self) -> Option<&str> {
        match &self.source.as_ref()?.state {
            State::Failed { error, .. } => Some(error),
            _ => None,
        }
    }

    pub fn retryable_failure(&self) -> bool {
        self.source.as_ref().is_some_and(|source| {
            matches!(
                source.state,
                State::Failed {
                    retryable: true,
                    ..
                }
            )
        })
    }

    /// Rebind only after verified same-account renewal and player activation.
    pub fn renew_session(
        &mut self,
        expected: &Arc<Session>,
        next: Arc<Session>,
    ) -> Result<bool, String> {
        let Some(source) = &mut self.source else {
            return Ok(false);
        };
        if !same_session(source.session.as_ref(), Some(expected)) {
            return Err(ACCOUNT_CHANGED.into());
        }
        source
            .continuation
            .renew_session(expected, &next)
            .map_err(|error| format!("{error:#}"))?;
        source.session = Some(next);
        source.state = State::Ready;
        source.retried = false;
        self.requests.cancel();
        Ok(true)
    }

    /// Cancel on queue replacement, clear, radio start, and account switches.
    /// The queue's incomplete marker remains until a new queue explicitly replaces it.
    pub fn cancel(&mut self) {
        self.source = None;
        self.requests.cancel();
    }
}

fn same_session(expected: Option<&Arc<Session>>, current: Option<&Arc<Session>>) -> bool {
    match (expected, current) {
        (None, None) => true,
        (Some(expected), Some(current)) => Arc::ptr_eq(expected, current),
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        catalog::{Item, Shelf},
        library::{Library, Repeat},
        search::{SearchFilter, SearchScope},
    };
    use serde_json::json;
    use std::{collections::VecDeque, sync::mpsc, time::Duration};

    #[test]
    fn collection_shuffle_keeps_issued_actions_out_of_saved_queues() {
        let page = crate::catalog::parse_page(&json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Playlist"},"buttons":[
                    {"musicPlayButtonRenderer":{"playNavigationEndpoint":{"watchPlaylistEndpoint":{
                        "playlistId":"PLsource","params":"original%3D","index":0
                    }}}},
                    {"menuRenderer":{"items":[{"menuNavigationItemRenderer":{
                        "icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchPlaylistEndpoint":{
                            "playlistId":"PLsource","params":"shuffle%3D","index":7
                        }}
                    }}]}}
                ]
            }},"contents":[]
        }), "Playlist").unwrap();
        let details = page.header.unwrap().collection;
        let original =
            CollectionPlayback::new("VLPLsource", &details, PlaybackOrder::Original).unwrap();
        assert_eq!(
            original.target().unwrap().request(),
            json!({
                "playlistId":"PLsource","params":"original%3D","index":0
            })
        );
        let shuffled = original.toggled();
        assert_eq!(
            shuffled.target().unwrap().request(),
            json!({
                "playlistId":"PLsource","params":"shuffle%3D","index":7
            })
        );
        let saved = serde_json::to_value(&shuffled).unwrap();
        assert_eq!(saved, json!({"id":"VLPLsource","order":"Shuffled"}));
        let restored: CollectionPlayback = serde_json::from_value(saved).unwrap();
        assert!(restored.actions.is_none());
        assert_eq!(restored.order, PlaybackOrder::Shuffled);
        assert!(
            CollectionPlayback::new("unsupported", &details, PlaybackOrder::Original).is_none()
        );
        let mut queue = Queue {
            collection: Some(shuffled),
            ..Default::default()
        };
        queue.replace(vec![track("new-selection")], 0);
        assert!(queue.collection.is_none());
    }

    #[test]
    fn album_orders_fill_missing_album_credits_in_the_playback_queue() {
        let action = Arc::new(
            PlaylistTarget::from_navigation(&json!({
                "watchPlaylistEndpoint": {"playlistId": "OLAK5uy_collection"}
            }))
            .unwrap(),
        );
        let details = CollectionDetails {
            play: Some(action.clone()),
            shuffle: Some(action),
            ..Default::default()
        };
        for (id, expected) in [("MPREbalbum", Some("The album")), ("VLPLsource", None)] {
            let collection =
                CollectionPlayback::new(id, &details, PlaybackOrder::Original).unwrap();
            for mut collection in [collection.clone(), collection.toggled()] {
                let response = collection
                    .watch_with(|_| {
                        let mut response = watch(&["abcdefghijk", "dQw4w9WgXcQ"], None, None);
                        response.source = Some("The album".into());
                        response.queue[1].album = Some("The credited release".into());
                        Ok(response)
                    })
                    .unwrap();
                assert_eq!(response.queue[0].album.as_deref(), expected);
                assert_eq!(response.current.unwrap().album.as_deref(), expected);
                assert_eq!(
                    response.queue[1].album.as_deref(),
                    Some("The credited release")
                );
            }
        }
    }

    #[test]
    #[ignore = "requires network; public guest collection only, no account or playback"]
    fn restored_collection_refreshes_its_actions_and_loads_both_playback_orders() -> Result<()> {
        let id = "VLRDCLAK5uy_k0UsUzNCizrQpUspNsoj2iO-EsevEywLY";
        let catalog = Catalog::new()?;
        let page = catalog.browse(&BrowseLink::new(id, "Instrumental Pop Covers"))?;
        let first = page.tracks().first().map(|track| track.id.clone()).unwrap();
        let mut restored: CollectionPlayback = serde_json::from_value(json!({
            "id":id,"order":"Shuffled"
        }))?;
        assert!(restored.actions.is_none());
        let shuffled = restored.watch(&catalog)?;
        let shuffled_request = restored.target()?.request();
        assert!(!shuffled.queue.is_empty());
        assert!(shuffled.current.is_some());
        let mut original = restored.toggled();
        let original_request = original.target()?.request();
        assert_ne!(original_request, shuffled_request);
        let watch = original.watch(&catalog)?;
        assert_eq!(watch.current.as_ref().map(|track| &track.id), Some(&first));
        println!(
            "COLLECTION_RESTART guest=true actions_refreshed=true shuffled_rows={} original_rows={} original_first_matches=true",
            shuffled.queue.len(),
            watch.queue.len()
        );
        Ok(())
    }

    #[test]
    fn artist_shuffle_retains_queue_controls_without_persisting_them() {
        let target = |playlist: &str, params: &str| {
            Arc::new(
                PlaylistTarget::from_navigation(&json!({
                    "watchEndpoint":{"playlistId":playlist,"params":params}
                }))
                .unwrap(),
            )
        };
        let details = CollectionDetails {
            shuffle: Some(target("RDAOartist", "header-shuffle%3D")),
            mix: Some(target("RDEMartist", "header-mix%3D")),
            ..Default::default()
        };
        for (mut source, origin, playlist, initial_order) in [
            (
                CollectionPlayback::new("UCartist", &details, PlaybackOrder::Shuffled).unwrap(),
                "Shuffle",
                "RDAOartist",
                PlaybackOrder::Shuffled,
            ),
            (
                CollectionPlayback::mix("UCartist", &details).unwrap(),
                "Mix",
                "RDEMartist",
                PlaybackOrder::Original,
            ),
        ] {
            assert_eq!(source.target().unwrap().request()["playlistId"], playlist);
            assert!(
                !source.apply_watch(&watch(&["abcdefghijk"], None, None)),
                "Missing toggle controls must fall back to ordinary playback"
            );
            let mut response = watch(&["abcdefghijk"], None, None);
            response.shuffle = Some(crate::watch::QueueShuffle {
                shuffled: initial_order == PlaybackOrder::Shuffled,
                actions: Arc::new(PlaybackActions {
                    play: target(playlist, "queue-original%3D"),
                    shuffle: target(playlist, "queue-shuffle%3D"),
                }),
            });
            assert!(source.apply_watch(&response));
            let toggled = source.toggled();
            let expected = if initial_order == PlaybackOrder::Shuffled {
                "queue-original%3D"
            } else {
                "queue-shuffle%3D"
            };
            assert_eq!(
                toggled.target().unwrap().request(),
                json!({"playlistId":playlist,"params":expected})
            );
            let saved = serde_json::to_value(&source).unwrap();
            assert_eq!(
                saved,
                json!({"id":"UCartist","order":initial_order,"artist_action":origin})
            );
            let restored: CollectionPlayback = serde_json::from_value(saved).unwrap();
            assert!(restored.actions.is_none());
            response.shuffle.as_mut().unwrap().shuffled = false;
            assert!(source.apply_watch(&response));
            assert_eq!(
                source.order,
                PlaybackOrder::Original,
                "The response owns the confirmed order"
            );
        }
        assert!(CollectionPlayback::new("UCartist", &details, PlaybackOrder::Original).is_none());
    }

    #[test]
    fn missing_artist_bootstrap_controls_keep_the_playable_queue() {
        let target = Arc::new(
            PlaylistTarget::from_navigation(&json!({
                "watchPlaylistEndpoint":{"playlistId":"RDartist","params":"header%3D"}
            }))
            .unwrap(),
        );
        let details = CollectionDetails {
            shuffle: Some(target.clone()),
            mix: Some(target),
            ..Default::default()
        };
        for mut source in [
            CollectionPlayback::new("UCartist", &details, PlaybackOrder::Shuffled)
                .unwrap()
                .toggled(),
            CollectionPlayback::mix("UCartist", &details)
                .unwrap()
                .toggled(),
        ] {
            let mut requests = Vec::new();
            let loaded = source
                .watch_with(|target| {
                    requests.push(target.request());
                    Ok(watch(&["abcdefghijk", "lmnopqrstuv"], None, None))
                })
                .unwrap();
            assert_eq!(
                requests,
                vec![json!({"playlistId":"RDartist","params":"header%3D"})]
            );
            assert_eq!(
                loaded
                    .queue
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect::<Vec<_>>(),
                ["abcdefghijk", "lmnopqrstuv"]
            );
            assert_eq!(loaded.current.as_ref().unwrap().id, "abcdefghijk");
            assert!(
                !source.apply_watch(&loaded),
                "The worker must discard unsupported collection controls while retaining playback"
            );
        }
    }

    #[test]
    #[ignore = "requires network; public guest artist only, no account or playback"]
    fn artist_queues_refresh_both_orders_for_shuffle_and_mix() -> Result<()> {
        let id = "UCLEcrRNFiDrhwENdwVI-ZPQ";
        let catalog = Catalog::new()?;
        let header = catalog
            .browse(&BrowseLink::new(id, "Vitamin String Quartet"))?
            .header
            .unwrap();
        let details = CollectionDetails {
            shuffle: header.shuffle,
            mix: header.mix,
            ..Default::default()
        };
        for mut source in [
            CollectionPlayback::new(id, &details, PlaybackOrder::Shuffled).unwrap(),
            CollectionPlayback::mix(id, &details).unwrap(),
        ] {
            let watch = source.watch(&catalog)?;
            ensure!(
                source.apply_watch(&watch),
                "Artist queue must supply toggle actions"
            );
            ensure!(
                !watch.queue.is_empty() && watch.current.is_some(),
                "Artist queue must be playable"
            );
            let initial = source.order;
            let mut toggled = source.toggled();
            let requested = toggled.order;
            let watch = toggled.watch(&catalog)?;
            ensure!(
                toggled.apply_watch(&watch) && toggled.order == requested,
                "Toggle must return the requested order"
            );
            let saved = serde_json::to_value(&toggled)?;
            let mut restored: CollectionPlayback = serde_json::from_value(saved)?;
            let watch = restored.watch(&catalog)?;
            ensure!(
                restored.apply_watch(&watch) && restored.order == requested,
                "Restart must refresh the same artist action and order"
            );
            println!(
                "ARTIST_QUEUE guest=true origin={:?} initial={initial:?} toggled={requested:?} restored={:?} rows={}",
                source.artist_action,
                restored.order,
                watch.queue.len()
            );
        }
        Ok(())
    }

    fn track(id: &str) -> crate::catalog::Track {
        crate::catalog::Track {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        }
    }

    pub(crate) fn page(ids: &[&str], token: Option<&str>) -> Page {
        let mut response = json!({"contents": []});
        if let Some(token) = token {
            response["continuations"] = json!([{"nextContinuationData":{"continuation":token}}]);
        }
        let mut page = crate::catalog::parse_page(&response, "Test playlist").unwrap();
        page.shelves = vec![Shelf {
            rows_per_column: None,
            strapline: String::new(),
            link: None,
            layout: crate::catalog::ShelfLayout::Songs,
            more: None,
            title: String::new(),
            thumbnail: None,
            items: ids.iter().map(|id| Item::from(track(id))).collect(),
        }];
        page
    }

    fn next_page(ids: &[&str], token: Option<&str>) -> QueuePage {
        QueuePage::from_page(page(ids, token), &PageRequest::Browse)
    }

    pub(crate) fn watch(ids: &[&str], token: Option<&str>, session: Option<Arc<Session>>) -> Watch {
        let mut panel = json!({
            "contents": ids.iter().enumerate().map(|(index, id)| json!({
                "playlistPanelVideoRenderer": {
                    "videoId": id,
                    "title": {"simpleText": id},
                    "selected": index == 0
                }
            })).collect::<Vec<_>>()
        });
        if let Some(token) = token {
            panel["continuations"] = json!([{"nextRadioContinuationData":{"continuation":token}}]);
        }
        let response = json!({"contents":{"singleColumnMusicWatchNextResultsRenderer":{
            "tabbedRenderer":{"watchNextTabbedResultsRenderer":{"tabs":[{
                "tabRenderer":{"content":{"musicQueueRenderer":{"content":{
                    "playlistPanelRenderer":panel
                }}}}
            }]}}
        }}});
        crate::watch::parse_playlist_watch(&response, json!({"playlistId":"PLsynthetic"}), session)
            .unwrap()
    }

    fn watch_page(ids: &[&str], token: Option<&str>, session: Option<Arc<Session>>) -> QueuePage {
        let watch = watch(ids, token, session);
        QueuePage::from_watch(watch.queue, watch.continuation)
    }

    fn ids(queue: &Queue) -> Vec<&str> {
        queue.tracks.iter().map(|track| track.id.as_str()).collect()
    }

    fn session() -> Arc<Session> {
        account("synthetic-user||", None)
    }

    fn account(identity: &str, delegated: Option<&str>) -> Arc<Session> {
        Arc::new(
            serde_json::from_value(json!({
                "cookie":"synthetic", "playback_cookie":"synthetic",
                "authuser":"0", "delegated_session_id":delegated,
                "data_sync_id":identity, "client_version":"synthetic"
            }))
            .unwrap(),
        )
    }

    fn continuation(
        watch_source: bool,
        token: &str,
        session: Option<Arc<Session>>,
    ) -> SourceContinuation {
        if watch_source {
            return SourceContinuation::Watch(
                watch(&["abcdefghijk"], Some(token), session)
                    .continuation
                    .unwrap(),
            );
        }
        let continuation = Catalog::with_session(session)
            .unwrap()
            .bind_page(page(&[], Some(token)), &json!({}), None)
            .unwrap()
            .continuation
            .unwrap();
        SourceContinuation::Page {
            page: PageRequest::Browse,
            continuation,
        }
    }

    impl Worker {
        fn replace_browse_queue(
            &mut self,
            queue: &mut Queue,
            ids: &[&str],
            token: &str,
            selected: usize,
            session: Option<Arc<Session>>,
        ) {
            self.replace_queue(
                queue,
                &page(ids, Some(token)),
                selected,
                PageRequest::Browse,
                session,
            );
        }

        fn bind_tail(
            &mut self,
            queue: &mut Queue,
            watch: bool,
            bound: Option<&Arc<Session>>,
            active: Option<&Arc<Session>>,
        ) {
            self.set_source(
                queue,
                Some(continuation(watch, "tail", bound.cloned())),
                active.cloned(),
            );
        }

        #[track_caller]
        fn deliver(
            &mut self,
            events: &async_channel::Receiver<Event>,
            queue: &mut Queue,
            session: Option<&Arc<Session>>,
        ) -> Result<bool, String> {
            self.apply(events.recv_blocking().unwrap(), queue, session)
        }
    }

    fn local_client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap()
    }

    fn connection_failure(client: &reqwest::blocking::Client) -> anyhow::Error {
        client
            .get("http://127.0.0.1:0")
            .send()
            .unwrap_err()
            .without_url()
            .into()
    }

    #[test]
    fn renewal_preserves_the_source_and_queue_but_rejects_a_delivered_old_reply() {
        for watch_source in [false, true] {
            for stale_failure in [false, true] {
                let expected = session();
                let mut next = (*expected).clone();
                next.client_version = "renewed".into();
                let next = Arc::new(next);
                let renewed = next.clone();
                let mut calls = 0;
                let (mut worker, completed) = Worker::spawn(move |request| {
                    calls += 1;
                    if calls == 1 {
                        if stale_failure {
                            anyhow::bail!("delayed page failure");
                        }
                        return Ok(next_page(&["stale-tail"], None));
                    }
                    assert!(same_session(request.session.as_ref(), Some(&renewed)));
                    request
                        .continuation
                        .clone()
                        .renew_session(&renewed, &renewed)?;
                    Ok(QueuePage {
                        reordered: false,
                        tracks: vec![track("b"), track("a")],
                        continuation: Some(continuation(
                            watch_source,
                            "more",
                            Some(renewed.clone()),
                        )),
                    })
                });
                let mut queue = Queue::default();
                queue.replace(vec![track("a"), track("a"), track("b")], 1);
                worker.bind_tail(&mut queue, watch_source, Some(&expected), Some(&expected));
                worker.load(Some(&expected), false).unwrap();
                let old_reply = completed.recv_blocking().unwrap();
                let source_id = queue.source_id.clone().unwrap();
                assert!(worker.renew_session(&expected, next.clone()).unwrap());
                let source = worker.source.as_ref().unwrap();
                assert!(Arc::ptr_eq(&source.id, &source_id));
                assert_eq!(source.continuation.token(), "tail");
                assert_eq!(source.seen, HashSet::from(["tail".to_owned()]));
                // A delayed failure can also arrive while the new request is loading.
                if stale_failure {
                    worker.load(Some(&next), false).unwrap();
                }
                assert!(!worker.apply(old_reply, &mut queue, Some(&next)).unwrap());
                assert_eq!(ids(&queue), ["a", "a", "b"]);
                assert_eq!(queue.index, Some(1));
                worker.load(Some(&next), false).unwrap();
                worker.deliver(&completed, &mut queue, Some(&next)).unwrap();
                assert_eq!(ids(&queue), ["a", "a", "b", "b", "a"]);
                assert_eq!(queue.index, Some(1));
                assert!(queue.incomplete);
                assert!(Arc::ptr_eq(queue.source_id.as_ref().unwrap(), &source_id));
                assert_eq!(
                    worker.source.as_ref().unwrap().seen,
                    HashSet::from(["tail".to_owned(), "more".to_owned()])
                );
            }
        }
    }

    #[test]
    fn renewal_discards_in_flight_and_queued_requests() {
        for watch_source in [false, true] {
            let expected = session();
            let next = Arc::new((*expected).clone());
            let renewed = next.clone();
            let (started, began) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let mut calls = 0;
            let (mut worker, completed) = Worker::spawn(move |request| {
                calls += 1;
                started.send(request.id).unwrap();
                if calls == 1 {
                    resume.recv().unwrap();
                } else {
                    assert!(same_session(request.session.as_ref(), Some(&renewed)));
                    request
                        .continuation
                        .clone()
                        .renew_session(&renewed, &renewed)?;
                }
                Ok(next_page(
                    &[if calls == 1 { "stale" } else { "tail" }],
                    None,
                ))
            });
            let mut queue = Queue::default();
            queue.replace(vec![track("loaded")], 0);
            worker.bind_tail(&mut queue, watch_source, Some(&expected), Some(&expected));
            worker.load(Some(&expected), false).unwrap();
            began.recv_timeout(Duration::from_secs(2)).unwrap();
            worker.renew_session(&expected, next.clone()).unwrap();
            worker.load(Some(&next), false).unwrap();
            worker.renew_session(&next, next.clone()).unwrap();
            worker.load(Some(&next), false).unwrap();
            let latest = worker.requests.generation();
            release.send(()).unwrap();
            assert_eq!(began.recv_timeout(Duration::from_secs(2)).unwrap(), latest);
            worker.deliver(&completed, &mut queue, Some(&next)).unwrap();
            assert_eq!(ids(&queue), ["loaded", "tail"]);
            assert!(!queue.incomplete);
            assert!(completed.try_recv().is_err());
            assert!(began.try_recv().is_err());
        }
    }

    #[test]
    fn renewal_rejects_unrelated_bindings_without_changing_failed_source_state() {
        let expected = session();
        let equivalent = Arc::new((*expected).clone());
        let brand = account("brand-one||synthetic-user", Some("brand-one"));
        let other = account("other-primary||", None);
        let other_brand = account("brand-two||synthetic-user", Some("brand-two"));
        let other_primary = account("brand-one||other-primary", Some("brand-one"));
        for watch_source in [false, true] {
            for (bound, active, expected, next) in [
                (None, None, &expected, &expected),
                (None, Some(&expected), &expected, &expected),
                (Some(&equivalent), Some(&expected), &expected, &expected),
                (Some(&equivalent), Some(&equivalent), &expected, &expected),
                (Some(&expected), Some(&expected), &expected, &other),
                (Some(&brand), Some(&brand), &brand, &other_brand),
                (Some(&brand), Some(&brand), &brand, &other_primary),
            ] {
                let (mut worker, completed) =
                    Worker::spawn(|_| anyhow::bail!("synthetic page failure"));
                let mut queue = Queue::default();
                queue.replace(vec![track("loaded")], 0);
                worker.bind_tail(&mut queue, watch_source, bound, active);
                worker.load(active, false).unwrap();
                assert!(worker.deliver(&completed, &mut queue, active).is_err());
                let generation = worker.requests.generation();
                let source_id = queue.source_id.clone().unwrap();
                assert!(worker.renew_session(expected, next.clone()).is_err());
                let source = worker.source.as_ref().unwrap();
                assert!(Arc::ptr_eq(&source.id, &source_id));
                assert!(same_session(source.session.as_ref(), active));
                assert_eq!(source.continuation.token(), "tail");
                assert_eq!(source.seen, HashSet::from(["tail".to_owned()]));
                if let Some(bound) = bound {
                    source
                        .continuation
                        .clone()
                        .renew_session(bound, bound)
                        .unwrap();
                }
                assert_eq!(worker.requests.generation(), generation);
                assert_eq!(
                    worker.load(active, false).unwrap_err(),
                    "synthetic page failure"
                );
                assert_eq!(ids(&queue), ["loaded"]);
                assert!(queue.incomplete);
            }
        }
    }

    #[test]
    fn healthy_same_snapshot_renewal_retries_a_failed_page() {
        for watch_source in [false, true] {
            let expected = session();
            let mut calls = 0;
            let (mut worker, completed) = Worker::spawn(move |_| {
                calls += 1;
                if calls == 1 {
                    return Err(auth::RejectedSession.into());
                }
                Ok(next_page(&["tail"], None))
            });
            let mut queue = Queue::default();
            queue.replace(vec![track("loaded")], 0);
            worker.bind_tail(&mut queue, watch_source, Some(&expected), Some(&expected));
            worker.load(Some(&expected), false).unwrap();
            let rejected = completed.recv_blocking().unwrap();
            assert!(rejected.rejected_for(Some(&expected)));
            assert!(worker.apply(rejected, &mut queue, Some(&expected)).is_err());
            assert!(worker.load(Some(&expected), false).is_err());
            assert!(worker.renew_session(&expected, expected.clone()).unwrap());
            worker.load(Some(&expected), false).unwrap();
            worker
                .deliver(&completed, &mut queue, Some(&expected))
                .unwrap();
            assert_eq!(ids(&queue), ["loaded", "tail"]);
            assert!(!queue.incomplete);
            assert!(!worker.renew_session(&expected, expected.clone()).unwrap());
        }
    }

    #[test]
    fn two_page_queue_preserves_duplicates_before_autoplay_on_or_off() {
        for autoplay in [false, true] {
            for natural in [false, true] {
                let (mut worker, completed) = Worker::spawn(|request| {
                    assert_eq!(request.continuation.token(), "second-page");
                    Ok(next_page(&["b", "a"], None))
                });
                let mut queue = Queue::default();
                worker.replace_browse_queue(&mut queue, &["a", "a"], "second-page", 0, None);
                let mut recommendations = VecDeque::from([track("recommended")]);
                assert!(
                    !Library {
                        queue: queue.clone(),
                        autoplay,
                        ..Default::default()
                    }
                    .music_autoplay()
                );
                assert!(queue.advance_with_autoplay(
                    Repeat::Off,
                    natural,
                    autoplay,
                    &mut recommendations,
                    |_| false
                ));
                assert_eq!(queue.index, Some(1));
                for repeat in [Repeat::Off, Repeat::All] {
                    assert!(!queue.advance_with_autoplay(
                        repeat,
                        natural,
                        autoplay,
                        &mut recommendations,
                        |_| false
                    ));
                    assert_eq!(queue.index, Some(1));
                    assert_eq!(recommendations.len(), 1);
                }
                assert!(queue.advance(Repeat::One, true));
                assert!(worker.load(None, false).unwrap());
                assert!(worker.load(None, false).unwrap());
                assert!(worker.deliver(&completed, &mut queue, None).unwrap());
                assert_eq!(ids(&queue), ["a", "a", "b", "a"]);
                assert!(!queue.incomplete);
                assert_eq!(
                    Library {
                        queue: queue.clone(),
                        autoplay,
                        ..Default::default()
                    }
                    .music_autoplay(),
                    autoplay
                );
                for index in [2, 3] {
                    assert!(queue.advance_with_autoplay(
                        Repeat::Off,
                        natural,
                        autoplay,
                        &mut recommendations,
                        |_| false
                    ));
                    assert_eq!(queue.index, Some(index));
                    assert_eq!(recommendations.len(), 1);
                }
                assert_eq!(
                    queue.advance_with_autoplay(
                        Repeat::Off,
                        natural,
                        autoplay,
                        &mut recommendations,
                        |_| false
                    ),
                    autoplay
                );
                assert_eq!(recommendations.is_empty(), autoplay);
                assert!(!worker.load(None, false).unwrap());
                assert!(queue.advance(Repeat::All, natural));
                assert_eq!(queue.index, Some(0));
            }
        }
    }

    #[test]
    fn issued_watch_queue_continues_with_autoplay_off_before_repeating() {
        let (mut worker, completed) = Worker::spawn(|request| {
            assert!(matches!(request.continuation, SourceContinuation::Watch(_)));
            assert_eq!(request.continuation.token(), "watch-tail");
            Ok(watch_page(&["lmnopqrstuv", "abcdefghijk"], None, None))
        });
        let watch = watch(&["abcdefghijk", "abcdefghijk"], Some("watch-tail"), None);
        let mut library = Library {
            autoplay: false,
            repeat: Repeat::All,
            ..Default::default()
        };
        library
            .queue
            .replace(watch.queue.clone(), watch.current_index.unwrap());
        worker.attach_watch(&mut library.queue, &watch, None);
        assert!(library.queue.incomplete);
        assert!(!library.music_autoplay());
        assert!(library.queue.advance(library.repeat, true));
        let mut recommendations = VecDeque::from([track("recommendation")]);
        assert!(!library.queue.advance_with_autoplay(
            library.repeat,
            true,
            library.autoplay,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(library.queue.index, Some(1));
        worker.load(None, false).unwrap();
        worker
            .deliver(&completed, &mut library.queue, None)
            .unwrap();
        assert_eq!(
            ids(&library.queue),
            ["abcdefghijk", "abcdefghijk", "lmnopqrstuv", "abcdefghijk"]
        );
        assert!(!library.queue.incomplete);
        assert!(!worker.can_continue());
        for index in [2, 3, 0] {
            assert!(library.queue.advance_with_autoplay(
                library.repeat,
                true,
                library.autoplay,
                &mut recommendations,
                |_| false
            ));
            assert_eq!(library.queue.index, Some(index));
        }
        assert_eq!(recommendations.len(), 1);
    }

    #[test]
    fn issued_watch_queue_rejects_replacements_and_changed_account_sessions() {
        let session = session();
        let other = Arc::new((*session).clone());
        for replace in [false, true] {
            let (mut worker, completed) =
                Worker::spawn(|_| Ok(watch_page(&["lmnopqrstuv"], None, None)));
            let watch = watch(&["abcdefghijk"], Some("watch-tail"), Some(session.clone()));
            let mut queue = Queue::default();
            queue.replace(watch.queue.clone(), 0);
            worker.attach_watch(&mut queue, &watch, Some(session.clone()));
            worker.load(Some(&session), false).unwrap();
            let event = completed.recv_blocking().unwrap();
            if replace {
                queue.replace(vec![track("replacement")], 0);
                assert!(!worker.apply(event, &mut queue, Some(&session)).unwrap());
                assert_eq!(ids(&queue), ["replacement"]);
            } else {
                assert!(worker.apply(event, &mut queue, Some(&other)).is_err());
                assert_eq!(ids(&queue), ["abcdefghijk"]);
                assert!(queue.incomplete);
            }
            assert!(!worker.can_continue());
            assert!(!worker.load(Some(&session), true).unwrap());
        }
    }

    #[test]
    fn cancellation_discards_in_flight_and_queued_requests() {
        let (started, began) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (mut worker, completed) = Worker::spawn(move |request| {
            let token = request.continuation.token();
            started.send(token.to_owned()).unwrap();
            if token == "blocked" {
                resume.recv().unwrap();
            }
            Ok(next_page(&[token], None))
        });
        let mut queue = Queue::default();
        worker.replace_browse_queue(&mut queue, &["old"], "blocked", 0, None);
        worker.load(None, false).unwrap();
        assert_eq!(
            began.recv_timeout(Duration::from_secs(2)).unwrap(),
            "blocked"
        );
        for token in ["discarded", "latest"] {
            worker.replace_browse_queue(&mut queue, &["replacement"], token, 0, None);
            worker.load(None, false).unwrap();
        }
        release.send(()).unwrap();
        assert_eq!(
            began.recv_timeout(Duration::from_secs(2)).unwrap(),
            "latest"
        );
        assert!(worker.deliver(&completed, &mut queue, None).unwrap());
        assert_eq!(ids(&queue), ["replacement", "latest"]);
        assert!(completed.try_recv().is_err());
    }

    #[test]
    fn exact_session_identity_is_required_before_dispatch_and_after_completion() {
        let session = session();
        let other = Arc::new((*session).clone());
        let (mut worker, completed) = Worker::spawn(|_| Ok(next_page(&["private-tail"], None)));
        let mut queue = Queue::default();
        for current in [None, Some(&other)] {
            worker.replace_browse_queue(&mut queue, &["loaded"], "tail", 0, Some(session.clone()));
            assert!(worker.load(current, false).is_err());
            assert!(completed.try_recv().is_err());
            worker.replace_browse_queue(&mut queue, &["loaded"], "tail", 0, Some(session.clone()));
            worker.load(Some(&session), false).unwrap();
            assert!(worker.deliver(&completed, &mut queue, current).is_err());
            assert_eq!(ids(&queue), ["loaded"]);
            assert!(queue.incomplete);
            assert!(!worker.load(current, true).unwrap());
        }
    }

    #[test]
    fn transient_failures_retry_once_per_page_without_appending_twice() {
        let client = local_client();
        let mut calls = 0;
        let (mut worker, completed) = Worker::spawn(move |_| {
            calls += 1;
            match calls {
                1 | 3 => Err(connection_failure(&client)),
                2 => Ok(next_page(&["a"], Some("second"))),
                4 => Ok(next_page(&["a", "tail"], None)),
                _ => panic!("A continuation must have at most one automatic retry"),
            }
        });
        let mut queue = Queue::default();
        worker.replace_browse_queue(&mut queue, &["a", "a"], "first", 1, None);
        for _ in 0..2 {
            worker.load(None, false).unwrap();
            let before = queue.tracks.clone();
            assert!(
                !worker.deliver(&completed, &mut queue, None).unwrap(),
                "A transient failure must start one retry instead of ending the queue"
            );
            assert!(worker.error().is_none());
            assert_eq!(queue.tracks, before);
            assert!(worker.deliver(&completed, &mut queue, None).unwrap());
        }
        assert_eq!(ids(&queue), ["a", "a", "a", "a", "tail"]);
        assert_eq!(queue.index, Some(1));
        assert!(!queue.incomplete);
        assert!(!worker.can_continue());
        assert!(completed.try_recv().is_err());
    }

    #[test]
    fn exhausted_transient_recovery_waits_for_an_explicit_retry() {
        let client = local_client();
        let (called, calls) = mpsc::channel();
        let mut attempt = 0;
        let (mut worker, completed) = Worker::spawn(move |_| {
            attempt += 1;
            called.send(attempt).unwrap();
            if attempt <= 2 {
                return Err(connection_failure(&client));
            }
            Ok(next_page(&["tail"], None))
        });
        let mut queue = Queue::default();
        worker.replace_browse_queue(&mut queue, &["loaded"], "tail", 0, None);
        worker.load(None, false).unwrap();
        assert!(!worker.deliver(&completed, &mut queue, None).unwrap());
        let error = worker.deliver(&completed, &mut queue, None).unwrap_err();
        assert_eq!(worker.error(), Some(error.as_str()));
        assert!(worker.retryable_failure());
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(ids(&queue), ["loaded"]);
        assert!(queue.incomplete);
        assert_eq!(worker.load(None, false).unwrap_err(), error);
        assert!(completed.try_recv().is_err());
        assert!(calls.try_recv().is_err());
        worker.load(None, true).unwrap();
        assert!(worker.deliver(&completed, &mut queue, None).unwrap());
        assert_eq!(calls.try_recv().unwrap(), 3);
        assert_eq!(ids(&queue), ["loaded", "tail"]);
        assert!(!queue.incomplete);
        assert!(worker.error().is_none());
    }

    #[test]
    fn failed_pages_block_recommendations_until_an_explicit_retry_succeeds() {
        let mut calls = 0;
        let (mut worker, completed) = Worker::spawn(move |_| {
            calls += 1;
            if calls == 1 {
                anyhow::bail!("synthetic connection failure");
            }
            Ok(next_page(&["tail"], None))
        });
        let mut queue = Queue::default();
        worker.replace_browse_queue(&mut queue, &["loaded"], "tail", 0, None);
        worker.load(None, false).unwrap();
        assert!(worker.deliver(&completed, &mut queue, None).is_err());
        let mut recommendations = VecDeque::from([track("recommended")]);
        assert!(!queue.advance_with_autoplay(
            Repeat::Off,
            true,
            true,
            &mut recommendations,
            |_| false
        ));
        assert_eq!(recommendations.len(), 1);
        assert!(worker.load(None, false).is_err());
        worker.load(None, true).unwrap();
        worker.deliver(&completed, &mut queue, None).unwrap();
        assert!(
            queue.advance_with_autoplay(Repeat::Off, true, true, &mut recommendations, |_| false)
        );
        assert_eq!(queue.current().unwrap().id, "tail");
        assert_eq!(recommendations.len(), 1);
    }

    #[test]
    fn empty_pages_continue_and_repeated_tokens_are_errors_not_exhaustion() {
        for last_token in [None, Some("first")] {
            let mut responses =
                VecDeque::from([next_page(&[], Some("second")), next_page(&[], last_token)]);
            let (mut worker, completed) =
                Worker::spawn(move |_| Ok(responses.pop_front().unwrap()));
            let mut queue = Queue::default();
            worker.replace_browse_queue(&mut queue, &["loaded"], "first", 0, None);
            worker.load(None, false).unwrap();
            worker.deliver(&completed, &mut queue, None).unwrap();
            assert!(queue.incomplete);
            assert!(!queue.advance(Repeat::All, true));
            worker.load(None, false).unwrap();
            assert_eq!(
                worker.deliver(&completed, &mut queue, None).is_err(),
                last_token.is_some()
            );
            assert_eq!(queue.incomplete, last_token.is_some());
            assert_eq!(ids(&queue), ["loaded"]);
        }
    }

    #[test]
    fn shuffle_fetches_all_continuations_and_keeps_played_tracks_fixed() {
        let (mut worker, completed) = Worker::spawn(|request| {
            Ok(match request.continuation.token() {
                "first" => next_page(&["d", "e"], Some("second")),
                "second" => next_page(&["f", "g"], None),
                _ => panic!("unexpected continuation"),
            })
        });
        let mut queue = Queue::default();
        worker.replace_browse_queue(&mut queue, &["a", "b", "c"], "first", 1, None);
        worker.shuffle(&mut queue, None).unwrap();
        for _ in 0..2 {
            worker.deliver(&completed, &mut queue, None).unwrap();
        }
        assert!(!queue.incomplete);
        assert!(!worker.can_continue());
        assert_eq!(queue.index, Some(1));
        assert_eq!(&ids(&queue)[..2], ["a", "b"]);
        let mut all = ids(&queue);
        all.sort_unstable();
        assert_eq!(all, ["a", "b", "c", "d", "e", "f", "g"]);
        assert!(queue.shuffled);
    }

    #[test]
    fn queue_edits_keep_the_source_and_persistence_omits_request_context() {
        let (mut worker, completed) = Worker::spawn(|_| Ok(next_page(&["a", "tail"], None)));
        let mut queue = Queue::default();
        worker.replace_browse_queue(
            &mut queue,
            &["a", "remove", "b", "c"],
            "private-continuation",
            0,
            Some(session()),
        );
        queue.tracks_mut().insert(1, track("play-next").into());
        assert!(!queue.remove(2));
        queue.shuffle_upcoming();
        let loaded = queue.tracks.clone();
        let saved = serde_json::to_value(&queue).unwrap();
        let mut keys = saved.as_object().unwrap().keys().collect::<Vec<_>>();
        keys.sort();
        assert_eq!(
            keys,
            ["incomplete", "index", "playing_from", "shuffled", "tracks"]
        );
        let mut restored: Queue = serde_json::from_value(saved).unwrap();
        assert!(restored.incomplete);
        assert!(restored.source_id.is_none());
        restored.select(restored.tracks.len() - 1);
        let mut recommendations = VecDeque::from([track("recommended")]);
        assert!(!restored.advance_with_autoplay(
            Repeat::All,
            true,
            true,
            &mut recommendations,
            |_| false
        ));
        let session = worker.source.as_ref().unwrap().session.clone();
        worker.load(session.as_ref(), false).unwrap();
        worker
            .deliver(&completed, &mut queue, session.as_ref())
            .unwrap();
        assert_eq!(queue.tracks[0], loaded[0]);
        let mut all = ids(&queue);
        all.sort_unstable();
        assert_eq!(all, ["a", "a", "b", "c", "play-next", "tail"]);
        assert_eq!(queue.current().unwrap().id, "a");
    }

    #[test]
    fn restart_verifies_source_occurrences_without_replacing_edited_or_shuffled_tracks() {
        for issued in [false, true] {
            for shuffled in [false, true] {
                for signed_in in [false, true] {
                    let original: Vec<String> = (0..177)
                        .map(|i| format!("{:011}", if i == 7 || i == 80 { 0 } else { i % 173 }))
                        .collect();
                    let initial: Vec<&str> = original[..100].iter().map(String::as_str).collect();
                    let (mut worker, _) = Worker::spawn(|_| panic!());
                    let mut queue = Queue::default();
                    let old_session = signed_in.then(session);
                    if issued {
                        let watch = watch(&initial, Some("secret-old-token"), old_session.clone());
                        queue.replace(watch.queue.clone(), 7);
                        worker.attach_watch(&mut queue, &watch, old_session);
                    } else {
                        worker.replace_queue(
                            &mut queue,
                            &page(&initial, Some("secret-old-token")),
                            7,
                            PageRequest::Collection("VLPLsynthetic".into()),
                            old_session,
                        );
                    }
                    queue.tracks_mut().insert(8, track("manual-next").into());
                    queue.remove(15);
                    queue.move_track(35, 9);
                    if shuffled {
                        queue.shuffle_upcoming();
                    }
                    let before = queue.tracks.clone();
                    let selected = queue.current().unwrap().clone();
                    let serialized = serde_json::to_string(&queue).unwrap();
                    for secret in [
                        "secret-old-token",
                        "cookie",
                        "visitor",
                        "authuser",
                        "data_sync_id",
                        "synthetic-user",
                    ] {
                        assert!(
                            !serialized.contains(secret),
                            "Saved queue contains {secret}"
                        );
                    }
                    drop(worker);
                    let mut queue: Queue = serde_json::from_str(&serialized).unwrap();
                    let renewed = signed_in.then(|| account("synthetic-user||", None));
                    let current = renewed.clone();
                    let source_tracks = original.clone();
                    let (mut worker, events) = Worker::spawn(move |request| {
                        assert!(same_session(request.session.as_ref(), current.as_ref()));
                        if let SourceContinuation::Restore(saved) = &request.continuation {
                            assert_eq!(saved.loaded.as_slice(), &source_tracks[..100]);
                            // A fresh session may use different page boundaries.
                            let first: Vec<&str> =
                                source_tracks[..60].iter().map(String::as_str).collect();
                            let rest: Vec<&str> =
                                source_tracks[60..].iter().map(String::as_str).collect();
                            return resume_prefix(
                                saved,
                                next_page(&first, Some("fresh-token")),
                                &mut request.prefix_tokens,
                                |_| Ok(next_page(&rest, None)),
                            );
                        }
                        panic!("Restoration must reacquire the source, not replay an old token");
                    });
                    assert!(!worker.can_continue());
                    assert!(events.try_recv().is_err());
                    worker.restore(&mut queue, renewed.as_ref());
                    worker.load(renewed.as_ref(), false).unwrap();
                    worker
                        .deliver(&events, &mut queue, renewed.as_ref())
                        .unwrap();
                    assert_eq!(queue.index, Some(7));
                    assert_eq!(queue.current(), Some(&selected));
                    assert_eq!(queue.shuffled, shuffled);
                    assert!(!queue.incomplete);
                    if !shuffled {
                        assert_eq!(&queue.tracks[..100], before.as_slice());
                        queue.select(99);
                        assert!(queue.advance(Repeat::Off, false));
                        assert_eq!(queue.current().unwrap().id, original[100]);
                    }
                    let mut expected: Vec<_> = before
                        .iter()
                        .map(|track| track.id.as_str())
                        .chain(original[100..].iter().map(String::as_str))
                        .collect();
                    let mut actual = ids(&queue);
                    expected.sort_unstable();
                    actual.sort_unstable();
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn restored_static_queue_rejects_back_edges_before_appending() {
        // Four pages of two occurrences. Vary where the saved prefix ends and
        // whether the final page ends the playlist or points back to any cursor.
        let rows = ["a", "b", "a", "c", "c", "b", "a", "d"];
        let cursors = ["A", "B", "C"];
        for prefix in 1..=rows.len() {
            for back_edge in [None, Some("A"), Some("B"), Some("C")] {
                let mut queue = Queue::default();
                let (mut worker, _) = Worker::spawn(|_| panic!());
                worker.replace_queue(
                    &mut queue,
                    &page(&rows[..prefix], Some("previous-session")),
                    prefix - 1,
                    PageRequest::Collection("VLPLtest".into()),
                    None,
                );
                let mut queue =
                    serde_json::from_value(serde_json::to_value(queue).unwrap()).unwrap();
                let (sent, calls) = std::sync::mpsc::channel();
                let (mut worker, events) = Worker::spawn(move |request| {
                    request.read(|next| {
                        if matches!(next, SourceContinuation::Restore(_)) {
                            return Ok(next_page(&rows[..2], Some("A")));
                        }
                        let token = next.token();
                        sent.send(token.to_owned()).unwrap();
                        let page = cursors.iter().position(|cursor| *cursor == token).unwrap() + 1;
                        Ok(next_page(
                            &rows[2 * page..2 * page + 2],
                            cursors.get(page).copied().or(back_edge),
                        ))
                    })
                });
                worker.restore(&mut queue, None);
                let mut error = None;
                for _ in 0..=cursors.len() {
                    if !worker.load(None, false).unwrap() {
                        break;
                    }
                    if let Err(reason) =
                        worker.apply(events.recv_blocking().unwrap(), &mut queue, None)
                    {
                        error = Some(reason);
                        break;
                    }
                }

                // The oracle reads the original occurrence list directly. A back
                // edge rejects the final page as a unit, including its new rows.
                let end = if back_edge.is_some() {
                    prefix.max(6)
                } else {
                    rows.len()
                };
                assert_eq!(
                    ids(&queue),
                    rows[..end],
                    "prefix={prefix}, edge={back_edge:?}"
                );
                assert_eq!(queue.index, Some(prefix - 1));
                assert_eq!(calls.try_iter().collect::<Vec<_>>(), cursors);
                assert_eq!(
                    error
                        .as_deref()
                        .is_some_and(|s| s.contains("repeated a queue page")),
                    back_edge.is_some()
                );
                assert_eq!(queue.incomplete, back_edge.is_some());
            }
        }
    }

    #[test]
    fn reselecting_a_playlist_picks_up_changed_occurrences_and_resumes_after_them() {
        let (mut worker, events) =
            Worker::spawn(|request| request.read(|_| Ok(next_page(&["a", "a", "c"], None))));
        let mut queue = Queue::default();
        let playlist = || PageRequest::for_page("VLPLmix");
        let mut page = page(&["a", "a", "b"], Some("more"));
        worker.replace_queue(&mut queue, &page, 0, playlist(), None);

        page.continuation = None;
        page.saved_without_rest = true;
        let items = &mut page.shelves[0].items;
        items.pop();
        let second = items[1].track_mut().expect("second copy");
        second.details.set_video_id = Some("second-copy".into());
        assert_eq!(ids(&queue), ["a", "a", "b"]);
        assert_eq!(queue.track(1).unwrap().details.set_video_id, None);

        worker.replace_queue(&mut queue, &page, 1, playlist(), None);
        assert!(worker.load(None, false).unwrap());
        worker.deliver(&events, &mut queue, None).unwrap();
        assert_eq!(ids(&queue), ["a", "a", "c"]);
        assert_eq!(
            queue.current().unwrap().details.set_video_id.as_deref(),
            Some("second-copy")
        );
    }

    #[test]
    fn a_queue_from_a_saved_copy_loads_the_rest_of_its_list() {
        let (mut worker, events) = Worker::spawn(|request| {
            request.read(|next| {
                Ok(match next {
                    SourceContinuation::Restore(_) => next_page(&["a", "b", "c"], Some("next")),
                    _ => next_page(&["d"], None),
                })
            })
        });
        let mut saved = page(&["a", "b"], None);
        let mut queue = Queue::default();
        let playlist = || PageRequest::for_page("VLPLlong");
        worker.replace_queue(&mut queue, &saved, 1, playlist(), None);
        assert!(!queue.incomplete, "The saved copy is the whole list");

        saved.saved_without_rest = true;
        worker.replace_queue(&mut queue, &saved, 1, playlist(), None);
        while worker.load(None, false).unwrap() {
            worker.deliver(&events, &mut queue, None).unwrap();
        }
        assert_eq!(ids(&queue), ["a", "b", "c", "d"]);
        assert_eq!(queue.index, Some(1));
        assert!(!queue.incomplete);
    }

    #[test]
    fn shuffling_liked_music_loads_every_song() {
        let mut pages = vec![next_page(&["d"], None), next_page(&["c"], Some("last"))];
        let (mut worker, events) = Worker::spawn(move |_| Ok(pages.pop().unwrap()));
        let mut queue = Queue::default();
        worker.replace_queue(
            &mut queue,
            &page(&["a", "b"], Some("next")),
            0,
            PageRequest::for_page("VLLM"),
            None,
        );
        worker.shuffle(&mut queue, None).unwrap();
        worker.deliver(&events, &mut queue, None).unwrap();
        assert!(matches!(
            worker.source.as_ref().unwrap().state,
            State::Loading(_)
        ));
        worker.deliver(&events, &mut queue, None).unwrap();
        let mut songs = ids(&queue);
        songs.sort_unstable();
        assert_eq!(songs, ["a", "b", "c", "d"]);
        assert!(!queue.incomplete);
    }

    #[test]
    fn a_sorted_playlist_queue_loads_its_remaining_songs_after_a_restart() {
        let mut sorted = page(&["d", "a", "c"], Some("sorted-next"));
        sorted.custom_reload = true;
        let mut queue = Queue::default();
        let (mut worker, events) = Worker::spawn(|_| Ok(next_page(&["c", "b"], Some("more"))));
        worker.replace_queue(
            &mut queue,
            &sorted,
            1,
            PageRequest::for_page("VLPLsorted"),
            None,
        );
        worker.load(None, false).unwrap();
        worker.deliver(&events, &mut queue, None).unwrap();
        assert_eq!(ids(&queue), ["d", "a", "c", "c", "b"]);
        let saved = serde_json::to_string(&queue).unwrap();

        let mut queue: Queue = serde_json::from_str(&saved).unwrap();
        let (mut worker, events) = Worker::spawn(|request| {
            request.read(|next| {
                Ok(match next {
                    SourceContinuation::Restore(_) => next_page(&["a", "b", "c"], Some("default")),
                    _ => next_page(&["c", "d", "e"], None),
                })
            })
        });
        worker.restore(&mut queue, None);
        for _ in 0..2 {
            worker.load(None, false).unwrap();
            worker.deliver(&events, &mut queue, None).unwrap();
        }
        assert_eq!(ids(&queue), ["d", "a", "c", "c", "b", "e"]);
        assert_eq!(queue.index, Some(1));
        assert!(!queue.incomplete);
    }

    #[test]
    fn a_podcast_show_queue_loads_more_episodes_after_a_restart_and_a_new_episode() {
        let (mut worker, _) = Worker::spawn(|_| panic!());
        let mut queue = Queue::default();
        worker.replace_queue(
            &mut queue,
            &page(&["episode1", "episode2"], Some("show-next")),
            1,
            PageRequest::for_page("MPSPPLshow"),
            None,
        );
        drop(worker);
        let mut queue: Queue =
            serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        let (mut worker, events) = Worker::spawn(|request| {
            request.read(|next| {
                let SourceContinuation::Restore(saved) = next else {
                    panic!("A restart reopens the show instead of replaying an old token")
                };
                assert!(
                    matches!(&saved.target, SavedTarget::Browse(id) if id == "MPSPPLshow" && reloadable_browse(id))
                );
                Ok(next_page(
                    &["newepisode", "episode1", "episode2", "episode3"],
                    None,
                ))
            })
        });
        worker.restore(&mut queue, None);
        assert!(worker.load(None, false).unwrap(), "The saved show reloads");
        worker.deliver(&events, &mut queue, None).unwrap();
        assert_eq!(
            ids(&queue),
            ["episode1", "episode2", "newepisode", "episode3"]
        );
        assert_eq!(queue.index, Some(1));
        assert!(!queue.incomplete);
    }

    #[test]
    fn curated_liked_and_saved_episode_queues_restore_while_unreloadable_ids_do_not_persist() {
        for id in [
            "VLRDCLAK5uy_k0UsUzNCizrQpUspNsoj2iO-EsevEywLY",
            "VLLM",
            "VLSE",
            "VLPLsource",
            "VLOLAK5uy_album",
            "MPREbalbum",
            "MPSPPLshow",
            "FEmusic_liked_videos",
            "FEmusic_library_privately_owned_tracks",
        ] {
            assert!(
                matches!(PageRequest::for_page(id), PageRequest::Collection(ref saved) if saved == id),
                "{id} must map to PageRequest::Collection"
            );
        }
        for id in [
            "VLunknown",
            "VLRDother",
            "VLLMextra",
            "VLSEextra",
            "FEmusic_home",
            "UCartist",
        ] {
            assert!(
                matches!(PageRequest::for_page(id), PageRequest::Browse),
                "{id} must map to PageRequest::Browse"
            );
            let (mut worker, _) = Worker::spawn(|_| panic!());
            let mut queue = Queue::default();
            worker.replace_queue(
                &mut queue,
                &page(&["track1"], Some("next-page")),
                0,
                PageRequest::for_page(id),
                None,
            );
            assert!(
                queue.source.is_none(),
                "unreloadable {id} must never persist a SavedTarget::Browse"
            );
        }

        for id in [
            "VLRDCLAK5uy_k0UsUzNCizrQpUspNsoj2iO-EsevEywLY",
            "VLLM",
            "VLSE",
            "MPSPPLshow",
            "FEmusic_liked_videos",
        ] {
            let (mut worker, _) = Worker::spawn(|_| panic!());
            let mut queue = Queue::default();
            worker.replace_queue(
                &mut queue,
                &page(&["track1", "track2"], Some("old-token")),
                1,
                PageRequest::for_page(id),
                None,
            );
            assert_eq!(
                queue.source.as_ref().and_then(SavedSource::browse_id),
                Some(id)
            );
            drop(worker);
            let mut queue: Queue =
                serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
            let expected_id = id.to_owned();
            let (mut worker, events) = Worker::spawn(move |request| {
                request.read(|next| {
                    let SourceContinuation::Restore(saved) = next else {
                        panic!("Restart must restore from the saved browse ID");
                    };
                    assert!(
                        matches!(&saved.target, SavedTarget::Browse(saved_id) if saved_id == &expected_id && reloadable_browse(saved_id))
                    );
                    Ok(next_page(&["track1", "track2", "track3"], None))
                })
            });
            worker.restore(&mut queue, None);
            assert!(worker.load(None, false).unwrap());
            worker.deliver(&events, &mut queue, None).unwrap();
            assert_eq!(ids(&queue), ["track1", "track2", "track3"]);
            assert!(!queue.incomplete);
            assert!(queue.advance(Repeat::All, false));
            assert_eq!(queue.index, Some(2));
        }
    }

    #[test]
    fn a_changed_collection_goes_on_with_the_songs_it_has_not_given_yet() {
        type Pages = &'static [&'static [&'static str]];
        let cases: [(Pages, &[&str]); 4] = [
            (&[&["b", "a", "new"], &["c", "d"]], &["new", "d"]),
            (&[&["a", "b"], &["d", "c", "new"]], &["d", "new"]),
            (&[&["a", "b"]], &[]),
            (&[&["b", "c"]], &[]),
        ];
        for (pages, rest) in cases {
            let mut queue = Queue::default();
            queue.replace(vec![track("a"), track("manual"), track("c")], 2);
            queue.incomplete = true;
            queue.source = Some(SavedSource {
                target: SavedTarget::Browse("VLPLsynthetic".into()),
                loaded: Arc::new(vec!["a".into(), "b".into(), "c".into()]),
                shuffled: false,
                reordered: false,
            });
            let mut index = 0;
            let (mut worker, events) = Worker::spawn(move |request| {
                request.read(|_| {
                    index += 1;
                    let token = index.to_string();
                    Ok(next_page(
                        pages[index - 1],
                        (index < pages.len()).then_some(token.as_str()),
                    ))
                })
            });
            worker.restore(&mut queue, None);
            while queue.incomplete {
                worker.load(None, false).unwrap();
                worker.deliver(&events, &mut queue, None).unwrap();
            }
            assert_eq!(ids(&queue), [&["a", "manual", "c"], rest].concat());
            assert_eq!(queue.index, Some(2));
            if rest.is_empty() {
                assert!(queue.advance_with_autoplay(
                    Repeat::Off,
                    true,
                    true,
                    &mut VecDeque::from([track("radio")]),
                    |_| false
                ));
            }
        }
    }

    #[test]
    fn restarted_mixes_keep_edits_and_append_unique_fresh_recommendations() {
        for endpoint in [
            json!({"videoId":"abcdefghijk", "playlistId":"RDAMVMabcdefghijk", "params":"wAEB"}),
            json!({"videoId":"abcdefghijk"}),
        ] {
            for shuffled in [false, true] {
                let mut watch = watch(
                    &["abcdefghijk", "removed0000", "lmnopqrstuv"],
                    Some("private-old-token"),
                    Some(session()),
                );
                watch.source_target = Some(WatchTarget::try_from(endpoint.clone()).unwrap());
                let mut queue = Queue::default();
                queue.replace(watch.queue.clone(), 0);
                let (mut worker, _) = Worker::spawn(|_| panic!());
                worker.attach_watch(&mut queue, &watch, Some(session()));
                queue.remove(1);
                queue.tracks_mut().insert(1, track("manual-next").into());
                queue.move_track(2, 1);
                if shuffled {
                    queue.shuffle_upcoming();
                }
                let before = queue.tracks.clone();
                let saved = serde_json::to_string(&queue).unwrap();
                for secret in [
                    "private-old-token",
                    "cookie",
                    "authuser",
                    "synthetic-user",
                    "data_sync_id",
                ] {
                    assert!(!saved.contains(secret));
                }
                drop(worker);
                let mut queue: Queue = serde_json::from_str(&saved).unwrap();
                queue.select(queue.tracks.len() - 1);
                assert!(
                    !queue.advance(Repeat::All, false),
                    "Repeat All must wait for more mix tracks"
                );
                // Recommendations can change completely and include removed tracks,
                // manual additions and duplicates, including on later pages.
                let fresh_session = account("synthetic-user||", None);
                let expected_session = fresh_session.clone();
                let (mut worker, events) = Worker::spawn(move |request| {
                    assert!(same_session(
                        request.session.as_ref(),
                        Some(&expected_session)
                    ));
                    match &request.continuation {
                        SourceContinuation::Restore(saved) => {
                            assert!(saved.target.is_generated());
                            Ok(next_page(
                                &[
                                    "lmnopqrstuv",
                                    "removed0000",
                                    "manual-next",
                                    "fresh-first",
                                    "fresh-first",
                                ],
                                Some("fresh-token"),
                            ))
                        }
                        _ => Ok(next_page(
                            &["fresh-first", "fresh-next"],
                            Some("next-token"),
                        )),
                    }
                });
                assert!(!worker.can_continue());
                worker.restore(&mut queue, Some(&fresh_session));
                for _ in 0..2 {
                    worker.load(Some(&fresh_session), false).unwrap();
                    worker
                        .deliver(&events, &mut queue, Some(&fresh_session))
                        .unwrap();
                    assert!(
                        matches!(worker.source.as_ref().unwrap().state, State::Ready),
                        "Shuffling an endless mix must not eagerly load every page"
                    );
                }
                assert_eq!(&queue.tracks[..before.len()], before.as_slice());
                let mut appended = ids(&queue)[before.len()..].to_vec();
                appended.sort_unstable();
                assert_eq!(appended, ["fresh-first", "fresh-next"]);
                assert!(queue.advance(Repeat::All, false));
                assert!(matches!(
                    queue.current().unwrap().id.as_str(),
                    "fresh-first" | "fresh-next"
                ));
                assert!(queue.incomplete);
                assert!(queue.source.is_some());
                let saved_again: Queue =
                    serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
                assert!(
                    saved_again
                        .source
                        .unwrap()
                        .loaded
                        .iter()
                        .any(|id| id == "fresh-next")
                );
            }
        }
    }

    #[test]
    #[ignore = "reacquires public radio and single-song mix queues under a fresh guest session"]
    fn live_public_mix_restore() {
        let catalog = Catalog::new().unwrap();
        let seed = catalog
            .search_filtered(
                "Khruangbin August 10",
                SearchFilter::Songs,
                SearchScope::Catalog,
            )
            .unwrap()
            .tracks()
            .into_iter()
            .find(|track| {
                track
                    .details
                    .watch
                    .as_ref()
                    .is_some_and(|target| target.is_single_video())
            })
            .expect("Search must provide a single-song destination");
        for (seed, mode) in [
            (seed.mix(), crate::watch::WatchMode::Issued),
            (seed.clone(), crate::watch::WatchMode::Details),
        ] {
            let watch = catalog.watch(&seed, mode).unwrap();
            assert!(watch.continuation.is_some());
            let (mut worker, _) = Worker::start();
            let mut queue = Queue::default();
            queue.replace(watch.queue.clone(), 0);
            worker.attach_watch(&mut queue, &watch, None);
            let saved = serde_json::to_string(&queue).unwrap();
            drop(worker);
            let mut queue: Queue = serde_json::from_str(&saved).unwrap();
            let cached = queue.tracks.clone();
            let (mut worker, events) = Worker::start();
            queue.select(cached.len() - 1);
            assert!(!queue.advance(Repeat::All, false));
            worker.restore(&mut queue, None);
            for _ in 0..8 {
                worker.load(None, false).unwrap();
                worker.deliver(&events, &mut queue, None).unwrap();
                if queue.tracks.len() > cached.len() {
                    break;
                }
                assert!(
                    queue.incomplete,
                    "Public mix ended without fresh recommendations"
                );
            }
            assert_eq!(&queue.tracks[..cached.len()], cached.as_slice());
            let mut seen: HashSet<_> = cached.iter().map(|track| &track.id).collect();
            assert!(
                queue.tracks[cached.len()..]
                    .iter()
                    .all(|track| seen.insert(&track.id))
            );
            assert!(queue.advance(Repeat::All, false));
            assert_eq!(queue.index, Some(cached.len()));
            println!(
                "PUBLIC_MIX_RESTORE mode={mode:?} seed={} cached={} loaded={} next={}",
                seed.title,
                cached.len(),
                queue.tracks.len(),
                queue.current().unwrap().title
            );
        }
    }

    #[test]
    fn restarted_server_shuffled_playlist_deduplicates_instead_of_requiring_prefix() {
        let collection_shuffle = CollectionPlayback {
            id: "VLPLshuffled".into(),
            order: PlaybackOrder::Shuffled,
            artist_action: None,
            actions: None,
        };
        for (endpoint, collection, strip_shuffled_flag) in [
            (
                json!({"playlistId": "PLshuffled", "params": "wAEB8gECKAE%3D"}),
                None,
                true,
            ),
            (
                json!({"playlistId": "OLAK5uy_shuffled", "params": "wAEB8gECGAE%3D"}),
                None,
                true,
            ),
            (
                json!({"playlistId": "PLshuffled", "params": "custom-shuffle%3D"}),
                Some(collection_shuffle),
                false,
            ),
        ] {
            let target = WatchTarget::try_from(endpoint).unwrap();
            assert!(target.restorable());
            assert!(!target.is_generated());
            let mut initial = watch(
                &["track000001", "removed0001", "track000002"],
                Some("old-token"),
                None,
            );
            initial.source_target = Some(target);
            let mut queue = Queue::default();
            queue.replace(initial.queue.clone(), 0);
            queue.collection = collection;
            let (mut worker, _) = Worker::spawn(|_| panic!());
            worker.attach_watch(&mut queue, &initial, None);
            queue.remove(1);
            queue.tracks_mut().insert(1, track("manual00001").into());
            let before = queue.tracks.clone();

            let mut saved = serde_json::to_value(&queue).unwrap();
            if strip_shuffled_flag {
                saved["source"].as_object_mut().unwrap().remove("shuffled");
            }
            drop(worker);

            let mut queue: Queue = serde_json::from_value(saved).unwrap();
            let (mut worker, events) = Worker::spawn(|request| {
                request.read(|next| match next {
                    SourceContinuation::Restore(_) => Ok(watch_page(
                        &[
                            "track000002",
                            "removed0001",
                            "manual00001",
                            "fresh000001",
                            "fresh000001",
                        ],
                        Some("fresh-page-2"),
                        None,
                    )),
                    SourceContinuation::Watch(continuation)
                        if continuation.token() == "fresh-page-2" =>
                    {
                        Ok(watch_page(
                            &["track000001", "fresh000001", "fresh000002"],
                            None,
                            None,
                        ))
                    }
                    _ => panic!("unexpected continuation"),
                })
            });
            worker.restore(&mut queue, None);
            worker.load(None, false).unwrap();
            assert!(worker.deliver(&events, &mut queue, None).unwrap());
            assert!(queue.incomplete);
            worker.load(None, false).unwrap();
            assert!(worker.deliver(&events, &mut queue, None).unwrap());
            assert!(!queue.incomplete);
            assert_eq!(&queue.tracks[..before.len()], before.as_slice());
            assert_eq!(&ids(&queue)[before.len()..], ["fresh000001", "fresh000002"]);
        }
    }

    #[test]
    fn shuffled_playlist_keeps_songs_it_lists_twice() {
        let mut initial = watch(&["track000001", "track000002"], Some("page-2"), None);
        initial.source_target = Some(
            WatchTarget::try_from(json!({
                "playlistId": "PLshuffled", "params": "wAEB8gECKAE%3D"
            }))
            .unwrap(),
        );
        let mut queue = Queue::default();
        queue.replace(initial.queue.clone(), 0);
        let (mut worker, events) = Worker::spawn(|request| {
            request.read(|_| {
                Ok(watch_page(
                    &["track000001", "track000003", "track000003"],
                    None,
                    None,
                ))
            })
        });
        worker.attach_watch(&mut queue, &initial, None);
        worker.load(None, false).unwrap();
        assert!(worker.deliver(&events, &mut queue, None).unwrap());
        assert_eq!(
            ids(&queue),
            [
                "track000001",
                "track000002",
                "track000001",
                "track000003",
                "track000003"
            ]
        );
    }

    #[test]
    fn liked_music_keeps_playing_after_a_restart_when_another_song_was_liked() {
        for started_with_play in [false, true] {
            let (mut worker, _) = Worker::spawn(|_| panic!());
            let mut queue = Queue::default();
            if started_with_play {
                let mut issued = watch(&["track000001", "track000002"], Some("old-token"), None);
                issued.source_target = WatchTarget::try_from(json!({"playlistId": "LM"}))
                    .ok()
                    .filter(WatchTarget::restorable);
                queue.replace(issued.queue.clone(), 1);
                worker.attach_watch(&mut queue, &issued, None);
            } else {
                worker.replace_queue(
                    &mut queue,
                    &page(&["track000001", "track000002"], Some("old-token")),
                    1,
                    PageRequest::for_page("VLLM"),
                    None,
                );
            }
            let saved = serde_json::to_string(&queue).unwrap();
            drop(worker);

            let mut queue: Queue = serde_json::from_str(&saved).unwrap();
            let (mut worker, events) = Worker::spawn(|request| {
                request.read(|_| {
                    Ok(next_page(
                        &["newlikesong", "track000001", "track000002", "track000003"],
                        None,
                    ))
                })
            });
            worker.restore(&mut queue, None);
            assert!(worker.load(None, false).unwrap());
            worker.deliver(&events, &mut queue, None).unwrap();
            assert_eq!(
                ids(&queue),
                ["track000001", "track000002", "newlikesong", "track000003"]
            );
        }
    }
}
