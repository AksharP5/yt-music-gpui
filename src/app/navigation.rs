//! Routes, catalog workers, request generations, navigation history, and page loading.

use super::pages::{GuestRows, items::track_menu};
use super::*;
use crate::catalog::{BrowseChoice, LibraryFilters, PlaylistSuggestions};
use crate::playlist_choices::{ChoiceList, Choices, LIKED_MUSIC_ART};
use crate::search::{SearchChips, Suggestion};
use std::sync::{Mutex, PoisonError, atomic::AtomicUsize, mpsc};

#[derive(Clone, PartialEq)]
pub(in crate::app) enum Route {
    Home,
    Explore,
    Search(Search),
    Browse(BrowseLink),
    Liked,
    Recent,
    Saved,
    Library(Section),
}
impl Route {
    fn playlist_rows_id(&self) -> Option<Arc<str>> {
        match self {
            Self::Browse(link) if link.id.starts_with("VL") || link.id.starts_with("MPRE") => {
                Some(Arc::from(link.id.as_str()))
            }
            _ => None,
        }
    }

    pub(in crate::app) fn same_page(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Home, Self::Browse(link)) | (Self::Browse(link), Self::Home) => {
                link.id == "FEmusic_home" && link.params.is_none() && link.chart_country.is_none()
            }
            (Self::Explore, Self::Browse(link)) | (Self::Browse(link), Self::Explore) => {
                link.id == "FEmusic_explore"
                    && link.params.is_none()
                    && link.chart_country.is_none()
            }
            (left, right) if left.is_history() && right.is_history() => true,
            (left, right) if left.is_liked() && right.is_liked() => true,
            (left, right) if left.is_saved_episodes() && right.is_saved_episodes() => true,
            (Self::Browse(left), Self::Browse(right)) => {
                left.id == right.id
                    && left.params == right.params
                    && left.chart_country == right.chart_country
            }
            _ => self == other,
        }
    }

    /// The browse ID of a collection page, including signed-in auto playlists
    /// (`Liked Music` / `VLLM` and `Episodes for Later` / `VLSE`).
    pub(in crate::app) fn collection_browse_id(&self, signed_in: bool) -> Option<&str> {
        match self {
            Self::Browse(link) => Some(&link.id),
            Self::Liked | Self::Library(Section::Liked) if signed_in => Some(LIKED_MUSIC_ID),
            Self::Library(Section::Episodes) if signed_in => Some(SAVED_EPISODES_ID),
            _ => None,
        }
    }

    /// The account library page behind a library route.
    pub(in crate::app) fn library_section(&self) -> Option<Section> {
        match self {
            Self::Liked => Some(Section::Liked),
            Self::Recent => Some(Section::History),
            Self::Saved => Some(Section::Landing),
            Self::Library(section) => Some(*section),
            _ => None,
        }
    }
    #[expect(clippy::expect_used, reason = "every library route has a section")]
    pub(super) fn page_query(&self, page: &Page) -> Query {
        if let Some(reload) = page
            .podcast
            .as_ref()
            .and_then(|podcast| podcast.reload.as_ref())
        {
            return Query::Reload(reload.clone());
        }
        if let Some(reload) = page
            .library
            .as_ref()
            .and_then(|library| library.reload.as_ref())
        {
            return Query::Reload(reload.clone());
        }
        if let Some(reload) = page.selected_sort().and_then(|sort| sort.reload.as_ref()) {
            return Query::Reload(reload.clone());
        }
        if page.podcast.is_none()
            && let Some(reload) = page
                .playlist_sort
                .iter()
                .find(|choice| choice.selected && choice.label != "Default ordering")
                .and_then(|choice| choice.reload.as_ref())
        {
            return Query::Reload(reload.clone());
        }
        match self {
            Route::Home => Query::Home,
            Route::Explore => Query::Explore,
            Route::Search(search) => Query::Search(search.clone()),
            Route::Browse(link) => Query::Browse(link.clone()),
            Route::Liked | Route::Recent | Route::Saved | Route::Library(_) => {
                Query::Library(self.library_section().expect("library route"))
            }
        }
    }

    /// The page `link` leads to, as the sidebar opens it for the account's own pages.
    pub(in crate::app) fn of_link(link: BrowseLink) -> Self {
        match Section::from_browse_id(&link.id) {
            Some(Section::Landing) => Self::Saved,
            Some(section) => Self::Library(section),
            None if link.id == "FEmusic_explore" => Self::Explore,
            None => Self::Browse(link),
        }
    }
    pub(in crate::app) fn is_artist(&self) -> bool {
        matches!(self, Self::Browse(link) if link.id.starts_with("UC"))
    }

    pub(in crate::app) fn is_album(&self) -> bool {
        matches!(self, Self::Browse(link) if link.id.starts_with("MPRE"))
    }

    pub(in crate::app) fn is_podcast_show(&self) -> bool {
        matches!(self, Self::Browse(link) if link.id.starts_with("MPSP"))
    }

    pub(in crate::app) fn is_home(&self) -> bool {
        matches!(self, Self::Home)
            || matches!(self, Self::Browse(link) if link.id == "FEmusic_home")
    }

    pub(in crate::app) fn is_history(&self) -> bool {
        matches!(self, Self::Recent | Self::Library(Section::History))
            || matches!(
                self,
                Self::Browse(link)
                    if Section::from_browse_id(&link.id) == Some(Section::History)
                        && link.params.is_none()
                        && link.chart_country.is_none()
            )
    }

    /// Whether this Library page lists only collections the account saved or follows.
    pub(in crate::app) fn lists_saved_collections(&self) -> bool {
        matches!(
            self,
            Self::Saved
                | Self::Library(
                    Section::Albums
                        | Section::Playlists
                        | Section::Subscriptions
                        | Section::Profiles
                        | Section::Podcasts
                        | Section::Channels
                )
        )
    }

    pub(in crate::app) fn is_liked(&self) -> bool {
        matches!(self, Self::Liked | Self::Library(Section::Liked))
            || matches!(
                self,
                Self::Browse(link)
                    if link.id == LIKED_MUSIC_ID
                        && link.params.is_none()
                        && link.chart_country.is_none()
            )
    }

    pub(in crate::app) fn is_saved_episodes(&self) -> bool {
        matches!(self, Self::Library(Section::Episodes))
            || matches!(
                self,
                Self::Browse(link)
                    if link.id == SAVED_EPISODES_ID
                        && link.params.is_none()
                        && link.chart_country.is_none()
            )
    }

    /// The page a card or row for `item` opens, unless it plays instead.
    pub(in crate::app) fn of_item<'a>(item: impl Into<Row<'a>>) -> Option<Self> {
        match item.into() {
            Row::Navigation(link) => Some(Self::Browse(link.as_ref().clone())),
            Row::Collection(collection) => Some(Self::Browse(BrowseLink::new(
                collection.id.clone(),
                collection.title.clone(),
            ))),
            Row::Track(_) => None,
        }
    }

    /// The read for this route's first page, or None for a guest's local library.
    pub(super) fn first_query(&self, signed_in: bool) -> Option<Query> {
        Some(match self {
            Self::Home => Query::Home,
            Self::Explore => Query::Explore,
            Self::Search(search) => Query::Search(search.clone()),
            Self::Browse(link) => Query::Browse(link.clone()),
            _ if signed_in => Query::Library(self.library_section()?),
            _ => return None,
        })
    }

    fn loading_title(&self) -> String {
        match self {
            Self::Home => "Home".into(),
            Self::Explore => "Explore".into(),
            Self::Search(search) => format!("Results for \"{}\"", search.query),
            Self::Browse(link) => link.title.clone(),
            _ => self
                .library_section()
                .map(|section| section.title().into())
                .unwrap_or_default(),
        }
    }
}
#[derive(Clone)]
pub(in crate::app) enum Query {
    Home,
    Explore,
    Search(Search),
    Browse(BrowseLink),
    More {
        token: Continuation,
        search: Option<Search>,
    },
    Library(Section),
    PrefetchHistory,
    /// The page behind a link the pointer rests on.
    ReadAhead(Box<Query>),
    SidebarPlaylists,
    SidebarMore(Continuation),
    PlaylistChoices(crate::library::SharedTracks),
    PlaylistMetadata(sync::PlaylistRefresh),
    PlaylistSuggestions {
        playlist: BrowseLink,
        token: Option<Continuation>,
    },
    /// The first page for a server-provided sort or podcast filter.
    Reload(Continuation),
    Revalidate(Box<Query>),
}
impl Query {
    pub(in crate::app) fn target(&self) -> CatalogTarget {
        match self {
            Self::SidebarPlaylists | Self::SidebarMore(_) => CatalogTarget::Sidebar,
            Self::PrefetchHistory => CatalogTarget::HistoryPrefetch,
            Self::ReadAhead(_) => CatalogTarget::ReadAhead,
            Self::PlaylistChoices(_) => CatalogTarget::PlaylistChoices,
            Self::PlaylistMetadata(_) => CatalogTarget::PlaylistMetadata,
            Self::PlaylistSuggestions { .. } => CatalogTarget::Suggestions,
            Self::Revalidate(query) => query.target(),
            _ => CatalogTarget::Page,
        }
    }
}
#[derive(Clone)]
pub(in crate::app) struct Job {
    pub(in crate::app) id: u64,
    pub(in crate::app) account_revision: u64,
    pub(in crate::app) account_generation: u64,
    pub(in crate::app) history_generation: u64,
    pub(in crate::app) query: Query,
    pub(in crate::app) session: Option<Arc<Session>>,
    search_chips: Option<Arc<SearchChips>>,
}
pub(in crate::app) struct CatalogResult<T = Page> {
    pub(in crate::app) job: Job,
    pub(in crate::app) result: Result<T, String>,
    pub(in crate::app) session_rejected: bool,
}

impl<T> CatalogResult<T> {
    fn from_read(job: Job, result: anyhow::Result<T>) -> Box<Self> {
        Box::new(Self {
            job,
            session_rejected: result.as_ref().is_err_and(auth::session_was_rejected),
            result: result.map_err(|error| format!("{error:#}")),
        })
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn fixture(job: Job, result: Result<T, String>) -> Self {
        Self {
            job,
            result,
            session_rejected: false,
        }
    }
}

enum CatalogEvent {
    Page(Box<CatalogResult>),
    PlaylistChoices(Box<CatalogResult<Choices>>),
    Suggestions(Box<CatalogResult<PlaylistSuggestions>>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum CatalogTarget {
    Page,
    Sidebar,
    PlaylistChoices,
    PlaylistMetadata,
    Suggestions,
    HistoryPrefetch,
    ReadAhead,
}
impl CatalogTarget {
    pub(in crate::app) const ALL: [Self; 7] = [
        Self::Page,
        Self::Sidebar,
        Self::PlaylistChoices,
        Self::PlaylistMetadata,
        Self::Suggestions,
        Self::HistoryPrefetch,
        Self::ReadAhead,
    ];
}
struct RestoringRequest {
    id: u64,
    result: Option<CatalogResult>,
}

struct RestoringCatalog {
    session: Arc<Session>,
    account_revision: u64,
    requests: [Option<RestoringRequest>; CatalogTarget::ALL.len()],
}

enum PageRead {
    Skip,
    Disk(CacheKey),
    Live,
}

/// A page read on its way while the page on screen stays up.
pub(in crate::app) enum PendingNavigation {
    /// The left button is still down on a link to `route`. Its read started on the
    /// press, and nothing on screen changes until the click, so a reply that comes
    /// first waits here.
    Pressed {
        route: Route,
        reply: Option<Box<CatalogResult>>,
    },
    /// The link was followed, and `route` opens when its read is back.
    Opening(Route),
}

struct PendingSearchChips {
    query: String,
    session: Option<Arc<Session>>,
    chips: Arc<SearchChips>,
}

pub(in crate::app) struct CatalogRequests {
    pub(in crate::app) generations: Arc<[AtomicU64; CatalogTarget::ALL.len()]>,
    pub(in crate::app) loading: [bool; CatalogTarget::ALL.len()],
    pub(in crate::app) jobs: async_channel::Sender<Job>,
    pub(in crate::app) pending: async_channel::Receiver<Job>,
    metadata_queue: Option<(async_channel::Sender<Job>, async_channel::Receiver<Job>)>,
    suggestions_queue: Option<(async_channel::Sender<Job>, async_channel::Receiver<Job>)>,
    pub(in crate::app) prefetch_queue:
        Option<(async_channel::Sender<Job>, async_channel::Receiver<Job>)>,
    main_idle: Arc<AtomicUsize>,
    main_starters: VecDeque<Box<dyn FnOnce() + Send>>,
    metadata_starter: Option<Box<dyn FnOnce() + Send>>,
    suggestions_starter: Option<Box<dyn FnOnce() + Send>>,
    prefetch_starter: Option<Box<dyn FnOnce() + Send>>,
    prefetch: Arc<Mutex<Option<CatalogPrefetch>>>,
    pub(in crate::app) playlist_choices: Option<Choices>,
    pub(in crate::app) playlist_choices_error: Option<String>,
    restoring: Option<RestoringCatalog>,
    search_chips: Option<PendingSearchChips>,
}
impl CatalogRequests {
    pub(in crate::app) fn new() -> Self {
        let (jobs, pending) = async_channel::bounded(CatalogTarget::ALL.len());
        Self {
            generations: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
            loading: [false; CatalogTarget::ALL.len()],
            jobs,
            pending,
            metadata_queue: None,
            suggestions_queue: None,
            prefetch_queue: None,
            main_idle: Arc::new(AtomicUsize::new(0)),
            main_starters: VecDeque::new(),
            metadata_starter: None,
            suggestions_starter: None,
            prefetch_starter: None,
            prefetch: Arc::new(Mutex::new(None)),
            playlist_choices: None,
            playlist_choices_error: None,
            restoring: None,
            search_chips: None,
        }
    }

    pub(super) fn discard_prefetch(&self) {
        *self.prefetch.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub(super) fn try_take_ready_guest_home(&self) -> Option<anyhow::Result<Page>> {
        let mut guard = self.prefetch.lock().unwrap_or_else(PoisonError::into_inner);
        let CatalogPrefetch::Guest(receiver) = guard.as_ref()? else {
            return None;
        };
        match receiver.try_recv() {
            Ok(result) => {
                *guard = None;
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                *guard = None;
                None
            }
        }
    }

    pub(super) fn restore(
        &mut self,
        session: Arc<Session>,
        account_revision: u64,
        account_generation: u64,
        history_generation: u64,
    ) {
        self.discard_restore();
        let mut requests = std::array::from_fn(|_| None);
        for query in [Query::Home, Query::SidebarPlaylists] {
            let target = query.target();
            if self
                .request(
                    query,
                    account_revision,
                    account_generation,
                    history_generation,
                    Some(session.clone()),
                )
                .is_ok()
            {
                requests[target as usize] = Some(RestoringRequest {
                    id: self.generations[target as usize].load(Ordering::Relaxed),
                    result: None,
                });
            }
        }
        self.restoring = Some(RestoringCatalog {
            session,
            account_revision,
            requests,
        });
    }

    pub(super) fn restoring_session_is(&self, session: &Arc<Session>) -> bool {
        self.restoring
            .as_ref()
            .is_some_and(|restoring| Arc::ptr_eq(&restoring.session, session))
    }

    pub(super) fn discard_restore(&mut self) {
        let Some(restoring) = self.restoring.take() else {
            return;
        };
        for target in CatalogTarget::ALL {
            if restoring.requests[target as usize]
                .as_ref()
                .is_some_and(|request| {
                    request.id == self.generations[target as usize].load(Ordering::Relaxed)
                })
            {
                self.cancel(target);
            }
        }
    }

    // Only activation of the exact saved session can carry requests across the
    // account reset. Refreshed cookies, even for the same account, start over.
    pub(super) fn reset_account(&mut self, session: Option<&Arc<Session>>, account_revision: u64) {
        if !self.restoring.as_ref().is_some_and(|restoring| {
            restoring.account_revision == account_revision
                && session.is_some_and(|session| Arc::ptr_eq(session, &restoring.session))
        }) {
            self.discard_restore();
        }
        for target in CatalogTarget::ALL {
            let preserved = self.restoring.as_ref().is_some_and(|restoring| {
                restoring.requests[target as usize]
                    .as_ref()
                    .is_some_and(|request| {
                        request.id == self.generations[target as usize].load(Ordering::Relaxed)
                    })
            });
            if !preserved {
                self.cancel(target);
            }
        }
    }

    fn has_restored_result(
        &self,
        query: &Query,
        session: Option<&Arc<Session>>,
        account_revision: u64,
    ) -> bool {
        if !matches!(query, Query::Home | Query::SidebarPlaylists) {
            return false;
        }
        let Some(restoring) = self.restoring.as_ref() else {
            return false;
        };
        if restoring.account_revision != account_revision
            || !session.is_some_and(|session| Arc::ptr_eq(session, &restoring.session))
        {
            return false;
        }
        let target = query.target();
        restoring.requests[target as usize]
            .as_ref()
            .is_some_and(|request| {
                request.result.is_some()
                    && request.id == self.generations[target as usize].load(Ordering::Relaxed)
            })
    }

    fn take_restored(
        &mut self,
        query: &Query,
        session: Option<&Arc<Session>>,
        account_revision: u64,
    ) -> Option<RestoringRequest> {
        if !matches!(query, Query::Home | Query::SidebarPlaylists) {
            return None;
        }
        let restoring = self.restoring.as_mut()?;
        if restoring.account_revision != account_revision
            || !session.is_some_and(|session| Arc::ptr_eq(session, &restoring.session))
        {
            return None;
        }
        let target = query.target();
        let request = restoring.requests[target as usize].take()?;
        if restoring.requests.iter().all(Option::is_none) {
            self.restoring = None;
        }
        (request.id == self.generations[target as usize].load(Ordering::Relaxed)).then_some(request)
    }

    pub(in crate::app) fn request(
        &mut self,
        query: Query,
        account_revision: u64,
        account_generation: u64,
        history_generation: u64,
        session: Option<Arc<Session>>,
    ) -> Result<(), String> {
        let target = query.target();
        let search_chips = if target == CatalogTarget::Page {
            let previous = self.search_chips.take();
            let query = match &query {
                Query::Revalidate(query) => query.as_ref(),
                query => query,
            };
            if let Query::Search(search) = query
                && (search.supplies_catalog_chips() || search.needs_catalog_chips())
            {
                let previous = previous.filter(|previous| {
                    search.needs_catalog_chips()
                        && previous.query == search.query.trim()
                        && match (&previous.session, &session) {
                            (Some(previous), Some(current)) => Arc::ptr_eq(previous, current),
                            (None, None) => true,
                            _ => false,
                        }
                });
                Some(previous.unwrap_or_else(|| PendingSearchChips {
                    query: search.query.trim().to_owned(),
                    session: session.clone(),
                    chips: Arc::new(SearchChips::new()),
                }))
            } else {
                None
            }
        } else {
            None
        };
        self.cancel(target);
        let id = self.generations[target as usize].load(Ordering::Relaxed);
        let (jobs, pending) = match (
            target,
            &self.metadata_queue,
            &self.suggestions_queue,
            &self.prefetch_queue,
        ) {
            (CatalogTarget::PlaylistMetadata, Some((jobs, pending)), _, _) => (jobs, pending),
            (CatalogTarget::Suggestions, _, Some((jobs, pending)), _) => (jobs, pending),
            (CatalogTarget::HistoryPrefetch, _, _, Some((jobs, pending))) => (jobs, pending),
            _ => (&self.jobs, &self.pending),
        };
        let mut other = Vec::with_capacity(CatalogTarget::ALL.len() - 1);
        while let Ok(job) = pending.try_recv() {
            if job.query.target() != target {
                other.push(job);
            }
        }
        // Keep one pending request per destination, including sidebar and picker reads.
        for job in other.into_iter().chain(std::iter::once(Job {
            id,
            account_revision,
            account_generation,
            history_generation,
            query,
            session,
            search_chips: search_chips.as_ref().map(|search| search.chips.clone()),
        })) {
            jobs.try_send(job).map_err(|_| {
                "The music connection stopped. Restart the app to reconnect.".to_owned()
            })?;
        }
        self.loading[target as usize] = true;
        if target == CatalogTarget::Page {
            self.search_chips = search_chips;
        }
        match target {
            CatalogTarget::PlaylistMetadata => {
                if let Some(start) = self.metadata_starter.take() {
                    start();
                }
            }
            CatalogTarget::Suggestions => {
                if let Some(start) = self.suggestions_starter.take() {
                    start();
                }
            }
            CatalogTarget::HistoryPrefetch => {
                if let Some(start) = self.prefetch_starter.take() {
                    start();
                }
            }
            _ => {
                let queued = self.pending.len().max(1);
                if self.main_idle.load(Ordering::Acquire) < queued
                    && let Some(start) = self.main_starters.pop_front()
                {
                    start();
                }
            }
        }
        Ok(())
    }

    pub(in crate::app) fn cancel(&mut self, target: CatalogTarget) {
        self.generations[target as usize].fetch_add(1, Ordering::Relaxed);
        self.loading[target as usize] = false;
        if target == CatalogTarget::Page {
            self.search_chips = None;
        }
        if target == CatalogTarget::PlaylistChoices {
            self.playlist_choices = None;
            self.playlist_choices_error = None;
        }
    }

    /// Drops the page's current read for one already on its way, and returns the
    /// request that one now answers.
    pub(super) fn replace_page_read(&mut self) -> u64 {
        self.cancel(CatalogTarget::Page);
        self.loading[CatalogTarget::Page as usize] = true;
        self.generations[CatalogTarget::Page as usize].load(Ordering::Relaxed)
    }

    pub(in crate::app) fn is_current(&self, target: CatalogTarget, id: u64) -> bool {
        id == self.generations[target as usize].load(Ordering::Relaxed)
    }

    pub(in crate::app) fn finish(&mut self, target: CatalogTarget, id: u64) -> bool {
        if !self.is_current(target, id) {
            return false;
        }
        self.loading[target as usize] = false;
        if target == CatalogTarget::Page {
            self.search_chips = None;
        }
        true
    }

    pub(in crate::app) fn is_loading(&self, target: CatalogTarget) -> bool {
        self.loading[target as usize]
    }
}
const PAGE_CACHE_LIMIT: usize = 12;

// Forward visits only. Back owns a separate snapshot for each visit.
pub(in crate::app) struct CachedPage {
    pub(in crate::app) route: Route,
    pub(in crate::app) account_revision: u64,
    pub(in crate::app) account_generation: u64,
    pub(in crate::app) history_generation: u64,
    pub(in crate::app) page: Arc<Page>,
    pub(in crate::app) fetched_at: Instant,
    pub(in crate::app) coverage: sync::PageCoverage,
}

// A Back restore changes list_id without adopting this forward visit's cache metadata.
pub(in crate::app) struct ForwardPage {
    list_id: usize,
    pub(super) fetched_at: Option<Instant>,
    account_generation: u64,
    history_generation: u64,
}

impl ForwardPage {
    pub(super) fn new(list_id: usize, account_generation: u64, history_generation: u64) -> Self {
        Self {
            list_id,
            fetched_at: None,
            account_generation,
            history_generation,
        }
    }
}

pub(in crate::app) struct NavigationState {
    pub(in crate::app) route: Route,
    pub(in crate::app) page: Option<Arc<Page>>,
    pub(in crate::app) fetched_at: Option<Instant>,
    pub(in crate::app) coverage: sync::PageCoverage,
    pub(in crate::app) page_error: Option<String>,
    page_custom_reload: bool,
    pub(in crate::app) detail_list: DetailList,
    pub(in crate::app) shelf_scroll: HashMap<usize, ScrollHandle>,
    related: Option<Box<suggestions::Suggestions>>,
}

pub(super) struct LinkLookup {
    plays: bool,
    _task: Task<()>,
}

impl Music {
    pub(super) fn cache_scope(&self) -> CacheScope {
        self.account
            .as_ref()
            .map_or_else(CacheScope::guest, |account| {
                CacheScope::for_session(&account.session)
            })
    }

    fn route_cache_key(&self, route: &Route) -> Option<CacheKey> {
        if route.same_page(&Route::Home) {
            return Some(CacheKey::Home);
        }
        if route.same_page(&Route::Explore) {
            return Some(CacheKey::Explore);
        }
        if let Some(section) = route.library_section() {
            return self.account.is_some().then_some(CacheKey::Library(section));
        }
        match route {
            // Library pages reached through a browse link keep their own section entries.
            Route::Browse(link)
                if Section::from_browse_id(&link.id).is_none()
                    && !route.is_liked()
                    && !route.is_saved_episodes() =>
            {
                Some(CacheKey::browse(link))
            }
            _ => None,
        }
    }

    /// The disk entry the page on screen can be saved as. A page opened by a sort, filter
    /// or reload-only control has no entry: the disk keeps each route's default view.
    pub(super) fn page_cache_key(&self) -> Option<CacheKey> {
        let key = self.route_cache_key(&self.route)?;
        let reloaded = self
            .page
            .podcast
            .as_ref()
            .is_some_and(|podcast| podcast.reload.is_some())
            || self
                .page
                .library
                .as_ref()
                .is_some_and(|library| library.reload.is_some());
        let allowed = self.account.is_some() || self.can_persist_guest_cache();
        (!reloaded && allowed).then_some(key)
    }

    pub(super) fn persist_sidebar_cache(&self) {
        if self.account.is_none() || !self.disk_page_cache.is_enabled() {
            return;
        }
        self.disk_page_cache.save_sidebar(
            self.cache_scope(),
            &self.sidebar_playlists,
            self.sync.has_saved_episodes,
        );
    }

    fn can_persist_guest_cache(&self) -> bool {
        self.account.is_none()
            && !matches!(
                self.account_operation,
                Some(
                    AccountOperation::Restoring(_)
                        | AccountOperation::RestoreFailed
                        | AccountOperation::Activating { .. }
                )
            )
            && !Session::has_saved_account()
    }

    fn persist_query_page_cache(&mut self, query: &Query) {
        if !self.disk_page_cache.is_enabled() {
            return;
        }
        let inner = match query {
            Query::Revalidate(inner) => inner.as_ref(),
            other => other,
        };
        let Some(key) = self.page_cache_key() else {
            return;
        };
        // Only the read for the route's default view replaces its entry.
        let default_view = match (inner, key) {
            (Query::Home, CacheKey::Home) | (Query::Explore, CacheKey::Explore) => true,
            (Query::Library(section), CacheKey::Library(current)) => *section == current,
            (Query::Browse(link), CacheKey::Browse(_)) => CacheKey::browse(link) == key,
            _ => false,
        };
        if !default_view {
            return;
        }
        // A reply without the edits confirmed before it is behind them.
        if self.sync.page_fetched_at.is_some() {
            self.save_page_cache(key);
        } else {
            self.disk_page_cache.invalidate(key);
        }
    }

    pub(super) fn save_page_cache(&self, key: CacheKey) {
        let first_page = self
            .sync
            .page_coverage
            .continued
            .then_some(self.sync.page_coverage.first_page_len);
        self.disk_page_cache
            .save_page(self.cache_scope(), key, &self.page, first_page);
    }

    pub(super) fn hydrate_disk_page(&mut self, mut page: Page) {
        self.sync.hide_deleted_playlists(&mut page);
        if let Some(key) = self.route_cache_key(&self.route) {
            self.sync.replay_edits(&mut page, &self.route, key);
        }
        self.page = page;
        self.sync.page_from_disk = true;
        self.sync.page_fetched_at = None;
        self.sync.page_coverage = sync::PageCoverage {
            first_page_len: self.page.shelves.len(),
            continued: false,
        };
        self.forward_page = Some(ForwardPage::new(
            self.list_id,
            self.account_generation,
            self.history_generation,
        ));
        self.rebuild_rows();
        self.overlay_ratings();
    }

    pub(super) fn take_startup_guest_home(&mut self, wait: bool) -> Option<Page> {
        match StartupPageCache::take_guest_home(&mut self.startup_cache, wait) {
            Some(cached) => cached,
            None => self
                .disk_page_cache
                .load_page(&CacheScope::guest(), CacheKey::Home),
        }
    }

    fn take_startup_account_home(&mut self, session: &Arc<Session>) -> Option<Page> {
        match StartupPageCache::take_account_home(&mut self.startup_cache, session) {
            Some(cached) => cached,
            None => self
                .disk_page_cache
                .load_page(&CacheScope::for_session(session), CacheKey::Home),
        }
    }

    pub(super) fn hydrate_startup_sidebar(&mut self, session: &Arc<Session>) {
        if self.catalog_requests.has_restored_result(
            &Query::SidebarPlaylists,
            Some(session),
            self.account_revision,
        ) {
            if matches!(
                self.startup_cache,
                Some(StartupPageCache::AccountPending(_) | StartupPageCache::AccountReady(_))
            ) {
                self.startup_cache = None;
            }
            return;
        }
        let cached = match StartupPageCache::take_account_sidebar(&mut self.startup_cache, session)
        {
            Some(cached) => cached,
            None => self
                .disk_page_cache
                .load_sidebar(&CacheScope::for_session(session)),
        };
        if let Some(cached) = cached {
            self.sidebar_playlists = cached.playlists;
            self.sync.has_saved_episodes = cached.has_saved_episodes;
            self.sync.sidebar_loaded = true;
        }
    }

    fn hydrate_live_page(&mut self, mut page: Page) {
        self.sync.hide_deleted_playlists(&mut page);
        let fetched_at = Instant::now();
        self.page = page;
        self.sync.page_from_disk = false;
        self.sync.page_fetched_at = Some(fetched_at);
        self.sync.page_coverage = sync::PageCoverage {
            first_page_len: self.page.shelves.len(),
            continued: false,
        };
        let mut forward = ForwardPage::new(
            self.list_id,
            self.account_generation,
            self.history_generation,
        );
        forward.fetched_at = Some(fetched_at);
        self.forward_page = Some(forward);
        self.rebuild_rows();
        self.overlay_ratings();
    }

    pub(super) fn open_startup_guest_home(&mut self, cx: &mut Context<Self>) {
        if let Some(Ok(page)) = self.catalog_requests.try_take_ready_guest_home() {
            self.startup_cache = None;
            self.hydrate_live_page(page);
            self.save_page_cache(CacheKey::Home);
            return;
        }
        if let Some(cached) = self.take_startup_guest_home(true) {
            self.hydrate_disk_page(cached);
            self.request(Query::Revalidate(Box::new(Query::Home)), cx);
        } else {
            self.request(Query::Home, cx);
        }
    }

    pub(super) fn page_is_current(
        &self,
        account_generation: u64,
        history_generation: u64,
        route: &Route,
    ) -> bool {
        account_generation == self.account_generation
            && (!route.is_history() || history_generation == self.history_generation)
    }

    /// Cached History from the current account generation opens at once even
    /// after newer plays bumped `history_generation`; `load_route` then merges
    /// fresh rows in place.
    fn page_is_usable(
        &self,
        account_generation: u64,
        history_generation: u64,
        route: &Route,
    ) -> bool {
        if route.is_history() {
            account_generation == self.account_generation
        } else {
            self.page_is_current(account_generation, history_generation, route)
        }
    }

    pub(in crate::app) fn prefetch_history(&mut self) {
        if self.account.is_none()
            || self.account_operation.is_some()
            || self.route.is_history()
            || self.catalog_requests.prefetch_queue.is_none()
            || self
                .catalog_requests
                .is_loading(CatalogTarget::HistoryPrefetch)
        {
            return;
        }
        let now = Instant::now();
        let fresh = self.page_cache.iter().any(|entry| {
            entry.account_revision == self.account_revision
                && entry.route.is_history()
                && self.page_is_current(
                    entry.account_generation,
                    entry.history_generation,
                    &Route::Recent,
                )
                && !sync::needs_refresh(Some(entry.fetched_at), now)
        });
        if fresh {
            return;
        }
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        let _ = self.catalog_requests.request(
            Query::PrefetchHistory,
            self.account_revision,
            self.account_generation,
            self.history_generation,
            session,
        );
    }

    pub(in crate::app) fn request(&mut self, query: Query, cx: &mut Context<Self>) {
        let target = query.target();
        if target == CatalogTarget::Sidebar {
            self.sync.sidebar_changes.clear();
        }
        if target == CatalogTarget::Page {
            // A newer read for the page replaces a navigation still on its way.
            self.pending_navigation = None;
            if let Some(page) = &mut self.forward_page
                && page.list_id == self.list_id
                && matches!(&query, Query::Reload(_))
            {
                page.fetched_at = None;
            }
            self.sync.page_changes.clear();
            self.sync.page_reload = None;
            if self.error == self.sync.page_error {
                self.error = None;
            }
            self.sync.page_error = None;
        }
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        if let Some(request) =
            self.catalog_requests
                .take_restored(&query, session.as_ref(), self.account_revision)
        {
            if let Some(result) = request.result {
                self.catalog_result(result, cx);
            }
            cx.notify();
            return;
        }
        let result = self.catalog_requests.request(
            query,
            self.account_revision,
            self.account_generation,
            self.history_generation,
            session,
        );
        if target == CatalogTarget::Sidebar {
            self.sidebar_error = result.err();
        } else if target == CatalogTarget::PlaylistChoices {
            self.catalog_requests.playlist_choices_error = result.err();
        } else if target == CatalogTarget::Page {
            self.sync.page_error = result.err();
            if let Some(error) = &self.sync.page_error {
                self.error = Some(error.clone());
            }
        } else if target == CatalogTarget::PlaylistMetadata
            && let Err(error) = result
        {
            self.sync.fail_playlist_reads();
            self.error.get_or_insert(error);
        } else if target == CatalogTarget::Suggestions
            && let Err(error) = result
            && let Some(suggestions) = &mut self.suggestions
        {
            suggestions.error = Some(error);
        }
        cx.notify();
    }

    pub(in crate::app) fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.navigate_with_page(route, None, cx);
    }

    pub(in crate::app) fn search_for(&mut self, query: String, cx: &mut Context<Self>) {
        self.navigate(self.search_route(query), cx);
    }

    /// The results `query` opens. Like the web, a new query shows every category again.
    pub(in crate::app) fn search_route(&self, query: String) -> Route {
        let scope = match &self.route {
            Route::Search(search) => search.scope,
            _ => SearchScope::Catalog,
        };
        Route::Search(Search::new(query, scope))
    }

    /// The page a suggestion in the search box opens, unless it plays or needs looking up.
    pub(in crate::app) fn suggestion_route(&self, suggestion: &Suggestion) -> Option<Route> {
        match suggestion {
            Suggestion::Query { query, .. } => {
                let query = query.trim();
                PastedLink::parse(query)
                    .is_none()
                    .then(|| self.search_route(query.to_owned()))
            }
            Suggestion::Item(item) => Route::of_item(item),
        }
    }

    /// Other music was chosen, or playback stopped, before a pasted song link was looked up.
    pub(in crate::app) fn drop_song_link(&mut self) {
        self.opening_link.take_if(|link| link.plays);
    }

    /// Follows a YouTube Music link, or returns false when `text` is not one.
    pub(in crate::app) fn follow_link(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        let Some(link) = PastedLink::parse(&text) else {
            return false;
        };
        if self.account_starting() {
            self.held_link = Some(text);
            return true;
        }
        match link {
            PastedLink::Page(page) => self.open_link(page, text, cx),
            PastedLink::Search(words) => self.search_for(words, cx),
            PastedLink::Song { video_id, start } => self.play_link(video_id, start, text, cx),
            PastedLink::Queue(playlist) => {
                self.close_narrow_search(cx);
                self.start_queue(PlaybackQuery::Playlist(playlist.into()), cx);
            }
        }
        true
    }

    /// Opens the page a pasted link leads to, or searches for the link's text without one.
    fn open_link(&mut self, page: reqwest::Url, query: String, cx: &mut Context<Self>) {
        let session = self.account.as_ref().map(|account| account.session.clone());
        let resolve = cx
            .background_executor()
            .spawn(async move { Catalog::with_session(session)?.resolve_link(&page) });
        self.opening_link = Some(LinkLookup {
            plays: false,
            _task: cx.spawn(async move |view, cx| {
                let page = resolve.await;
                let _ = view.update(cx, |view, cx| match page {
                    Ok(Some(page)) => view.navigate(Route::of_link(page), cx),
                    Ok(None) | Err(_) => view.search_for(query, cx),
                });
            }),
        });
    }

    /// Plays the song a pasted link leads to, or searches for the link's text without one.
    fn play_link(
        &mut self,
        video_id: String,
        start: Option<f64>,
        query: String,
        cx: &mut Context<Self>,
    ) {
        self.press_song(&video_id);
        let session = self.account.as_ref().map(|account| account.session.clone());
        let resolve = cx
            .background_executor()
            .spawn(async move { Catalog::with_session(session)?.resolve_song(&video_id) });
        self.opening_link = Some(LinkLookup {
            plays: true,
            _task: cx.spawn(async move |view, cx| {
                let song = resolve.await;
                let _ = view.update(cx, |view, cx| match (song, start) {
                    (Ok(song), Some(start)) => {
                        view.close_narrow_search(cx);
                        view.player_open = true;
                        view.play_from_timestamp(Some(song), start, cx);
                        if view.playback.is_paused() {
                            view.toggle_play(cx);
                        }
                    }
                    (Ok(song), None) => {
                        view.close_narrow_search(cx);
                        view.play_track(song, cx);
                    }
                    (Err(_), _) => view.search_for(query, cx),
                });
            }),
        });
    }

    /// Opens Home at once after an account change: the last account's page must not stay
    /// on screen, or reach Back, while Home loads.
    pub(in crate::app) fn open_account_home(&mut self, cx: &mut Context<Self>) {
        self.opening_link = None;
        self.pending_navigation = None;
        self.pressed_playlist = None;
        self.leave_page(&Route::Home);
        self.back.clear();
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        let cached = if let Some(session) = &session {
            (!self.catalog_requests.has_restored_result(
                &Query::Home,
                Some(session),
                self.account_revision,
            ))
            .then(|| self.take_startup_account_home(session))
            .flatten()
        } else {
            self.disk_page_cache
                .load_page(&CacheScope::guest(), CacheKey::Home)
        };
        if let Some(cached) = cached {
            self.show_route(Route::Home, cx);
            self.hydrate_disk_page(cached);
            self.request(Query::Home, cx);
            cx.notify();
            return;
        }
        self.load_route(Route::Home, None, cx);
    }

    pub(super) fn navigate_with_page(
        &mut self,
        route: Route,
        page: Option<Page>,
        cx: &mut Context<Self>,
    ) {
        self.opening_link = None;
        self.close_narrow_search(cx);
        // Like the web's drawer, the guide closes once it has taken you somewhere.
        self.guide_drawer = false;
        let route = self.destination(route);
        // Like the web, clicking the page you're on loads it again.
        let reopening = self.route.same_page(&route);
        // Like the web, the page on screen stays up, and keeps working, until the
        // next one arrives. Only then does the route change.
        if page.is_none()
            && matches!(self.page_read(&route), PageRead::Live)
            && let Some(query) = route.first_query(self.account.is_some())
        {
            self.close_player_page();
            self.error = None;
            self.notice = None;
            // Pressing the link already asked for the page.
            if let Some(PendingNavigation::Pressed {
                route: pressed,
                reply,
            }) = self.pending_navigation.take()
                && pressed == route
            {
                self.pending_navigation = Some(PendingNavigation::Opening(route));
                if let Some(reply) = reply {
                    self.catalog_result(*reply, cx);
                }
                cx.notify();
                return;
            }
            if !reopening && self.open_read_ahead(&route, cx) {
                return;
            }
            // The read is for the next page. The page on screen keeps its own error,
            // so Back still refetches a page that failed.
            let page_error = self.sync.page_error.clone();
            self.request(query, cx);
            if self.catalog_requests.is_loading(CatalogTarget::Page) {
                self.pending_navigation = Some(PendingNavigation::Opening(route));
                self.sync.page_error = page_error;
            }
            return;
        }
        let pressed = self.pressed_playlist.take();
        let forward = self.leave_page(&route);
        let cached = self
            .page_cache
            .iter()
            .position(|entry| {
                entry.account_revision == self.account_revision && entry.route.same_page(&route)
            })
            .and_then(|index| self.page_cache.remove(index))
            .filter(|entry| {
                !reopening
                    && self.page_is_usable(
                        entry.account_generation,
                        entry.history_generation,
                        &route,
                    )
            });
        let cached = page
            .map(|page| {
                self.remember_track_ratings(&page);
                CachedPage {
                    route: route.clone(),
                    account_revision: self.account_revision,
                    account_generation: self.account_generation,
                    history_generation: self.history_generation,
                    fetched_at: Instant::now(),
                    coverage: sync::PageCoverage {
                        first_page_len: page.shelves.len(),
                        continued: false,
                    },
                    page: Arc::new(page),
                }
            })
            .or(cached);
        if self.page_cache.len() > PAGE_CACHE_LIMIT {
            self.page_cache.pop_front();
        }
        if cached.is_none()
            && !reopening
            && let Some(key) = self.route_cache_key(&route)
            && let Some(query) = route.first_query(self.account.is_some())
            && let Some(disk_page) = self.disk_page_cache.revisit(
                &self.cache_scope(),
                key,
                pressed
                    .iter()
                    .filter_map(page_cache::PlaylistPress::finish)
                    .chain(
                        self.back
                            .iter()
                            .chain(&forward)
                            .rev()
                            .filter_map(|visit| visit.page.as_deref()),
                    ),
                route.playlist_rows_id(),
            )
        {
            self.show_route(route, cx);
            self.catalog_requests.cancel(CatalogTarget::Page);
            self.hydrate_disk_page(disk_page);
            // A History prefetch on its way refreshes the page in place, so a second
            // read would only repeat it.
            if !(self.route.is_history()
                && self
                    .catalog_requests
                    .is_loading(CatalogTarget::HistoryPrefetch))
            {
                self.request(Query::Revalidate(Box::new(query)), cx);
            }
            cx.notify();
            return;
        }
        self.load_route(route, cached, cx);
    }

    /// The page the row at `index` opens, unless it plays instead.
    pub(in crate::app) fn row_route(&self, index: usize) -> Option<Route> {
        self.row_item(index).and_then(Route::of_item)
    }

    /// Where a link to `route` goes. History, Liked Music and signed-in Episodes for Later
    /// normalize to their canonical library routes so sidebar and Library links share
    /// state, active highlight, and cache.
    pub(super) fn destination(&self, route: Route) -> Route {
        match route {
            Route::Browse(link)
                if link.id == LIKED_MUSIC_ID
                    && link.params.is_none()
                    && link.chart_country.is_none() =>
            {
                Route::Liked
            }
            Route::Library(Section::Liked) => Route::Liked,
            route if route.is_history() => Route::Recent,
            Route::Browse(link)
                if self.account.is_some()
                    && link.id == SAVED_EPISODES_ID
                    && link.params.is_none()
                    && link.chart_country.is_none() =>
            {
                Route::Library(Section::Episodes)
            }
            route => route,
        }
    }

    pub(super) fn reads_live(&self, route: &Route) -> bool {
        matches!(self.page_read(route), PageRead::Live)
    }

    fn page_read(&self, route: &Route) -> PageRead {
        if self.page_blank() || self.catalog_requests.restoring.is_some() {
            return PageRead::Skip;
        }
        if self.route.same_page(route) {
            return PageRead::Live;
        }
        if self.page_cache.iter().any(|entry| {
            entry.account_revision == self.account_revision
                && entry.route.same_page(route)
                && self.page_is_usable(entry.account_generation, entry.history_generation, route)
        }) {
            return PageRead::Skip;
        }
        if let Some(key) = self.route_cache_key(route)
            && self.disk_page_cache.has_entry(&self.cache_scope(), key)
        {
            return PageRead::Disk(key);
        }
        PageRead::Live
    }

    /// Decode saved songs during a press. Only the mouse also starts a live
    /// request, so return the destination when the link needs one.
    pub(in crate::app) fn prepare_link(
        &mut self,
        route: Route,
        cx: &mut Context<Self>,
    ) -> Option<Route> {
        if self.pending_navigation.is_some() {
            return None;
        }
        let route = self.destination(route);
        match self.page_read(&route) {
            PageRead::Skip => None,
            PageRead::Disk(key) => {
                if let Some(id) = route.playlist_rows_id()
                    && !self.back.iter().chain(&self.forward).any(|visit| {
                        visit.route.same_page(&route)
                            && visit
                                .page
                                .as_ref()
                                .is_some_and(|page| page.disk_source.is_some())
                    })
                {
                    let (press, read) =
                        self.disk_page_cache
                            .prepare_playlist(self.cache_scope(), key, id);
                    self.pressed_playlist = Some(press);
                    cx.background_executor().spawn(read).detach();
                }
                None
            }
            PageRead::Live => Some(route),
        }
    }

    pub(in crate::app) fn press_link(&mut self, route: Route, cx: &mut Context<Self>) {
        let Some(route) = self.prepare_link(route, cx) else {
            return;
        };
        // A local read can run alongside a refresh. A live request would replace it.
        if self.catalog_requests.is_loading(CatalogTarget::Page) || self.sync.page_reload.is_some()
        {
            return;
        }
        if self.has_read_ahead(&route) {
            return;
        }
        let Some(query) = route.first_query(self.account.is_some()) else {
            return;
        };
        let (error, page_error) = (self.error.clone(), self.sync.page_error.clone());
        self.request(query, cx);
        (self.error, self.sync.page_error) = (error, page_error);
        if self.catalog_requests.is_loading(CatalogTarget::Page) {
            self.pending_navigation = Some(PendingNavigation::Pressed { route, reply: None });
        }
    }

    /// A link's click opens the page its press started reading. A release that opened nothing
    /// drops that read once every handler has seen it. The search box's choice arrives as an
    /// event queued behind the first defer, so this waits for a second.
    pub(in crate::app) fn end_press(window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |_, window, cx| {
            cx.defer_in(window, |view, _, _| view.drop_press());
        });
    }

    /// Drops the read a pressed link started, once the button came up without a click on it.
    pub(in crate::app) fn drop_press(&mut self) {
        self.pressed_playlist = None;
        if matches!(
            self.pending_navigation,
            Some(PendingNavigation::Pressed { .. })
        ) {
            self.pending_navigation = None;
            self.sync.page_reload = None;
            self.catalog_requests.cancel(CatalogTarget::Page);
        }
    }

    /// Whether the page is still waiting for its first content, with nothing to show.
    pub(in crate::app) fn page_blank(&self) -> bool {
        self.rows.is_empty()
            && self.pending_navigation.is_none()
            && (self.catalog_requests.is_loading(CatalogTarget::Page) || self.account_starting())
    }

    /// Whether a page is on its way, either for a navigation or to fill a blank page.
    pub(in crate::app) fn page_loading(&self) -> bool {
        (self.page_blank() && self.sync.page_error.is_none())
            || (matches!(self.pending_navigation, Some(PendingNavigation::Opening(_)))
                && self.catalog_requests.is_loading(CatalogTarget::Page))
    }

    /// Keeps the page on screen for Back and the page cache, as it gives way to `route`.
    /// A new link replaces Forward, but its saved pages can still match the destination.
    fn leave_page(&mut self, route: &Route) -> Vec<NavigationState> {
        let cache = self
            .forward_page
            .as_ref()
            .filter(|active| {
                active.list_id == self.list_id
                    && self.sync.page_error.is_none()
                    && self.page_is_usable(
                        active.account_generation,
                        active.history_generation,
                        &self.route,
                    )
            })
            .and_then(|active| {
                Some((
                    active.account_generation,
                    active.history_generation,
                    active.fetched_at?,
                ))
            });
        let push_back = !self.route.same_page(route);
        let snapshot_for_back = push_back && self.can_snapshot_page();
        self.page.custom_reload = self.sync.page_custom_reload;
        let shared = (cache.is_some() || snapshot_for_back)
            .then(|| Arc::new(std::mem::take(&mut self.page)));
        if let Some((account_generation, history_generation, fetched_at)) = cache
            && let Some(page) = &shared
        {
            self.page_cache.push_back(CachedPage {
                route: self.route.clone(),
                account_revision: self.account_revision,
                account_generation,
                history_generation,
                page: Arc::clone(page),
                fetched_at,
                coverage: self.sync.page_coverage,
            });
        }
        self.playlist_find = None;
        self.selected_songs.clear();
        let forward = if push_back {
            let state =
                self.take_navigation_state_with(snapshot_for_back.then_some(()).and(shared));
            self.back.push(state);
            if self.back.len() > 12 {
                self.back.remove(0);
            }
            std::mem::take(&mut self.forward)
        } else {
            self.clear_suggestions();
            Vec::new()
        };
        self.forward_page = Some(ForwardPage::new(
            self.list_id.wrapping_add(1),
            self.account_generation,
            self.history_generation,
        ));
        forward
    }

    /// Moves to the page a waiting navigation asked for, now that its read is back.
    fn finish_navigation(&mut self, route: Route, cx: &mut Context<Self>) {
        // What went wrong or changed while the page was on its way is still news.
        let (error, notice) = (self.error.take(), self.notice.take());
        self.leave_page(&route);
        if self.page_cache.len() > PAGE_CACHE_LIMIT {
            self.page_cache.pop_front();
        }
        if self.search.read(cx).is_open() {
            // Keep the next query someone started typing while this page loaded.
            self.replace_page(route, cx);
        } else {
            self.show_route(route, cx);
        }
        self.error = error;
        self.notice = notice;
    }

    fn can_snapshot_page(&self) -> bool {
        let local = self.account.is_none() && self.route.library_section().is_some();
        let loaded = !self.rows.is_empty()
            || (!self.catalog_requests.is_loading(CatalogTarget::Page)
                && self.sync.page_error.is_none());
        loaded && !local
    }

    fn take_navigation_state(&mut self) -> NavigationState {
        let page = self
            .can_snapshot_page()
            .then(|| Arc::new(std::mem::take(&mut self.page)));
        self.take_navigation_state_with(page)
    }

    fn take_navigation_state_with(&mut self, page: Option<Arc<Page>>) -> NavigationState {
        let related = self
            .suggestions
            .take_if(|s| self.account.is_none() && !s.related.is_empty())
            .map(Box::new);
        self.clear_suggestions();
        NavigationState {
            route: self.route.clone(),
            page,
            fetched_at: self.sync.page_fetched_at,
            coverage: self.sync.page_coverage,
            page_error: self.sync.page_error.take(),
            page_custom_reload: self.sync.page_custom_reload,
            related,
            shelf_scroll: std::mem::take(&mut self.shelf_scroll),
            detail_list: std::mem::replace(&mut self.detail_list, DetailList::new()),
        }
    }

    /// Clears the page for `route`, leaving only its title until its content arrives.
    fn show_route(&mut self, route: Route, cx: &mut Context<Self>) {
        // Like the web, the search box only keeps a query on its results.
        let query = match &route {
            Route::Search(search) => search.query.clone(),
            _ => String::new(),
        };
        self.search
            .update(cx, |input, cx| input.set_query(query, cx));
        self.replace_page(route, cx);
        // Menus anchored to the old page have closed. Keep focus in any open overlay.
        if !self.guide_drawer && self.overlay.is_none() {
            self.focus_after_navigation(cx);
            self.focus_page = self.keyboard_in_use;
        }
    }

    fn replace_page(&mut self, route: Route, cx: &mut Context<Self>) {
        self.focus_page = false;
        self.pending_navigation = None;
        self.card_focus = None;
        self.artwork.cancel_pending();
        self.close_player_page();
        self.list_id = self.list_id.wrapping_add(1);
        self.detail_list = DetailList::new();
        self.shelf_scroll.clear();
        self.sync.page_fetched_at = None;
        self.sync.page_from_disk = false;
        self.sync.page_custom_reload = false;
        self.sync.page_reload = None;
        self.sync.page_coverage = sync::PageCoverage::default();
        self.sync.page_error = None;
        self.error = None;
        self.notice = None;
        self.page = Page {
            title: route.loading_title(),
            ..Page::default()
        };
        if self
            .overlay_kind()
            .is_some_and(|overlay| overlay.in_page() || matches!(overlay, Overlay::Selection))
        {
            self.drop_overlay(cx);
        }
        self.rows.clear();
        self.list_rows.clear();
        self.route = route;
    }

    fn load_route(&mut self, route: Route, cached: Option<CachedPage>, cx: &mut Context<Self>) {
        let query = route.first_query(self.account.is_some());
        self.show_route(route, cx);
        if let Some(entry) = cached {
            self.catalog_requests.cancel(CatalogTarget::Page);
            self.page = Arc::unwrap_or_clone(entry.page);
            self.sync.page_fetched_at = Some(entry.fetched_at);
            self.sync.page_custom_reload = self.page.custom_reload;
            self.sync.page_coverage = entry.coverage;
            self.forward_page = Some(ForwardPage {
                list_id: self.list_id,
                fetched_at: Some(entry.fetched_at),
                account_generation: entry.account_generation,
                history_generation: entry.history_generation,
            });
            self.rebuild_rows();
            self.overlay_ratings();
            let history_stale =
                self.route.is_history() && entry.history_generation != self.history_generation;
            if history_stale {
                // Show cached History at once, then merge fresh rows in place.
                self.request(
                    Query::Revalidate(Box::new(self.route.page_query(&self.page))),
                    cx,
                );
            } else if sync::needs_refresh(Some(entry.fetched_at), Instant::now()) {
                // Forward visits start at the top and replace expired loaded tails.
                self.request(self.route.page_query(&self.page), cx);
            } else {
                self.load_suggestions(true, cx);
            }
            cx.notify();
            return;
        }
        match query {
            Some(query) => self.request(query, cx),
            None => {
                self.catalog_requests.cancel(CatalogTarget::Page);
                self.refresh_local();
                cx.notify();
            }
        }
    }

    pub(in crate::app) fn guest_likes(&self) -> bool {
        self.route == Route::Liked && self.account.is_none()
    }

    pub(in crate::app) fn row_item(&self, row: usize) -> Option<Row<'_>> {
        self.rows.get(&self.page.shelves, row)
    }

    pub(in crate::app) fn row_at(&self, row: usize) -> Row<'_> {
        self.rows.at(&self.page.shelves, row)
    }

    pub(in crate::app) fn row_items(&self) -> impl Iterator<Item = Row<'_>> {
        self.rows.iter(&self.page.shelves)
    }

    pub(in crate::app) fn shelf_items_from(&self, start: usize) -> impl Iterator<Item = &Item> {
        self.rows.shelf_items_from(&self.page.shelves, start)
    }

    fn rebuild_row_indices(&mut self) {
        #[cfg(test)]
        {
            self.row_rebuilds += 1;
        }
        self.list_rows.clear();
        self.detail_list.has_grid_shelf = false;
        let guest = match (&self.account, &self.route) {
            (None, Route::Liked) => Some(GuestRows::Likes(self.library.liked.snapshot())),
            (None, Route::Saved) => Some(GuestRows::Saved(local_library_items(
                &self.library.saved,
                None,
            ))),
            (None, Route::Library(section)) => Some(GuestRows::Saved(local_library_items(
                &self.library.saved,
                Some(*section),
            ))),
            _ => None,
        };
        if let Some(guest) = guest {
            self.rows.set_guest(guest);
        } else {
            self.rows.clear();
            self.append_rows(0);
        }
        if let Some(overlay) = &mut self.overlay
            && let Overlay::Track {
                track,
                index,
                queue_entry: None,
            } = &mut overlay.kind
        {
            let moved = self.rows.iter(&self.page.shelves).position(|item| {
                item.track()
                    .is_some_and(|current| current.same_playlist_entry(track))
            });
            // The menu stays beside its song's own button.
            if let (Some(from), Some(to)) = (*index, moved)
                && let Some(OverlayPlacement::MoreButton(button, _)) = &mut overlay.placement
                && *button == track_menu(from as u64)
            {
                *button = track_menu(to as u64);
            }
            *index = moved;
        }
    }

    pub(in crate::app) fn rebuild_rows(&mut self) {
        self.rebuild_row_indices();
        if self.route.is_home() || matches!(self.route, Route::Explore) {
            self.detail_list.state.remeasure();
        } else if self.grouped_rows() {
            self.detail_list.reset_rows(self.list_rows.len());
        } else {
            // A flat list has an item per row. Grids size theirs from the window when they render.
            if self.flat_list() {
                self.detail_list.set_rows(self.rows.len());
            }
            self.detail_list.state.remeasure();
        }
    }

    fn append_history_rows(&mut self, first_shelf: usize) -> Option<usize> {
        if self
            .playlist_find
            .as_ref()
            .is_some_and(|find| find.filtering())
        {
            return None;
        }
        let start = append_history_list_rows(&self.page.shelves, first_shelf, &mut self.list_rows)?;
        self.shelf_heights.truncate(first_shelf);
        self.rows.truncate(first_shelf);
        for shelf in self.page.shelves.iter().skip(first_shelf) {
            self.rows.push(shelf);
        }
        Some(start)
    }

    pub(in crate::app) fn append_rows(&mut self, first_shelf: usize) -> usize {
        let start = self.playlist_rows_end();
        self.list_rows.truncate(start);
        self.shelf_heights.truncate(first_shelf);
        self.rows.truncate(first_shelf);
        let sectioned = self.page.header.is_some();
        let podcast_show = self.route.is_podcast_show();
        let browse_sections = self.browse_sections();
        let search_all =
            matches!(&self.route, Route::Search(search) if search.filter == SearchFilter::All);
        let history = self.history_groups();
        let playlist = self.route.playlist_rows_id();
        for (index, shelf) in self.page.shelves.iter_mut().enumerate().skip(first_shelf) {
            let first = self.rows.len();
            self.rows.push(shelf);
            if history {
                continue;
            }
            let featured = search_all && shelf.layout == ShelfLayout::Featured;
            let carousel = (browse_sections
                && (!shelf.title.is_empty() || shelf.layout == ShelfLayout::Grid))
                || sectioned
                    && match shelf.layout {
                        ShelfLayout::Cards
                        | ShelfLayout::SmallCards
                        | ShelfLayout::Videos
                        | ShelfLayout::Grid
                        | ShelfLayout::TasteBuilder => true,
                        ShelfLayout::Episodes => !podcast_show,
                        _ => false,
                    };
            if featured {
                if shelf.items.is_empty() {
                    continue;
                }
                self.list_rows.push(ListRow::Featured {
                    shelf: index,
                    first,
                });
            } else if carousel {
                if shelf.layout == ShelfLayout::Grid {
                    self.detail_list.has_grid_shelf = true;
                }
                self.list_rows.push(ListRow::Shelf(index));
            } else if !shelf.title.is_empty() {
                self.list_rows.push(ListRow::Heading(index));
            }
            for (item_index, item) in shelf.items.iter_mut().enumerate() {
                if !carousel && !(featured && item_index <= 3) {
                    let row = first + item_index;
                    if let Some(id) = &playlist {
                        item.set_playlist_row(id, row);
                    }
                    self.list_rows.push(ListRow::Item(row));
                }
            }
            if sectioned && !carousel && matches!(shelf.more, Some(ShelfMore::Browse(_))) {
                self.list_rows.push(ListRow::More(index));
            }
        }
        if self.rows.is_empty()
            && self
                .page
                .podcast
                .as_ref()
                .is_some_and(|podcast| podcast.empty.is_some())
        {
            self.list_rows.push(ListRow::EmptyPodcast);
        }
        if let Some(id) = playlist {
            self.rows
                .match_restored_queue(&id, &self.page, &self.library.queue);
        }
        if self.route.is_artist() && !self.page.description.is_empty() {
            self.list_rows.push(ListRow::ArtistAbout);
        }
        if history {
            build_history_list_rows(&self.page.shelves, &mut self.list_rows);
        }
        if let Some(find) = self.playlist_find.as_ref().filter(|find| find.filtering()) {
            self.list_rows = find.filtered_rows(self.rows.shelf_items(&self.page.shelves));
            return 0;
        }
        self.append_suggestion_rows();
        start
    }

    pub(super) fn toggle_guest_like(&mut self, track: &Track) {
        let visible = self.guest_likes();
        if visible {
            // Release the page's snapshot before editing, so it can be changed in place.
            self.rows.clear();
        }
        let list = &mut self.detail_list;
        let added = self.library.liked.toggle(track, |row| {
            if visible {
                list.splice(row..row + 1, 0);
            }
        });
        if !visible {
            return;
        }
        if added {
            list.splice(0..0, 1);
        }
        self.rebuild_row_indices();
    }

    pub(in crate::app) fn fill_lengths(&mut self, lengths: &HashMap<String, u64>) {
        if !self.library.fill_lengths(lengths) {
            return;
        }
        if self.guest_likes() {
            self.rebuild_row_indices();
        } else if self.account.is_none() && self.route == Route::Recent {
            for item in self
                .page
                .shelves
                .iter_mut()
                .flat_map(|shelf| &mut shelf.items)
            {
                if let Item::Track(track) = item
                    && track.duration.is_none()
                    && let Some(&length) = lengths.get(&track.id)
                {
                    Arc::make_mut(track).duration = Some(length);
                }
            }
        }
        self.save();
    }

    pub(in crate::app) fn refresh_local(&mut self) {
        let (title, rows, library) = match self.route {
            Route::Liked => ("Liked songs", Vec::new(), None),
            Route::Recent => (
                "Recently played",
                self.library
                    .recent
                    .iter()
                    .cloned()
                    .map(Item::Track)
                    .collect(),
                None,
            ),
            Route::Saved => ("Library", Vec::new(), Some(local_library_filters(None))),
            Route::Library(section) => (
                section.title(),
                Vec::new(),
                Some(local_library_filters(Some(section))),
            ),
            _ => return,
        };
        self.page = Page {
            title: title.into(),
            shelves: vec![Shelf {
                rows_per_column: None,
                strapline: String::new(),
                link: None,
                layout: ShelfLayout::Cards,
                title: String::new(),
                thumbnail: None,
                more: None,
                items: rows,
            }],
            library,
            ..Default::default()
        };
        self.rebuild_rows();
    }

    pub(in crate::app) fn go_back(&mut self, cx: &mut Context<Self>) {
        self.navigate_history(NavigationDirection::Back, cx);
    }

    pub(in crate::app) fn navigate_history(
        &mut self,
        direction: NavigationDirection,
        cx: &mut Context<Self>,
    ) {
        self.opening_link = None;
        if direction == NavigationDirection::Back && self.player_open {
            self.focus_after_navigation(cx);
            self.close_player_page();
            cx.notify();
            return;
        }
        let visits = match direction {
            NavigationDirection::Back => &mut self.back,
            NavigationDirection::Forward => &mut self.forward,
        };
        let mut skipped = false;
        let state = std::iter::from_fn(|| visits.pop()).find(|state| {
            let deleted = self.sync.shows_deleted_playlist(&state.route);
            // The page before a deleted playlist is often the one its deletion opened.
            let repeated = skipped && state.route.same_page(&self.route);
            skipped |= deleted;
            !deleted && !repeated
        });
        let Some(state) = state else { return };
        // History moves from the page on screen, dropping a navigation that hasn't arrived.
        if self.pending_navigation.take().is_some() {
            self.catalog_requests.cancel(CatalogTarget::Page);
        }
        // Like the web's drawer, the guide closes once it has taken you somewhere.
        self.guide_drawer = false;
        self.focus_after_navigation(cx);
        self.focus_page = self.keyboard_in_use;
        self.playlist_find = None;
        self.selected_songs.clear();
        let previous = self.take_navigation_state();
        match direction {
            NavigationDirection::Back => self.forward.push(previous),
            NavigationDirection::Forward => self.back.push(previous),
        }
        self.close_player_page();
        self.sync.page_reload = None;
        self.sync.page_changes.clear();
        if let Some(page) = state.page {
            self.catalog_requests.cancel(CatalogTarget::Page);
            self.artwork.cancel_pending();
            self.list_id = self.list_id.wrapping_add(1);
            self.route = state.route;
            let query = match &self.route {
                Route::Search(search) => search.query.clone(),
                _ => String::new(),
            };
            self.search
                .update(cx, |input, cx| input.set_query(query, cx));
            self.page = Arc::unwrap_or_clone(page);
            self.sync.page_fetched_at = state.fetched_at;
            self.sync.page_from_disk = false;
            self.sync.page_custom_reload = state.page_custom_reload;
            self.sync.page_coverage = state.coverage;
            self.sync.page_error = state.page_error;
            self.error = self.sync.page_error.clone();
            self.notice = None;
            if let Some(mut related) = state.related {
                related.visit = self.list_id;
                self.suggestions = Some(*related);
            }
            self.detail_list = state.detail_list;
            self.shelf_scroll = state.shelf_scroll;
            self.rebuild_row_indices();
            if self.grouped_rows() {
                let expected = self.list_rows.len() + usize::from(self.detail_list.inline_header);
                if self.detail_list.state.item_count() != expected {
                    self.detail_list.reset_rows(self.list_rows.len());
                }
            } else if self.flat_list() {
                let expected = self.rows.len() + usize::from(self.detail_list.inline_header);
                if self.detail_list.state.item_count() != expected {
                    self.detail_list.set_rows(self.rows.len());
                }
            }
            if self.account.is_some()
                || (state.fetched_at.is_none() && self.route.first_query(false).is_some())
            {
                self.revalidate_page(cx);
            }
        } else {
            self.route = state.route.clone();
            self.load_route(state.route, None, cx);
            self.detail_list = state.detail_list;
            self.shelf_scroll = state.shelf_scroll;
            if self.grouped_rows() {
                let expected = self.list_rows.len() + usize::from(self.detail_list.inline_header);
                if self.detail_list.state.item_count() != expected {
                    self.detail_list.reset_rows(self.list_rows.len());
                }
            } else if self.flat_list() {
                let expected = self.rows.len() + usize::from(self.detail_list.inline_header);
                if self.detail_list.state.item_count() != expected {
                    self.detail_list.set_rows(self.rows.len());
                }
            }
        }
        cx.notify();
    }

    pub(in crate::app) fn playlist_choices_result(
        &mut self,
        response: CatalogResult<Choices>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Query::PlaylistChoices(requested) = &response.job.query else {
            return;
        };
        let Some(Overlay::PlaylistPicker { tracks }) = self.overlay_kind() else {
            return;
        };
        if response.job.account_revision != self.account_revision
            || !self.account.as_ref().is_some_and(|account| {
                response
                    .job
                    .session
                    .as_ref()
                    .is_some_and(|session| Arc::ptr_eq(session, &account.session))
            })
            || !Arc::ptr_eq(tracks, requested)
            || !self
                .catalog_requests
                .finish(CatalogTarget::PlaylistChoices, response.job.id)
        {
            return;
        }
        if response.job.account_generation != self.account_generation {
            self.refresh_playlist_choices(cx);
            return;
        }
        if response.session_rejected {
            self.refresh_session(false, cx);
        }
        match response.result {
            Ok(mut choices) => {
                if choices.merge_recent_saves(&self.recent_save_ids) {
                    self.recent_save_ids.clear();
                }
                if !choices.recent.is_empty() {
                    self.recent_playlists = choices
                        .recent
                        .iter()
                        .filter_map(|choice| match &choice.target {
                            crate::playlist_choices::Destination::Playlist(id) => Some(id.clone()),
                            crate::playlist_choices::Destination::LikedMusic => None,
                        })
                        .collect();
                }
                if let Some(window) = window
                    && let Some(target) = self.picker_focus.focused(window)
                {
                    let previous = self.playlist_picker_choices().index_of(&target);
                    match ChoiceList::Server(&choices).index_of(&target) {
                        Some(index) if Some(index) != previous => {
                            self.picker_scroll
                                .scroll_to_item(index, ScrollStrategy::Nearest);
                        }
                        None => window.focus(&self.overlay_focus, cx),
                        _ => {}
                    }
                }
                self.catalog_requests.playlist_choices = Some(choices);
                self.catalog_requests.playlist_choices_error = None;
            }
            Err(error) => self.catalog_requests.playlist_choices_error = Some(error),
        }
        cx.notify();
    }

    fn remember_track_ratings(&mut self, page: &Page) {
        for track in page
            .shelves
            .iter()
            .flat_map(|shelf| &shelf.items)
            .filter_map(|item| match item {
                Item::Track(track) => Some(track),
                _ => None,
            })
        {
            if self.account.is_some()
                && self
                    .library
                    .queue
                    .current()
                    .is_some_and(|current| current.id == track.id)
            {
                continue;
            }
            if self.sync.rating_edits.contains_key(&track.id) {
                continue;
            }
            if let Some(rating) = track.details.rating {
                self.ratings.insert(track.id.clone(), rating);
            }
        }
    }

    pub(in crate::app) fn catalog_result(&mut self, result: CatalogResult, cx: &mut Context<Self>) {
        let target = result.job.query.target();
        if target == CatalogTarget::ReadAhead {
            self.read_ahead_result(result, cx);
            return;
        }
        if let Some(PendingNavigation::Pressed { reply, .. }) = &mut self.pending_navigation
            && target == CatalogTarget::Page
            && self.catalog_requests.is_current(target, result.job.id)
        {
            *reply = Some(Box::new(result));
            return;
        }
        // Quarantine early responses before finish(), refresh, ratings, page/cache,
        // or sidebar state can observe them. Activation consumes each held request.
        if let Some(restoring) = &mut self.catalog_requests.restoring
            && result.job.account_revision == restoring.account_revision
            && let Some(request) = &mut restoring.requests[target as usize]
            && result.job.id == request.id
        {
            if result.session_rejected {
                self.catalog_requests.discard_restore();
            } else {
                request.result = Some(result);
            }
            return;
        }
        if result.job.account_revision != self.account_revision
            || !self.catalog_requests.finish(target, result.job.id)
        {
            return;
        }
        let reconnected = result.result.is_ok()
            && matches!(self.network, Network::Offline(_))
            && (target == CatalogTarget::Page || self.sync.page_reload.is_none());
        if reconnected {
            self.retry_after_outage(cx);
            self.network = Network::BackOnline(Instant::now());
            self.network_recheck = None;
        } else if let Err(error) = &result.result
            && pages::is_offline(error)
        {
            self.connection_lost(cx);
        }

        self.apply_catalog_result(target, result, cx);
        // A background read can beat the connectivity check or even fill the
        // failed page itself (History). Retry only a page that still needs it.
        if reconnected && self.sync.page_failed_offline() {
            self.revalidate_page(cx);
        }
    }

    pub(super) fn apply_catalog_result(
        &mut self,
        target: CatalogTarget,
        mut result: CatalogResult,
        cx: &mut Context<Self>,
    ) {
        if result.session_rejected {
            self.refresh_session(false, cx);
        }
        if target == CatalogTarget::HistoryPrefetch {
            let current = result.job.account_generation == self.account_generation;
            let Some(mut page) = result.result.ok().filter(|_| current) else {
                // Cached History that waited on this prefetch reads for itself instead.
                if self.route.is_history()
                    && self.sync.page_from_disk
                    && !self.catalog_requests.is_loading(CatalogTarget::Page)
                {
                    self.revalidate_page(cx);
                }
                return;
            };
            self.sync.hide_deleted_playlists(&mut page);
            self.remember_track_ratings(&page);
            let same_history_generation = result.job.history_generation == self.history_generation;
            if self.account.is_some()
                && self.disk_page_cache.is_enabled()
                && same_history_generation
            {
                self.disk_page_cache.save_page(
                    self.cache_scope(),
                    CacheKey::Library(Section::History),
                    &page,
                    None,
                );
            }
            let fetched_at = Instant::now();
            let coverage = sync::PageCoverage {
                first_page_len: page.shelves.len(),
                continued: false,
            };
            match history_prefetch_action(
                &self.route,
                self.pending_navigation.as_ref(),
                self.page_blank(),
                self.sync.page_from_disk,
                same_history_generation,
            ) {
                HistoryPrefetchAction::OpenPendingHistory => {
                    let Some(PendingNavigation::Opening(route)) = self.pending_navigation.take()
                    else {
                        return;
                    };
                    self.catalog_requests.cancel(CatalogTarget::Page);
                    self.finish_navigation(route, cx);
                    self.sync.page_coverage = coverage;
                    self.page = page;
                    self.rebuild_rows();
                    self.sync.page_fetched_at = Some(fetched_at);
                    if let Some(active) = &mut self.forward_page
                        && active.list_id == self.list_id
                    {
                        active.account_generation = result.job.account_generation;
                        active.history_generation = result.job.history_generation;
                        active.fetched_at = Some(fetched_at);
                    }
                    if !same_history_generation {
                        self.request(
                            Query::Revalidate(Box::new(self.route.page_query(&self.page))),
                            cx,
                        );
                    }
                    self.overlay_ratings();
                    cx.notify();
                }
                HistoryPrefetchAction::ApplyInPlace {
                    was_blank,
                    cancel_page_request,
                } => {
                    let anchor = self.page_anchor();
                    if was_blank {
                        self.sync.page_coverage = coverage;
                        self.page = page;
                    } else {
                        sync::merge_page(&mut self.page, page, &mut self.sync.page_coverage);
                    }
                    self.sync.page_from_disk = false;
                    if self.error == self.sync.page_error {
                        self.error = None;
                    }
                    self.sync.page_error = None;
                    self.sync.page_custom_reload = false;
                    self.page.custom_reload = false;
                    if cancel_page_request {
                        self.catalog_requests.cancel(CatalogTarget::Page);
                    }
                    self.rebuild_rows();
                    if !was_blank {
                        self.restore_page_anchor(&anchor);
                    }
                    self.sync.page_fetched_at = Some(fetched_at);
                    if let Some(active) = &mut self.forward_page
                        && active.list_id == self.list_id
                    {
                        active.account_generation = result.job.account_generation;
                        active.history_generation = result.job.history_generation;
                        active.fetched_at = Some(fetched_at);
                    }
                    if !same_history_generation {
                        self.request(
                            Query::Revalidate(Box::new(self.route.page_query(&self.page))),
                            cx,
                        );
                    }
                    self.overlay_ratings();
                    cx.notify();
                }
                HistoryPrefetchAction::Ignore => {}
                HistoryPrefetchAction::StoreInCache => {
                    self.page_cache.retain(|entry| {
                        entry.account_revision != self.account_revision || !entry.route.is_history()
                    });
                    self.page_cache.push_back(CachedPage {
                        route: Route::Recent,
                        account_revision: self.account_revision,
                        account_generation: result.job.account_generation,
                        history_generation: result.job.history_generation,
                        page: Arc::new(page),
                        fetched_at,
                        coverage,
                    });
                    if self.page_cache.len() > PAGE_CACHE_LIMIT {
                        self.page_cache.pop_front();
                    }
                }
            }
            return;
        }
        if target == CatalogTarget::PlaylistMetadata {
            self.playlist_metadata_result(result.result, result.job.account_generation, cx);
            return;
        }
        if let Ok(page) = &mut result.result {
            self.sync.hide_deleted_playlists(page);
        }
        let append = matches!(result.job.query, Query::More { .. } | Query::SidebarMore(_));
        let explicit_revalidate = matches!(result.job.query, Query::Revalidate(_));
        if target == CatalogTarget::Sidebar {
            match result.result {
                Ok(page) => {
                    self.sync.update_sidebar(
                        &mut self.sidebar_playlists,
                        page,
                        append,
                        explicit_revalidate,
                    );
                    self.sidebar_error = None;
                    if self.account.is_some() && !append {
                        self.persist_sidebar_cache();
                    }
                }
                Err(error) => {
                    self.sync.sidebar_changes.clear();
                    self.sidebar_error = Some(error);
                }
            }
            cx.notify();
            return;
        }
        // Any newer page read drops the waiting navigation, so this is its own read.
        // A pressed link's reply waits above for the click, so it never gets here.
        if target == CatalogTarget::Page
            && !append
            && !explicit_revalidate
            && let Some(PendingNavigation::Opening(route)) = self.pending_navigation.take()
        {
            self.finish_navigation(route, cx);
        }
        if !self.startup_settled && result.result.is_ok() {
            // Startup is done with the network. Prepare the song Play would start,
            // or with nothing queued, fetch the lookup's visitor ID for the first click.
            self.startup_settled = true;
            if self.library.queue.current().is_none()
                && let Some(player) = &self.player
            {
                player.warm_up();
            }
            self.prefetch_history();
            self.notify_playback(cx);
        }
        let mut append_first_shelf = None;
        match result.result {
            Ok(mut page) => {
                let revalidate = explicit_revalidate || (!append && self.sync.page_from_disk);
                let inner_reload = !append
                    && matches!(
                        &result.job.query,
                        Query::Revalidate(inner) if matches!(inner.as_ref(), Query::Reload(_))
                    );
                if !append {
                    self.sync.page_from_disk = false;
                    if matches!(result.job.query, Query::Reload(_)) {
                        self.sync.page_custom_reload = true;
                    } else if !inner_reload {
                        self.sync.page_custom_reload = false;
                    }
                    page.custom_reload = self.sync.page_custom_reload;
                }
                // Sorting an artist's Show all table can return the underlying playlist's cover.
                if (matches!(result.job.query, Query::Reload(_)) || inner_reload)
                    && self.song_table()
                {
                    page.header = None;
                    page.title = self.page.title.clone();
                }
                // A page reloaded in place (sort, filter chip, or podcast filter)
                // arrives without its header or title.
                if !append && page.title.is_empty() {
                    page.title = self.page.title.clone();
                }
                if !append
                    && page.header.is_none()
                    && !page.playlist_sort.is_empty()
                    && let Some(header) = &self.page.header
                {
                    page.header = Some(header.clone());
                    page.title = self.page.title.clone();
                    page.description = self.page.description.clone();
                    page.background = self.page.background.clone();
                }
                let reload_verified = append
                    || self.sync.page_reload.is_none()
                    || self.playlist_reloaded(&page, result.job.account_generation, cx);
                // The view now has newer content for this route than any cached copy,
                // however the user leaves it (link, Back, or another Back).
                self.page_cache.retain(|entry| {
                    entry.account_revision != self.account_revision
                        || !entry.route.same_page(&self.route)
                });
                let mut replayed_changes = false;
                let mut retained_coverage = None;
                for change in self.sync.page_changes.drain(..) {
                    replayed_changes |=
                        change.apply(&mut page, &self.route, !append, &mut retained_coverage);
                }
                replayed_changes |=
                    self.replay_playlist_edits(&mut page, !append, &mut retained_coverage);
                self.remember_track_ratings(&page);
                self.sync.page_error = None;
                if matches!(result.job.query, Query::Reload(_))
                    && !self.page.editable
                    && self.suggestions.is_some()
                {
                    self.clear_suggestions();
                } else if !append && self.sync.page_reload.is_some() {
                    self.clear_failed_public_recommendations();
                }
                if revalidate {
                    let anchor = self.page_anchor();
                    if self.sync.page_reload.is_some() || retained_coverage.is_some() {
                        sync::keep_partial_view(&mut self.page, &mut page);
                        replayed_changes |= sync::finish_playlist_edits(&mut page, 0);
                        self.sync.page_coverage = retained_coverage.unwrap_or(sync::PageCoverage {
                            first_page_len: page.shelves.len(),
                            continued: false,
                        });
                        self.page = page;
                    } else {
                        replayed_changes |=
                            sync::merge_page(&mut self.page, page, &mut self.sync.page_coverage);
                    }
                    self.rebuild_rows();
                    if self.sync.page_reload.is_none() {
                        self.restore_page_anchor(&anchor);
                    }
                } else if append {
                    self.sync.page_coverage.continued = true;
                    let first_shelf = self.page.shelves.len();
                    append_first_shelf = Some(first_shelf);
                    let was_grouped = self.grouped_rows();
                    self.page.continuation = page.continuation;
                    self.page.shelves.extend(page.shelves);
                    self.page.playlist_edits.merge(page.playlist_edits);
                    let repaired_rows = sync::finish_playlist_edits(&mut self.page, first_shelf);
                    replayed_changes |= repaired_rows;
                    let changed_previous_shelf =
                        repaired_rows && self.page.shelves.len() == first_shelf;
                    // A second titled shelf can turn a plain list into sections.
                    if changed_previous_shelf || self.grouped_rows() != was_grouped {
                        self.rebuild_rows();
                    } else if self.history_groups() {
                        if let Some(start) = self.append_history_rows(first_shelf) {
                            self.detail_list
                                .replace_tail(start, self.list_rows.len() - start);
                        } else {
                            self.rebuild_rows();
                        }
                    } else {
                        let start = self.append_rows(first_shelf);
                        if was_grouped {
                            self.detail_list
                                .replace_tail(start, self.list_rows.len() - start);
                        } else if self.flat_list() {
                            self.detail_list.set_rows(self.rows.len());
                        }
                    }
                    self.update_playlist_rows_snapshot();
                } else {
                    replayed_changes |= sync::finish_playlist_edits(&mut page, 0);
                    self.sync.page_coverage = retained_coverage.unwrap_or(sync::PageCoverage {
                        first_page_len: page.shelves.len(),
                        continued: false,
                    });
                    self.page = page;
                    if matches!(
                        self.overlay_kind(),
                        Some(Overlay::Track {
                            queue_entry: None,
                            ..
                        })
                    ) {
                        self.drop_overlay(cx);
                    }
                    self.rebuild_rows();
                }
                if matches!(result.job.query, Query::Reload(_)) {
                    self.selected_songs.clear();
                } else if !self.selected_songs.is_empty() {
                    let mut refreshed = Vec::with_capacity(self.selected_songs.len());
                    for selected in self.selected_songs.drain(..) {
                        if let Some(live) = self
                            .page
                            .playable_tracks()
                            .find(|track| track.same_playlist_entry(&selected))
                        {
                            refreshed.push((**live).clone());
                        } else if self.page.continuation.is_some() {
                            refreshed.push(selected);
                        }
                    }
                    self.selected_songs = refreshed;
                }
                if self.selected_songs.is_empty()
                    && matches!(self.overlay_kind(), Some(Overlay::Selection))
                {
                    self.drop_overlay(cx);
                }
                self.sync.page_fetched_at =
                    (!replayed_changes && reload_verified).then(Instant::now);
                if let Some(active) = &mut self.forward_page
                    && active.list_id == self.list_id
                    && !append
                    && (!revalidate
                        || active.fetched_at.is_none()
                        || self.sync.page_reload.is_some()
                        || self.route.is_history())
                {
                    active.account_generation = result.job.account_generation;
                    active.history_generation = result.job.history_generation;
                    active.fetched_at = self.sync.page_fetched_at;
                }
                if !append
                    && self.page_is_current(
                        result.job.account_generation,
                        result.job.history_generation,
                        &self.route,
                    )
                {
                    self.persist_query_page_cache(&result.job.query);
                } else if !append
                    && self.route.is_history()
                    && result.job.account_generation == self.account_generation
                    && self.sync.page_reload.is_none()
                {
                    // A play was reported while this read was on its way, so read again
                    // to show it.
                    self.revalidate_page(cx);
                }
                if self.sync.page_reload.is_some() {
                    self.rebuild_rows();
                    self.continue_page_reload(cx);
                }
                if !append {
                    self.load_suggestions(false, cx);
                }
            }
            Err(error) => {
                self.sync.page_reload = None;
                if let Some(active) = &mut self.forward_page
                    && active.list_id == self.list_id
                {
                    active.fetched_at = None;
                }
                self.sync.page_error = Some(error.clone());
                self.error = Some(error);
            }
        }
        if let Some(first_shelf) = append_first_shelf {
            self.overlay_ratings_from(first_shelf);
        } else {
            self.overlay_ratings();
        }
        cx.notify();
    }
}

impl Music {
    fn focus_after_navigation(&mut self, cx: &mut Context<Self>) {
        // A card a shelf arrow asked to focus belongs to the page being left.
        self.card_focus = None;
        let focus = self.focus.clone();
        // The activated row or card can disappear with the old page. Restore a
        // stable focus target so shortcuts keep reaching Music after navigation.
        cx.defer(move |cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, cx| window.focus(&focus, cx));
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryPrefetchAction {
    OpenPendingHistory,
    ApplyInPlace {
        was_blank: bool,
        cancel_page_request: bool,
    },
    Ignore,
    StoreInCache,
}

fn history_prefetch_action(
    route: &Route,
    pending_navigation: Option<&PendingNavigation>,
    page_blank: bool,
    page_from_disk: bool,
    same_history_generation: bool,
) -> HistoryPrefetchAction {
    if matches!(
        pending_navigation,
        Some(PendingNavigation::Opening(target)) if target.is_history()
    ) {
        return HistoryPrefetchAction::OpenPendingHistory;
    }
    if route.is_history() {
        if pending_navigation.is_none() && (page_blank || page_from_disk || same_history_generation)
        {
            return HistoryPrefetchAction::ApplyInPlace {
                was_blank: page_blank,
                cancel_page_request: page_blank || page_from_disk,
            };
        }
        return HistoryPrefetchAction::Ignore;
    }
    HistoryPrefetchAction::StoreInCache
}

fn build_history_list_rows(shelves: &[Shelf], list_rows: &mut Vec<ListRow>) {
    list_rows.clear();
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut days = HashMap::new();
    let mut offset = 0;
    for (index, shelf) in shelves.iter().enumerate() {
        let group = *days.entry(shelf.title.as_str()).or_insert_with(|| {
            groups.push((index, Vec::new()));
            groups.len() - 1
        });
        groups[group].1.extend(offset..offset + shelf.items.len());
        offset += shelf.items.len();
    }
    for (shelf, items) in groups {
        if items.is_empty() {
            continue;
        }
        if !shelves[shelf].title.is_empty() {
            list_rows.push(ListRow::Heading(shelf));
        }
        list_rows.extend(items.into_iter().map(ListRow::Item));
    }
}

/// Appends newly arrived History `Query::More` shelves in place when they only
/// extend the trailing day group or introduce new day groups, returning the
/// `list_rows` tail start index. Returns `None` if an incoming shelf belongs
/// to an earlier day group so the caller can fall back to `rebuild_rows()`.
fn append_history_list_rows(
    shelves: &[Shelf],
    first_shelf: usize,
    list_rows: &mut Vec<ListRow>,
) -> Option<usize> {
    let existing = &shelves[..first_shelf];
    let mut existing_groups: Vec<(&str, bool)> = Vec::new();
    let mut existing_days: HashMap<&str, usize> = HashMap::new();
    for shelf in existing {
        let group = *existing_days
            .entry(shelf.title.as_str())
            .or_insert_with(|| {
                existing_groups.push((shelf.title.as_str(), false));
                existing_groups.len() - 1
            });
        if !shelf.items.is_empty() {
            existing_groups[group].1 = true;
        }
    }
    let trailing_title = existing_groups
        .iter()
        .rev()
        .find(|(_, non_empty)| *non_empty)
        .map(|(title, _)| *title);
    for shelf in &shelves[first_shelf..] {
        if shelf.items.is_empty() {
            continue;
        }
        let title = shelf.title.as_str();
        if existing_days.contains_key(title) && trailing_title != Some(title) {
            return None;
        }
    }
    let start = list_rows.len();
    let mut offset: usize = existing.iter().map(|shelf| shelf.items.len()).sum();
    let mut trailing_items = Vec::new();
    let mut new_groups: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut new_days: HashMap<&str, usize> = HashMap::new();
    for (rel, shelf) in shelves[first_shelf..].iter().enumerate() {
        let index = first_shelf + rel;
        let len = shelf.items.len();
        if len > 0 {
            if trailing_title == Some(shelf.title.as_str()) {
                trailing_items.extend(offset..offset + len);
            } else {
                let group = *new_days.entry(shelf.title.as_str()).or_insert_with(|| {
                    new_groups.push((index, Vec::new()));
                    new_groups.len() - 1
                });
                new_groups[group].1.extend(offset..offset + len);
            }
        }
        offset += len;
    }
    list_rows.extend(trailing_items.into_iter().map(ListRow::Item));
    for (shelf, items) in new_groups {
        if !shelves[shelf].title.is_empty() {
            list_rows.push(ListRow::Heading(shelf));
        }
        list_rows.extend(items.into_iter().map(ListRow::Item));
    }
    Some(start)
}

pub(super) struct PrefetchedAccountCache {
    session: Arc<Session>,
    home: Option<Option<Page>>,
    sidebar: Option<Option<CachedSidebar>>,
}

pub(super) enum StartupPageCache {
    Guest(mpsc::Receiver<Option<Page>>),
    AccountPending(mpsc::Receiver<(Arc<Session>, Option<Page>, Option<CachedSidebar>)>),
    AccountReady(Box<PrefetchedAccountCache>),
}

impl StartupPageCache {
    /// Returns `Some(cached)` when the background guest read has already resolved
    /// (including a confirmed `Some(None)` miss), or `None` when absent/pending.
    fn take_guest_home(slot: &mut Option<Self>, wait: bool) -> Option<Option<Page>> {
        match slot.take() {
            Some(Self::Guest(receiver)) => {
                if wait {
                    receiver.recv().ok()
                } else {
                    match receiver.try_recv() {
                        Ok(cached) => Some(cached),
                        Err(mpsc::TryRecvError::Empty) => {
                            *slot = Some(Self::Guest(receiver));
                            None
                        }
                        Err(mpsc::TryRecvError::Disconnected) => None,
                    }
                }
            }
            other => {
                *slot = other;
                None
            }
        }
    }

    fn take_account_ready(slot: &mut Option<Self>) -> Option<Box<PrefetchedAccountCache>> {
        match slot.take() {
            Some(Self::AccountPending(receiver)) => match receiver.try_recv() {
                Ok((session, home, sidebar)) => Some(Box::new(PrefetchedAccountCache {
                    session,
                    home: Some(home),
                    sidebar: Some(sidebar),
                })),
                Err(mpsc::TryRecvError::Empty) => {
                    *slot = Some(Self::AccountPending(receiver));
                    None
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            },
            Some(Self::AccountReady(ready)) => Some(ready),
            other => {
                *slot = other;
                None
            }
        }
    }

    /// Returns `Some(cached)` when the background account Home read has already
    /// resolved for `session` (including `Some(None)` on a confirmed miss),
    /// while preserving any unconsumed sidebar result (including a confirmed miss).
    fn take_account_home(slot: &mut Option<Self>, session: &Arc<Session>) -> Option<Option<Page>> {
        let mut ready = Self::take_account_ready(slot)?;
        if !Arc::ptr_eq(&ready.session, session) {
            return None;
        }
        let home = ready.home.take();
        if ready.sidebar.is_some() {
            *slot = Some(Self::AccountReady(ready));
        }
        home
    }

    /// Returns `Some(cached)` when the background sidebar read has already
    /// resolved for `session` (including `Some(None)` on a confirmed miss).
    fn take_account_sidebar(
        slot: &mut Option<Self>,
        session: &Arc<Session>,
    ) -> Option<Option<CachedSidebar>> {
        let mut ready = Self::take_account_ready(slot)?;
        if !Arc::ptr_eq(&ready.session, session) {
            return None;
        }
        let sidebar = ready.sidebar.take();
        if ready.home.is_some() {
            *slot = Some(Self::AccountReady(ready));
        }
        sidebar
    }
}

/// Home and the saved session, if any, requested while GPUI opens the window.
pub(super) enum HomePrefetch {
    Guest {
        session: Option<account::SessionPrefetch>,
        home: mpsc::Receiver<anyhow::Result<Page>>,
        cached: mpsc::Receiver<Option<Page>>,
    },
    Account {
        session: account::SessionPrefetch,
        home: mpsc::Receiver<(Arc<Session>, anyhow::Result<Page>)>,
        sidebar: mpsc::Receiver<(Arc<Session>, anyhow::Result<Page>)>,
        cached: mpsc::Receiver<(Arc<Session>, Option<Page>, Option<CachedSidebar>)>,
    },
}

pub(super) enum CatalogPrefetch {
    Guest(mpsc::Receiver<anyhow::Result<Page>>),
    Account {
        home: Option<mpsc::Receiver<(Arc<Session>, anyhow::Result<Page>)>>,
        sidebar: Option<mpsc::Receiver<(Arc<Session>, anyhow::Result<Page>)>>,
    },
}

enum PrefetchedHome {
    Guest(mpsc::Receiver<anyhow::Result<Page>>),
    Account(mpsc::Receiver<(Arc<Session>, anyhow::Result<Page>)>),
}

impl HomePrefetch {
    pub(super) fn start(startup: Startup) -> Option<Self> {
        let restoring = startup == Startup::Restore && auth::ACCOUNT_LOGIN_ENABLED;
        if restoring && Session::has_saved_account() {
            let (home_tx, home_rx) = mpsc::channel();
            let (sidebar_tx, sidebar_rx) = mpsc::channel();
            let (cached_tx, cached_rx) = mpsc::channel();
            let session = account::SessionPrefetch::start(move |session, load_op| {
                let home_session = session.clone();
                let home_op = load_op.clone();
                let _ = thread::Builder::new()
                    .name("home-prefetch".into())
                    .spawn(move || {
                        if home_op.is_cancelled() {
                            return;
                        }
                        let result = Catalog::new().and_then(|catalog| {
                            catalog.for_session(Some(home_session.clone())).home()
                        });
                        let _ = home_tx.send((home_session, result));
                    });
                if !load_op.is_cancelled() {
                    let scope = CacheScope::for_session(&session);
                    let cached_home = page_cache::load_startup_page(&scope, CacheKey::Home);
                    let cached_sidebar = page_cache::load_startup_sidebar(&scope);
                    let _ = cached_tx.send((session.clone(), cached_home, cached_sidebar));
                }
                if !load_op.is_cancelled() {
                    let result = Catalog::new().and_then(|catalog| {
                        catalog
                            .for_session(Some(session.clone()))
                            .library(Section::Playlists)
                    });
                    let _ = sidebar_tx.send((session, result));
                }
            })?;
            return Some(Self::Account {
                session,
                home: home_rx,
                sidebar: sidebar_rx,
                cached: cached_rx,
            });
        }
        let (sender, receiver) = mpsc::channel();
        let (cached_tx, cached_rx) = mpsc::channel();
        thread::Builder::new()
            .name("home-prefetch".into())
            .spawn(move || {
                let _ = cached_tx.send(page_cache::load_startup_page(
                    &CacheScope::guest(),
                    CacheKey::Home,
                ));
                let home = {
                    #[cfg(ytm_perf)]
                    {
                        Catalog::home_from_perf_fixture()
                            .unwrap_or_else(|| Catalog::new().and_then(|catalog| catalog.home()))
                    }
                    #[cfg(not(ytm_perf))]
                    {
                        Catalog::new().and_then(|catalog| catalog.home())
                    }
                };
                let _ = sender.send(home);
            })
            .ok()?;
        // Old Linux keyring entries can predate the saved-account marker. Check once
        // while the window opens, without delaying the guest Home read.
        let session = if cfg!(target_os = "linux") && restoring {
            account::SessionPrefetch::start(|_, _| {})
        } else {
            None
        };
        Some(Self::Guest {
            session,
            home: receiver,
            cached: cached_rx,
        })
    }

    pub(super) fn split(
        self,
    ) -> (
        Option<account::SessionPrefetch>,
        CatalogPrefetch,
        StartupPageCache,
    ) {
        match self {
            Self::Guest {
                session,
                home,
                cached,
            } => (
                session,
                CatalogPrefetch::Guest(home),
                StartupPageCache::Guest(cached),
            ),
            Self::Account {
                session,
                home,
                sidebar,
                cached,
            } => (
                Some(session),
                CatalogPrefetch::Account {
                    home: Some(home),
                    sidebar: Some(sidebar),
                },
                StartupPageCache::AccountPending(cached),
            ),
        }
    }
}

impl CatalogRequests {
    #[expect(
        clippy::expect_used,
        reason = "the app cannot run without this worker, and spawning one fails only when the OS is out of threads"
    )]
    fn start_workers<F>(mut self, run_worker: F) -> Self
    where
        F: Fn(async_channel::Receiver<Job>, Option<Arc<AtomicUsize>>) + Clone + Send + 'static,
    {
        let (jobs, pending) = async_channel::bounded(1);
        let (suggestion_jobs, suggestion_pending) = async_channel::bounded(1);
        let (prefetch_jobs, prefetch_pending) = async_channel::bounded(1);
        // Startup sends Home and the sidebar before verification. Up to four
        // foreground workers spawn lazily as concurrent requests arrive, so a
        // read for a link under the pointer leaves three for clicks, and
        // metadata/suggestions/prefetch each spawn on first use.
        let make_starter = |name: String,
                            receiver: async_channel::Receiver<Job>,
                            idle: Option<Arc<AtomicUsize>>,
                            run: F|
         -> Box<dyn FnOnce() + Send> {
            Box::new(move || {
                thread::Builder::new()
                    .name(name)
                    .spawn(move || run(receiver, idle))
                    .expect("start catalog worker");
            })
        };
        for worker in 0..4 {
            self.main_starters.push_back(make_starter(
                format!("catalog-{worker}"),
                self.pending.clone(),
                Some(self.main_idle.clone()),
                run_worker.clone(),
            ));
        }
        self.metadata_starter = Some(make_starter(
            "catalog-metadata".to_owned(),
            pending.clone(),
            None,
            run_worker.clone(),
        ));
        self.suggestions_starter = Some(make_starter(
            "catalog-suggestions".to_owned(),
            suggestion_pending.clone(),
            None,
            run_worker.clone(),
        ));
        self.prefetch_starter = Some(make_starter(
            "catalog-prefetch".to_owned(),
            prefetch_pending.clone(),
            None,
            run_worker,
        ));
        self.metadata_queue = Some((jobs, pending));
        self.suggestions_queue = Some((suggestion_jobs, suggestion_pending));
        self.prefetch_queue = Some((prefetch_jobs, prefetch_pending));
        self
    }

    pub(super) fn start(cx: &mut Context<Music>, home: Option<CatalogPrefetch>) -> Self {
        let mut catalog_requests = CatalogRequests::new();
        let (results, completed) = async_channel::unbounded::<CatalogEvent>();
        let generations = catalog_requests.generations.clone();
        let prefetch = Arc::new(Mutex::new(home));
        catalog_requests.prefetch = prefetch.clone();
        let catalog_requests = catalog_requests.start_workers(move |receiver, idle| {
            let mut catalog = None;
            loop {
                if let Some(idle) = &idle {
                    idle.fetch_add(1, Ordering::AcqRel);
                }
                let received = receiver.recv_blocking();
                if let Some(idle) = &idle {
                    idle.fetch_sub(1, Ordering::AcqRel);
                }
                let Ok(job) = received else {
                    break;
                };
                let target = job.query.target();
                let id = job.id;
                let current = || generations[target as usize].load(Ordering::Relaxed) == id;
                if !current() {
                    continue;
                }
                let catalog = catalog
                    .get_or_insert_with(Catalog::new)
                    .as_ref()
                    .map(|catalog| catalog.for_session(job.session.clone()))
                    .map_err(|error| anyhow::anyhow!("{error:#}"));
                let event = match &job.query {
                    Query::PlaylistSuggestions { playlist, token } => {
                        let result = catalog.and_then(|catalog| {
                            let seed = match token {
                                Some(token) => token.clone(),
                                None => catalog
                                    .browse(playlist)?
                                    .header
                                    .and_then(|header| header.suggestions)
                                    .ok_or_else(|| anyhow::anyhow!("No suggestions available"))?,
                            };
                            anyhow::ensure!(current(), "Suggestions read was superseded");
                            catalog.playlist_suggestions(&seed, &playlist.id)
                        });
                        CatalogEvent::Suggestions(CatalogResult::from_read(job, result))
                    }
                    Query::PlaylistChoices(tracks) => {
                        let result = catalog.and_then(|catalog| {
                            let ids: Vec<_> =
                                tracks.iter().map(|track| track.id.as_str()).collect();
                            catalog.playlist_choices(&ids)
                        });
                        CatalogEvent::PlaylistChoices(CatalogResult::from_read(job, result))
                    }
                    query => {
                        let query = match query {
                            Query::Revalidate(query) | Query::ReadAhead(query) => query.as_ref(),
                            query => query,
                        };
                        // Match each startup prefetch strictly to its mode and exact Arc<Session>.
                        let prefetched_home = matches!(query, Query::Home)
                            .then(|| {
                                let mut guard =
                                    prefetch.lock().unwrap_or_else(PoisonError::into_inner);
                                match guard.as_mut()? {
                                    CatalogPrefetch::Guest(_) if job.session.is_none() => {
                                        let Some(CatalogPrefetch::Guest(receiver)) = guard.take()
                                        else {
                                            return None;
                                        };
                                        Some(PrefetchedHome::Guest(receiver))
                                    }
                                    CatalogPrefetch::Account { home, .. }
                                        if job.session.is_some() =>
                                    {
                                        home.take().map(PrefetchedHome::Account)
                                    }
                                    _ => None,
                                }
                            })
                            .flatten();
                        let prefetched_sidebar = matches!(query, Query::SidebarPlaylists)
                            .then(|| {
                                let mut guard =
                                    prefetch.lock().unwrap_or_else(PoisonError::into_inner);
                                match guard.as_mut()? {
                                    CatalogPrefetch::Account { sidebar, .. }
                                        if job.session.is_some() =>
                                    {
                                        sidebar.take()
                                    }
                                    _ => None,
                                }
                            })
                            .flatten();
                        let result = match catalog {
                            Err(error) => Err(error),
                            Ok(catalog) => match query {
                                Query::Home => prefetched_home
                                    .and_then(|home| match home {
                                        PrefetchedHome::Guest(receiver) => receiver.recv().ok(),
                                        PrefetchedHome::Account(receiver) => receiver
                                            .recv()
                                            .ok()
                                            .and_then(|(prefetched_session, result)| {
                                                job.session
                                                    .as_ref()
                                                    .is_some_and(|current| {
                                                        Arc::ptr_eq(current, &prefetched_session)
                                                    })
                                                    .then_some(result)
                                            }),
                                    })
                                    .unwrap_or_else(|| catalog.home()),
                                Query::Explore => catalog.explore(),
                                Query::Library(section) => catalog.library(*section),
                                Query::PrefetchHistory => catalog.library(Section::History),
                                Query::SidebarPlaylists => prefetched_sidebar
                                    .and_then(|receiver| {
                                        receiver.recv().ok().and_then(
                                            |(prefetched_session, result)| {
                                                job.session
                                                    .as_ref()
                                                    .is_some_and(|current| {
                                                        Arc::ptr_eq(current, &prefetched_session)
                                                    })
                                                    .then_some(result)
                                            },
                                        )
                                    })
                                    .unwrap_or_else(|| catalog.library(Section::Playlists)),
                                Query::SidebarMore(token) => catalog.more(token),
                                Query::Reload(token) => {
                                    catalog.reload(token).map(|page| page.with_reload(token))
                                }
                                Query::Revalidate(_) | Query::ReadAhead(_) => {
                                    Err(anyhow::anyhow!("Nested page request"))
                                }
                                Query::PlaylistChoices(_) => {
                                    Err(anyhow::anyhow!("Invalid playlist destination request"))
                                }
                                Query::PlaylistSuggestions { .. } => {
                                    Err(anyhow::anyhow!("Invalid suggestions request"))
                                }
                                Query::PlaylistMetadata(refresh) => catalog.playlist_metadata(
                                    &refresh.id,
                                    &refresh.edits.addition_ids(),
                                    &refresh.edits.removals,
                                    refresh.order_page(),
                                    current,
                                ),
                                Query::Search(search) => {
                                    let Some(result) =
                                        catalog.search(search, job.search_chips.as_deref())
                                    else {
                                        continue;
                                    };
                                    result
                                }
                                Query::Browse(link) => catalog.browse(link),
                                Query::More {
                                    token,
                                    search: Some(search),
                                } => catalog.search_more(search, token),
                                Query::More {
                                    token,
                                    search: None,
                                } => catalog.more(token),
                            },
                        };
                        CatalogEvent::Page(CatalogResult::from_read(job, result))
                    }
                };
                // Page replies also go through the saved-account restore check.
                if (matches!(event, CatalogEvent::Page(_)) || current())
                    && results.send_blocking(event).is_err()
                {
                    break;
                }
            }
        });
        cx.spawn(async move |view, cx| {
            while let Ok(result) = completed.recv().await {
                if Music::update_with_window(&view, cx, |view, window, cx| match result {
                    CatalogEvent::Page(result) => view.catalog_result(*result, cx),
                    CatalogEvent::PlaylistChoices(result) => {
                        view.playlist_choices_result(*result, window, cx)
                    }
                    CatalogEvent::Suggestions(result) => {
                        view.suggestions_result(*result, window.as_deref(), cx)
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        catalog_requests
    }
}

/// The library chips a guest can fill from saved collections.
const LOCAL_SECTIONS: [Section; 4] = [
    Section::Playlists,
    Section::Albums,
    Section::Artists,
    Section::Podcasts,
];

fn local_section(id: &str) -> Section {
    if id.starts_with("MPRE") {
        Section::Albums
    } else if id.starts_with("UC") {
        Section::Artists
    } else if id.starts_with("MPSP") {
        Section::Podcasts
    } else {
        Section::Playlists
    }
}

pub(super) const LIKED_MUSIC_ID: &str = "VLLM";
const SAVED_EPISODES_ID: &str = "VLSE";

pub(super) fn guest_collections(
    saved: &[Arc<Collection>],
) -> impl Iterator<Item = &Arc<Collection>> {
    saved
        .iter()
        .filter(|collection| collection.id != LIKED_MUSIC_ID)
}

fn local_library_items(
    saved: &[Arc<Collection>],
    section: Option<Section>,
) -> Vec<Arc<Collection>> {
    let capacity = if section.is_none() {
        saved.len() + 1
    } else {
        0
    };
    let mut cards = Vec::with_capacity(capacity);
    if matches!(section, None | Some(Section::Playlists)) {
        cards.push(Arc::new(Collection {
            id: LIKED_MUSIC_ID.into(),
            title: "Liked Music".into(),
            subtitle: "Auto playlist".into(),
            thumbnail: Some(LIKED_MUSIC_ART.into()),
            details: Default::default(),
        }));
    }
    cards.extend(
        guest_collections(saved)
            .filter(|collection| section.is_none_or(|s| local_section(&collection.id) == s))
            .cloned(),
    );
    cards
}

/// The guest library's chips, shaped like the web's: every section on the
/// landing page, or only the selected one beside a clear chip.
fn local_library_filters(selected: Option<Section>) -> LibraryFilters {
    let landing = Section::Landing.link();
    let chip = |section: Section| BrowseChoice {
        label: section.title().into(),
        selected: Some(section) == selected,
        target: if Some(section) == selected {
            landing.clone()
        } else {
            section.link()
        },
    };
    match selected {
        Some(section) => LibraryFilters {
            clear: Some(landing.clone()),
            chips: vec![chip(section)],
            empty: Some((
                format!("No {} yet", section.title().to_lowercase()),
                format!("{} you save will show here", section.title()),
            )),
            ..LibraryFilters::default()
        },
        None => LibraryFilters {
            chips: LOCAL_SECTIONS.into_iter().map(chip).collect(),
            ..LibraryFilters::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BrowseLink, CatalogRequests, Duration, Item, LOCAL_SECTIONS, Query, Route, Section,
        local_library_filters, local_library_items, local_section, sync,
    };
    use std::sync::mpsc;

    #[test]
    fn guest_library_chips_stay_on_local_routes() {
        let landing = local_library_filters(None);
        assert!(landing.clear.is_none());
        assert_eq!(landing.chips.len(), LOCAL_SECTIONS.len());
        for (chip, section) in landing.chips.into_iter().zip(LOCAL_SECTIONS) {
            assert!(Route::of_link(chip.target) == Route::Library(section));
        }
        let albums = local_library_filters(Some(Section::Albums));
        assert!(Route::of_link(albums.clear.unwrap()) == Route::Saved);
        assert!(albums.chips[0].selected);
        assert!(Route::of_link(albums.chips[0].target.clone()) == Route::Saved);
        for (id, section) in [
            ("MPREb_album", Section::Albums),
            ("UCartist", Section::Artists),
            ("MPSPPLshow", Section::Podcasts),
            ("VLPLplaylist", Section::Playlists),
        ] {
            assert_eq!(local_section(id), section);
        }
    }

    #[test]
    fn liked_music_remains_in_the_guest_playlists_filter() {
        let items = local_library_items(&[], Some(Section::Playlists));
        assert!(matches!(&items[..], [liked] if liked.id == "VLLM"));
        assert!(local_library_items(&[], Some(Section::Albums)).is_empty());
    }

    #[test]
    fn a_saved_copy_of_guest_liked_music_does_not_add_a_second_card() {
        let liked = local_library_items(&[], None).remove(0);
        let mut other = (*liked).clone();
        other.id = "VLother".into();
        let saved = [liked, std::sync::Arc::new(other)];
        for section in [None, Some(Section::Playlists)] {
            let mut rows = crate::app::pages::Rows::default();
            rows.set_guest(super::GuestRows::Saved(local_library_items(
                &saved, section,
            )));
            assert_eq!(rows.len(), 2);
            assert_eq!(rows.at(&[], 0).id(), "VLLM");
            assert_eq!(rows.guest_items_from(1).next().unwrap().id(), "VLother");
        }
    }

    #[test]
    fn playlist_background_reads_do_not_delay_a_replacement_page() {
        let (started, observed) = mpsc::channel();
        let (release, blocked) = async_channel::bounded::<()>(1);
        let playlist = BrowseLink::new("VLplaylist", "Playlist");
        let mut requests = CatalogRequests::new().start_workers(move |receiver, _| {
            while let Ok(job) = receiver.recv_blocking() {
                let replacement = matches!(job.query, Query::Revalidate(_));
                if started.send(job).is_err() {
                    break;
                }
                if !replacement {
                    let _ = blocked.recv_blocking();
                }
            }
        });
        for query in [
            Query::PlaylistMetadata(sync::PlaylistRefresh::new("playlist", 0)),
            Query::PlaylistSuggestions {
                playlist: playlist.clone(),
                token: None,
            },
            Query::Browse(playlist.clone()),
            Query::SidebarPlaylists,
        ] {
            let target = query.target();
            requests.request(query, 0, 0, 0, None).unwrap();
            let job = observed
                .recv_timeout(Duration::from_secs(5))
                .expect("each read must enter its worker");
            assert!(job.query.target() == target);
        }
        requests
            .request(
                Query::Revalidate(Box::new(Query::Browse(playlist))),
                0,
                0,
                0,
                None,
            )
            .unwrap();
        let job = observed
            .recv_timeout(Duration::from_secs(5))
            .expect("Reload must start while Suggestions, metadata, the old page, and the sidebar are blocked");
        assert!(matches!(job.query, Query::Revalidate(_)));
        drop(release);
    }

    #[test]
    fn early_catalog_filters_share_chips_only_with_the_same_query() {
        use crate::search::{Search, SearchFilter, SearchScope};
        use std::sync::Arc;

        let mut requests = CatalogRequests::new();
        let search = Search::new("Daft Punk", SearchScope::Catalog);
        let album = Search {
            filter: SearchFilter::Albums,
            ..search.clone()
        };
        let seed = |requests: &mut CatalogRequests, search| {
            requests
                .request(Query::Search(search), 0, 0, 0, None)
                .unwrap();
            requests.pending.try_recv().unwrap().search_chips.unwrap()
        };
        let first = seed(&mut requests, search);
        assert!(Arc::ptr_eq(&first, &seed(&mut requests, album.clone())));
        let other = Search {
            query: "Discovery".into(),
            ..album
        };
        assert!(!Arc::ptr_eq(&first, &seed(&mut requests, other)));
    }

    #[test]
    fn auto_playlist_routes_share_collection_browse_id_and_same_page() {
        let vllm = Route::Browse(BrowseLink::new("VLLM", "Liked Music"));
        let vlse = Route::Browse(BrowseLink::new("VLSE", "Episodes for Later"));
        let custom = Route::Browse(BrowseLink::new("VLPL123", "My Playlist"));

        // Signed-in auto-playlist routes resolve to their canonical browse IDs.
        assert_eq!(Route::Liked.collection_browse_id(true), Some("VLLM"));
        assert_eq!(
            Route::Library(Section::Liked).collection_browse_id(true),
            Some("VLLM")
        );
        assert_eq!(
            Route::Library(Section::Episodes).collection_browse_id(true),
            Some("VLSE")
        );
        assert_eq!(vllm.collection_browse_id(true), Some("VLLM"));
        assert_eq!(vlse.collection_browse_id(true), Some("VLSE"));
        assert_eq!(custom.collection_browse_id(true), Some("VLPL123"));
        assert_eq!(Route::Home.collection_browse_id(true), None);
        assert_eq!(
            Route::Library(Section::Playlists).collection_browse_id(true),
            None
        );

        // Guests keep local Liked Music / Library routes distinct from server collections.
        assert_eq!(Route::Liked.collection_browse_id(false), None);
        assert_eq!(
            Route::Library(Section::Liked).collection_browse_id(false),
            None
        );
        assert_eq!(
            Route::Library(Section::Episodes).collection_browse_id(false),
            None
        );
        assert_eq!(custom.collection_browse_id(false), Some("VLPL123"));

        // same_page unifies Liked Music variants and Episodes for Later variants.
        assert!(Route::Liked.same_page(&vllm));
        assert!(vllm.same_page(&Route::Liked));
        assert!(Route::Liked.same_page(&Route::Library(Section::Liked)));
        assert!(vllm.same_page(&Route::Library(Section::Liked)));
        assert!(Route::Library(Section::Episodes).same_page(&vlse));
        assert!(vlse.same_page(&Route::Library(Section::Episodes)));
        assert!(!Route::Liked.same_page(&vlse));
        assert!(!Route::Liked.same_page(&custom));
    }

    #[test]
    fn history_prefetch_guards_pending_navigation_and_pagination_and_stale_generation() {
        use super::{HistoryPrefetchAction, PendingNavigation, history_prefetch_action};

        let opening_other = PendingNavigation::Opening(Route::Explore);
        let opening_history = PendingNavigation::Opening(Route::Recent);
        let pressed_other = PendingNavigation::Pressed {
            route: Route::Explore,
            reply: None,
        };
        let pressed_history = PendingNavigation::Pressed {
            route: Route::Recent,
            reply: None,
        };

        // On History with Opening(other) or Pressed: must ignore (never cancel Page request
        // or strand pending_navigation).
        assert_eq!(
            history_prefetch_action(&Route::Recent, Some(&opening_other), false, false, true),
            HistoryPrefetchAction::Ignore
        );
        assert_eq!(
            history_prefetch_action(&Route::Recent, Some(&pressed_other), false, false, true),
            HistoryPrefetchAction::Ignore
        );
        assert_eq!(
            history_prefetch_action(&Route::Recent, Some(&pressed_history), false, true, true),
            HistoryPrefetchAction::Ignore
        );

        // Opening(Recent) from any route opens History immediately.
        assert_eq!(
            history_prefetch_action(&Route::Home, Some(&opening_history), false, false, true),
            HistoryPrefetchAction::OpenPendingHistory
        );

        // On History with no pending navigation:
        // - blank or disk-hydrated cancels the redundant initial/revalidation Page read.
        assert_eq!(
            history_prefetch_action(&Route::Recent, None, true, false, true),
            HistoryPrefetchAction::ApplyInPlace {
                was_blank: true,
                cancel_page_request: true,
            }
        );
        assert_eq!(
            history_prefetch_action(&Route::Recent, None, false, true, false),
            HistoryPrefetchAction::ApplyInPlace {
                was_blank: false,
                cancel_page_request: true,
            }
        );
        // - live loaded History (e.g. while Query::More pagination is in flight) merges
        //   without cancelling CatalogTarget::Page.
        assert_eq!(
            history_prefetch_action(&Route::Recent, None, false, false, true),
            HistoryPrefetchAction::ApplyInPlace {
                was_blank: false,
                cancel_page_request: false,
            }
        );
        // - stale history_generation on live History is ignored.
        assert_eq!(
            history_prefetch_action(&Route::Recent, None, false, false, false),
            HistoryPrefetchAction::Ignore
        );

        // On non-History routes, prefetch stores in page_cache.
        assert_eq!(
            history_prefetch_action(&Route::Home, None, false, false, true),
            HistoryPrefetchAction::StoreInCache
        );
    }

    #[test]
    fn startup_page_cache_distinguishes_confirmed_misses_from_pending_or_absent() {
        use super::{CachedSidebar, StartupPageCache};
        use crate::{auth::Session, catalog::Page};
        use serde_json::json;
        use std::sync::Arc;

        // Guest: confirmed background miss returns Some(None) (no redundant sync disk read).
        let (tx, rx) = mpsc::channel();
        tx.send(None).unwrap();
        let mut slot = Some(StartupPageCache::Guest(rx));
        assert!(matches!(
            StartupPageCache::take_guest_home(&mut slot, true),
            Some(None)
        ));
        assert!(slot.is_none());

        // Guest: non-blocking empty channel stays pending and returns None (allows fallback).
        let (_tx, rx) = mpsc::channel::<Option<Page>>();
        let mut slot = Some(StartupPageCache::Guest(rx));
        assert!(StartupPageCache::take_guest_home(&mut slot, false).is_none());
        assert!(matches!(slot, Some(StartupPageCache::Guest(_))));

        // Account: confirmed background miss for BOTH home and sidebar preserves the
        // confirmed sidebar miss after home is consumed, so neither triggers a sync read.
        let session = Arc::new(
            serde_json::from_value::<Session>(json!({
                "cookie": "synthetic",
                "playback_cookie": "synthetic",
                "authuser": "0",
                "data_sync_id": "acct-startup||",
                "client_version": "v1"
            }))
            .unwrap(),
        );
        let (tx, rx) = mpsc::channel::<(Arc<Session>, Option<Page>, Option<CachedSidebar>)>();
        tx.send((session.clone(), None, None)).unwrap();
        let mut slot = Some(StartupPageCache::AccountPending(rx));
        assert!(matches!(
            StartupPageCache::take_account_home(&mut slot, &session),
            Some(None)
        ));
        // AccountReady must still be retained for sidebar even though sidebar resolved to None.
        assert!(matches!(slot, Some(StartupPageCache::AccountReady(_))));
        assert!(matches!(
            StartupPageCache::take_account_sidebar(&mut slot, &session),
            Some(None)
        ));
        assert!(slot.is_none());
    }

    #[test]
    fn page_query_replays_selected_playlist_sort_and_library_reload_chips() {
        use crate::catalog::{Continuation, LibraryFilters, Page, SortChoice};
        use serde_json::json;

        let choice = |label: &str, selected: bool, token: &str| SortChoice {
            label: label.into(),
            selected,
            reload: Some(Continuation::from_response(token, &json!({}), None).unwrap()),
        };

        let playlist_route = Route::Browse(BrowseLink::new("VLPL123", "Playlist"));
        let default_playlist = Page {
            playlist_sort: vec![
                choice("Default ordering", true, "default-tok"),
                choice("Title", false, "title-tok"),
            ],
            ..Default::default()
        };
        assert!(matches!(
            playlist_route.page_query(&default_playlist),
            Query::Browse(_)
        ));

        let sorted_playlist = Page {
            playlist_sort: vec![
                choice("Default ordering", false, "default-tok"),
                choice("Title", true, "title-tok"),
            ],
            ..Default::default()
        };
        let Query::Reload(reload) = playlist_route.page_query(&sorted_playlist) else {
            panic!("expected Query::Reload for non-default playlist_sort");
        };
        assert_eq!(reload.token(), "title-tok");

        // Discography reload_chips: Page::with_reload records the applied token even
        // though the selected chip's own token is onDeselectedCommand.
        let discog_route = Route::Browse(BrowseLink::new("MPADUCartist", "Albums"));
        let applied = Continuation::from_response("albums-apply-tok", &json!({}), None).unwrap();
        let filtered_discog = Page {
            library: Some(LibraryFilters {
                reload_chips: vec![
                    choice("Albums", true, "deselect-all-tok"),
                    choice("Singles & EPs", false, "singles-apply-tok"),
                ],
                ..Default::default()
            }),
            ..Default::default()
        }
        .with_reload(&applied);
        let Query::Reload(reload) = discog_route.page_query(&filtered_discog) else {
            panic!("expected Query::Reload for reload_chips-filtered page");
        };
        assert_eq!(reload.token(), "albums-apply-tok");
    }

    #[test]
    fn incremental_history_append_matches_full_day_grouping() {
        use super::{ListRow, append_history_list_rows, build_history_list_rows};
        use crate::catalog::{Shelf, ShelfLayout};

        let make_shelf = |title: &str, count: usize| Shelf {
            title: title.into(),
            layout: ShelfLayout::Songs,
            items: (0..count)
                .map(|i| Item::from(BrowseLink::new(format!("FEmusic_{i}"), format!("T{i}"))))
                .collect(),
            ..Default::default()
        };
        let encode = |rows: &[ListRow]| -> Vec<(&'static str, usize)> {
            rows.iter()
                .map(|row| match *row {
                    ListRow::Heading(i) => ("H", i),
                    ListRow::Item(i) => ("I", i),
                    _ => panic!("unexpected History ListRow"),
                })
                .collect()
        };

        // 1. Common case: continues trailing day ("Yesterday") and adds a new day ("Last week")
        //    plus a duplicate trailing shelf in the same continuation batch.
        let mut shelves = vec![make_shelf("Today", 2), make_shelf("Yesterday", 2)];
        let mut incremental = Vec::new();
        build_history_list_rows(&shelves, &mut incremental);
        let old_len = incremental.len();
        let first_shelf = shelves.len();
        shelves.extend([
            make_shelf("Yesterday", 1),
            make_shelf("Last week", 2),
            make_shelf("Yesterday", 1),
            make_shelf("Last week", 1),
        ]);
        let start = append_history_list_rows(&shelves, first_shelf, &mut incremental)
            .expect("trailing-day continuation must append incrementally");
        assert_eq!(start, old_len);
        let mut full = Vec::new();
        build_history_list_rows(&shelves, &mut full);
        assert_eq!(encode(&incremental), encode(&full));

        // 2. Rare case: incoming shelf belongs to an earlier non-trailing day ("Today")
        //    -> returns None so caller falls back to full rebuild, without mutating list_rows.
        let mut shelves = vec![make_shelf("Today", 2), make_shelf("Yesterday", 2)];
        let mut incremental = Vec::new();
        build_history_list_rows(&shelves, &mut incremental);
        let snapshot = encode(&incremental);
        let first_shelf = shelves.len();
        shelves.push(make_shelf("Today", 1));
        assert!(append_history_list_rows(&shelves, first_shelf, &mut incremental).is_none());
        assert_eq!(encode(&incremental), snapshot);

        // 3. Earlier empty shelf with matching title also falls back so Heading index stays exact.
        let mut shelves = vec![make_shelf("Today", 0), make_shelf("Yesterday", 2)];
        let mut incremental = Vec::new();
        build_history_list_rows(&shelves, &mut incremental);
        let first_shelf = shelves.len();
        shelves.push(make_shelf("Today", 1));
        assert!(append_history_list_rows(&shelves, first_shelf, &mut incremental).is_none());

        // 4. Verify ListRow equality matches exact structure on normal append.
        let mut shelves = vec![make_shelf("Today", 1)];
        let mut incremental = Vec::new();
        build_history_list_rows(&shelves, &mut incremental);
        assert_eq!(encode(&incremental), vec![("H", 0), ("I", 0)]);
        shelves.push(make_shelf("Today", 1));
        shelves.push(make_shelf("Yesterday", 1));
        let start = append_history_list_rows(&shelves, 1, &mut incremental).unwrap();
        assert_eq!(start, 2);
        assert_eq!(
            encode(&incremental),
            vec![("H", 0), ("I", 0), ("I", 1), ("H", 2), ("I", 2)]
        );
    }
}
