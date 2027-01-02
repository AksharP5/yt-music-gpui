//! Window composition and cached page body, kept separate from the playback bar.

use super::*;

// Music owns commands and state. These cached siblings of PlayerBar isolate
// page scrolling from the header, sidebar and playback bar.
pub(super) struct HeaderView {
    music: WeakEntity<Music>,
    _subscription: Subscription,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl HeaderView {
    fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&music, |_, _, cx| cx.notify());
        Self {
            music: music.downgrade(),
            _subscription: subscription,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for HeaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let width: f32 = window.viewport_size().width.into();
        self.music
            .update(cx, |music, cx| {
                let compact = music.sidebar_compact(width);
                music.header(compact, width, cx)
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct SidebarView {
    music: WeakEntity<Music>,
    _subscription: Subscription,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl SidebarView {
    fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&music, |_, _, cx| cx.notify());
        Self {
            music: music.downgrade(),
            _subscription: subscription,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let width: f32 = window.viewport_size().width.into();
        self.music
            .update(cx, |music, cx| {
                let compact = music.sidebar_compact(width);
                let mut height = music
                    .network
                    .page_height(window.viewport_size().height.into())
                    - HEADER_HEIGHT;
                if music.player_bar_shown {
                    height -= player_bar_height(width, false);
                }
                music.sidebar(compact, false, height, cx).into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

const RESIZE_SETTLE_DELAY: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeFollowUp {
    None,
    Immediate,
    Debounced,
}

#[derive(Default)]
struct ResizeDebounce {
    last_width: Option<f32>,
    last_change: Option<Instant>,
}

impl ResizeDebounce {
    fn observe(&mut self, width: Option<f32>, now: Instant) -> ResizeFollowUp {
        let Some(width) = width else {
            return ResizeFollowUp::None;
        };
        let changed = self
            .last_width
            .replace(width)
            .is_some_and(|previous| (previous - width).abs() > 0.5);
        if !changed {
            return ResizeFollowUp::None;
        }
        let recent = self
            .last_change
            .replace(now)
            .is_some_and(|previous| now.saturating_duration_since(previous) < RESIZE_SETTLE_DELAY);
        if recent {
            ResizeFollowUp::Debounced
        } else {
            ResizeFollowUp::Immediate
        }
    }
}

pub(super) struct MusicContent {
    music: WeakEntity<Music>,
    pub(super) header_view: Entity<HeaderView>,
    pub(super) sidebar_view: Entity<SidebarView>,
    resize: ResizeDebounce,
    resize_settle: Option<Task<()>>,
    _subscription: Subscription,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl MusicContent {
    pub(super) fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let header_view = cx.new(|cx| HeaderView::new(music.clone(), cx));
        let sidebar_view = cx.new(|cx| SidebarView::new(music.clone(), cx));
        let subscription = cx.observe(&music, |_, _, cx| cx.notify());
        Self {
            music: music.downgrade(),
            header_view,
            sidebar_view,
            resize: ResizeDebounce::default(),
            resize_settle: None,
            _subscription: subscription,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for MusicContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let mut follow_up = ResizeFollowUp::None;
        let element = self
            .music
            .update(cx, |music, cx| {
                let element = music.render_page(window, cx);
                let player_page = music.player_open
                    && music.library.queue.current().is_some()
                    && music.player_slide.is_none();
                let page_list = !player_page
                    && matches!(
                        &music.scroll_areas.page,
                        Some(Scroller::List(list)) if list.item_count() > 0
                    );
                let body_width = page_list.then(|| {
                    let width: f32 = window.viewport_size().width.into();
                    (width - music.sidebar_width(width)).max(0.)
                });
                follow_up = self.resize.observe(body_width, Instant::now());
                if page_list {
                    music.scroll_areas.page_resizing = follow_up != ResizeFollowUp::None;
                    music
                        .detail_list
                        .prepare_layout(music.scroll_areas.page_resizing, window, cx);
                } else {
                    self.resize_settle = None;
                }
                element
            })
            .unwrap_or_else(|_| div().into_any_element());
        // Rebuild the list estimates on the next frame after a discrete change,
        // or once at the end of a drag. The rest of the window stays cached.
        match follow_up {
            ResizeFollowUp::None => {}
            ResizeFollowUp::Immediate => {
                self.resize_settle = None;
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
            ResizeFollowUp::Debounced => {
                self.resize_settle = Some(cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(RESIZE_SETTLE_DELAY).await;
                    let _ = view.update(cx, |view, cx| {
                        view.resize_settle = None;
                        cx.notify();
                    });
                }));
            }
        }
        element
    }
}

/// Surfaces whose cached paint depends on an arriving artwork batch.
/// `SidebarView` renders no artwork and is never invalidated directly.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(in crate::app) struct ArtworkTargets {
    pub(in crate::app) root: bool,
    pub(in crate::app) content: bool,
    pub(in crate::app) header: bool,
    pub(in crate::app) search: bool,
    pub(in crate::app) player_bar: bool,
    pub(in crate::app) player_slide: bool,
}

impl ArtworkTargets {
    pub(in crate::app) fn merge(&mut self, other: Self) {
        self.root |= other.root;
        self.content |= other.content;
        self.header |= other.header;
        self.search |= other.search;
        self.player_bar |= other.player_bar;
        self.player_slide |= other.player_slide;
    }

    pub(in crate::app) fn is_empty(self) -> bool {
        !(self.root
            || self.content
            || self.header
            || self.search
            || self.player_bar
            || self.player_slide)
    }
}

fn background_in_view(scrolled: f32, extent: f32, has_extent: bool) -> bool {
    !has_extent || scrolled > -extent
}

fn row_contains_artwork(row: Row<'_>, url: &str) -> bool {
    match row {
        Row::Track(track) => track.thumbnail.as_deref() == Some(url),
        Row::Collection(card) => {
            card.thumbnail.as_deref() == Some(url)
                || card
                    .details
                    .thumbnail_corner
                    .as_deref()
                    .is_some_and(|(corner, _)| corner == url)
        }
        Row::Navigation(_) => false,
    }
}

fn shelf_contains_artwork(shelf: &Shelf, url: &str) -> bool {
    shelf
        .thumbnail
        .as_ref()
        .is_some_and(|thumbnail| thumbnail.url == url)
        || shelf
            .items
            .iter()
            .any(|item| row_contains_artwork(Row::from(item), url))
}

pub(in crate::app) fn page_contains_artwork(page: &Page, url: &str) -> bool {
    page.header.as_ref().is_some_and(|header| {
        header.thumbnail.as_deref() == Some(url)
            || header.banner.as_deref() == Some(url)
            || header.artist_thumbnail.as_deref() == Some(url)
            || header.owner_thumbnail.as_deref() == Some(url)
    }) || page
        .shelves
        .iter()
        .any(|shelf| shelf_contains_artwork(shelf, url))
}

#[derive(Clone, Copy, Debug)]
struct ArtworkTargetContext {
    is_wash: bool,
    showing_player_page: bool,
    search_route: bool,
    player_slide: bool,
    avatar: bool,
    search: bool,
    player_bar: bool,
    page_background: bool,
    overlay: bool,
    content_displays: bool,
}

fn resolve_artwork_targets(ctx: ArtworkTargetContext) -> ArtworkTargets {
    if ctx.is_wash {
        let root = ctx.page_background;
        return ArtworkTargets {
            root,
            content: !root && (ctx.showing_player_page || ctx.search_route),
            header: false,
            search: false,
            player_bar: false,
            player_slide: ctx.player_slide,
        };
    }
    let root = ctx.page_background || ctx.overlay;
    let chrome_only = if ctx.showing_player_page {
        !ctx.player_bar && (ctx.avatar || ctx.search) && !ctx.content_displays
    } else {
        (ctx.avatar || ctx.search || ctx.player_bar) && !ctx.content_displays
    };
    ArtworkTargets {
        root,
        content: !root && !chrome_only,
        header: !root && (ctx.avatar || ctx.search),
        search: ctx.search,
        player_bar: !root && ctx.player_bar,
        player_slide: ctx.player_slide,
    }
}

impl Music {
    fn matches_account_avatar(&self, url: &str) -> bool {
        self.account
            .as_ref()
            .and_then(|connection| connection.account.thumbnail.as_deref())
            == Some(url)
    }

    fn page_displays_artwork(&self, url: &str) -> bool {
        self.rows
            .guest_items_from(0)
            .any(|item| row_contains_artwork(item, url))
            || page_contains_artwork(&self.page, url)
            || self.suggestions.as_ref().is_some_and(|suggestions| {
                suggestions
                    .tracks
                    .iter()
                    .any(|row| row.track.thumbnail.as_deref() == Some(url))
                    || suggestions
                        .related
                        .iter()
                        .any(|shelf| shelf_contains_artwork(shelf, url))
            })
    }

    fn matches_page_background_artwork(
        &self,
        url: &str,
        is_wash: bool,
        window: Option<&Window>,
    ) -> bool {
        if !self.immersive_header() {
            return false;
        }
        let scrolled = f32::from(self.detail_list.state.scroll_px_offset_for_scrollbar().y);
        let viewport = window
            .map(|window| window.viewport_size())
            .unwrap_or_else(|| self.detail_list.state.viewport_bounds().size);
        let viewport_width = f32::from(viewport.width);
        let viewport_height = f32::from(viewport.height);
        if self.route.is_home() {
            if is_wash || self.page.background.as_deref() != Some(url) {
                return false;
            }
            return background_in_view(scrolled, viewport_height * 0.49, viewport_height > 0.);
        }
        if self.route.is_artist() {
            if is_wash || self.artist_hero() != Some(url) {
                return false;
            }
            let Some(heading) = self.detail_list.state.bounds_for_item(0) else {
                return self.detail_list.state.logical_scroll_top().item_ix == 0;
            };
            let gap = if viewport_width > 0. && viewport_width < 616. {
                16.
            } else {
                24.
            };
            let hero = HEADER_HEIGHT + f32::from(heading.size.height) - gap;
            return background_in_view(scrolled, hero, hero > 0.);
        }
        // The remaining immersive_header() branch is a collection/episode wash,
        // which draws only the blurred Resolution::Wash texture.
        let header = self.page.header.as_ref();
        if !is_wash || header.and_then(|header| header.thumbnail.as_deref()) != Some(url) {
            return false;
        }
        background_in_view(
            scrolled,
            viewport_height * 0.49 + 160.,
            viewport_height > 0.,
        )
    }

    fn matches_overlay_artwork(&self, url: &str) -> bool {
        match self.overlay_kind() {
            Some(Overlay::Account) => self.matches_account_avatar(url),
            Some(Overlay::SongText {
                content: Some(Ok(SongText::Credits(credits))),
                ..
            }) => {
                credits
                    .song
                    .as_ref()
                    .and_then(|song| song.thumbnail.as_deref())
                    == Some(url)
            }
            Some(Overlay::PlaylistPicker { .. }) => true,
            _ => false,
        }
    }

    pub(in crate::app) fn artwork_targets(
        &self,
        url: &str,
        is_wash: bool,
        window: Option<&Window>,
        cx: &App,
    ) -> ArtworkTargets {
        let showing_player_page = self.player_open
            && self.library.queue.current().is_some()
            && self.player_slide.is_none();
        let search_route = matches!(self.route, Route::Search(_));
        let player_slide = self.player_slide.is_some();
        let page_background = self.matches_page_background_artwork(url, is_wash, window);
        if is_wash {
            return resolve_artwork_targets(ArtworkTargetContext {
                is_wash: true,
                showing_player_page,
                search_route,
                player_slide,
                avatar: false,
                search: false,
                player_bar: false,
                page_background,
                overlay: false,
                content_displays: false,
            });
        }
        let avatar = self.matches_account_avatar(url);
        let search = self.search.read(cx).displays_thumbnail(url);
        let player_bar = self.matches_player_bar_artwork(url);
        let overlay = self.matches_overlay_artwork(url);
        let root = page_background || overlay;
        let check_content = !root
            && if showing_player_page {
                !player_bar && (avatar || search)
            } else {
                avatar || search || player_bar
            };
        let content_displays = if check_content {
            if showing_player_page {
                self.player_page_displays_artwork(url)
            } else {
                self.page_displays_artwork(url)
            }
        } else {
            false
        };
        resolve_artwork_targets(ArtworkTargetContext {
            is_wash: false,
            showing_player_page,
            search_route,
            player_slide,
            avatar,
            search,
            player_bar,
            page_background,
            overlay,
            content_displays,
        })
    }

    /// Nothing else redraws a still page, so covers that failed would stay blank.
    pub(in crate::app) fn redraw_to_retry_artwork(
        failed: Vec<(String, bool)>,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = Self::update_with_window(&view, cx, |view, window, cx| {
                let mut targets = ArtworkTargets::default();
                for (url, is_wash) in failed {
                    targets.merge(view.artwork_targets(&url, is_wash, window.as_deref(), cx));
                }
                view.notify_artwork_targets(targets, cx);
            });
        })
        .detach();
    }

    pub(in crate::app) fn notify_artwork_targets(
        &self,
        targets: ArtworkTargets,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        if targets.root {
            // Root Music observers invalidate MusicContent, HeaderView, SidebarView and PlayerBar.
            cx.notify();
            if targets.search {
                self.search.update(cx, |_, cx| cx.notify());
            }
            if targets.player_slide {
                self.player_slide_view.update(cx, |_, cx| cx.notify());
            }
            return;
        }
        if targets.content {
            self.content_view.update(cx, |_, cx| cx.notify());
        }
        if targets.header {
            let header_view = self.content_view.read(cx).header_view.clone();
            header_view.update(cx, |_, cx| cx.notify());
        }
        if targets.search {
            self.search.update(cx, |_, cx| cx.notify());
        }
        if targets.player_bar {
            self.player_bar.update(cx, |_, cx| cx.notify());
        }
        if targets.player_slide {
            self.player_slide_view.update(cx, |_, cx| cx.notify());
        }
    }

    /// Mouse Back and Forward close a More menu or sign-in prompt and still navigate, as on the web. A dialog
    /// keeps them from leaving the page under it.
    pub(super) fn mouse_history(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_kind().is_none_or(Overlay::leaves_page_live)
            && let MouseButton::Navigate(direction) = event.button
        {
            self.close_overlay(window, cx);
            self.navigate_history(direction, cx);
        }
    }

    pub(super) fn restore_keyboard_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A scroll request can land between frames. The target handle is already focused,
        // but its virtual row has not entered the dispatch tree yet.
        if self.queue_focus.reveal_pending(window)
            || self.sidebar_focus.reveal_pending(window)
            || self.comments_reveal_pending(window)
            || self.detail_list.episode_focus.reveal_pending(window)
        {
            cx.notify();
            return;
        }
        #[cfg(test)]
        {
            self.focus_restores += 1;
        }
        window.focus(self.focus_scope(window), cx);
    }

    /// Mark when the first frame, and the first frame showing Home, reach the screen.
    #[cfg(ytm_perf)]
    fn mark_startup_frames(&self, window: &mut Window) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static FIRST: AtomicBool = AtomicBool::new(false);
        static HOME: AtomicBool = AtomicBool::new(false);
        if !FIRST.swap(true, Ordering::Relaxed) {
            window.on_next_frame(|_, _| crate::perf::mark("first_frame"));
        }
        if self.route.is_home()
            && !self.page.shelves.is_empty()
            && !HOME.swap(true, Ordering::Relaxed)
        {
            window.on_next_frame(|_, _| crate::perf::mark("home_frame"));
        }
    }

    pub(in crate::app) fn sidebar_compact(&self, width: f32) -> bool {
        width < GUIDE_DRAWER_BELOW || self.sidebar_collapsed
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(ytm_perf)]
        self.mark_startup_frames(window);
        // While it slides, the player page is drawn above this view, over the page.
        let player_page = self.player_open
            && self.library.queue.current().is_some()
            && self.player_slide.is_none();
        let fullscreen = player_page && self.is_player_fullscreen(window);
        let viewport = window.viewport_size();
        let width: f32 = viewport.width.into();
        let height = if fullscreen {
            f32::from(viewport.height)
        } else {
            self.network.page_height(viewport.height.into())
        };
        // Scroll keys and scrollbars follow only what this frame draws, so the page hidden
        // under a full-window player page never scrolls.
        self.scroll_areas = Default::default();
        if player_page && width < MOBILE_BELOW {
            return self.player_page(width, 0., height, window, cx);
        }
        let sidebar_width = self.sidebar_width(width);
        let available = width - sidebar_width;
        let content = if player_page {
            let body = if fullscreen {
                height
            } else {
                height - player_bar_height(width, false) - HEADER_HEIGHT
            };
            self.player_page(width, sidebar_width, body, window, cx)
        } else {
            if self.route.is_podcast_show() {
                self.detail_list.retain_episode_focus(window);
            }
            self.content(width, available, window, cx)
        };
        div().size_full().flex().child(content).into_any_element()
    }
    /// The player page on its way up or down, until it settles into the content view.
    fn render_slide(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(slide) = self.player_slide else {
            return div().into_any_element();
        };
        let moving = slide.progress() < 1.;
        if moving {
            window.request_animation_frame();
        } else {
            // The content view takes over where the page settled. Notifying during the
            // draw would not redraw it, so this waits until the frame is done.
            let music = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = music.update(cx, |music, cx| {
                    if music.player_slide == Some(slide) {
                        music.player_slide = None;
                        cx.notify();
                    }
                });
            });
        }
        let viewport = window.viewport_size();
        let width: f32 = viewport.width.into();
        let height = self.network.page_height(viewport.height.into());
        let sidebar = self.sidebar_width(width);
        // Below 616px the page covers the whole window, player bar included.
        let body = if width < MOBILE_BELOW {
            height
        } else {
            height - player_bar_height(width, false) - HEADER_HEIGHT
        };
        let top = (1. - slide.openness()) * height;
        if slide.can_clip && top >= body && !window.is_a11y_active() {
            return div().into_any_element();
        }
        // The page underneath can stay cached for the whole slide. Keep its scroll
        // targets when the player is on its way out.
        let underneath = std::mem::take(&mut self.scroll_areas);
        // The web starts the page a full window height down, behind the player bar.
        let page = div()
            .absolute()
            .left_0()
            .top(px(top))
            .size_full()
            .flex()
            .child(self.player_page(width, sidebar, body, window, cx));
        if moving && !slide.can_clip {
            self.player_slide = Some(Slide {
                can_clip: true,
                ..slide
            });
        }
        if !slide.opening {
            self.scroll_areas = underneath;
        }
        div().size_full().relative().child(page).into_any_element()
    }

    #[cfg(target_os = "macos")]
    pub(in crate::app) fn track_window_buttons(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buttons = if window.is_fullscreen() {
            0.
        } else {
            WINDOW_BUTTONS_WIDTH
        };
        if self.window_buttons != buttons {
            self.window_buttons = buttons;
            cx.notify();
        }
    }

    pub(in crate::app) fn sidebar_width(&self, width: f32) -> f32 {
        if width < MINI_GUIDE_FROM {
            0.
        } else if self.sidebar_compact(width) {
            72.
        } else {
            240.
        }
    }

    pub(in crate::app) fn has_player_bar(&self, width: f32, fullscreen: bool) -> bool {
        // The narrow player page has its own controls. In full screen only the media remains.
        self.library.queue.current().is_some()
            && (fullscreen
                || width >= MOBILE_BELOW
                || !self.player_open
                || self.player_slide.is_some())
    }
}

/// Embeds `view` laid out at `style`, cached until it changes. While assistive technology
/// listens it is drawn afresh each frame instead, because GPUI leaves a reused view's
/// controls out of the accessibility tree.
fn embed(view: impl Into<AnyView>, style: StyleRefinement, window: &Window) -> AnyElement {
    let view = view.into();
    if !window.is_a11y_active() {
        return view.cached(style).into_any_element();
    }
    let mut frame = div().child(view);
    frame.style().refine(&style);
    frame.into_any_element()
}

pub(super) fn player_bar_height(width: f32, fullscreen_overlay: bool) -> f32 {
    let height = if width < 936. { 64. } else { 72. };
    height + if fullscreen_overlay { 16. } else { 0. }
}

/// Leave the video at full size as the controls come and go on X11 and Windows.
fn fullscreen_bar_cutout(
    viewport: Size<Pixels>,
    player: f32,
    banner: f32,
) -> Option<Bounds<Pixels>> {
    let height = px(player + banner);
    (height > px(0.)).then(|| {
        Bounds::new(
            point(px(0.), viewport.height - height),
            size(viewport.width, height),
        )
    })
}

impl Render for Music {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        if self.video_fullscreen != VideoFullscreen::Off {
            let (fullscreen_state, sync) = self.video_fullscreen.sync(
                self.player_open && self.library.queue.current().is_some(),
                window.is_fullscreen(),
                Instant::now(),
            );
            self.video_fullscreen = fullscreen_state;
            if sync.toggle_window {
                window.toggle_fullscreen();
            }
            if sync.request_frame {
                window.request_animation_frame();
            }
        }
        if self.video_error.is_none()
            && self
                .video
                .as_ref()
                .is_some_and(|video| video.status() == VideoStatus::Failed)
        {
            self.video_error = Some(video::VideoError::Surface(
                "Video is unavailable. Try again or switch to audio.".into(),
            ));
        }
        let page_open = self.player_open && self.library.queue.current().is_some();
        if page_open != self.player_page_shown {
            self.player_page_shown = page_open;
            self.player_slide = (self.library.queue.current().is_some()
                && !window.is_fullscreen()
                && !Slide::DURATION.is_zero()
                && !cx.reduce_motion())
            .then(|| {
                let from = self
                    .player_slide
                    .map_or(if page_open { 0. } else { 1. }, Slide::openness);
                Slide::new(page_open, from)
            });
        }
        let native_video = self.sync_video(cx);
        self.sync_screen_awake(window, cx);
        let transparent =
            native_video && self.player_slide.is_none() && crate::video::SHOWS_THROUGH_WINDOW;
        // The slide paints an opaque background. Changing the Wayland surface
        // to opaque as well leaves a black picture if the slide reverses
        // while the same video surface is still attached.
        let keep_surface =
            native_video && self.player_slide.is_some() || self.video_release.is_some();
        if !keep_surface && self.video_transparent != transparent {
            window.set_background_appearance(if transparent {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            });
            self.video_transparent = transparent;
        }
        // music.youtube.com titles its tab after the song only while it plays, not
        // while it loads, buffers or pauses.
        let playing_title = match (self.playback, self.library.queue.current()) {
            (
                Playback::Loaded {
                    paused: false,
                    buffering: false,
                },
                Some(track),
            ) => Some(track.title.as_str()),
            _ => None,
        };
        let title_matches = match playing_title {
            Some(title) => self.window_title.strip_suffix(" | YouTube Music") == Some(title),
            None => self.window_title == "YouTube Music",
        };
        if !title_matches {
            let title = match playing_title {
                Some(title) => format!("{title} | YouTube Music"),
                None => "YouTube Music".into(),
            };
            window.set_window_title(&title);
            self.window_title = title;
        }
        let width: f32 = window.viewport_size().width.into();
        let height: f32 = window.viewport_size().height.into();
        let mobile = width < MOBILE_BELOW;
        self.mobile_layout = mobile;
        let player_page = page_open && self.player_slide.is_none();
        let fullscreen_overlay = self.fullscreen_video_overlay(window);
        let fullscreen = player_page && self.is_player_fullscreen(window);
        let has_player = self.has_player_bar(width, fullscreen);
        if !fullscreen {
            self.player_page.pointer_out = false;
        }
        let (banner, banner_moving) = self.network.shown(Instant::now());
        if banner == 0. && !banner_moving && matches!(self.network, Network::BackOnline(_)) {
            self.network = Network::Online;
        }
        let banner_height = Network::HEIGHT * banner;
        let bar_height = player_bar_height(width, fullscreen_overlay);
        let opacity = self.fullscreen_controls_opacity(
            fullscreen && has_player,
            fullscreen_overlay,
            height - bar_height - banner_height,
            window,
            cx,
        );
        self.player_bar_shown = has_player && opacity > 0.;
        let player_height = if self.player_bar_shown {
            bar_height
        } else {
            0.
        };
        if fullscreen
            && !fullscreen_overlay
            && let Some(bounds) =
                fullscreen_bar_cutout(window.viewport_size(), player_height, banner_height)
        {
            self.player_page.video_covers.borrow_mut().push(bounds);
        }
        let page_height = self.network.page_height(height);
        let content_height = if fullscreen {
            height
        } else {
            (page_height - player_height).max(0.)
        };
        let hide_chrome = fullscreen || (player_page && mobile);
        let content = if hide_chrome {
            embed(
                self.content_view.clone(),
                StyleRefinement {
                    size: SizeRefinement {
                        width: Some(px(width).into()),
                        height: Some(px(content_height).into()),
                    },
                    flex_shrink: Some(0.),
                    ..Default::default()
                },
                window,
            )
        } else {
            let compact = self.sidebar_compact(width);
            let sidebar_width = self.sidebar_width(width);
            let body_width = (width - sidebar_width).max(0.);
            let body_height = (content_height - HEADER_HEIGHT).max(0.);
            let solid = self.header_solid();
            let (header_view, sidebar_view) = {
                let content = self.content_view.read(cx);
                (content.header_view.clone(), content.sidebar_view.clone())
            };
            let background = self.page_background(compact, width, height, window, cx);
            let header = div()
                .id(("header-cache", usize::from(solid)))
                .w(px(width))
                .h(px(HEADER_HEIGHT))
                .flex_shrink_0()
                .child(embed(
                    header_view,
                    StyleRefinement {
                        size: SizeRefinement {
                            width: Some(px(width).into()),
                            height: Some(px(HEADER_HEIGHT).into()),
                        },
                        flex_shrink: Some(0.),
                        ..Default::default()
                    },
                    window,
                ));
            let sidebar = (sidebar_width > 0.).then(|| {
                div()
                    .id(("sidebar-cache", usize::from(solid)))
                    .w(px(sidebar_width))
                    .h(px(body_height))
                    .flex_shrink_0()
                    .child(embed(
                        sidebar_view,
                        StyleRefinement {
                            size: SizeRefinement {
                                width: Some(px(sidebar_width).into()),
                                height: Some(px(body_height).into()),
                            },
                            flex_shrink: Some(0.),
                            ..Default::default()
                        },
                        window,
                    ))
            });
            let page = embed(
                self.content_view.clone(),
                StyleRefinement {
                    size: SizeRefinement {
                        width: Some(px(body_width).into()),
                        height: Some(px(body_height).into()),
                    },
                    flex_shrink: Some(0.),
                    ..Default::default()
                },
                window,
            );
            let rule = self.guide_rule(sidebar_width);
            let divider = self.header_divider();
            div()
                .w(px(width))
                .h(px(content_height))
                .flex_shrink_0()
                .relative()
                .flex()
                .flex_col()
                .children(background)
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .children(sidebar)
                        .child(page),
                )
                .children(rule)
                .children(divider)
                .into_any_element()
        };
        // The web's player page sits below the header and beside the guide, and slides
        // up from behind the player bar.
        // Below 616px it covers the whole window and slides over the player bar.
        let slide = self.player_slide.is_some().then(|| {
            let (top, left) = if mobile {
                (0., 0.)
            } else {
                (HEADER_HEIGHT, self.sidebar_width(width))
            };
            let bottom = if mobile { 0. } else { player_height };
            div()
                .absolute()
                .top(px(top))
                .left(px(left))
                .w(px(width - left))
                .h(px((page_height - bottom - top).max(0.)))
                .overflow_hidden()
                .child(self.player_slide_view.clone())
        });
        let (slide_under_bar, slide_over_bar) = if mobile { (None, slide) } else { (slide, None) };
        // The web darkens the bottom quarter of what fills the screen, behind the player bar.
        let bar_shade = (fullscreen_overlay && self.player_bar_shown).then(|| {
            div()
                .opacity(opacity)
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(relative(0.25))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(gpui::black().opacity(0.), 0.),
                    linear_color_stop(gpui::black().opacity(0.6), 1.),
                ))
        });
        // Like the web, the network banner lifts the player bar as it slides in.
        let player = self.player_bar_shown.then(|| {
            div()
                .when(fullscreen_overlay, |bar| bar.opacity(opacity))
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(banner_height))
                .child(embed(
                    self.player_bar.clone(),
                    StyleRefinement {
                        size: SizeRefinement {
                            width: Some(relative(1.).into()),
                            height: Some(px(player_height).into()),
                        },
                        flex_shrink: Some(0.),
                        ..Default::default()
                    },
                    window,
                ))
        });
        self.guide_drawer &= width < GUIDE_DRAWER_BELOW;
        let drawer = self.guide_drawer.then(|| self.guide_drawer(height, cx));
        let overlay = self.render_overlay(window, cx);
        // A previous save can finish while the next playlist dialog is already open.
        let playlist_dialog = matches!(
            self.overlay_kind(),
            Some(Overlay::PlaylistPicker { .. } | Overlay::PlaylistForm { .. })
        );
        self.cut_covers_from_video(window, cx);
        let live_page = self.overlay_kind().is_some_and(Overlay::leaves_page_live);
        let overlay = overlay.map(|overlay| {
            div()
                .id("overlay-focus")
                .track_focus(&self.overlay_focus)
                .tab_group()
                .tab_stop(false)
                .absolute()
                .inset_0()
                // Over a live page only scrolling is blocked; dialogs block everything.
                .when(live_page, |layer| {
                    layer.on_scroll(|_, _, cx| cx.stop_propagation())
                })
                // Clear of the header, where the layer taking focus would stop a press from
                // moving the window on macOS.
                .when(live_page && self.window_buttons > 0., |layer| {
                    layer.top(px(HEADER_HEIGHT))
                })
                .when(!live_page, |layer| layer.occlude())
                .child(overlay)
        });
        let overlay_bottom = player_height + banner_height;
        let selection = (!page_open && !fullscreen && !self.video_fullscreen.is_active())
            .then(|| self.selection_bar(overlay_bottom, width, cx))
            .flatten();
        #[cfg(all(test, unix))]
        let selection = selection.map(|bar| native_tests::render::observe_overlay_bounds(0, bar));
        let drag_view = cx.weak_entity();
        let autoplay_notice = self
            .autoplay_notice_open
            .then(|| self.autoplay_notice(overlay_bottom, width, cx));
        let stats = self.stats_open.then(|| {
            let page_origin = if hide_chrome {
                Point::default()
            } else {
                point(px(self.sidebar_width(width)), px(HEADER_HEIGHT))
            };
            self.stats_view
                .update(cx, |view, _| view.page_origin = page_origin);
            self.stats_view.clone()
        });
        let show_page_progress = self.page_loading() || self.page_progress.read(cx).is_active();
        let show_network_banner = banner > 0. || banner_moving;
        let show_scrollbars = !(fullscreen && self.overlay.is_none());
        div()
            .size_full()
            .relative()
            .when(!transparent, |view| view.bg(self.theme.bg))
            .text_color(self.theme.text)
            .text_size(px(14.))
            .line_height(relative(1.6))
            .font(roboto())
            .flex()
            .flex_col()
            .key_context("Music")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::capture_key_down))
            .on_key_down(cx.listener(Self::key_down))
            .capture_key_up(cx.listener(Self::capture_key_up))
            .capture_any_mouse_down(cx.listener(|view, _, _, _| {
                view.keyboard_in_use = false;
                view.focus_page = false;
                view.guide_scroll_origin = None;
                // A press whose release never reached the window ends here.
                view.drop_press();
            }))
            .capture_any_mouse_up(cx.listener(|view, _, window, cx| {
                view.reveal_fullscreen_controls(cx);
                Self::end_press(window, cx);
            }))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                view.guide_scroll_origin
                    .take_if(|origin| *origin != event.position);
                view.reconnect(cx);
            }))
            .child(touch::listener())
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, _| {
                        if fullscreen {
                            // On macOS window hover follows activation, even when the
                            // pointer has left for another display.
                            let exit_view = drag_view.clone();
                            window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture {
                                    let _ = exit_view.update(cx, |view, cx| {
                                        view.player_page.pointer_out = true;
                                        cx.notify();
                                    });
                                }
                            });
                        }
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            let dragging = event.pressed_button == Some(MouseButton::Left);
                            // Content paints over this canvas, so its links see the move first,
                            // even in menus and dialogs that cover the window.
                            if phase == DispatchPhase::Bubble {
                                let _ = drag_view
                                    .update(cx, |view, cx| view.pointer_moved(dragging, cx));
                            }
                            if phase == DispatchPhase::Capture && (fullscreen || dragging) {
                                let _ = drag_view.update(cx, |view, cx| {
                                    view.player_page.pointer_out = false;
                                    view.reveal_fullscreen_controls(cx);
                                    if dragging {
                                        view.drag_to(event.position, cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if view.search_open {
                        cx.defer_in(window, |view, window, cx| {
                            if view.search_open && !view.search.read(cx).has_focus(window, cx) {
                                view.search.update(cx, |search, cx| search.close(cx));
                                view.close_narrow_search(cx);
                            }
                        });
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(Self::mouse_history),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(Self::mouse_history),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.end_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    view.reveal_fullscreen_controls(cx);
                    view.end_drag(cx);
                    Self::end_press(window, cx);
                }),
            )
            .child(content)
            // The video page only paints around its picture inside content.
            // Cover the space below it while the bar slides over the banner.
            .when(transparent && show_network_banner && !fullscreen, |view| {
                view.child(div().flex_1().w_full().bg(self.theme.bg))
            })
            .when(show_page_progress, |view| {
                view.child(self.page_progress.clone())
            })
            .children(slide_under_bar)
            .children(bar_shade)
            .children(player)
            .children(slide_over_bar)
            .when(
                self.drag == Some(Drag::Queue) && self.player_page.press.is_none(),
                |view| view.child(self.dragged_row.clone()),
            )
            .when(show_network_banner, |view| {
                view.child(self.network_banner.clone())
            })
            .children(drawer)
            .children(selection)
            .children(autoplay_notice)
            .children(stats)
            .children(overlay)
            .when(!playlist_dialog, |view| view.child(self.toast_view.clone()))
            .when(show_scrollbars, |view| view.child(self.scrollbars.clone()))
    }
}

/// Whether YouTube Music could be reached at the last read, for the web's banner along
/// the bottom of the window.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Network {
    Online,
    Offline(Instant),
    BackOnline(Instant),
}

impl Network {
    /// The web moves the banner and the player bar with `max-height 0.5s` and `bottom 0.5s`.
    const SLIDE: Duration = Duration::from_millis(500);
    /// "Back Online" stays this long before it slides away.
    const BACK_ONLINE: Duration = Duration::from_millis(2500);
    pub(super) const HEIGHT: f32 = 28.;
    /// While offline, the app checks the connection this often, so "Back Online" shows
    /// within a few seconds of the connection returning.
    const RECHECK: Duration = Duration::from_secs(3);

    // Reserve the full strip once so the banner can slide without laying out
    // every list on every frame. Fullscreen media stays behind the controls.
    fn page_height(self, height: f32) -> f32 {
        let inset = if self == Self::Online {
            0.
        } else {
            Self::HEIGHT
        };
        (height - inset).max(0.)
    }

    /// How much of the banner shows, from 0 to 1, and whether it is still moving.
    pub(super) fn shown(self, now: Instant) -> (f32, bool) {
        let slid = |from: Instant| {
            let progress =
                now.saturating_duration_since(from).as_secs_f32() / Self::SLIDE.as_secs_f32();
            // CSS's default `ease`.
            (
                components::cubic_bezier(0.25, 0.1, 0.25, 1., progress.min(1.)),
                progress < 1.,
            )
        };
        match self {
            Self::Online => (0., false),
            Self::Offline(since) => slid(since),
            Self::BackOnline(at) => {
                let hide = at + Self::BACK_ONLINE;
                if now < hide {
                    (1., false)
                } else {
                    let (eased, moving) = slid(hide);
                    (1. - eased, moving)
                }
            }
        }
    }
}

impl Music {
    /// The web clears its banner when the connection returns. Reads here only happen when
    /// the user asks for something, so while offline one cheap read checks again, waiting
    /// on a timer in between.
    pub(super) fn recheck_network(&self, cx: &mut Context<Self>) -> Task<()> {
        // A request in progress is what makes the client notice, and close, a dead connection.
        cx.background_executor()
            .spawn(async { crate::catalog::warm_up() })
            .detach();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Network::RECHECK).await;
            loop {
                let next = cx.background_executor().timer(Network::RECHECK);
                let reachable = cx
                    .background_executor()
                    .spawn(async { crate::catalog::reachable() })
                    .await;
                if reachable {
                    let retrying = view.update(cx, |view, cx| {
                        view.back_online(cx);
                        matches!(view.network, Network::Offline(_))
                    });
                    if !matches!(retrying, Ok(true)) {
                        return;
                    }
                }
                next.await;
            }
        })
    }

    /// A successful connection check can precede recovery of the actual page.
    /// Let playback resume immediately, but keep the banner still until the page answers.
    pub(super) fn back_online(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.network, Network::Offline(_)) {
            return;
        }
        self.retry_after_outage(cx);
        if self.sync.page_reload.is_some() {
            return;
        }
        if self.sync.page_failed_offline() {
            let offline = self.sync.page_error.clone();
            self.reload_current_page(cx);
            if self.sync.page_reload.is_some() {
                // An automatic retry must not blank the page or hide its Retry button.
                self.sync.page_error = offline;
                return;
            }
        }
        self.network = Network::BackOnline(Instant::now());
        cx.notify();
    }

    /// Like the web, a banner along the bottom says when YouTube Music can't be reached.
    pub(super) fn connection_lost(&mut self, cx: &mut Context<Self>) {
        if matches!(self.network, Network::Offline(_)) {
            return;
        }
        self.network = Network::Offline(Instant::now());
        self.network_recheck = Some(self.recheck_network(cx));
        cx.notify();
    }

    /// Messages that only said YouTube could not be reached are out of date once it can
    /// be. A song the outage interrupted, or one from the rest of a playlist that could
    /// not load, goes on; a stopped player stays stopped. Either gets the details it missed.
    pub(super) fn retry_after_outage(&mut self, cx: &mut Context<Self>) {
        self.resume_after_outage(cx);
        self.load_current_details(cx);
        self.artwork.forget_failures();
        if self.error.as_deref().is_some_and(pages::only_offline) {
            self.error = None;
        }
        if self.notice.as_deref().is_some_and(pages::only_offline) {
            self.notice = None;
        }
        cx.notify();
    }
}

/// Draws the toast notification. It is its own view, so its slide animation and
/// dismissal redraw only the toast, not the page or chrome under it.
pub(super) struct ToastView {
    music: WeakEntity<Music>,
    had_toast: bool,
    _subscription: Subscription,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl ToastView {
    pub(super) fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&music, |view, music, cx| {
            let has_toast = music.read(cx).toast.is_some();
            if has_toast || view.had_toast {
                view.had_toast = has_toast;
                cx.notify();
            }
        });
        Self {
            music: music.downgrade(),
            had_toast: false,
            _subscription: subscription,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for ToastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(music) = self.music.upgrade() else {
            self.had_toast = false;
            return div().into_any_element();
        };
        if music.read(cx).toast.is_none() {
            self.had_toast = false;
            let _ = self.music.update(cx, |music, _| {
                music.set_video_cover_slot(VideoCoverSlot::Toast, None, window);
            });
            return div().into_any_element();
        }
        let music = music.read(cx);
        let Some(toast) = music.toast.as_ref() else {
            return div().into_any_element();
        };
        self.had_toast = true;
        let width: f32 = window.viewport_size().width.into();
        let player_height = if music.has_player_bar(width, music.is_player_fullscreen(window)) {
            player_bar_height(width, music.fullscreen_video_overlay(window))
        } else {
            0.
        };
        let (banner, _) = music.network.shown(Instant::now());
        let banner_height = Network::HEIGHT * banner;
        let element = toast
            .render(
                player_height + banner_height,
                width,
                music.theme,
                &self.music,
            )
            .into_any_element();
        #[cfg(all(test, unix))]
        return native_tests::render::observe_overlay_bounds(1, element);
        #[cfg(not(all(test, unix)))]
        element
    }
}

/// Draws the network banner. It is its own view, so its frames redraw only the
/// banner and the player bar it lifts, not the page.
pub(super) struct NetworkBanner {
    music: WeakEntity<Music>,
    wake: Option<(Instant, Task<()>)>,
    _subscription: Subscription,
}

impl NetworkBanner {
    pub(super) fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&music, |banner, music, cx| {
            if music.read(cx).network != Network::Online || banner.wake.is_some() {
                cx.notify();
            }
        });
        Self {
            music: music.downgrade(),
            wake: None,
            _subscription: subscription,
        }
    }
}

impl Render for NetworkBanner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(music) = self.music.upgrade() else {
            return div();
        };
        let network = music.read(cx).network;
        if network == Network::Online {
            self.wake = None;
            return div();
        }
        let now = Instant::now();
        let (shown, moving) = network.shown(now);
        // If the slide finished since Music laid out the page, give it one
        // last frame to reclaim the banner's space before the window idles.
        if moving || shown == 0. {
            self.wake = None;
            window.request_animation_frame();
        } else if let Network::BackOnline(at) = network {
            // Wake for the slide away without drawing every frame of the wait.
            let deadline = at + Network::BACK_ONLINE;
            if self.wake.as_ref().is_none_or(|(due, _)| *due != deadline) {
                let wait = deadline.saturating_duration_since(now);
                self.wake = Some((
                    deadline,
                    cx.spawn(async move |banner, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = banner.update(cx, |banner, cx| {
                            banner.wake = None;
                            cx.notify();
                        });
                    }),
                ));
            }
        } else {
            self.wake = None;
        }
        if shown == 0. {
            return div();
        }
        let (label, background) = match network {
            Network::BackOnline(_) => ("Back Online", rgb(0x2ba640)),
            _ => ("No internet connection", rgb(0x0f0f0f)),
        };
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(Network::HEIGHT * (shown - 1.)))
            .h(px(Network::HEIGHT))
            .py(px(4.))
            .bg(background)
            .text_color(gpui::white())
            .text_size(px(14.))
            .line_height(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .text_center()
            .child(label)
    }
}

/// The player page sliding up over the page, or back down, as it opens or closes.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Slide {
    start: Instant,
    opening: bool,
    /// The first layout on opening starts loading all the covers that will be visible.
    pub(super) can_clip: bool,
    /// How far open the page was at the start: partway when this slide reverses another.
    from: f32,
}

impl Slide {
    /// The web moves the page with `transform 0.3s`. Tests skip the slide.
    const DURATION: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 300 });

    pub(super) fn new(opening: bool, from: f32) -> Self {
        Self {
            start: Instant::now(),
            opening,
            can_clip: !opening,
            from,
        }
    }

    /// The elapsed fraction of the slide, reaching 1 when it settles.
    pub(super) fn progress(self) -> f32 {
        (self.start.elapsed().as_secs_f32() / Self::DURATION.as_secs_f32()).min(1.)
    }

    /// How far open the page is, with the web's `cubic-bezier(0.2, 0, 0.6, 1)` applied to
    /// the progress.
    pub(super) fn openness(self) -> f32 {
        self.openness_at(cubic_bezier(0.2, 0., 0.6, 1., self.progress()))
    }

    /// How far open the page is after an eased fraction of the slide.
    pub(super) fn openness_at(self, eased: f32) -> f32 {
        let to = if self.opening { 1. } else { 0. };
        self.from + (to - self.from) * eased
    }
}

/// Draws the player page during a slide. It is its own view so each frame of the
/// slide redraws only the player page, while the page under it stays cached.
pub(super) struct PlayerSlide {
    music: WeakEntity<Music>,
}

impl PlayerSlide {
    pub(super) fn new(music: WeakEntity<Music>) -> Self {
        Self { music }
    }
}

impl Render for PlayerSlide {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.music
            .update(cx, |music, cx| music.render_slide(window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

/// YouTube Music's page loading bar, a 2px line along the top of the window. It is
/// its own view, so each frame of it redraws only the bar, not the page under it.
pub(super) struct PageProgress {
    music: WeakEntity<Music>,
    run: Option<ProgressRun>,
    _subscription: Subscription,
}

impl PageProgress {
    pub(super) fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        // Music's changes start and finish the bar, which otherwise draws only its own frames.
        let subscription = cx.observe(&music, |progress, music, cx| {
            if progress.run.is_some() || music.read(cx).page_loading() {
                cx.notify();
            }
        });
        Self {
            music: music.downgrade(),
            run: None,
            _subscription: subscription,
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.run.is_some()
    }
}

#[derive(Clone, Copy)]
struct ProgressRun {
    start: Instant,
    done: Option<Instant>,
}

impl ProgressRun {
    /// The web adds 1% a frame at 60 frames a second, and waits at 80% for the page.
    const RATE: f32 = 0.6;
    const WAIT: f32 = 0.8;
    /// Once the page arrives, the web fills the bar with `transform 0.08s ease` and
    /// hides it soon after.
    const FILL: Duration = Duration::from_millis(80);
    const HIDE: Duration = Duration::from_millis(130);

    /// The bar's width as a fraction of the window's.
    fn width(self, now: Instant) -> f32 {
        let creep = |at: Instant| {
            (at.duration_since(self.start).as_secs_f32() * Self::RATE).min(Self::WAIT)
        };
        let Some(done) = self.done else {
            return creep(now);
        };
        let from = creep(done);
        let fill = now.duration_since(done).as_secs_f32() / Self::FILL.as_secs_f32();
        from + (1. - from) * fill.min(1.)
    }
}

impl Render for PageProgress {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(music) = self.music.upgrade() else {
            return div();
        };
        let music = music.read(cx);
        let loading = music.page_loading();
        if self.run.is_none() && !loading {
            return div();
        }
        let now = Instant::now();
        match &mut self.run {
            Some(run) if loading && run.done.is_some() => {
                *run = ProgressRun {
                    start: now,
                    done: None,
                }
            }
            Some(run) if !loading && run.done.is_none() => run.done = Some(now),
            None if loading => {
                self.run = Some(ProgressRun {
                    start: now,
                    done: None,
                })
            }
            _ => {}
        }
        let Some(run) = self.run else {
            return div();
        };
        if run
            .done
            .is_some_and(|done| now.duration_since(done) >= ProgressRun::HIDE)
        {
            self.run = None;
            return div();
        }
        // The web draws the bar under its header, which hides it once the header
        // turns solid, and over an expanded guide, where the header has its own background.
        if music.header_solid() {
            if run.done.is_some() {
                self.run = None;
            }
            return div();
        }
        let width = run.width(now);
        if run.done.is_some() || width < ProgressRun::WAIT {
            window.request_animation_frame();
        }
        let window_width: f32 = window.viewport_size().width.into();
        let left = if music.sidebar_compact(window_width) {
            0.
        } else {
            240.
        };
        div()
            .absolute()
            .top_0()
            .left(px(left))
            .right_0()
            .h(px(2.))
            .overflow_hidden()
            .bg(music.theme.bg)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(-left))
                    .h_full()
                    .w(px(window_width * width))
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(music.theme.accent, 0.8),
                        linear_color_stop(rgb(0xff2791), 1.),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ArtworkTargetContext, ArtworkTargets, Network, RESIZE_SETTLE_DELAY, ResizeDebounce,
        ResizeFollowUp, Slide, background_in_view, cubic_bezier, fullscreen_bar_cutout,
        page_contains_artwork, player_bar_height, resolve_artwork_targets,
    };
    use crate::catalog::{BrowseLink, Collection, Item, Page, Shelf, ShelfThumbnail, Track};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    #[test]
    fn artwork_targets_merge_accumulates_surface_flags() {
        let mut targets = ArtworkTargets::default();
        assert!(targets.is_empty());

        targets.merge(ArtworkTargets {
            content: true,
            ..ArtworkTargets::default()
        });
        assert!(!targets.is_empty());
        assert!(targets.content);
        assert!(!targets.header);
        assert!(!targets.player_bar);
        assert!(!targets.root);

        targets.merge(ArtworkTargets {
            player_bar: true,
            header: true,
            search: true,
            ..ArtworkTargets::default()
        });
        assert!(targets.content);
        assert!(targets.player_bar);
        assert!(targets.header);
        assert!(targets.search);
        assert!(!targets.root);
    }

    #[test]
    fn artwork_targets_skip_content_for_chrome_only_hits_and_keep_shared_page_urls() {
        let base = ArtworkTargetContext {
            is_wash: false,
            showing_player_page: false,
            search_route: false,
            player_slide: false,
            avatar: false,
            search: false,
            player_bar: false,
            page_background: false,
            overlay: false,
            content_displays: false,
        };

        // Chrome-only account avatar, search suggestion, or player bar thumbnail.
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                avatar: true,
                ..base
            }),
            ArtworkTargets {
                header: true,
                ..ArtworkTargets::default()
            }
        );
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                search: true,
                ..base
            }),
            ArtworkTargets {
                header: true,
                search: true,
                ..ArtworkTargets::default()
            }
        );
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                player_bar: true,
                ..base
            }),
            ArtworkTargets {
                player_bar: true,
                ..ArtworkTargets::default()
            }
        );

        // When the playing song's art also appears on the current page, content must update.
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                player_bar: true,
                content_displays: true,
                ..base
            }),
            ArtworkTargets {
                content: true,
                player_bar: true,
                ..ArtworkTargets::default()
            }
        );

        // When the player page is open, player bar art always updates content too.
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                showing_player_page: true,
                player_bar: true,
                ..base
            }),
            ArtworkTargets {
                content: true,
                player_bar: true,
                ..ArtworkTargets::default()
            }
        );

        // A scrolled-past collection wash redraws nothing; a visible wash redraws root.
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                is_wash: true,
                page_background: false,
                ..base
            }),
            ArtworkTargets::default()
        );
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                is_wash: true,
                page_background: true,
                ..base
            }),
            ArtworkTargets {
                root: true,
                ..ArtworkTargets::default()
            }
        );
        // Featured search cards draw washes inside content even without a page background wash.
        assert_eq!(
            resolve_artwork_targets(ArtworkTargetContext {
                is_wash: true,
                search_route: true,
                ..base
            }),
            ArtworkTargets {
                content: true,
                ..ArtworkTargets::default()
            }
        );
    }

    #[test]
    fn page_contains_artwork_checks_headers_shelves_and_card_badges() {
        let track: Track = serde_json::from_value(serde_json::json!({
            "id": "aaaaaaaaaaa",
            "title": "Song",
            "artist": "Artist",
            "thumbnail": "https://img/track"
        }))
        .unwrap();
        let mut collection: Collection = serde_json::from_value(serde_json::json!({
            "id": "VLPL1",
            "title": "Mix",
            "subtitle": "Playlist",
            "thumbnail": "https://img/collection"
        }))
        .unwrap();
        collection.details.thumbnail_corner = Some(Arc::new((
            "https://img/corner".into(),
            BrowseLink::new("UC1", "Creator"),
        )));
        let page = Page {
            shelves: vec![Shelf {
                thumbnail: Some(ShelfThumbnail {
                    url: "https://img/shelf-avatar".into(),
                    circle: true,
                }),
                items: vec![Item::from(track), Item::from(collection)],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(page_contains_artwork(&page, "https://img/track"));
        assert!(page_contains_artwork(&page, "https://img/collection"));
        assert!(page_contains_artwork(&page, "https://img/corner"));
        assert!(page_contains_artwork(&page, "https://img/shelf-avatar"));
        assert!(!page_contains_artwork(&page, "https://img/other"));
        assert!(background_in_view(0., 500., true));
        assert!(!background_in_view(-500., 500., true));
        assert!(background_in_view(-500., 0., false));
    }

    #[test]
    fn resize_debounce_settles_single_changes_immediately_and_coalesces_drag_bursts() {
        let mut debounce = ResizeDebounce::default();
        let t0 = Instant::now();
        assert_eq!(debounce.observe(Some(1000.), t0), ResizeFollowUp::None);
        assert_eq!(
            debounce.observe(Some(1000.2), t0 + Duration::from_millis(10)),
            ResizeFollowUp::None
        );
        // First discrete width change settles immediately on the next frame.
        assert_eq!(
            debounce.observe(Some(800.), t0 + Duration::from_millis(10)),
            ResizeFollowUp::Immediate
        );
        // Rapid drag-resize pixels within the settle window coalesce onto a trailing timer.
        assert_eq!(
            debounce.observe(Some(805.), t0 + Duration::from_millis(26)),
            ResizeFollowUp::Debounced
        );
        assert_eq!(
            debounce.observe(Some(810.), t0 + Duration::from_millis(42)),
            ResizeFollowUp::Debounced
        );
        // A later discrete change after the settle window settles immediately again.
        assert_eq!(
            debounce.observe(
                Some(1040.),
                t0 + Duration::from_millis(42) + RESIZE_SETTLE_DELAY
            ),
            ResizeFollowUp::Immediate
        );
        assert_eq!(
            debounce.observe(None, t0 + Duration::from_secs(1)),
            ResizeFollowUp::None
        );
    }

    #[test]
    fn native_video_leaves_room_only_for_visible_fullscreen_controls() {
        use gpui::{px, size};
        let viewport = size(px(1440.), px(900.));
        let bar = player_bar_height(1440., false);
        let cutout = fullscreen_bar_cutout(viewport, bar, Network::HEIGHT).unwrap();
        assert_eq!(cutout.top(), px(800.));
        assert_eq!(cutout.bottom(), viewport.height);
        assert_eq!(cutout.size.width, viewport.width);
        let banner = fullscreen_bar_cutout(viewport, 0., Network::HEIGHT).unwrap();
        assert_eq!(banner.top(), px(872.));
        assert!(fullscreen_bar_cutout(viewport, 0., 0.).is_none());
    }

    #[test]
    fn slide_easing_matches_chromium() {
        // Chromium's own values for the web player page's cubic-bezier(0.2, 0, 0.6, 1).
        for (x, y) in [
            (0.1, 0.0580),
            (0.25, 0.2461),
            (0.5, 0.6044),
            (0.75, 0.8863),
            (0.9, 0.9803),
        ] {
            let eased = cubic_bezier(0.2, 0., 0.6, 1., x);
            assert!((eased - y).abs() < 1e-3, "{x}: {eased} != {y}");
        }
    }

    #[test]
    fn a_reversed_slide_continues_from_where_it_was() {
        let opening = Slide::new(true, 0.);
        assert_eq!((opening.openness_at(0.), opening.openness_at(1.)), (0., 1.));
        let closing = Slide::new(false, opening.openness_at(0.4));
        assert_eq!(
            (closing.openness_at(0.), closing.openness_at(1.)),
            (0.4, 0.)
        );
    }

    #[test]
    fn back_online_stays_still_until_its_slide_out_starts() {
        use std::time::{Duration, Instant};

        let at = Instant::now();
        let banner = Network::BackOnline(at);
        assert_eq!(banner.shown(at), (1., false));
        assert_eq!(banner.shown(at + Duration::from_secs(1)), (1., false));
        assert_eq!(
            banner.shown(at + Network::BACK_ONLINE.saturating_sub(Duration::from_millis(1))),
            (1., false)
        );

        let (shown, moving) = banner.shown(at + Network::BACK_ONLINE + Duration::from_millis(100));
        assert!(moving);
        assert!(shown > 0. && shown < 1.);

        assert_eq!(
            banner.shown(at + Network::BACK_ONLINE + Network::SLIDE),
            (0., false)
        );
    }
}
