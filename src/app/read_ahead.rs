//! Reads what a link or Play button leads to while the pointer rests on it, so a click
//! opens the page, or starts the music, sooner.

use super::*;
use crate::app::{navigation::PendingNavigation, player_page::PlayerTab};

/// Long enough that sweeping across a page of links reads none of them.
/// Tests say when the pointer has rested instead of racing a clock.
const REST: Duration = if cfg!(test) {
    Duration::from_secs(3600)
} else {
    Duration::from_millis(80)
};
/// Anything read longer ago than this is read again on the click.
pub(super) const KEEP: Duration = Duration::from_secs(60);
const LIMIT: usize = 6;

/// What a click on the control under the pointer needs from YouTube Music.
#[derive(Clone)]
pub(super) enum Destination {
    Page(Route),
    Queue(PlaybackQuery),
    /// A song by its video ID.
    Song(String),
    /// Whatever the Play button of the page on screen starts.
    PagePlay,
    PlayerTab(PlayerTab),
}

impl PartialEq for Destination {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Page(route), Self::Page(other)) => route == other,
            (Self::Queue(query), Self::Queue(other)) => query.starts_same_queue(other),
            (Self::Song(id), Self::Song(other)) => id == other,
            (Self::PagePlay, Self::PagePlay) => true,
            (Self::PlayerTab(tab), Self::PlayerTab(other)) => tab == other,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct ReadAhead {
    /// The innermost control the current mouse move is over, before the window sees that move.
    touched: Option<Rc<Destination>>,
    over: Option<Rc<Destination>>,
    resting: Option<Task<()>>,
    /// The link the pointer rested on, until its read starts.
    wanted: Option<Route>,
    reading: Option<Reading>,
    ready: VecDeque<Ready>,
}

struct Reading {
    route: Route,
    account_generation: u64,
    /// The page request this read answers, once its link was followed.
    page_request: Option<u64>,
}

struct Ready {
    route: Route,
    read_at: Instant,
    result: Box<CatalogResult>,
}

impl ReadAhead {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// The reply to a read made for a link, as the reply to the page `request` its click made.
fn page_reply(mut result: CatalogResult, request: u64) -> CatalogResult {
    result.job.id = request;
    if let Query::ReadAhead(query) = result.job.query {
        result.job.query = *query;
    }
    result
}

impl Music {
    /// Links and Play buttons report each move over them, innermost first.
    pub(super) fn touch(&mut self, destination: &Rc<Destination>) {
        if self.read_ahead.touched.is_none() {
            self.read_ahead.touched = Some(destination.clone());
        }
    }

    /// Runs after everything under the pointer has seen the move.
    pub(super) fn pointer_moved(&mut self, dragging: bool, cx: &mut Context<Self>) {
        let touched = self
            .read_ahead
            .touched
            .take()
            .or_else(|| self.pointed_suggestion(cx))
            .filter(|_| !dragging);
        if touched == self.read_ahead.over {
            return;
        }
        self.read_ahead.wanted = None;
        self.read_ahead.resting = touched.is_some().then(|| {
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(REST).await;
                let Ok(Some(queue)) = view.update(cx, |view, cx| view.pointer_rested(cx)) else {
                    return;
                };
                // Leaving the button drops this task, so only a click still likely looks up
                // the song.
                if let Ok(first) = queue.recv().await {
                    let _ = view.update(cx, |view, _| view.press_song(&first));
                }
            })
        });
        self.read_ahead.over = touched;
    }

    fn pointed_suggestion(&self, cx: &App) -> Option<Rc<Destination>> {
        let suggestion = self.search.read(cx).pointed()?;
        self.suggestion_route(suggestion)
            .map(|route| Rc::new(Destination::Page(route)))
    }

    /// Returns a channel that names the first song of a queue it fetches.
    pub(super) fn pointer_rested(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<async_channel::Receiver<String>> {
        if matches!(self.network, Network::Offline(_)) {
            return None;
        }
        match self.read_ahead.over.as_deref() {
            Some(Destination::Page(route)) => {
                self.read_ahead.wanted = Some(route.clone());
                self.start_read_ahead();
                None
            }
            Some(Destination::Queue(query)) => self.rest_queue(query.clone()),
            Some(Destination::Song(id)) => {
                self.press_song(id);
                None
            }
            Some(Destination::PagePlay) => self.rest_page(),
            Some(&Destination::PlayerTab(tab)) => {
                self.prepare_player_tab(tab, cx);
                None
            }
            None => None,
        }
    }

    /// Fetches a queue that a click would start.
    pub(super) fn rest_queue(
        &self,
        query: PlaybackQuery,
    ) -> Option<async_channel::Receiver<String>> {
        self.playback_jobs.rest(self.queue_job(query))
    }

    /// One read at a time. The next starts from the link the pointer rests on by then.
    fn start_read_ahead(&mut self) {
        if self.catalog_requests.is_loading(CatalogTarget::ReadAhead)
            || self.pending_navigation.is_some()
            || matches!(self.network, Network::Offline(_))
        {
            return;
        }
        let Some(route) = self.read_ahead.wanted.take() else {
            return;
        };
        let route = self.destination(route);
        if self.route.same_page(&route)
            || !self.may_read_ahead(&route)
            || !self.reads_live(&route)
            || self.has_read_ahead(&route)
        {
            return;
        }
        let Some(query) = route.first_query(self.account.is_some()) else {
            return;
        };
        let session = self.account.as_ref().map(|account| account.session.clone());
        let started = self.catalog_requests.request(
            Query::ReadAhead(Box::new(query)),
            self.account_revision,
            self.account_generation,
            self.history_generation,
            session,
        );
        if started.is_ok() {
            self.read_ahead.reading = Some(Reading {
                route,
                account_generation: self.account_generation,
                page_request: None,
            });
        }
    }

    /// Anything read before a change to the library may not show it.
    pub(super) fn library_changed(&mut self) {
        self.account_generation = self.account_generation.wrapping_add(1);
        self.forget_read_ahead();
    }

    /// A page already on its way to the screen stays, since changes are applied to it when it
    /// arrives.
    pub(super) fn forget_read_ahead(&mut self) {
        self.read_ahead.ready.clear();
        self.read_ahead
            .reading
            .take_if(|reading| reading.page_request.is_none());
        self.playback_jobs.forget_rested();
    }

    fn may_read_ahead(&self, route: &Route) -> bool {
        match route {
            // YouTube Music remembers what an account searched for. A category of the search on
            // screen adds nothing to that.
            Route::Search(next) => {
                self.account.is_none()
                    || matches!(&self.route, Route::Search(shown) if shown.query == next.query)
            }
            // History has its own read, which follows what plays.
            _ => !route.is_history(),
        }
    }

    fn is_ready(&self, ready: &Ready, route: &Route) -> bool {
        let job = &ready.result.job;
        ready.route == *route
            && ready.read_at.elapsed() < KEEP
            && job.account_revision == self.account_revision
            && job.account_generation == self.account_generation
    }

    fn is_reading(&self, route: &Route) -> bool {
        self.catalog_requests.is_loading(CatalogTarget::ReadAhead)
            && self.read_ahead.reading.as_ref().is_some_and(|reading| {
                reading.route == *route && reading.account_generation == self.account_generation
            })
    }

    pub(super) fn has_read_ahead(&self, route: &Route) -> bool {
        self.is_reading(route)
            || self
                .read_ahead
                .ready
                .iter()
                .any(|ready| self.is_ready(ready, route))
    }

    /// Opens `route` from the read its link started under the pointer, if there is one.
    pub(super) fn open_read_ahead(&mut self, route: &Route, cx: &mut Context<Self>) -> bool {
        if !self.has_read_ahead(route) {
            return false;
        }
        let ready = self
            .read_ahead
            .ready
            .iter()
            .position(|ready| self.is_ready(ready, route))
            .and_then(|index| self.read_ahead.ready.remove(index));
        let request = self.catalog_requests.replace_page_read();
        self.sync.page_changes.clear();
        self.sync.page_reload = None;
        self.pending_navigation = Some(PendingNavigation::Opening(route.clone()));
        if let Some(ready) = ready {
            // This reply may be older than an outage, so it can't show that the network is back.
            self.catalog_requests.finish(CatalogTarget::Page, request);
            self.apply_catalog_result(CatalogTarget::Page, page_reply(*ready.result, request), cx);
        } else if let Some(reading) = &mut self.read_ahead.reading {
            reading.page_request = Some(request);
        }
        cx.notify();
        true
    }

    pub(super) fn read_ahead_result(&mut self, result: CatalogResult, cx: &mut Context<Self>) {
        if !self
            .catalog_requests
            .finish(CatalogTarget::ReadAhead, result.job.id)
        {
            return;
        }
        let Some(reading) = self.read_ahead.reading.take() else {
            return;
        };
        let followed = reading.page_request.filter(|request| {
            self.catalog_requests
                .is_current(CatalogTarget::Page, *request)
        });
        if let Some(request) = followed {
            self.catalog_result(page_reply(result, request), cx);
        } else if result.result.is_ok() {
            // Nobody asked for this page yet, so a failure is only reported by the click's own read.
            self.read_ahead
                .ready
                .retain(|ready| ready.route != reading.route);
            if self.read_ahead.ready.len() == LIMIT {
                self.read_ahead.ready.pop_front();
            }
            self.read_ahead.ready.push_back(Ready {
                route: reading.route,
                read_at: Instant::now(),
                result: Box::new(result),
            });
        }
        self.start_read_ahead();
    }
}
