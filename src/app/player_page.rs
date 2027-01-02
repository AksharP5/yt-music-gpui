//! The player page: artwork or video beside the Up next, Lyrics, Comments and Related tabs.

use super::*;
use crate::catalog::{CreditRun, DescriptionSection};
use crate::song_text::{LyricsText, current_line};
use pages::shelves::{
    CarouselMotion, ShelfHeight, ShelfSize, cards_height, carousel_page, visible_cards,
};
use queue_panel::{QueueHeader, Reorder};

mod comments;
mod mobile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PlayerTab {
    UpNext,
    Lyrics,
    Comments,
    Related,
}

impl PlayerTab {
    const ALL: [Self; 4] = [Self::UpNext, Self::Lyrics, Self::Comments, Self::Related];

    fn label(self) -> &'static str {
        match self {
            Self::UpNext => "UP NEXT",
            Self::Lyrics => "LYRICS",
            Self::Comments => "COMMENTS",
            Self::Related => "RELATED",
        }
    }

    /// The web's mobile page sets its tabs in sentence case.
    fn mobile_label(self) -> &'static str {
        match self {
            Self::UpNext => "Up next",
            Self::Lyrics => "Lyrics",
            Self::Comments => "Comments",
            Self::Related => "Related",
        }
    }
}

/// Tab details for the browse ID YouTube Music issued with the current song.
struct Details {
    id: String,
    /// The account session the request was made with; another account must not reuse it.
    session: Option<Arc<Session>>,
    request: u64,
    result: Option<Result<SongText, String>>,
}

/// How timed lyrics follow the song: they keep the playing line in view until the
/// user scrolls, then pick it up again once the user stops for a moment.
pub(in crate::app) struct LyricsFollow {
    scroll: ScrollHandle,
    pub(in crate::app) list: ListState,
    estimate: scrolling::RowEstimate,
    pub(in crate::app) line: Option<usize>,
    viewport: Size<Pixels>,
    /// The list scroll top after the last prepaint. A different one means the user scrolled.
    seen: Rc<Cell<Option<ListOffset>>>,
    /// Set while the user reads elsewhere; following resumes when it fires.
    resume: Option<Task<()>>,
    /// Avoid looping animation frames if the lyrics pane remains unlaid-out.
    layout_retry: bool,
    #[cfg(all(test, unix))]
    pub(in crate::app) rows_rendered: Rc<Cell<usize>>,
}

const LYRICS_RESUME_DELAY: Duration = Duration::from_secs(3);
const LYRICS_OVERDRAW: f32 = 320.;
// Lay out a few plain lines together to avoid a separate layout pass for every line.
const PLAIN_GROUP: usize = 10;
// On short songs the extra list layouts cost more than drawing the whole text.
const PLAIN_DIRECT_LINES: usize = 80;

impl LyricsFollow {
    fn new(lyrics: Option<&song_text::Lyrics>) -> Self {
        let footer = usize::from(lyrics.is_some_and(|lyrics| lyrics.source.is_some()));
        let list = |lines| ListState::new(lines + footer, ListAlignment::Top, px(LYRICS_OVERDRAW));
        let list = match lyrics.map(|lyrics| &lyrics.text) {
            // Plain lines can wrap. Measure once per width to keep the scrollbar exact.
            Some(LyricsText::Plain(lines)) => list(lines.len().div_ceil(PLAIN_GROUP)).measure_all(),
            Some(LyricsText::Timed(lines)) => list(lines.len()),
            None => list(0),
        };
        Self {
            scroll: ScrollHandle::new(),
            list,
            estimate: scrolling::RowEstimate::for_wrapped_text(),
            line: None,
            viewport: Size::default(),
            seen: Rc::new(Cell::new(None)),
            resume: None,
            layout_retry: false,
            #[cfg(all(test, unix))]
            rows_rendered: Rc::new(Cell::new(0)),
        }
    }

    fn request_layout_retry(&mut self) -> bool {
        !std::mem::replace(&mut self.layout_retry, true)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum VideoCoverSlot {
    SeekPreview,
    SearchSuggestions,
    Toast,
    DraggedRow,
    CommentSort,
    MobileError,
}

impl VideoCoverSlot {
    pub(in crate::app) const COUNT: usize = 6;
}

pub(in crate::app) struct PlayerPage {
    tab: PlayerTab,
    worker: song_text::Worker,
    pub(in crate::app) latest_request: u64,
    lyrics: Option<Details>,
    pub(in crate::app) lyrics_follow: LyricsFollow,
    related: Option<Details>,
    comments: comments::State,
    related_list: ListState,
    pub(in crate::app) tabs_scroll: ScrollHandle,
    /// Focus handles for the tabs, made on first render, so a focused tab can scroll into view.
    pub(in crate::app) tab_focus: Option<[FocusHandle; PlayerTab::ALL.len()]>,
    /// The tab Left or Right last moved focus to. Shift+Tab back into the tabs returns
    /// there, as on the web; Tab into them lands on the selected tab.
    tab_stop: Option<PlayerTab>,
    /// Focus handles for each shelf's items, so keyboard focus can scroll its carousel.
    related_controls: Vec<(ScrollHandle, Vec<FocusHandle>)>,
    /// The height of each Related shelf's cards, once measured.
    related_heights: Vec<Option<ShelfHeight>>,
    /// Whether "About the artist" shows in full.
    related_about_open: bool,
    pub(in crate::app) queue_scroll: UniformListScrollHandle,
    /// The queue position and song Up next last followed.
    pub(in crate::app) followed: Option<(usize, String)>,
    pub(in crate::app) queue_row_height: Pixels,
    pub(in crate::app) queue_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Up next's Playing from and Autoplay header, measured on the last frame.
    pub(in crate::app) queue_header: Rc<Cell<Pixels>>,
    pub(in crate::app) queue_header_focus: Option<FocusHandle>,
    pub(in crate::app) reorder: Option<Reorder>,
    /// The pointer while reordering Up next, kept for edge auto-scroll between moves.
    pub(in crate::app) drag_pointer: Point<Pixels>,
    /// Where a queue row was pressed, until the pointer moves far enough to drag it.
    pub(in crate::app) press: Option<Point<Pixels>>,
    /// Where in its row a dragged queue row was pressed, so its floating copy keeps that spot
    /// under the pointer.
    pub(in crate::app) grab: Point<Pixels>,
    pub(in crate::app) autoscrolling: bool,
    pub(in crate::app) video_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The video or artwork, as the page last laid it out, while Stats for nerds is open.
    pub(in crate::app) stats_picture: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The dialogs, menus and tooltips drawn over the page this frame.
    pub(in crate::app) video_covers: Rc<std::cell::RefCell<Vec<Bounds<Pixels>>>>,
    /// Whether a dialog's backdrop dims the window this frame, set by `Music::backdrop`.
    pub(in crate::app) video_dimmed: Rc<Cell<bool>>,
    /// The two above as the last frame left them.
    pub(in crate::app) video_covered: (Vec<Bounds<Pixels>>, bool),
    /// Below 616px the tabs sit at the bottom of the page until one is chosen, then
    /// slide up as a sheet over the controls.
    pub(in crate::app) sheet_open: bool,
    sheet_slide: Option<Slide>,
    /// The parts of the video the stacked page has scrolled under the header or the
    /// player bar, as of its last frame.
    pub(in crate::app) video_clip: Rc<std::cell::RefCell<Vec<Bounds<Pixels>>>>,
    /// Bounds reported by cached child views that can paint over the native video surface.
    pub(in crate::app) video_cover_slots: [Rc<Cell<Option<Bounds<Pixels>>>>; VideoCoverSlot::COUNT],
    /// Whether the video's last frame showed the buttons in its corner.
    pub(in crate::app) media_buttons_shown: bool,
    /// The pointer can leave the full-screen window even while playback is paused.
    pub(in crate::app) pointer_out: bool,
    /// When a click on the video or cover last played or paused, and the icon that shows it.
    pub(in crate::app) pulse: Option<(Instant, &'static str)>,
    /// Whether the last frame stacked the media over the tabs, below 936 px.
    pub(in crate::app) stacked: bool,
    /// Whether the current window is showing timed lyrics.
    pub(in crate::app) lyrics_shown: bool,
    /// Measured labels without padding, cached separately for desktop and mobile.
    tab_label_widths: [Option<[Pixels; PlayerTab::ALL.len()]>; 2],
    /// How far the stacked page has scrolled its media and tabs away.
    pub(in crate::app) page_scroll: ScrollHandle,
}

impl PlayerPage {
    fn reveal_in_stack(&self, top: Pixels, height: Pixels) {
        let page = &self.page_scroll;
        let bounds = page.bounds();
        if self.stacked && (top < bounds.top() || top + height > bounds.bottom()) {
            page.set_offset(point(px(0.), page.offset().y + (bounds.top() - top)));
        }
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(in crate::app) fn selected_tab(&self) -> PlayerTab {
        self.tab
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(in crate::app) fn show_lyrics(&mut self, id: &str, lyrics: song_text::Lyrics) {
        self.lyrics = Some(Details {
            id: id.into(),
            session: None,
            request: 0,
            result: None,
        });
        let event = song_text::Event {
            id: 0,
            result: Ok(SongText::Lyrics(lyrics)),
            session_rejected: false,
        };
        self.complete(event, None).expect("pending lyrics");
    }

    pub(in crate::app) fn start(cx: &mut Context<Music>) -> Self {
        let (worker, events) = song_text::Worker::start();
        cx.spawn(async move |view, cx| {
            while let Ok(event) = events.recv().await {
                if view
                    .update(cx, |view, cx| view.player_details_loaded(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self::new(worker)
    }

    fn new(worker: song_text::Worker) -> Self {
        Self {
            tab: PlayerTab::UpNext,
            worker,
            latest_request: 0,
            lyrics: None,
            lyrics_follow: LyricsFollow::new(None),
            related: None,
            comments: comments::State::new(),
            related_list: ListState::new(0, ListAlignment::Top, px(400.)),
            tabs_scroll: ScrollHandle::new(),
            tab_label_widths: [None; 2],
            tab_focus: None,
            tab_stop: None,
            related_controls: Vec::new(),
            related_heights: Vec::new(),
            related_about_open: false,
            queue_scroll: UniformListScrollHandle::new(),
            followed: None,
            queue_row_height: px(0.),
            queue_bounds: Rc::new(Cell::new(Bounds::default())),
            queue_header: Rc::new(Cell::new(px(queue_panel::DEFAULT_HEADER))),
            queue_header_focus: None,
            reorder: None,
            drag_pointer: Point::default(),
            press: None,
            grab: Point::default(),
            autoscrolling: false,
            video_bounds: Rc::new(Cell::new(None)),
            stats_picture: Rc::default(),
            video_covers: Rc::default(),
            video_dimmed: Rc::default(),
            video_covered: Default::default(),
            sheet_open: false,
            sheet_slide: None,
            video_clip: Rc::default(),
            video_cover_slots: std::array::from_fn(|_| Rc::default()),
            media_buttons_shown: false,
            pointer_out: false,
            pulse: None,
            stacked: false,
            lyrics_shown: false,
            page_scroll: ScrollHandle::new(),
        }
    }

    /// Store a finished request when it is still wanted by `session`'s account, returning
    /// the session rejection flag and the accepted result.
    fn complete(
        &mut self,
        event: song_text::Event,
        session: Option<&Arc<Session>>,
    ) -> Option<(bool, &Result<SongText, String>)> {
        let slot = [&mut self.lyrics, &mut self.related]
            .into_iter()
            .flatten()
            .find(|slot| slot.request == event.id && slot.result.is_none())?;
        if !same_session(slot.session.as_ref(), session) {
            return None;
        }
        if let Ok(SongText::Lyrics(lyrics)) = &event.result {
            self.lyrics_follow = LyricsFollow::new(Some(lyrics));
        }
        Some((event.session_rejected, slot.result.insert(event.result)))
    }

    /// Like `reset_account`, for a renewed session of the same account: the comment being
    /// written stays.
    pub(in crate::app) fn renew_account(&mut self, session: &Arc<Session>, cx: &App) {
        let comments = self.comments.renewed(session, cx);
        self.reset_account();
        self.comments = comments;
    }

    /// Clicking a tab that failed to load ahead of the click asks again instead of opening
    /// on an error.
    fn drop_unseen_errors(&mut self) {
        if self.tab != PlayerTab::Comments {
            self.comments.drop_error();
        }
        for (tab, slot) in [
            (PlayerTab::Lyrics, &mut self.lyrics),
            (PlayerTab::Related, &mut self.related),
        ] {
            slot.take_if(|details| {
                self.tab != tab
                    && matches!(&details.result, Some(Err(error)) if error != song_text::NO_LYRICS)
            });
        }
    }

    /// Whether a tab's reply is on its way.
    fn is_loading(&self) -> bool {
        self.comments.pending_id().is_some()
            || [&self.lyrics, &self.related]
                .into_iter()
                .flatten()
                .any(|slot| slot.result.is_none() && slot.request == self.latest_request)
    }

    fn related_page(&self) -> Option<&Page> {
        match self.related.as_ref()?.result.as_ref()? {
            Ok(SongText::Related(page)) => Some(page),
            _ => None,
        }
    }

    pub(in crate::app) fn related_shelves_mut(&mut self) -> &mut [Shelf] {
        match &mut self.related {
            Some(Details {
                result: Some(Ok(SongText::Related(page))),
                ..
            }) => &mut page.shelves,
            _ => &mut [],
        }
    }

    /// Drop Lyrics, Comments and Related loaded or loading for an account that is no longer current.
    pub(in crate::app) fn reset_account(&mut self) {
        self.worker.cancel();
        self.comments = comments::State::new();
        self.lyrics = None;
        self.related = None;
        self.related_controls.clear();
        self.related_list.reset(0);
    }

    /// Position range that keeps the line on screen current, including any lead-in.
    pub(in crate::app) fn lyric_range(
        &self,
        watch: Option<&Watch>,
    ) -> Option<std::ops::Range<f64>> {
        if !self.lyrics_shown || self.tab != PlayerTab::Lyrics {
            return None;
        }
        let details = self.lyrics.as_ref()?;
        if watch?.lyrics.as_ref()? != &details.id {
            return None;
        }
        let SongText::Lyrics(lyrics) = details.result.as_ref()?.as_ref().ok()? else {
            return None;
        };
        let LyricsText::Timed(lines) = &lyrics.text else {
            return None;
        };
        let Some(line) = self.lyrics_follow.line else {
            return Some(0.0..lines.first()?.start_seconds);
        };
        let start = lines[line].start_seconds;
        let end = lines
            .get(line + 1)
            .map_or(f64::INFINITY, |next| next.start_seconds);
        Some(start..end)
    }
}

/// Layout constants from music.youtube.com's player page breakpoints.
struct Spacing {
    vertical: f32,
    horizontal: f32,
    gap: f32,
    side: f32,
}

impl Spacing {
    fn for_width(width: f32) -> Self {
        let (vertical, horizontal, gap, side) = match width {
            ..936. => (16., 32., 32., 0.42),
            ..1150. => (24., 48., 48., 0.4),
            ..1364. => (32., 56., 56., 0.36),
            ..1578. => (40., 56., 56., 0.36),
            ..1800. => (48., 64., 64., 0.36),
            _ => (64., 96., 96., 0.36),
        };
        Self {
            vertical,
            horizontal,
            gap,
            side,
        }
    }
}

const TOGGLE_HEIGHT: f32 = 56.;
/// The tab strip and its 1 px rule.
const TABS_HEIGHT: f32 = 49.;
/// The stacked web page leaves this much above and below the 16:9 player.
const STACKED_MEDIA_MARGIN: f32 = 38.25;

/// What the page shows for the song: the age check in place of the media, the video
/// rather than the art, and whether the Song/Video switch shows.
#[derive(Clone, Copy)]
struct PageMedia {
    age_check: bool,
    video: bool,
    toggle: bool,
}

impl Music {
    pub(super) fn visible_queue_error(&self) -> Option<&str> {
        // While offline the banner says so, and the songs load once the connection returns.
        let offline = matches!(self.network, Network::Offline(_));
        self.queue_source.error().filter(|error| {
            self.player_page.tab == PlayerTab::UpNext
                && self.account_operation.is_none()
                && !(offline && pages::is_offline(error))
        })
    }

    /// Show `page` as the loaded Related tab for `id`, the current song's Related browse ID.
    #[cfg(all(test, unix))]
    pub(in crate::app) fn show_related(
        &mut self,
        id: &str,
        page: crate::catalog::Page,
        cx: &mut Context<Self>,
    ) {
        self.player_page.related = Some(Details {
            id: id.into(),
            session: self.account.as_ref().map(|account| account.session.clone()),
            request: 0,
            result: None,
        });
        let event = song_text::Event {
            id: 0,
            result: Ok(SongText::Related(Box::new(page))),
            session_rejected: false,
        };
        self.player_details_loaded(event, cx);
    }

    /// A Related shelf's carousel and the focus handle of each of its items.
    #[cfg(all(test, unix))]
    pub(in crate::app) fn related_carousel(
        &self,
        shelf: usize,
    ) -> &(ScrollHandle, Vec<FocusHandle>) {
        &self.player_page.related_controls[shelf]
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn related_bounds(&self, index: usize) -> Option<Bounds<Pixels>> {
        self.player_page.related_list.bounds_for_item(index)
    }

    pub(in crate::app) fn select_player_tab(&mut self, tab: PlayerTab, cx: &mut Context<Self>) {
        if self.player_page.tab != tab {
            self.cancel_queue_drag();
            if self.player_page.tab == PlayerTab::Comments && self.player_page.comments.cancel() {
                self.player_page.worker.cancel();
            }
            if matches!(self.overlay_kind(), Some(Overlay::CommentSort)) {
                self.drop_overlay(cx);
            }
            self.player_page.tab = tab;
            cx.notify();
        }
    }

    fn player_tab_available(&self, tab: PlayerTab) -> bool {
        let watch = self.current_watch();
        match tab {
            PlayerTab::UpNext => true,
            PlayerTab::Comments => watch.is_some_and(|watch| watch.comments.is_some()),
            PlayerTab::Lyrics => watch.is_some_and(|watch| watch.lyrics.is_some()),
            PlayerTab::Related => watch.is_some_and(|watch| watch.related.is_some()),
        }
    }

    fn focused_player_tab(&self, window: &Window) -> Option<PlayerTab> {
        let focus = self.player_page.tab_focus.as_ref()?;
        PlayerTab::ALL
            .into_iter()
            .zip(focus)
            .find_map(|(tab, focus)| focus.is_focused(window).then_some(tab))
    }

    /// Moves focus a Tab stop, passing over every tab but one, as the web does: Tab
    /// lands on the selected tab, and Shift+Tab on the tab Left or Right last moved to.
    pub(in crate::app) fn step_focus_past_player_tabs(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = self.focused_player_tab(window);
        let stop = [
            from,
            self.player_page.tab_stop.filter(|_| reverse),
            Some(self.player_page.tab),
            Some(PlayerTab::UpNext),
        ]
        .into_iter()
        .flatten()
        .find(|tab| self.player_tab_available(*tab));
        for _ in PlayerTab::ALL {
            if reverse {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            if self
                .focused_player_tab(window)
                .is_none_or(|tab| Some(tab) == stop)
            {
                break;
            }
        }
        let to = self.focused_player_tab(window);
        if to.is_some() || (reverse && from.is_some()) {
            self.player_page.tab_stop = to;
        }
        let player = &self.player_page;
        if player.queue_header.get() > px(0.)
            && player
                .queue_header_focus
                .as_ref()
                .is_some_and(|header| header.contains_focused(window, cx))
        {
            // Save, Autoplay and the mix filters scroll with row zero.
            let top = player.queue_scroll.0.borrow().base_handle.bounds().top();
            player.queue_scroll.scroll_to_item(0, ScrollStrategy::Top);
            player.reveal_in_stack(top, player.queue_header.get());
        }
    }

    pub(in crate::app) fn close_player_page(&mut self) {
        self.cancel_queue_drag();
        self.player_open = false;
        self.open_player_on_queue = false;
        self.player_page.sheet_open = false;
        self.player_page.sheet_slide = None;
    }

    pub(in crate::app) fn toggle_player_page(&mut self, cx: &mut Context<Self>) {
        if self.player_open {
            self.close_player_page();
        } else if self.library.queue.current().is_some() {
            self.player_open = true;
            // The stacked page opens at its top, with the queue from its first row.
            self.player_page.page_scroll.set_offset(Point::default());
            if self.player_page.stacked {
                self.player_page
                    .queue_scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
            } else if let Some(index) = self.library.queue.index {
                self.player_page
                    .queue_scroll
                    .scroll_to_item(index, ScrollStrategy::Top);
            }
        }
        cx.notify();
    }

    /// Album pages list tracks without artwork, so fall back to the watch response's.
    pub(in crate::app) fn current_thumbnail(&self) -> Option<String> {
        let current = self.library.queue.current()?;
        current
            .thumbnail
            .clone()
            .or_else(|| self.current_watch()?.current.as_ref()?.thumbnail.clone())
    }

    /// The playing song's cover. Once it has loaded, the next song's loads at the same size,
    /// so moving on doesn't leave the page without one.
    fn player_cover(&mut self, edge: f32) -> Option<Arc<RenderImage>> {
        let size = size(px(edge), px(edge));
        let image = self.artwork.get(&self.current_thumbnail()?, size)?;
        if let Some(next) = self.next_thumbnail() {
            self.artwork.get(&next, size);
        }
        Some(image)
    }

    fn next_thumbnail(&self) -> Option<String> {
        self.next_track()?.thumbnail.clone()
    }

    /// The watch details for the current song, once they have loaded.
    pub(in crate::app) fn current_watch(&self) -> Option<&Watch> {
        let current = self.library.queue.current()?;
        self.now_playing
            .as_ref()
            .filter(|watch| watch.current.as_ref().is_some_and(|w| w.id == current.id))
    }

    fn track_details_pending(&self) -> bool {
        self.watch_pending.is_some() && self.current_watch().is_none()
    }

    fn player_details_loaded(&mut self, event: song_text::Event, cx: &mut Context<Self>) {
        if self.player_page.comments.pending_id() == Some(event.id) {
            self.comments_loaded(event, cx);
            return;
        }
        let session = self.account.as_ref().map(|account| &account.session);
        let Some((rejected, result)) = self.player_page.complete(event, session) else {
            return;
        };
        if let Ok(SongText::Related(page)) = result {
            let controls: Vec<_> = page
                .shelves
                .iter()
                .map(|shelf| {
                    let focus = shelf
                        .items
                        .iter()
                        .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                        .collect();
                    (ScrollHandle::new(), focus)
                })
                .collect();
            let count = controls.len() + usize::from(page.about.is_some());
            self.player_page.related_list.reset(count);
            self.player_page.related_heights.clear();
            self.player_page
                .related_heights
                .resize_with(controls.len(), || None);
            self.player_page.related_controls = controls;
            self.player_page.related_about_open = false;
        }
        self.player_page.drop_unseen_errors();
        if rejected {
            self.refresh_session(false, cx);
        }
        cx.notify();
    }

    fn page_media(&self) -> PageMedia {
        let current = self.library.queue.current();
        let age_check =
            current.is_some_and(|track| self.age_restricted.as_ref() == Some(&track.id));
        let video = self.library.video && !age_check;
        let toggle = current.is_some_and(|track| {
            track.details.wide_thumbnail
                || track.details.episode.is_some()
                || self
                    .media_pair
                    .as_ref()
                    .is_some_and(|pair| pair.target(&track.id, true).is_some())
                // The video error tells the listener they can switch back to audio.
                || (video && self.video_error.is_some())
        });
        PageMedia {
            age_check,
            video,
            toggle,
        }
    }

    pub(in crate::app) fn player_page(
        &mut self,
        width: f32,
        sidebar: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Only request cue updates for lyrics this frame actually shows.
        self.player_page.lyrics_shown = false;
        self.player_page.stats_picture.set(None);
        let page = self.player_page_layout(width, sidebar, height, window, cx);
        self.sync_lyric_range();
        page
    }

    fn player_page_layout(
        &mut self,
        width: f32,
        sidebar: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let media = self.page_media();
        self.player_page.stacked = (MOBILE_BELOW..936.).contains(&width);
        if self.is_player_fullscreen(window) && !media.age_check {
            // The desktop can also enter full screen without resizing the window.
            self.cancel_queue_drag();
            if media.video {
                return self
                    .video_viewport(height, window, cx)
                    .size_full()
                    .into_any_element();
            }
            return self
                .player_artwork(f32::from(window.viewport_size().width), 0., window, cx)
                .size_full()
                .into_any_element();
        }
        if width < MOBILE_BELOW {
            return self.mobile_player_page(width, height, media, window, cx);
        }
        let spacing = Spacing::for_width(width);
        if self.player_page.stacked {
            let inner = width - sidebar - spacing.horizontal * 2.;
            return self.stacked_player_page(width, inner, height, media, window, cx);
        }

        // Keep one complete song under the tabs. In a wide, short tile the
        // queue controls fit beside the artwork even when they cannot fit above the list.
        let spare = height - TABS_HEIGHT - self.min_queue_height();
        let vertical = spacing.vertical.min((spare / 2.).max(8.));
        let (inset, gap, header) = if spare < vertical {
            (16., 16., QueueHeader::Beside)
        } else {
            (
                spacing.horizontal,
                spacing.gap,
                self.queue_header_above(height - vertical - TABS_HEIGHT),
            )
        };
        let inner = width - sidebar - inset * 2.;
        let side = inner * spacing.side;
        let mut main_width = inner - side - gap;
        let main_height = height - vertical * 2.;
        let controls = (header == QueueHeader::Beside && self.player_page.tab == PlayerTab::UpNext)
            .then(|| {
                let width = ((main_width - gap) / 2.).clamp(200., 320.);
                main_width -= width + gap;
                div()
                    .ml(px(gap))
                    .w(px(width))
                    .h(px(main_height))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(self.up_next_header(true, cx))
            });
        let toggle_height = if media.toggle { TOGGLE_HEIGHT } else { 0. };
        let shown = self.player_media(media, main_width, main_height - toggle_height, window, cx);
        let main = div()
            .flex_shrink_0()
            .w(px(main_width))
            .h(px(main_height))
            .mb(px(vertical))
            .flex()
            .flex_col()
            .items_center()
            .children(media.toggle.then(|| self.media_toggle(cx)))
            .children(self.player_error(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(shown),
            );
        let tabs = self.player_tabs(side, None, window, cx);
        let body = self.tab_body(width, side, header, window, cx);
        let side_panel = div()
            .w(px(side))
            .flex_shrink_0()
            .min_h_0()
            .h_full()
            .ml(px(gap))
            .flex()
            .flex_col()
            .child(tabs)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body));
        self.player_page_frame(media.video)
            .pt(px(vertical))
            .px(px(inset))
            .flex()
            .child(main)
            .children(controls)
            .child(side_panel)
            .into_any_element()
    }

    /// Below 936 px the web stacks a 16:9 player over the tabs and scrolls the whole page,
    /// whatever the window's height. The open tab keeps its own scroller, a page tall, and
    /// `Scroller::Stacked` moves the media and tabs away before it, as one scroll.
    fn stacked_player_page(
        &mut self,
        width: f32,
        inner: f32,
        height: f32,
        media: PageMedia,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let spacing = Spacing::for_width(width);
        // music.youtube.com sets `--ytmusic-player-page-content-gap` to 64 px (32 px
        // below 616 px) as top margin on the stacked side panel.
        let gap = if width < 616. { 32. } else { 64. };
        let artwork = !media.video && !media.age_check;
        let margin = if artwork { 0. } else { STACKED_MEDIA_MARGIN };
        let slot = inner * 9. / 16. + 2. * (STACKED_MEDIA_MARGIN - margin);
        let media_width = if (artwork || media.video) && scrolling::scrollbars_always_shown() {
            inner - 15.
        } else {
            inner
        };
        let shown = self.player_media(media, media_width, slot, window, cx);
        let main = div()
            .relative()
            .flex_shrink_0()
            .w(px(media_width))
            .py(px(margin))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w_full()
                    .h(px(slot))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(shown),
            )
            .children(media.toggle.then(|| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(self.media_toggle(cx))
            }));
        let side = inner
            - if scrolling::scrollbars_always_shown() {
                15.
            } else {
                0.
            };
        let tabs = self.player_tabs(side, None, window, cx);
        let header = self.queue_header_above(height);
        let body = self.tab_body(width, side - 32., header, window, cx);
        let page = self.player_page.page_scroll.clone();
        let scroller = match self.scroll_areas.page.take() {
            Some(tab) => Scroller::Stacked(page.clone(), Box::new(tab)),
            None => Scroller::Div(page.clone()),
        };
        self.scroll_areas.page = Some(scroller.clone());
        let side_panel = div()
            .flex_shrink_0()
            .mt(px(gap))
            .w(px(side))
            // A page-tall tab under the tabs fills the page once the rest has scrolled away.
            .h(px(TABS_HEIGHT + height.max(self.min_queue_height())))
            .flex()
            .flex_col()
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(px(16.))
                    .flex()
                    .flex_col()
                    .child(body),
            );
        self.player_page_frame(media.video)
            .child(
                div()
                    .id("player-page-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&page)
                    .pt(px(spacing.vertical))
                    .px(px(spacing.horizontal))
                    .flex()
                    .flex_col()
                    .children(
                        self.player_error(cx)
                            .map(|error| error.w(px(media_width)).pb(px(24.))),
                    )
                    .child(main)
                    .child(side_panel),
            )
            .child(scrolling::stacked_wheel(scroller, cx.entity().downgrade()))
            .into_any_element()
    }

    /// The page behind the media. Native video shows through a transparent window, so
    /// the page paints around it.
    fn player_page_frame(&self, video: bool) -> Stateful<Div> {
        let hole = self.player_page.video_bounds.clone();
        let background = self.theme.bg;
        div()
            .id("player-page")
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .when(video, |page| {
                page.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_around(bounds, hole.get(), background, window)
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
            })
            .when(!video, |page| page.bg(background))
    }

    /// The age check, video or artwork, as large as fits in `width` by `height`.
    fn player_media(
        &mut self,
        media: PageMedia,
        width: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let video_width = width.min(height * 16. / 9.).max(0.);
        if media.age_check {
            return self.age_check(video_width, video_width * 9. / 16., cx);
        }
        if media.video {
            let video_height = video_width * 9. / 16.;
            return self
                .video_viewport(video_height, window, cx)
                .w(px(video_width))
                .h(px(video_height))
                .flex_shrink_0()
                .into_any_element();
        }
        let edge = width.min(height).clamp(0., 800.);
        self.player_artwork(edge, 8., window, cx)
            .h_full()
            .max_h(px(edge))
            .aspect_ratio(1.)
            .flex_shrink_0()
            .into_any_element()
    }

    /// Page failures stay on the page behind the player. Saving can fail here too.
    fn player_error(&self, cx: &mut Context<Self>) -> Option<Div> {
        if matches!(self.overlay_kind(), Some(Overlay::SignIn { .. })) {
            return None;
        }
        let library = self.library_warning(cx);
        let playback = self.error.as_deref().filter(|error| {
            self.sync.page_error.as_deref() != Some(*error)
                && self.visible_queue_error() != Some(*error)
        });
        if library.is_none() && playback.is_none() {
            return None;
        }
        Some(
            div()
                .w_full()
                .pb(px(12.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .children(library)
                .children(playback.map(|error| {
                    pages::error_banner(
                        pages::error_message(error, self.theme),
                        None,
                        button(
                            "dismiss-player-error",
                            "close",
                            "Close or remove",
                            self.theme,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.error = None;
                            cx.notify();
                        })),
                    )
                })),
        )
    }

    /// The web player's "Sign in to confirm your age" screen, in place of the media.
    fn age_check(&mut self, width: f32, height: f32, cx: &mut Context<Self>) -> AnyElement {
        const TITLE: &str = "Sign in to confirm your age";
        const WARNING: &str = "This video may be inappropriate for some users.";
        self.player_page.video_bounds.set(None);
        // Two lines each of title and warning, 16 px of spacing and the 36 px button.
        let short = height < 156.;
        let wide = !short && width >= 480.;
        let label = if short { TITLE } else { "Sign in" };
        let sign_in = div()
            .id("age-check-sign-in")
            .role(Role::Button)
            .when(short, |button| button.hint(WARNING, self.theme))
            .aria_label(label)
            .aria_description(WARNING)
            .keyboard_control(self.theme)
            .when(wide, |button| button.ml(px(12.)))
            .h(px(36.))
            .px(px(16.))
            .rounded_full()
            .bg(rgb(0x3ea6ff))
            .hover(|button| button.bg(rgb(0x65b8ff)))
            .text_color(rgb(0x0f0f0f))
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(|view, _, window, cx| view.connect_account(window, cx)));
        let prompt = div()
            .w(px(width))
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        if short {
            return prompt.child(sign_in).into_any_element();
        }
        prompt
            .when(wide, |prompt| {
                prompt
                    .bg(rgb(0x000000))
                    .px(px(24.))
                    .gap(px(24.))
                    .child(icon("error", 144., gpui::white()).flex_shrink_0())
            })
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(wide, |message| message.items_start())
                    .when(!wide, |message| message.items_center().text_center())
                    .text_color(gpui::white())
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::BOLD)
                            .child(TITLE),
                    )
                    .child(
                        div()
                            .my(px(8.))
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .child(WARNING),
                    )
                    .child(sign_in),
            )
            .into_any_element()
    }

    fn player_artwork(
        &mut self,
        edge: f32,
        radius: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.player_page.video_bounds.set(None);
        let image = self.player_cover(edge);
        let art = div()
            .id("player-artwork")
            .flex()
            .items_center()
            .justify_center()
            .when(image.is_none(), |art| {
                art.child(icon("music", (edge / 4.).min(64.), self.theme.muted))
            })
            .picture(image, radius, self.theme.raised)
            .children(self.stats_picture());
        self.media_controls(art, radius, window, cx)
    }

    fn media_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let episode = self
            .library
            .queue
            .current()
            .is_some_and(|track| track.details.episode.is_some());
        let video = self.library.video;
        let theme = self.theme;
        let option = move |id: &'static str, label: &'static str, mode: bool| {
            let selected = video == mode;
            div()
                .id(id)
                .role(Role::RadioButton)
                .aria_label(label)
                .aria_toggled(selected.into())
                .keyboard_control(theme)
                .h(px(28.))
                .px(px(16.))
                .rounded_full()
                .flex()
                .items_center()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(selected, |option| option.bg(gpui::white().opacity(0.2)))
                .when(!selected, |option| {
                    option
                        .text_color(theme.muted)
                        .hover(|option| option.text_color(theme.text))
                })
                .child(label)
                .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                    // Keep keyboard focus on the choice; a click hands it back to the app.
                    if !matches!(event, ClickEvent::Keyboard(_)) {
                        window.focus(&view.focus, cx);
                    }
                    if view.library.video != mode {
                        view.set_video_mode(mode, cx);
                    }
                }))
        };
        div()
            .h(px(TOGGLE_HEIGHT))
            .flex()
            .items_start()
            .child(
                div()
                    // In a narrow window this sits on the cover, which a click would also pause.
                    .block_mouse_except_scroll()
                    .p(px(4.))
                    .rounded_full()
                    .bg(theme.panel)
                    .flex()
                    .child(option(
                        "song-mode",
                        if episode { "Audio" } else { "Song" },
                        false,
                    ))
                    .child(option("video-mode", "Video", true)),
            )
            .into_any_element()
    }

    /// The tab strip. `sheet` is set below 616px, where it says whether the sheet is up:
    /// there the tabs open the sheet, and their underline and divider show only on it.
    fn player_tabs(
        &mut self,
        width: f32,
        sheet: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = |tab: PlayerTab| match sheet {
            Some(_) => tab.mobile_label(),
            None => tab.label(),
        };
        let underlined = sheet != Some(false);
        let focus = self
            .player_page
            .tab_focus
            .get_or_insert_with(|| {
                PlayerTab::ALL.map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
            })
            .clone();
        let scroll = self.player_page.tabs_scroll.clone();
        // Tabbing onto a clipped tab scrolls it into view, as a browser does.
        if let Some(focused) = keyboard_focus_moved("player-tabs-followed-focus", window, cx)
            && let Some(tab) = focus
                .iter()
                .position(|handle| *handle == focused)
                .and_then(|index| scroll.bounds_for_item(index))
        {
            let strip = scroll.bounds();
            self.player_page
                .reveal_in_stack(strip.top(), strip.size.height);
            let shown = -scroll.offset().x;
            let left = tab.left() - strip.left();
            let right = tab.right() - strip.left();
            let target = if left < shown {
                left
            } else if right > shown + strip.size.width {
                right - strip.size.width
            } else {
                shown
            };
            if window.pixel_snap(target - shown) != px(0.) {
                scroll.set_offset(point(px(0.) - target, scroll.offset().y));
            }
        }
        let cache_slot = usize::from(sheet.is_some());
        let labels = *self.player_page.tab_label_widths[cache_slot].get_or_insert_with(|| {
            PlayerTab::ALL.map(|tab| {
                let text = label(tab);
                let run = TextRun {
                    len: text.len(),
                    font: Font {
                        weight: FontWeight::MEDIUM,
                        ..roboto()
                    },
                    ..Default::default()
                };
                window
                    .text_system()
                    .layout_line(text, px(14.), &[run], None)
                    .width
            })
        });
        let padding = px(12.);
        let arrow = px(48.);
        let margin = px(4.);
        let minimum = labels
            .into_iter()
            .map(|label| label + padding * 2.)
            .sum::<Pixels>();
        let overflow = minimum > px(width);
        let shown = -scroll.offset().x;
        let mut back = window.pixel_snap(shown) > px(0.);
        let widths = overflow.then(|| {
            let available = window.pixel_snap(px(width) - arrow - margin * 2.);
            // Equal end tabs let either arrow reveal three complete labels.
            // If those would crowd together, show two tabs at a time.
            let [queue, lyrics, comments, related] = labels;
            let end = queue.max(related);
            let extra = (available - end - lyrics - comments) / 3.;
            let two_tabs = extra < px(16.);
            // Keep the focused or selected tab in view across resizes, unless the
            // user scrolled away from it with the arrow or wheel.
            let strip = scroll.bounds();
            if window.pixel_snap(available - strip.size.width) != px(0.) {
                let current = self
                    .focused_player_tab(window)
                    .unwrap_or(self.player_page.tab);
                if let Some(tab) = scroll.bounds_for_item(current as usize)
                    && strip.contains(&(tab.center() + scroll.offset()))
                {
                    back = match current {
                        PlayerTab::UpNext => false,
                        PlayerTab::Related => true,
                        PlayerTab::Lyrics if two_tabs => false,
                        PlayerTab::Comments if two_tabs => true,
                        _ => back,
                    };
                }
                scroll.set_offset(point(if back { -available } else { px(0.) }, px(0.)));
            }
            // Give one tab the remaining pixels so independent rounding cannot
            // push the last focus ring beyond the strip at fractional scale.
            if two_tabs {
                let first = window.pixel_snap(available / 2.);
                let second = available - first;
                [first, second, first, second]
            } else {
                let end = window.pixel_snap(end + extra);
                let lyrics = window.pixel_snap(lyrics + extra);
                [end, lyrics, available - end - lyrics, end]
            }
        });
        let selected = self.player_page.tab;
        let tabs = div()
            .id("player-tabs")
            .role(Role::TabList)
            // The tabs are one Tab stop, as on the web: Left and Right move focus round
            // them without selecting, and Up and Down select the focused tab.
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let Some(from) = view.focused_player_tab(window) else {
                    return;
                };
                match event.keystroke.key.as_str() {
                    key @ ("left" | "right") => {
                        let count = PlayerTab::ALL.len();
                        let step = if key == "left" { count - 1 } else { 1 };
                        let mut index = from as usize;
                        loop {
                            index = (index + step) % count;
                            if view.player_tab_available(PlayerTab::ALL[index]) {
                                break;
                            }
                        }
                        view.player_page.tab_stop = Some(PlayerTab::ALL[index]);
                        if let Some(focus) = &view.player_page.tab_focus {
                            window.focus(&focus[index], cx);
                        }
                        cx.notify();
                    }
                    "up" | "down" => {
                        view.select_player_tab(from, cx);
                        if sheet.is_some() {
                            view.set_sheet(true, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&scroll)
            .h_full()
            .flex()
            .children(PlayerTab::ALL.into_iter().zip(focus).map(|(tab, focus)| {
                let active = tab == selected;
                let enabled = self.player_tab_available(tab);
                div()
                    .id(tab.label())
                    .when(enabled, |control| {
                        control
                            .role(Role::Tab)
                            .aria_label(tab.mobile_label())
                            .aria_selected(active)
                            .track_focus(&focus)
                            .inset_keyboard_control(self.theme)
                    })
                    .flex_auto()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .h_full()
                    .map(|button| match widths {
                        Some(widths) => button.w(widths[tab as usize]),
                        None => button.px(padding),
                    })
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        self.theme.text
                    } else if !enabled {
                        gpui::white().opacity(0.3)
                    } else if focus.is_focused(window) {
                        gpui::white().opacity(0.7)
                    } else {
                        gpui::white().opacity(0.56)
                    })
                    .when(enabled, |tab| {
                        // The web's ripple fills a held tab with 25% white within a tenth of a second.
                        tab.cursor_pointer()
                            .active(|tab| tab.bg(gpui::white().opacity(0.25)))
                    })
                    .child(label(tab))
                    .when(active && underlined, |tab| {
                        tab.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(1.))
                                .bg(self.theme.text),
                        )
                    })
                    .when(enabled, |control| {
                        let rested = Rc::new(Destination::PlayerTab(tab));
                        control
                            .on_mouse_move(cx.listener(move |view, _, _, _| view.touch(&rested)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, _, cx| view.prepare_player_tab(tab, cx)),
                            )
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if enabled {
                            view.player_page.tab_stop = None;
                            view.select_player_tab(tab, cx);
                            if sheet.is_some() {
                                view.set_sheet(true, cx);
                            }
                        }
                    }))
            }));
        let mut control = overflow.then(|| {
            icon_button(
                "player-tabs-scroll",
                icon(if back { "back" } else { "forward" }, 20., self.theme.text),
                self.theme.raised,
                self.theme,
            )
            .hint(if back { "Previous" } else { "Next" }, self.theme)
            .w(arrow)
            .h_full()
            .mx(margin)
            .flex_shrink_0()
            .bg(self.theme.bg)
            .on_click(cx.listener(move |view, _, _, cx| {
                scroll.set_offset(point(
                    if back { px(0.) } else { -scroll.max_offset().x },
                    px(0.),
                ));
                view.content_view.update(cx, |_, cx| cx.notify());
            }))
        });
        div()
            .h(px(TABS_HEIGHT))
            .flex_shrink_0()
            .flex()
            .when(underlined, |strip| {
                strip.border_b_1().border_color(gpui::white().opacity(0.1))
            })
            .children(if back { control.take() } else { None })
            .child(tabs)
            .children(control)
    }

    /// Asks for what `tab` shows, unless it is loaded or on its way.
    fn load_player_tab(&mut self, tab: PlayerTab, cx: &mut Context<Self>) {
        let watch = self.current_watch();
        let id = match tab {
            PlayerTab::UpNext => return,
            PlayerTab::Comments => return self.load_comments(cx),
            PlayerTab::Lyrics => watch.and_then(|watch| watch.lyrics.clone()),
            PlayerTab::Related => watch.and_then(|watch| watch.related.clone()),
        };
        let Some(id) = id else {
            return;
        };
        let page = &mut self.player_page;
        let (slot, query) = if tab == PlayerTab::Lyrics {
            (&mut page.lyrics, TextQuery::Lyrics(id.clone()))
        } else {
            (&mut page.related, TextQuery::Related(id.clone()))
        };
        let session = self.account.as_ref().map(|account| &account.session);
        // A different tab can supersede a pending request. Keep completed results for both.
        slot.take_if(|d| {
            d.id != id
                || !same_session(d.session.as_ref(), session)
                || (d.result.is_none() && d.request != page.latest_request)
        });
        if slot.is_some() {
            return;
        }
        // This request takes the place of comments still on their way.
        page.comments.cancel();
        let request = page.worker.load(query, session.cloned());
        let (request, result) = match request {
            Ok(request) => {
                page.latest_request = request;
                (request, None)
            }
            Err(error) => (0, Some(Err(format!("{error:#}")))),
        };
        *slot = Some(Details {
            id,
            session: session.cloned(),
            request,
            result,
        });
    }

    /// Loads `tab` before its click. Tabs load one at a time, so one already on its way
    /// comes first.
    pub(in crate::app) fn prepare_player_tab(&mut self, tab: PlayerTab, cx: &mut Context<Self>) {
        if !self.player_page.is_loading() {
            self.load_player_tab(tab, cx);
        }
    }

    fn tab_body(
        &mut self,
        width: f32,
        side: f32,
        header: QueueHeader,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let position = self.playback_position();
        let tab = self.player_page.tab;
        self.load_player_tab(tab, cx);
        let (loaded, unavailable) = match tab {
            PlayerTab::UpNext => return self.up_next(header, window, cx),
            PlayerTab::Comments => return self.comments_tab(side, window, cx),
            PlayerTab::Lyrics => (&self.player_page.lyrics, song_text::NO_LYRICS),
            PlayerTab::Related => (&self.player_page.related, "Nothing related yet"),
        };
        let message = |text: &str| related_message(text.to_owned(), self.theme);
        let Some(loaded) = loaded.as_ref().filter(|_| self.player_tab_available(tab)) else {
            return message(if self.track_details_pending() {
                "Loading…"
            } else {
                unavailable
            });
        };
        match loaded.result.as_ref() {
            None => message("Loading…"),
            Some(Err(error)) if error == unavailable => message(error),
            Some(Err(error)) => {
                let body = div();
                #[cfg(all(test, unix))]
                let body = native_tests::render::observe_song_text_retry(body);
                body.pt(px(16.))
                    .text_size(px(14.))
                    .text_color(self.theme.muted)
                    .child(text!(pages::error_summary(error)))
                    .child(
                        div()
                            .id("retry-song-text")
                            .role(Role::Button)
                            .aria_label("Retry")
                            .keyboard_control(self.theme)
                            .cursor_pointer()
                            .py(px(8.))
                            .text_color(self.theme.text)
                            .child("Retry")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let page = &mut view.player_page;
                                match page.tab {
                                    PlayerTab::Lyrics => page.lyrics = None,
                                    PlayerTab::Related => page.related = None,
                                    PlayerTab::UpNext | PlayerTab::Comments => {}
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
            Some(Ok(SongText::Lyrics(lyrics))) => {
                if let LyricsText::Plain(lines) = &lyrics.text
                    && lines.len() <= PLAIN_DIRECT_LINES
                {
                    let scroll = &self.player_page.lyrics_follow.scroll;
                    self.scroll_areas.page = Some(Scroller::Div(scroll.clone()));
                    return Self::lyrics_pane(&loaded.id, self.theme)
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .pt(px(15.))
                        .pb(px(8.))
                        .children(Self::plain_lines(lines, 0))
                        .when_some(lyrics.source.clone(), |body, source| {
                            body.child(
                                div()
                                    .my(px(16.))
                                    .text_color(rgb(0xaaaaaa))
                                    .child(text!(source)),
                            )
                        })
                        .into_any_element();
                }
                let id = loaded.id.clone();
                if let LyricsText::Timed(lines) = &lyrics.text {
                    let current = current_line(lines, position);
                    self.follow_lyrics(current, window, cx);
                }
                self.lyrics_tab(&id, cx)
            }
            Some(Ok(SongText::Related(_))) => self.related_tab(width, side, cx),
            Some(Ok(_)) => message(unavailable),
        }
    }

    fn follow_lyrics(&mut self, current: Option<usize>, window: &Window, cx: &mut Context<Self>) {
        self.player_page.lyrics_shown = true;
        let follow = &mut self.player_page.lyrics_follow;
        let item_count = follow.list.item_count();
        let viewport = window.viewport_size();
        let resized = follow.viewport != viewport;
        if follow.line != current || resized {
            follow.layout_retry = false;
        }
        follow.line = current;
        follow.viewport = viewport;
        let top = follow.list.logical_scroll_top();
        let dragging = follow.list.is_scrollbar_dragging();
        if !dragging && !resized && follow.seen.get().is_some_and(|seen| seen != top) {
            follow.resume = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(LYRICS_RESUME_DELAY).await;
                let _ = view.update(cx, |view, cx| {
                    view.player_page.lyrics_follow.resume = None;
                    view.content_view.update(cx, |_, cx| cx.notify());
                });
            }));
        }
        if !dragging && follow.resume.is_none() && item_count > 0 {
            let target_line = current.unwrap_or(0).min(item_count - 1);
            let pane = follow.list.viewport_bounds();
            if !resized
                && let Some(line) = follow.list.bounds_for_item(target_line)
                && line.top() < pane.bottom()
            {
                follow.layout_retry = false;
                // Leave context above the playing line without clipping it below the pane.
                // Only the leading overdraw is guaranteed to be measured after a jump.
                let lead = (pane.size.height / 3.)
                    .min(px(LYRICS_OVERDRAW))
                    .min((pane.size.height - line.size.height).max(px(0.)));
                let delta = line.top() - pane.top() - lead;
                if delta.abs() > px(1.) {
                    follow.list.scroll_by(delta);
                }
            } else {
                // Anchor the cue itself. Even one preceding line can wrap past the whole pane.
                follow.list.scroll_to(ListOffset {
                    item_ix: target_line,
                    offset_in_item: px(0.),
                });
                if follow.request_layout_retry() {
                    window.request_animation_frame();
                }
            }
        }
        follow.estimate.apply(&follow.list, window);
    }

    /// Tab focuses the pane so the scroll keys can move it.
    pub(in crate::app) fn loaded_lyrics_text(&self) -> Option<String> {
        let SongText::Lyrics(lyrics) = self
            .player_page
            .lyrics
            .as_ref()
            .and_then(|loaded| loaded.result.as_ref())?
            .as_ref()
            .ok()?
        else {
            return None;
        };
        let joined = match &lyrics.text {
            LyricsText::Timed(lines) => lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join(
                    "
",
                ),
            LyricsText::Plain(lines) => lines.join(
                "
",
            ),
        };
        let trimmed = joined.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn lyrics_pane(id: &str, theme: Theme) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!("lyrics-{id}")))
            .tab_index(0)
            // Like a browser's outline, the ring stays outside the lyrics, clear of their first
            // letters, and the margin keeps its bottom edge above the player bar.
            .focus_visible(move |style| {
                style.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), theme.text).spread_radius(px(4.)),
                    BoxShadow::new(px(0.), px(0.), theme.bg).spread_radius(px(2.)),
                ])
            })
            .flex_1()
            .min_h_0()
            .mb(px(8.))
    }

    fn plain_lines(lines: &[String], start: usize) -> impl Iterator<Item = Stateful<Div>> + '_ {
        // The web's 19.6px line spacing rounded to whole pixels.
        let top = |line: usize| (line as f32 * 19.6).round();
        lines.iter().enumerate().map(move |(i, line)| {
            let i = start + i;
            div()
                .id(("plain-lyric", i))
                .spoken(line.clone())
                .min_h(px(20.))
                .mb(px(top(i + 1) - top(i) - 20.))
                .child(wrapping_text(line.clone()))
        })
    }

    fn plain_lyric_row(lines: &[String], source: Option<&String>, index: usize) -> AnyElement {
        let row = div().text_size(px(14.)).line_height(px(20.));
        let Some(group) = lines.chunks(PLAIN_GROUP).nth(index) else {
            return row
                .pt(px(16.))
                .pb(px(8.))
                .text_color(rgb(0xaaaaaa))
                .children(source.map(|source| text!(source.clone())))
                .into_any_element();
        };
        row.when(index == 0, |row| row.pt(px(15.)))
            .when(
                (index + 1) * PLAIN_GROUP >= lines.len() && source.is_none(),
                |row| row.pb(px(8.)),
            )
            .children(Self::plain_lines(group, index * PLAIN_GROUP))
            .into_any_element()
    }

    fn lyrics_tab(&mut self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let follow = &self.player_page.lyrics_follow;
        self.scroll_areas.page = Some(Scroller::List(follow.list.clone()));
        let current = follow.line;
        let item_count = follow.list.item_count();
        let paused = follow.resume.is_some() || follow.list.is_scrollbar_dragging();
        let list_state = follow.list.clone();
        let list_for_seen = follow.list.clone();
        let seen = follow.seen.clone();
        #[cfg(all(test, unix))]
        let rows_rendered = {
            follow.rows_rendered.set(0);
            follow.rows_rendered.clone()
        };
        let pane = Self::lyrics_pane(id, theme).flex().flex_col().child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .on_children_prepainted(move |_, _, _| {
                    // Start the reading timeout on release, even after a stationary drag.
                    if !list_for_seen.is_scrollbar_dragging() {
                        seen.set(Some(list_for_seen.logical_scroll_top()));
                    }
                })
                .child(
                    list(
                        list_state,
                        cx.processor(move |view, index: usize, _, cx| {
                            let Some(Ok(SongText::Lyrics(lyrics))) = view
                                .player_page
                                .lyrics
                                .as_ref()
                                .and_then(|loaded| loaded.result.as_ref())
                            else {
                                return div().into_any_element();
                            };
                            #[cfg(all(test, unix))]
                            rows_rendered.set(rows_rendered.get() + 1);
                            let lines = match &lyrics.text {
                                LyricsText::Timed(lines) => lines,
                                LyricsText::Plain(lines) => {
                                    return Self::plain_lyric_row(
                                        lines,
                                        lyrics.source.as_ref(),
                                        index,
                                    );
                                }
                            };
                            if let Some(line) = lines.get(index) {
                                let start = line.start_seconds;
                                let text = line.text.clone();
                                let theme = view.theme;
                                return div()
                                    .id(("lyric-line", index))
                                    .role(Role::Button)
                                    .aria_label(text.clone())
                                    .text_size(px(20.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::BOLD)
                                    .pt(px(if index == 0 { 22. } else { 6. }))
                                    .pb(px(if index + 1 == item_count { 30. } else { 6. }))
                                    .cursor_pointer()
                                    .map(|line| match Some(index) == current {
                                        true => line.text_color(theme.text),
                                        // Brighter, but short of the playing line, so only one line reads as current.
                                        false => line.text_color(theme.muted).hover(|line| {
                                            line.text_color(theme.text.opacity(0.85))
                                        }),
                                    })
                                    .child(wrapping_text(text))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.player_page.lyrics_follow.resume = None;
                                        view.play_from_timestamp(None, start, cx);
                                    }))
                                    .into_any_element();
                            }
                            if index == lines.len()
                                && let Some(source) = lyrics.source.as_ref()
                            {
                                return div()
                                    .my(px(16.))
                                    .pb(px(24.))
                                    .text_size(px(14.))
                                    .line_height(px(19.6))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(view.theme.muted)
                                    .child(text!(source.clone()))
                                    .into_any_element();
                            }
                            div().into_any_element()
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                ),
        );
        let has_copyable_lyrics = self
            .player_page
            .lyrics
            .as_ref()
            .and_then(|loaded| loaded.result.as_ref())
            .and_then(|result| result.as_ref().ok())
            .is_some_and(|text| match text {
                SongText::Lyrics(lyrics) => match &lyrics.text {
                    LyricsText::Timed(lines) => {
                        lines.iter().any(|line| !line.text.trim().is_empty())
                    }
                    LyricsText::Plain(lines) => lines.iter().any(|line| !line.trim().is_empty()),
                },
                _ => false,
            });
        let pill = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .keyboard_control(theme)
                .block_mouse_except_scroll()
                .h(px(36.))
                .px(px(16.))
                .rounded_full()
                .bg(theme.raised)
                .border_1()
                .border_color(gpui::white().opacity(0.2))
                .flex()
                .items_center()
                .text_size(px(14.))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .cursor_pointer()
                .hover(|button| button.bg(gpui::white().opacity(0.2)))
                .child(label)
        };
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .flex()
            .flex_col()
            .child(pane)
            .when(has_copyable_lyrics || paused, |wrapper| {
                wrapper.child(
                    div()
                        .absolute()
                        .right(px(16.))
                        .bottom(px(16.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when(has_copyable_lyrics, |controls| {
                            controls.child(pill("copy-lyrics", "Copy lyrics").on_click(
                                cx.listener(|view, _, _, cx| {
                                    if let Some(text) = view.loaded_lyrics_text() {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            text,
                                        ));
                                        view.show_toast("Lyrics copied", cx);
                                    }
                                }),
                            ))
                        })
                        .when(paused, |controls| {
                            controls.child(pill("sync-lyrics", "Sync lyrics").on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.player_page.lyrics_follow.resume = None;
                                    view.content_view.update(cx, |_, cx| cx.notify());
                                }),
                            ))
                        }),
                )
            })
            .into_any_element()
    }

    /// Related shelves, rendered like the web's player-page carousels. Only shelves in
    /// view, and only the columns in view within each, are built.
    fn related_tab(&mut self, width: f32, side: f32, cx: &mut Context<Self>) -> AnyElement {
        self.scroll_areas.page = Some(Scroller::List(self.player_page.related_list.clone()));
        let gutter = if scrolling::scrollbars_always_shown() {
            15.
        } else {
            0.
        };
        list(
            self.player_page.related_list.clone(),
            cx.processor(move |view, index: usize, window, cx| {
                let side = side - gutter;
                let about = view
                    .player_page
                    .related_page()
                    .filter(|page| index == page.shelves.len())
                    .and_then(|page| page.about.as_ref());
                div()
                    .pr(px(gutter))
                    .child(match about {
                        Some(about) => view.related_about(about, width, side, window, cx),
                        None => view.related_shelf(index, width, side, window, cx),
                    })
                    .into_any_element()
            }),
        )
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn related_shelf(
        &mut self,
        index: usize,
        width: f32,
        side: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let PlayerPage {
            related: Some(related),
            related_controls,
            related_heights,
            ..
        } = &mut self.player_page
        else {
            return div().into_any_element();
        };
        let Some(Ok(SongText::Related(page))) = &related.result else {
            return div().into_any_element();
        };
        let (Some(shelf), Some((scroll, focus)), Some(height)) = (
            page.shelves
                .get(index)
                .filter(|shelf| !shelf.items.is_empty()),
            related_controls.get(index),
            related_heights.get_mut(index),
        ) else {
            return div().into_any_element();
        };
        let scroll = scroll.clone();
        let songs = shelf.layout == ShelfLayout::Songs;
        let large = width >= 1364.;
        let text_size = if large { 16. } else { 14. };
        let (column, gap) = related_columns(songs, width, side);
        let stride = column + gap;
        let rows = if songs { 4 } else { 1 };
        let count = shelf.items.len().div_ceil(rows);
        let row_width = (count as f32 * stride - gap).max(0.);
        let end = (row_width - side).max(0.);
        let height = if songs {
            4. * 48. + 3. * 16.
        } else {
            cards_height(shelf, ShelfSize::square(column, text_size), height, window)
        };
        let motion = window
            .use_keyed_state(("related-arrow-scroll", index), cx, |_, _| {
                CarouselMotion::default()
            })
            .read(cx)
            .clone();
        motion.advance(0, side, &scroll, window);
        // Tabbing onto a clipped column scrolls it into view, as a browser does.
        if let Some(focused) = keyboard_focus_moved(("related-followed-focus", index), window, cx)
            && let Some(item) = focus.iter().position(|item| *item == focused)
        {
            let left = (item / rows) as f32 * stride;
            let shown = -f32::from(scroll.offset().x);
            let target = if left < shown {
                left
            } else if left + column > shown + side {
                left + column - side
            } else {
                shown
            };
            if target != shown {
                scroll.set_offset(point(px(-target), scroll.offset().y));
            }
        }
        let range = visible_cards(count, (-scroll.offset().x).into(), side, stride);
        let strapline = shelf.strapline.clone();
        let title = shelf.title.clone();
        let link = shelf.link.clone();
        let thumbnail = shelf.thumbnail.clone();
        let heading_size = related_heading_size(width);
        let visible = shelf
            .items
            .iter()
            .zip(focus)
            .skip(range.start * rows)
            .take(range.len() * rows)
            .map(|(item, focus)| (item.clone(), focus.clone()))
            .collect::<Vec<_>>();
        let columns = visible
            .chunks(rows)
            .enumerate()
            .map(|(offset, items)| {
                let column_index = range.start + offset;
                div()
                    .w(px(column))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .children(items.iter().enumerate().map(|(row, (item, focus))| {
                        let id = (index, column_index * rows + row);
                        if songs {
                            self.related_song(item, id, focus, text_size, window, cx)
                        } else {
                            self.related_card(item, id, focus, column, text_size, window, cx)
                        }
                    }))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let page_step = carousel_page(side, column, gap);
        let small_arrows = width <= 480.;
        let arrow = |id: &'static str,
                     name: &'static str,
                     label: &'static str,
                     enabled: bool,
                     step: f32| {
            let scroll = scroll.clone();
            let motion = motion.clone();
            let hover = if enabled {
                gpui::white().opacity(0.1)
            } else {
                gpui::transparent_black()
            };
            icon_button(
                (id, index),
                icon(name, 18., self.theme.text),
                hover,
                self.theme,
            )
            .hint(label, self.theme)
            .tab_stop(enabled)
            .size(px(if small_arrows { 24. } else { 36. }))
            .border_1()
            .border_color(gpui::white().opacity(0.2))
            .opacity(if enabled { 1. } else { 0.4 })
            .when(!enabled, |button| button.cursor_default())
            .when(enabled, |button| {
                button.on_click(cx.listener(move |view, click: &ClickEvent, _, cx| {
                    let animate = !cfg!(test) && !click.is_keyboard() && !cx.reduce_motion();
                    motion.start(0, side, &scroll, animate, |base| {
                        (base + step).clamp(-end, 0.)
                    });
                    view.content_view.update(cx, |_, cx| cx.notify());
                }))
            })
        };
        let shown = -f32::from(scroll.offset().x);
        let arrows = (row_width > side + 1.).then(|| {
            div()
                .flex_shrink_0()
                .flex()
                .gap(px(if small_arrows { 8. } else { 16. }))
                .child(arrow(
                    "related-previous",
                    "back",
                    "Previous",
                    shown > 1.,
                    page_step,
                ))
                .child(arrow(
                    "related-next",
                    "forward",
                    "Next",
                    shown + 1. < end,
                    -page_step,
                ))
        });
        let (avatar_size, avatar_gap) = pages::PageLayout::shelf_avatar(width);
        div()
            .w_full()
            .pt(px(if width >= 1150. { 32. } else { 16. }))
            .pb(px(if width < 616. { 40. } else { 48. }))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(24.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            // Like the web, a one-line title sits centered beside the arrows.
                            .self_center()
                            .flex()
                            .items_center()
                            .gap(px(avatar_gap))
                            .children(thumbnail.map(|thumbnail| {
                                self.shelf_avatar(&thumbnail, index, link.clone(), avatar_size, cx)
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(!strapline.is_empty(), |heading| {
                                        heading.child(
                                            div()
                                                .mb(px(2.))
                                                .one_line()
                                                .text_size(px(text_size))
                                                .line_height(px(if large { 19. } else { 16. }))
                                                .text_color(rgb(0xaaaaaa))
                                                .child(strapline),
                                        )
                                    })
                                    .child(self.shelf_title(index, title, link, heading_size, cx)),
                            ),
                    )
                    .children(arrows),
            )
            .child(
                div()
                    .id(("related-carousel", index))
                    .w_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&scroll)
                    .child(
                        div().relative().w(px(row_width)).h(px(height)).child(
                            div()
                                .absolute()
                                .left(px(range.start as f32 * stride))
                                .flex()
                                .gap(px(gap))
                                .children(columns),
                        ),
                    )
                    .child(touch::end_row_flings(&scroll)),
            )
            .into_any_element()
    }

    fn related_song(
        &mut self,
        item: &Item,
        id: (usize, usize),
        focus: &FocusHandle,
        text_size: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wide = matches!(item, Item::Track(track) if track.details.wide_thumbnail);
        let active = matches!(item, Item::Track(_)) && self.item_active(item);
        let art = self
            .row_thumbnail(
                item.thumbnail(),
                48.,
                ArtworkShape::Square,
                wide,
                (!active).then_some("related-row"),
                false,
            )
            .into_any_element();
        let play = |id, content| {
            let target = item.clone();
            self.play_target(id, content, item.track(), cx, move |view, cx| {
                view.open_related(&target, cx)
            })
            .page_link(Route::of_item(item), cx)
        };
        let art = if active {
            self.current_song_button(art, true, 24., cx)
        } else {
            play("related-song-art", art)
                .role(Role::Button)
                .aria_label(format!("Play {}", item.title()))
                .into_any_element()
        };
        let title = play(
            "related-song-title",
            left_to_right(item.title().to_owned()).into_any_element(),
        );
        let target = item.clone();
        let menu_target = item.clone();
        let byline = match item {
            Item::Track(track) => match track.details.byline_columns.as_deref() {
                Some(columns) => {
                    self.shelf_song_byline(columns, item.explicit(), text_size, window, cx)
                }
                None => {
                    let album = track.album.as_deref().map(|album| track.album_run(album));
                    let runs = CreditRun::join(track.artist_runs(), [album]);
                    self.byline(item.explicit(), runs, text_size, cx)
                }
            },
            _ => self.byline(
                false,
                vec![CreditRun::Plain(item.subtitle().to_owned())],
                text_size,
                cx,
            ),
        };
        let row_id = id.0 * 1000 + id.1;
        let menu_item = item.clone();
        let menu = self.menu_button(
            ("related-song-menu", row_id),
            cx,
            move |view, window, cx| view.open_related_menu(&menu_item, window, cx),
        );
        let keyboard = window.last_input_was_keyboard() && focus.contains_focused(window, cx);
        let controls = match item {
            Item::Track(track) => {
                self.song_row_controls(track, row_id, "related-row", menu, keyboard, cx)
            }
            _ => menu
                .w(px(40.))
                .opacity(0.)
                .group_hover("related-row", |style| style.opacity(1.))
                .menu_focus_style(self.theme, self.quiet_menu_button, |style| {
                    style.opacity(1.)
                }),
        };
        let row = div()
            .w_full()
            .when(window.viewport_size().width >= px(936.), |row| {
                row.pl(px(8.))
            })
            .id(("related-song", row_id))
            .role(Role::ListItem)
            .aria_label(item.spoken_name())
            .group("related-row")
            .track_focus(focus)
            .keyboard_control(self.theme)
            .h(px(48.))
            .flex()
            .items_center()
            .gap(px(16.))
            .rounded(px(4.))
            .when(active, |row| row.bg(gpui::white().opacity(0.1)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_related_menu(&menu_target, window, cx);
                }),
            )
            .child(art)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(if text_size >= 16. { 4. } else { 3. }))
                    // Centered whole-pixel lines sit half a pixel above the web's.
                    .when(text_size < 16., |text| text.pt(px(1.)))
                    .text_size(px(text_size))
                    .line_height(px(text_size * 1.2))
                    .child(full_text(
                        div()
                            .id("title")
                            .flex()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title.min_w_0().one_line()),
                        item.title().to_owned(),
                        self.theme,
                    ))
                    .child(byline),
            )
            .on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
                if !click.is_keyboard() {
                    return;
                }
                window.focus(&view.focus, cx);
                view.open_related(&target, cx)
            }));
        Self::shelf_song_row(row, controls, px(8.), keyboard)
            .w_full()
            .h(px(48.))
            .into_any_element()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each card takes its shelf index, focus handle, width and text scale"
    )]
    fn related_card(
        &mut self,
        item: &Item,
        id: (usize, usize),
        focus: &FocusHandle,
        width: f32,
        text_size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let artist =
            matches!(item, Item::Collection(collection) if collection.id.starts_with("UC"));
        let card_id = id.0 * 1000 + id.1;
        let radius = if artist { width / 2. } else { 8. };
        let play = match item {
            Item::Collection(collection) => {
                PlaybackQuery::collection(collection, PlaybackOrder::Original)
            }
            _ => None,
        };
        let playable = play.is_some() || matches!(item, Item::Track(_));
        let image = item
            .thumbnail()
            .and_then(|url| self.artwork.get(url, size(px(width), px(width))));
        let frame = div()
            .size(px(width))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(image.is_none(), |frame| {
                frame.child(icon("music", 32., self.theme.muted))
            })
            .picture(image, radius, self.theme.raised);
        let mut art = div().relative().size(px(width)).child(frame);
        let active = playable && self.item_active(item);
        let mut hover = div()
            .when(!active, |layer| layer.invisible())
            .group_hover("related-card", |style| style.visible())
            .absolute()
            .inset_0()
            .rounded(px(radius))
            .when(!artist, |layer| {
                layer.bg(linear_gradient(
                    180.,
                    linear_color_stop(rgba(0x00000080), 0.),
                    linear_color_stop(rgba(0x00000000), 0.5),
                ))
            });
        if playable {
            let play_target = item.clone();
            let queue = play.clone();
            let press = Rc::new(move |view: &mut Self, cx: &mut Context<Self>| match &play {
                Some(query) => view.start_queue(query.clone(), cx),
                None => view.open_related(&play_target, cx),
            });
            let assisted = press.clone();
            let button =
                self.card_play_button(("related-card-play", card_id), item.title(), active);
            hover = hover.child(if active {
                self.toggle_play_target(button, cx)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_a11y_action(
                        AccessibleAction::Click,
                        assistive_press(cx, |view, _, cx| view.toggle_play(cx)),
                    )
            } else {
                button
                    .on_a11y_action(
                        AccessibleAction::Click,
                        assistive_press(cx, move |view, _, cx| assisted(view, cx)),
                    )
                    .map(|button| match queue {
                        Some(query) => button.queue_press(query, cx),
                        None => button.play_press(item.track(), cx),
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(&view.focus, cx);
                        press(view, cx);
                    }))
            });
        }
        if playable || !artist {
            art = art.child(hover);
        }
        if let Item::Collection(collection) = item {
            let creator_focus = window
                .use_keyed_state(("related-card-creator-focus", card_id), cx, |_, cx| {
                    cx.focus_handle().tab_index(0).tab_stop(true)
                })
                .read(cx)
                .clone();
            art = art.children(self.card_creator(
                collection,
                ("related-card-creator", card_id),
                &creator_focus,
                cx,
            ));
        }
        if !artist {
            let menu_target = item.clone();
            art = art.child(
                self.menu_button(
                    ("related-card-menu", card_id),
                    cx,
                    move |view, window, cx| {
                        view.open_related_menu(&menu_target, window, cx);
                    },
                )
                .absolute()
                .right(px(4.))
                .top(px(8.))
                .size(px(36.))
                .opacity(0.)
                .group_hover("related-card", |style| style.opacity(1.))
                .keyboard_focus_style(self.theme, |style| style.opacity(1.)),
            );
        }
        // As on the web, only the picture and the title's own text open the card.
        let press = |part: Stateful<Div>| {
            let target = item.clone();
            part.cursor_pointer()
                .page_link(Route::of_item(item), cx)
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    window.focus(&view.focus, cx);
                    view.open_related(&target, cx)
                }))
        };
        let title = press(
            pages::items::card_title(item.title(), text_size, artist)
                .id(("related-card-title", card_id)),
        )
        .hover(|title| title.underline());
        let target = item.clone();
        let menu_target = item.clone();
        div()
            .id(("related-card", card_id))
            .role(item.role())
            .aria_label(item.spoken_name())
            .track_focus(focus)
            .keyboard_control(self.theme)
            .w(px(width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(press(
                art.id(("related-card-art", card_id)).group("related-card"),
            ))
            .child(pages::items::card_title_line(title, text_size, artist))
            .child(self.card_subtitle(item, width, text_size, cx))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_related_menu(&menu_target, window, cx);
                }),
            )
            .on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
                if click.is_keyboard() {
                    window.focus(&view.focus, cx);
                    view.open_related(&target, cx)
                }
            }))
            .into_any_element()
    }

    pub(in crate::app) fn open_related_menu(
        &mut self,
        item: &Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            Item::Track(track) => self.open_track_menu(track.as_ref().clone(), None, window, cx),
            Item::Collection(collection) => {
                self.open_collection_menu(collection.as_ref().clone(), window, cx)
            }
            Item::Navigation(_) => {}
        }
    }

    /// As on the web, a long biography shows four lines, and all of it after a click.
    fn related_about(
        &self,
        about: &DescriptionSection,
        width: f32,
        side: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let heading_size = related_heading_size(width);
        let open = self.player_page.related_about_open;
        let description = SharedString::from(about.description.clone());
        let (style, side) = (sized_style(14., window), px(side));
        let mut text = clamp_lines(description.clone(), &style, side, px(0.), 4, window);
        let expandable = text.cut;
        if open {
            text = BrokenText::new(description, &style, side, window);
        }
        let links = text.links(about.links.iter().cloned());
        let spoken = text.text.clone();
        let focus = window.use_keyed_state("related-about-links", cx, |_, _| Vec::new());
        let focus = focus.update(cx, |focus: &mut Vec<FocusHandle>, cx| {
            let shown = if open || !expandable { links.len() } else { 0 };
            focus.resize_with(shown, || cx.focus_handle().tab_index(0).tab_stop(true));
            focus.clone()
        });
        let text = StyledText::new(text.text).with_highlights(links.iter().map(|(range, _)| {
            let color = Some(rgb(0x3ea6ff).into());
            (
                range.clone(),
                HighlightStyle {
                    color,
                    ..Default::default()
                },
            )
        }));
        let layout = text.layout().clone();
        let ranges: Vec<_> = links.iter().map(|(range, _)| range.clone()).collect();
        let on_link = move |position| {
            layout
                .index_for_position(position)
                .is_ok_and(|index| ranges.iter().any(|range| range.contains(&index)))
        };
        let description = keyboard_text_links(
            "related-about-text",
            text,
            spoken,
            links,
            focus,
            |url, cx| cx.open_url(url.as_str()),
            window,
            cx,
        );
        div()
            .w_full()
            .pb(px(36.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .when(!about.title.is_empty(), |section| {
                section.child(
                    div()
                        .text_size(px(heading_size))
                        .line_height(px(heading_size * 1.2))
                        .font_weight(FontWeight::BOLD)
                        .child(left_to_right(about.title.clone())),
                )
            })
            .when_some(about.subheader.clone(), |section, subheader| {
                section.child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(19.6))
                        .text_color(rgb(0xaaaaaa))
                        .child(subheader),
                )
            })
            .child(
                div()
                    .id("related-about")
                    .text_size(px(14.))
                    .line_height(px(19.6))
                    .child(description)
                    .when(expandable, |description| {
                        description
                            .role(Role::Button)
                            .aria_label("Description")
                            .aria_expanded(open)
                            .keyboard_control(self.theme)
                            .cursor_pointer()
                            .on_click(cx.listener(move |view, click: &ClickEvent, _, cx| {
                                if let ClickEvent::Mouse(mouse) = click
                                    && (!click.standard_click()
                                        || on_link(mouse.down.position)
                                        || on_link(mouse.up.position))
                                {
                                    return;
                                }
                                view.player_page.related_about_open = !open;
                                view.content_view.update(cx, |_, cx| cx.notify());
                            }))
                    }),
            )
            .when_some(about.footer.clone(), |section, footer| {
                section.child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(19.6))
                        .text_color(rgb(0xaaaaaa))
                        .child(footer),
                )
            })
            .into_any_element()
    }

    pub(in crate::app) fn open_related(&mut self, item: &Item, cx: &mut Context<Self>) {
        if let Some(route) = Route::of_item(item) {
            self.navigate(route, cx);
        } else if let Item::Track(track) = item {
            self.play_track(track.as_ref().clone(), cx);
        }
    }
}

/// The web grows the Related tab's shelf titles to 24px from 1150px, well before
/// its 16px item text at 1364px.
fn related_heading_size(width: f32) -> f32 {
    if width >= 1150. { 24. } else { 20. }
}

/// Column width and gap for a Related carousel. From 936px songs follow the web's
/// responsive list item width, capped at 200 px below its large breakpoint, plus 8 px row
/// padding. Below it whole cards fill the panel, a little past its edge from 616px.
fn related_columns(songs: bool, width: f32, side: f32) -> (f32, f32) {
    let large = width >= 1364.;
    let gap = if large { 24. } else { 16. };
    let cards = |count: f32, room: f32| (room - (count - 1.) * gap) / count;
    let column = match (songs, width) {
        (true, ..616.) => 320.,
        (true, ..936.) => 428.,
        (true, ..1364.) => 216.,
        (true, _) => ((width - 452.).min(1478.) - 96.) / 3. + 16.,
        (false, ..435.) => cards(2., side - 12.),
        (false, ..616.) => cards(3., side - 12.),
        (false, ..756.) => cards(4., side + 44.),
        (false, ..936.) => cards(5., side + 44.),
        (false, _) => 160.,
    };
    (column, gap)
}

fn same_session(a: Option<&Arc<Session>>, b: Option<&Arc<Session>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn related_message(text: String, theme: Theme) -> AnyElement {
    div()
        .pt(px(16.))
        .text_size(px(14.))
        .text_color(theme.muted)
        .child(text!(text))
        .into_any_element()
}

fn paint_around(
    bounds: Bounds<Pixels>,
    hole: Option<Bounds<Pixels>>,
    color: Hsla,
    window: &mut Window,
) {
    let Some(hole) = hole.map(|hole| hole.intersect(&bounds)) else {
        window.paint_quad(fill(bounds, color));
        return;
    };
    for (top_left, bottom_right) in [
        (bounds.origin, point(bounds.right(), hole.top())),
        (point(bounds.left(), hole.bottom()), bounds.bottom_right()),
        (
            point(bounds.left(), hole.top()),
            point(hole.left(), hole.bottom()),
        ),
        (
            point(hole.right(), hole.top()),
            point(bounds.right(), hole.bottom()),
        ),
    ] {
        if bottom_right.x > top_left.x && bottom_right.y > top_left.y {
            window.paint_quad(fill(Bounds::from_corners(top_left, bottom_right), color));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Details, PlayerPage};
    use crate::{
        auth::Session,
        song_text::{self, Content, Lyrics},
    };
    use std::sync::Arc;

    pub(super) fn session(identity: &str) -> Arc<Session> {
        Arc::new(
            serde_json::from_value(serde_json::json!({
                "cookie":"synthetic", "playback_cookie":"synthetic", "authuser":"0",
                "data_sync_id":identity, "client_version":"synthetic"
            }))
            .unwrap(),
        )
    }

    fn rejected_lyrics(id: u64) -> song_text::Event {
        song_text::Event {
            id,
            result: Ok(Content::Lyrics(Lyrics {
                text: song_text::LyricsText::Plain(vec!["Another account's lyrics".into()]),
                source: None,
            })),
            session_rejected: true,
        }
    }

    #[test]
    fn tab_details_from_a_previous_account_are_dropped_without_renewing_the_new_one() {
        let (worker, _events) = song_text::Worker::start();
        let mut page = PlayerPage::new(worker);
        let first = session("first-account");
        let pending = || Details {
            id: "MPLYsong".into(),
            session: Some(first.clone()),
            request: 7,
            result: None,
        };

        // Renewed or switched session: the old request finishes after the change.
        page.lyrics = Some(pending());
        assert!(
            page.complete(rejected_lyrics(7), Some(&session("second-account")))
                .is_none()
        );
        assert!(page.lyrics.as_ref().unwrap().result.is_none());

        // Account replaced: the hook clears the request, so its completion matches nothing.
        page.reset_account();
        assert!(page.complete(rejected_lyrics(7), Some(&first)).is_none());
        assert!(page.lyrics.is_none());

        // The same account still receives its own result and rejection.
        page.lyrics = Some(pending());
        assert!(matches!(
            page.complete(rejected_lyrics(7), Some(&first)),
            Some((true, Ok(Content::Lyrics(_))))
        ));
        assert!(page.lyrics.as_ref().unwrap().result.is_some());
    }

    #[test]
    fn lyrics_layout_retry_fires_once_until_reset() {
        let mut follow = super::LyricsFollow::new(None);
        assert!(follow.request_layout_retry());
        assert!(!follow.request_layout_retry());
        follow.layout_retry = false;
        assert!(follow.request_layout_retry());
    }
}
