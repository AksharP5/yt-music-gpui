//! Keyboard scrolling, as a browser scrolls music.youtube.com: Page Up and Page Down move
//! most of a screen, Home and End reach either end, and the up and down arrows move a line.

use super::*;
use std::cell::RefCell;

pub(crate) fn keep_menu_focus(
    window: &Window,
    scroll: &ScrollHandle,
    height: Pixels,
    focused: impl FnOnce() -> Option<usize>,
) {
    keep_scroll_focus(window, scroll, Axis::Vertical, height, px(0.), focused);
}

/// GPUI's scroll_to_item uses the previous viewport on resize. Keep a visible
/// choice on screen without pulling a manually scrolled list back to it.
pub(in crate::app) fn keep_scroll_focus(
    window: &Window,
    scroll: &ScrollHandle,
    axis: Axis,
    length: Pixels,
    inset: Pixels,
    focused: impl FnOnce() -> Option<usize>,
) {
    let length = window.pixel_snap(length);
    let previous = scroll.bounds();
    let old_length = previous.size.along(axis);
    if length < old_length
        && let Some(item) = focused().and_then(|index| scroll.bounds_for_item(index))
    {
        let offset = scroll.offset();
        let end = (item.bottom_right() + offset - previous.origin).along(axis) + inset;
        if end > length && window.pixel_snap(end - old_length) <= px(0.) {
            scroll.set_offset(offset.apply_along(axis, |start| start + length - end));
        }
    }
}

/// Chrome's arrow-key step.
pub(in crate::app) const LINE: f32 = 40.;
/// Chrome pages by 87.5% of the viewport, so the lines at the edge stay in view.
const PAGE: f32 = 0.875;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Step {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl Step {
    pub(in crate::app) fn for_key(key: &str) -> Option<Self> {
        Some(match key {
            "up" => Self::LineUp,
            "down" => Self::LineDown,
            "pageup" => Self::PageUp,
            "pagedown" => Self::PageDown,
            "home" => Self::Top,
            "end" => Self::Bottom,
            _ => return None,
        })
    }

    /// How far a line or page step moves in a viewport this tall; negative moves up.
    fn distance(self, viewport: Pixels) -> Pixels {
        match self {
            Self::LineUp => px(-LINE),
            Self::LineDown => px(LINE),
            Self::PageUp => -viewport * PAGE,
            Self::PageDown => viewport * PAGE,
            Self::Top | Self::Bottom => px(0.),
        }
    }
}

/// What scroll keys can move, as drawn on the last frame.
#[derive(Default)]
pub(in crate::app) struct ScrollAreas {
    /// The page, or the player page's open tab.
    pub(in crate::app) page: Option<Scroller>,
    /// The page list has yet to measure rows at its new width.
    pub(in crate::app) page_resizing: bool,
    /// A stacked album or playlist header taller than the window, which scrolls on its own.
    pub(in crate::app) header: Option<Scroller>,
}

/// A vertical scroll area: a `list`, or a scrolling div or `uniform_list`.
#[derive(Clone)]
pub(in crate::app) enum Scroller {
    List(ListState),
    Div(ScrollHandle),
    /// The stacked player page, which scrolls its media and tabs away, then its open tab,
    /// so the two move as the web's single page scroll does.
    Stacked(ScrollHandle, Box<Scroller>),
}

impl From<&UniformListScrollHandle> for Scroller {
    fn from(handle: &UniformListScrollHandle) -> Self {
        Self::Div(handle.0.borrow().base_handle.clone())
    }
}

impl Scroller {
    fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Self::List(list) => list.viewport_bounds(),
            Self::Div(handle) | Self::Stacked(handle, _) => handle.bounds(),
        }
    }

    /// Moves at once, like the app's other programmatic scrolls. The next frame renders the
    /// rows now in view, which loads the next page just as the wheel does.
    pub(in crate::app) fn scroll(&self, step: Step) {
        match step {
            Step::Top => self.scroll_to_end(false),
            Step::Bottom => self.scroll_to_end(true),
            _ => self.scroll_lines(step.distance(self.bounds().size.height)),
        }
    }

    fn scroll_to_end(&self, bottom: bool) {
        match self {
            Self::Div(handle) => {
                let y = if bottom {
                    -handle.max_offset().y.max(px(0.))
                } else {
                    px(0.)
                };
                handle.set_offset(point(handle.offset().x, y));
            }
            Self::List(list) if bottom => list.scroll_to_end(),
            Self::List(list) => list.scroll_to(ListOffset::default()),
            Self::Stacked(page, tab) => {
                Self::Div(page.clone()).scroll_to_end(bottom);
                tab.scroll_to_end(bottom);
            }
        }
    }

    /// A line or page step, `distance` down (negative is up).
    fn scroll_lines(&self, distance: Pixels) {
        match self {
            Self::Div(handle) => move_div(handle, distance),
            Self::List(list) => scroll_list(list, distance),
            Self::Stacked(page, tab) => {
                let (page_move, tab_move) = split_stacked(page, tab, distance);
                move_div(page, page_move);
                if tab_move != px(0.) {
                    tab.scroll_lines(tab_move);
                }
            }
        }
    }
}

fn move_div(handle: &ScrollHandle, distance: Pixels) {
    let offset = handle.offset();
    let end = -handle.max_offset().y.max(px(0.));
    handle.set_offset(point(offset.x, (offset.y - distance).clamp(end, px(0.))));
}

/// Splits a move `distance` down between the stacked page and its open tab.
fn split_stacked(page: &ScrollHandle, tab: &Scroller, distance: Pixels) -> (Pixels, Pixels) {
    let page_max = page.max_offset().y.max(px(0.));
    split(-page.offset().y, page_max, tab.position().0, distance)
}

/// How one scroll over the stacked page and its tab moves each: down scrolls the page
/// until the tab fills it, then the tab; up scrolls the tab back to its top, then the
/// page. Takes the page's and tab's scroll positions and returns their moves.
fn split(page: Pixels, page_max: Pixels, tab: Pixels, distance: Pixels) -> (Pixels, Pixels) {
    if distance > px(0.) {
        let page_move = distance.min((page_max - page).max(px(0.)));
        return (page_move, distance - page_move);
    }
    let tab_move = distance.max(-tab);
    ((distance - tab_move).max(-page), tab_move)
}

/// Takes the wheel over the stacked player page before its scrollers do, which would
/// each move by the whole wheel step, and scrolls the page and its tab as one.
pub(in crate::app) fn stacked_wheel(
    scroller: Scroller,
    music: WeakEntity<Music>,
) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                // The page stays live under a More menu, which takes the wheel itself.
                let menu_open = music.upgrade().is_some_and(|music| {
                    let overlay = music.read(cx).overlay_kind();
                    overlay.is_some_and(Overlay::leaves_page_live)
                });
                if menu_open {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height());
                // Sideways moves belong to the tab strip and Related's carousels.
                if delta.y.abs() <= delta.x.abs() {
                    return;
                }
                let before = scroller.position();
                scroller.scroll_by_px(-delta.y);
                cx.stop_propagation();
                if scroller.position() != before {
                    notify(Surface::Page, &music, cx);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// GPUI's list counts a row it has not laid out as zero pixels tall, and lays out only the
/// rows in view plus its overdraw. Moving by pixels is exact while every row passed has been
/// laid out; otherwise the move would skip rows or barely move.
fn scroll_list(list: &ListState, distance: Pixels) {
    let count = list.item_count();
    if count == 0 {
        return;
    }
    let start = list.logical_scroll_top();
    list.scroll_by(distance);
    let end = list.logical_scroll_top();
    let (from, to) = if distance < px(0.) {
        (end, start)
    } else {
        (start, end)
    };
    // The list reports a row's bounds only from its top row down.
    list.scroll_to(from);
    if (from.item_ix..=to.item_ix.min(count - 1)).all(|row| list.bounds_for_item(row).is_some()) {
        list.scroll_to(end);
        return;
    }
    list.scroll_to(start);
    // Rows below come into view on the next frame, so a second step before then waits for
    // it. Rows above are sized like the ones in view.
    if distance < px(0.)
        && let Some(top) = estimate_scroll_up(list, start, -distance)
    {
        list.scroll_to(top);
    }
}

fn estimate_scroll_up(list: &ListState, start: ListOffset, distance: Pixels) -> Option<ListOffset> {
    let viewport = list.viewport_bounds();
    let mut rows = 0;
    let mut height = px(0.);
    for row in start.item_ix..list.item_count() {
        let Some(bounds) = list.bounds_for_item(row) else {
            break;
        };
        rows += 1;
        height += bounds.size.height;
        if bounds.bottom() >= viewport.bottom() {
            break;
        }
    }
    if rows == 0 || height <= px(0.) {
        return None;
    }
    Some(rows_above(start, distance, height / rows as f32))
}

/// The scroll position `distance` above `start` when each row above is `row` tall.
fn rows_above(start: ListOffset, distance: Pixels, row: Pixels) -> ListOffset {
    if distance <= start.offset_in_item {
        return ListOffset {
            item_ix: start.item_ix,
            offset_in_item: start.offset_in_item - distance,
        };
    }
    let above = distance - start.offset_in_item;
    let rows = (above / row).ceil() as usize;
    if rows > start.item_ix {
        return ListOffset::default();
    }
    ListOffset {
        item_ix: start.item_ix - rows,
        offset_in_item: row * rows as f32 - above,
    }
}

/// GPUI's list counts a row it has not laid out as zero pixels tall, so on its own a page
/// list would report only the rows laid out so far, and its scrollbar would grow and jump as
/// it scrolled. Use laid-out rows to estimate the rest.
#[derive(Default)]
pub(in crate::app) struct RowEstimate {
    wrapped_text: bool,
    stale: bool,
    width: Pixels,
    redraw_requested: bool,
}

impl RowEstimate {
    pub(in crate::app) fn for_wrapped_text() -> Self {
        Self {
            wrapped_text: true,
            ..Self::default()
        }
    }

    /// Rows were added, or the list was reset.
    pub(in crate::app) fn invalidate(&mut self) {
        self.stale = true;
        self.redraw_requested = false;
    }

    /// Sizes rows from the last frame's layout. GPUI forgets every size when the list's width
    /// changes, so this also runs on the frame after a resize.
    pub(in crate::app) fn apply(&mut self, list: &ListState, window: &Window) {
        let width = list.viewport_bounds().size.width;
        if !self.stale && self.width == width {
            return;
        }
        let top = list.logical_scroll_top().item_ix;
        let rows = (top..list.item_count())
            .map_while(|row| list.bounds_for_item(row))
            .map(|bounds| bounds.size.height);
        let height = if self.wrapped_text {
            // A single line can wrap many times. Sample all the lines already in view.
            let (sum, count) = rows.fold((px(0.), 0), |(sum, n), h| (sum + h, n + 1));
            (count > 0).then(|| sum / count as f32)
        } else {
            // Skip large headers at the start of a page of songs.
            rows.last()
        };
        let Some(height) = height else {
            // Nothing is laid out after a reset. The next frame sizes the rest from the rows this
            // one lays out. Without it nothing draws again until the first input, so a long wheel
            // would stop at the rows drawn so far.
            if !std::mem::replace(&mut self.redraw_requested, true) {
                window.request_animation_frame();
            }
            return;
        };
        // Keeps the size of every row already laid out, and hints the rest.
        list.clone().with_uniform_item_height(height);
        self.stale = false;
        self.width = width;
    }
}

// music.youtube.com's thumb, as Chrome on macOS draws it: #aaa, 7px wide and 2px in from the
// edge, with no track. As an overlay it shows while the area scrolls and fades out half a
// second later. Under the pointer it widens to 11px and stays.
const THUMB: f32 = 7.;
const THUMB_HOVERED: f32 = 11.;
/// The thumb's gap to the track's edge and to each of its ends.
const THUMB_INSET: f32 = 2.;
/// Chrome's shortest thumb, insets included.
const THUMB_MIN: f32 = 26.;
const THUMB_COLOR: u32 = 0xaaaaaa;
const HIDE_AFTER: Duration = Duration::from_millis(500);
const FADE: Duration = Duration::from_millis(250);
/// A click on the track pages by the visible height less this overlap...
const PAGE_OVERLAP: f32 = 20.;
/// ...and, held, pages on toward the pointer after this pause...
const REPEAT_DELAY: Duration = Duration::from_millis(250);
/// ...at this many pages a second.
const REPEAT_PAGES_PER_SECOND: f32 = 20.;

/// Whether thumbs stay shown wherever an area overflows. The web leaves its scrollbars to
/// the platform: macOS overlays them unless its settings, or a mouse without scroll
/// gestures, call for scrollers that are always shown, as they always are on Linux and
/// Windows.
pub(in crate::app) fn scrollbars_always_shown() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSScroller, NSScrollerStyle};
        MainThreadMarker::new()
            .is_some_and(|main| NSScroller::preferredScrollerStyle(main) == NSScrollerStyle::Legacy)
    }
    #[cfg(not(target_os = "macos"))]
    true
}

/// Which scroll area a scrollbar belongs to, so each keeps its own fade and drag.
#[derive(Clone, Copy)]
pub(in crate::app) enum Surface {
    Page,
    Guide,
    Dialog,
}

impl Surface {
    /// Whether something open over it takes its scrolling.
    fn covered(self, music: &Music) -> bool {
        match self {
            Self::Page => music.overlay.is_some() || music.guide_drawer,
            Self::Guide => music.overlay.is_some(),
            Self::Dialog => false,
        }
    }
}

struct ScrollbarArea {
    scroller: Scroller,
    /// The web scrolls a browse page with the whole document, so its thumb travels the
    /// window's full height, over the header and player bar.
    spans_window: bool,
    /// The page visit it scrolls, so landing on a page doesn't count as a scroll.
    visit: usize,
    /// The seek bar's strip, which a track spanning the window crosses. The seek bar keeps
    /// the pointer there, or its end would be out of reach wherever thumbs always show.
    seek: Option<Bounds<Pixels>>,
}

impl Scroller {
    /// How far the area has scrolled, and how far it can.
    fn position(&self) -> (Pixels, Pixels) {
        match self {
            Self::List(list) => (
                -list.scroll_px_offset_for_scrollbar().y,
                list.max_offset_for_scrollbar().y,
            ),
            Self::Div(handle) => (-handle.offset().y, handle.max_offset().y),
            Self::Stacked(page, tab) => {
                let (scrolled, max) = tab.position();
                (
                    scrolled - page.offset().y,
                    max + page.max_offset().y.max(px(0.)),
                )
            }
        }
    }

    fn scroll_to_px(&self, y: Pixels) {
        match self {
            Self::List(list) => list.set_offset_from_scrollbar(point(px(0.), -y)),
            Self::Div(handle) => handle.set_offset(point(handle.offset().x, -y)),
            Self::Stacked(page, tab) => {
                let page_max = page.max_offset().y.max(px(0.));
                page.set_offset(point(page.offset().x, -y.min(page_max)));
                tab.scroll_to_px((y - page_max).max(px(0.)));
            }
        }
    }

    fn scroll_by_px(&self, distance: Pixels) {
        let (offset, max) = self.position();
        match self {
            // The list's estimated rows make pixel moves land where the thumb says.
            Self::List(list) => list.scroll_by((offset + distance).clamp(px(0.), max) - offset),
            Self::Div(_) => self.scroll_to_px((offset + distance).clamp(px(0.), max)),
            Self::Stacked(page, tab) => {
                let (page_move, tab_move) = split_stacked(page, tab, distance);
                move_div(page, page_move);
                if tab_move != px(0.) {
                    tab.scroll_by_px(tab_move);
                }
            }
        }
    }

    fn list(&self) -> Option<&ListState> {
        match self {
            Self::List(list) => Some(list),
            Self::Div(_) => None,
            Self::Stacked(_, tab) => tab.list(),
        }
    }
}

enum Press {
    Thumb {
        grab: Pixels,
        list: Option<ListState>,
    },
    Track {
        pointer: Pixels,
        since: Instant,
        last_step: Instant,
    },
}

impl Drop for Press {
    fn drop(&mut self) {
        // Finish on the original list even if a different tab now occupies the pane.
        if let Self::Thumb {
            list: Some(list), ..
        } = self
        {
            list.scrollbar_drag_ended();
        }
    }
}

#[derive(Default)]
struct BarState {
    visit: usize,
    offset: Pixels,
    max: Pixels,
    /// When the area last scrolled.
    scrolled: Option<Instant>,
    hovered: bool,
    press: Option<Press>,
    wake: Option<(Instant, Task<()>)>,
    /// The pointer left the window, so its last position is stale.
    pointer_out: bool,
}

impl BarState {
    fn opacity(&self, now: Instant, always_shown: bool) -> f32 {
        if always_shown || self.hovered || self.press.is_some() {
            return 1.;
        }
        let Some(since) = self
            .scrolled
            .map(|scrolled| now.saturating_duration_since(scrolled))
        else {
            return 0.;
        };
        let fading = since.saturating_sub(HIDE_AFTER).as_secs_f32() / FADE.as_secs_f32();
        (1. - fading).clamp(0., 1.)
    }

    /// Starts the fade now, as Chrome does when the pointer leaves a shown scrollbar.
    fn release(&mut self, now: Instant) {
        self.hovered = false;
        self.scrolled = now.checked_sub(HIDE_AFTER);
    }
}

/// Where a shown thumb sits this frame.
struct Thumb {
    /// The strip the pointer can use: the widest thumb plus its insets, less the seek bar's.
    hitboxes: Vec<Hitbox>,
    track: Bounds<Pixels>,
    /// The thumb's travel, ends included, before the insets.
    top: Pixels,
    length: Pixels,
    max: Pixels,
    opacity: f32,
}

impl Thumb {
    fn hovered(hitboxes: &[Hitbox], window: &Window) -> bool {
        hitboxes.iter().any(|hitbox| hitbox.is_hovered(window))
    }

    fn contains_y(&self, y: Pixels) -> bool {
        (self.top..self.top + self.length).contains(&y)
    }
}

/// Where the thumb sits in a track `height` tall, from the track's top, and its length,
/// both before the insets.
fn thumb_extent(height: Pixels, offset: Pixels, max: Pixels) -> (Pixels, Pixels) {
    // The web's document is the visible height plus how far it scrolls.
    let length = (height * (height / (height + max)))
        .max(px(THUMB_MIN))
        .min(height);
    let top = (height - length) * (offset / max).clamp(0., 1.);
    (top, length)
}

/// Draws every scrollbar. A view of its own, so the frames that fade a thumb out redraw only
/// the thumbs, not the page.
pub(in crate::app) struct Scrollbars {
    music: WeakEntity<Music>,
    bars: [Rc<RefCell<BarState>>; 3],
}

impl Scrollbars {
    pub(in crate::app) fn cancel_press(&self) -> bool {
        self.bars
            .iter()
            .any(|bar| bar.borrow_mut().press.take().is_some())
    }

    pub(in crate::app) fn new(music: WeakEntity<Music>) -> Self {
        Self {
            music,
            bars: Default::default(),
        }
    }
}

impl Render for Scrollbars {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let always_shown = scrollbars_always_shown();
        div()
            .absolute()
            .inset_0()
            .children(
                [Surface::Page, Surface::Guide, Surface::Dialog].map(|surface| {
                    let state = self.bars[surface as usize].clone();
                    scrollbar(surface, state, always_shown, self.music.clone())
                }),
            )
            .children(
                [Surface::Page, Surface::Guide, Surface::Dialog].map(|surface| {
                    let music = self.music.clone();
                    touch::end_flings(Axis::Vertical, move |window, cx| {
                        let music = music.upgrade()?;
                        let music = music.read(cx);
                        if surface.covered(music) {
                            return None;
                        }
                        let scroller = music.scrollbar_area(surface, window)?.scroller;
                        let (offset, max) = scroller.position();
                        let bounds = scroller.bounds();
                        Some(touch::Extent {
                            bounds,
                            offset,
                            max,
                        })
                    })
                }),
            )
    }
}

fn scrollbar(
    surface: Surface,
    state: Rc<RefCell<BarState>>,
    always_shown: bool,
    music: WeakEntity<Music>,
) -> impl IntoElement {
    let paint_state = state.clone();
    let source = music.clone();
    canvas(
        move |_, window, cx| {
            let source = source.upgrade()?;
            let music = source.read(cx);
            let mut bar = state.borrow_mut();
            let Some(ScrollbarArea {
                scroller,
                spans_window,
                visit,
                seek,
            }) = music.scrollbar_area(surface, window)
            else {
                bar.press = None;
                return None;
            };
            if visit != bar.visit
                || (matches!(bar.press, Some(Press::Thumb { list: Some(_), .. }))
                    && !scroller
                        .list()
                        .is_some_and(ListState::is_scrollbar_dragging))
            {
                bar.press = None;
            }
            let covered = surface.covered(music);
            let now = Instant::now();
            // During a resize GPUI counts only the rows it just drew. Keep the
            // thumb in place until the rest of this list has height estimates.
            let (offset, max) =
                if spans_window && visit == bar.visit && music.scroll_areas.page_resizing {
                    (bar.offset, bar.max)
                } else {
                    scroller.position()
                };
            // A scroll shows the thumb. A new page, or more rows arriving, doesn't.
            if offset != bar.offset && max == bar.max && visit == bar.visit {
                bar.scrolled = Some(now);
            }
            bar.visit = visit;
            bar.offset = offset;
            bar.max = max;
            let viewport = scroller.bounds();
            let track = if spans_window {
                Bounds::new(point(px(0.), px(0.)), window.viewport_size())
            } else {
                viewport
            };
            let height = track.size.height;
            let opacity = bar.opacity(now, always_shown);
            if covered || max <= px(0.) || viewport.size.height <= px(0.) || opacity == 0. {
                bar.hovered = false;
                bar.press = None;
                return None;
            }
            let (top, length) = thumb_extent(height, offset, max);
            let top = track.top() + top;
            let width = px(THUMB_HOVERED + 2. * THUMB_INSET);
            let strip = Bounds::new(
                point(track.right() - width, track.top()),
                size(width, height),
            );
            let strips = match seek {
                Some(seek) if seek.intersects(&strip) => vec![
                    Bounds::from_corners(strip.origin, point(strip.right(), seek.top())),
                    Bounds::from_corners(point(strip.left(), seek.bottom()), strip.bottom_right()),
                ],
                _ => vec![strip],
            };
            let strips: Vec<_> = strips
                .into_iter()
                .filter(|strip| strip.size.height > px(0.))
                .collect();
            // A thumb that appears under a resting pointer is hovered at once.
            let mouse = window.mouse_position();
            bar.hovered |= !bar.pointer_out && strips.iter().any(|strip| strip.contains(&mouse));
            let thumb = Thumb {
                hitboxes: strips
                    .into_iter()
                    .map(|strip| {
                        window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll)
                    })
                    .collect(),
                track,
                top,
                length,
                max,
                opacity,
            };
            Some((scroller, thumb))
        },
        move |_, thumb, window, cx| {
            let state = paint_state;
            let view = window.current_view();
            let exit_state = state.clone();
            window.on_mouse_event(move |_: &MouseExitEvent, _, _, cx| {
                let mut bar = exit_state.borrow_mut();
                bar.pointer_out = true;
                if bar.hovered && bar.press.is_none() {
                    bar.release(Instant::now());
                    cx.notify(view);
                }
            });
            let Some((scroller, thumb)) = thumb else {
                let back_state = state.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, _, _, _| {
                    back_state.borrow_mut().pointer_out = false;
                });
                return;
            };
            let now = Instant::now();
            {
                let mut bar = state.borrow_mut();
                let width = if bar.hovered || bar.press.is_some() {
                    THUMB_HOVERED
                } else {
                    THUMB
                };
                let bounds = Bounds::new(
                    point(
                        thumb.track.right() - px(THUMB_INSET + width),
                        thumb.top + px(THUMB_INSET),
                    ),
                    size(px(width), thumb.length - px(2. * THUMB_INSET)),
                );
                window.paint_quad(
                    fill(bounds, Hsla::from(rgb(THUMB_COLOR)).opacity(thumb.opacity))
                        .corner_radii(px(width / 2.)),
                );

                if let Some(Press::Track {
                    pointer,
                    since,
                    last_step,
                }) = bar.press
                {
                    // Held on the track, it pages on until the thumb reaches the pointer.
                    if now.saturating_duration_since(since) >= REPEAT_DELAY
                        && !thumb.contains_y(pointer)
                    {
                        let page = thumb.track.size.height - px(PAGE_OVERLAP);
                        let step = page
                            * REPEAT_PAGES_PER_SECOND
                            * now.saturating_duration_since(last_step).as_secs_f32();
                        scroller.scroll_by_px(if pointer < thumb.top { -step } else { step });
                        notify(surface, &music, cx);
                    }
                    bar.press = Some(Press::Track {
                        pointer,
                        since,
                        last_step: now,
                    });
                    window.request_animation_frame();
                } else if !always_shown && !bar.hovered && bar.press.is_none() {
                    let hide = bar.scrolled.map(|scrolled| scrolled + HIDE_AFTER);
                    match hide {
                        // Wakes once to start the fade, instead of drawing every frame.
                        Some(hide) if hide > now => {
                            if bar.wake.as_ref().is_none_or(|(at, _)| *at != hide) {
                                let timer = cx.background_executor().timer(hide - now);
                                let task = cx.spawn(async move |cx| {
                                    timer.await;
                                    cx.update(|cx| cx.notify(view));
                                });
                                bar.wake = Some((hide, task));
                            }
                        }
                        _ => window.request_animation_frame(),
                    }
                }
            }

            let hitboxes = thumb.hitboxes.clone();
            let move_state = state.clone();
            let move_scroller = scroller.clone();
            let move_music = music.clone();
            let track = thumb.track;
            let length = thumb.length;
            let max = thumb.max;
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let mut bar = move_state.borrow_mut();
                bar.pointer_out = false;
                if event.pressed_button != Some(MouseButton::Left) && bar.press.take().is_some() {
                    notify(surface, &move_music, cx);
                }
                match bar.press {
                    Some(Press::Thumb { grab, .. }) => {
                        // The thumb follows the pointer 1:1, and the page follows the thumb.
                        let travel = track.size.height - length;
                        if travel <= px(0.) {
                            return;
                        }
                        let moved = (event.position.y - grab - track.top()) / travel;
                        if moved >= 1. {
                            // Row measurements can outgrow the height captured at drag start.
                            move_scroller.scroll_to_end(true);
                        } else {
                            move_scroller.scroll_to_px(moved.max(0.) * max);
                        }
                        notify(surface, &move_music, cx);
                    }
                    Some(Press::Track {
                        since, last_step, ..
                    }) => {
                        bar.press = Some(Press::Track {
                            pointer: event.position.y,
                            since,
                            last_step,
                        });
                    }
                    None => {
                        let hovered = Thumb::hovered(&hitboxes, window);
                        if hovered != bar.hovered {
                            if hovered {
                                bar.hovered = true;
                            } else {
                                bar.release(Instant::now());
                            }
                            cx.notify(view);
                        }
                    }
                }
            });

            let up_hitboxes = thumb.hitboxes.clone();
            let down_state = state.clone();
            let down_scroller = scroller.clone();
            let down_music = music.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !Thumb::hovered(&thumb.hitboxes, window)
                {
                    return;
                }
                cx.stop_propagation();
                let y = event.position.y;
                let now = Instant::now();
                let mut bar = down_state.borrow_mut();
                bar.hovered = true;
                if thumb.contains_y(y) {
                    let list = down_scroller.list().cloned();
                    if let Some(list) = &list {
                        list.scrollbar_drag_started();
                    }
                    bar.press = Some(Press::Thumb {
                        grab: y - thumb.top,
                        list,
                    });
                } else {
                    let page = thumb.track.size.height - px(PAGE_OVERLAP);
                    down_scroller.scroll_by_px(if y < thumb.top { -page } else { page });
                    bar.press = Some(Press::Track {
                        pointer: y,
                        since: now,
                        last_step: now,
                    });
                    notify(surface, &down_music, cx);
                }
                cx.notify(view);
            });

            let up_state = state;
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let mut bar = up_state.borrow_mut();
                let Some(press) = bar.press.take() else {
                    return;
                };
                if matches!(press, Press::Thumb { list: Some(_), .. }) {
                    notify(surface, &music, cx);
                }
                let now = Instant::now();
                bar.scrolled = Some(now);
                bar.hovered = Thumb::hovered(&up_hitboxes, window);
                cx.notify(view);
            });
        },
    )
    .absolute()
    .size_full()
}

/// Redraws only the view owning the scrolled surface, keeping sibling cached views warm.
fn notify(surface: Surface, music: &WeakEntity<Music>, cx: &mut App) {
    let Some(music) = music.upgrade() else {
        return;
    };
    match surface {
        Surface::Page => {
            let content = music.read(cx).content_view.entity_id();
            cx.notify(content);
        }
        Surface::Guide => {
            let view = music.read(cx);
            if view.guide_drawer {
                cx.notify(music.entity_id());
            } else {
                let sidebar = view.content_view.read(cx).sidebar_view.entity_id();
                cx.notify(sidebar);
            }
        }
        Surface::Dialog => cx.notify(music.entity_id()),
    }
}

impl Music {
    /// The area a scroll key moves: an open dialog's body; the guide while one of its
    /// playlists has focus; with no control focused, the guide or a scrolling album header
    /// under the pointer; otherwise the page, or the player page's open tab.
    fn scroll_target(&mut self, window: &Window, cx: &App) -> Option<(Surface, Scroller)> {
        if self.overlay.is_some() {
            return self
                .dialog_scroller()
                .map(|scroller| (Surface::Dialog, scroller));
        }
        let guide = Scroller::from(&self.sidebar_scroll);
        let control_focused = window
            .focused(cx)
            .is_some_and(|focused| focused != self.focus);
        let guide_shown = self.guide_shown(window);
        if guide_shown && self.sidebar_focus.focused(window).is_some() {
            self.guide_scroll_origin = Some(window.mouse_position());
        } else if !guide_shown || control_focused {
            self.guide_scroll_origin = None;
        }
        if self.guide_drawer || self.guide_scroll_origin.is_some() {
            return Some((Surface::Guide, guide));
        }
        let page = self.scroll_areas.page.clone();
        if control_focused {
            return page.map(|scroller| (Surface::Page, scroller));
        }
        let pointer = window.mouse_position();
        guide_shown
            .then_some((Surface::Guide, guide))
            .into_iter()
            .chain(
                self.scroll_areas
                    .header
                    .clone()
                    .map(|scroller| (Surface::Page, scroller)),
            )
            .find(|(_, area)| area.bounds().contains(&pointer))
            .or_else(|| page.map(|scroller| (Surface::Page, scroller)))
    }

    /// A dialog's scrolling body. Menus move between their items, and text fields keep the keys.
    fn dialog_scroller(&self) -> Option<Scroller> {
        match self.overlay_kind()? {
            Overlay::PlaylistPicker { .. } => Some(Scroller::from(&self.picker_scroll)),
            Overlay::Settings if self.settings_list_only() => None,
            Overlay::Help
            | Overlay::Settings
            | Overlay::SongText { .. }
            | Overlay::Description { .. }
            | Overlay::Chapters(_)
            | Overlay::CaptionTracks
            | Overlay::NoKeyring(_) => Some(Scroller::Div(self.overlay_scroll.clone())),
            _ => None,
        }
    }

    /// Whether the guide stands beside the page, rather than collapsed to its rail.
    fn guide_shown(&self, window: &Window) -> bool {
        !self.sidebar_compact(f32::from(window.viewport_size().width))
            && !self.is_player_fullscreen(window)
    }

    /// The cached content publishes the visible tab's scroller during prepaint, after layout.
    fn scrollbar_area(&self, surface: Surface, window: &Window) -> Option<ScrollbarArea> {
        let scroller = match surface {
            Surface::Page => self.scroll_areas.page.clone()?,
            Surface::Guide if self.guide_drawer || self.guide_shown(window) => {
                Scroller::from(&self.sidebar_scroll)
            }
            Surface::Guide => return None,
            Surface::Dialog => match self.scrollable_menu() {
                Some((menu, _)) => Scroller::Div(menu.clone()),
                None => self.dialog_scroller()?,
            },
        };
        let page = matches!(surface, Surface::Page);
        let spans_window = page && !(self.player_open && self.library.queue.current().is_some());
        Some(ScrollbarArea {
            scroller,
            spans_window,
            visit: if page { self.list_id } else { 0 },
            // The phone-width bar has no seek strip, so the last one measured is stale there.
            seek: (spans_window
                && self.library.queue.current().is_some()
                && f32::from(window.viewport_size().width) >= MOBILE_BELOW)
                .then(|| self.seek_bounds.get()),
        })
    }

    fn notify_scroll(&self, surface: Surface, cx: &mut Context<Self>) {
        match surface {
            Surface::Page => self.content_view.update(cx, |_, cx| cx.notify()),
            Surface::Guide if !self.guide_drawer => {
                let sidebar = self.content_view.read(cx).sidebar_view.clone();
                sidebar.update(cx, |_, cx| cx.notify());
            }
            Surface::Guide | Surface::Dialog => cx.notify(),
        }
    }

    /// Scrolls for an unmodified scroll key, returning whether it was one.
    pub(in crate::app) fn scroll_by_key(
        &mut self,
        key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(step) = Step::for_key(key) else {
            return false;
        };
        if let Some((surface, scroller)) = self.scroll_target(window, cx) {
            let was_solid = self.header_solid();
            scroller.scroll(step);
            if self.header_solid() != was_solid {
                cx.notify();
            } else {
                self.notify_scroll(surface, cx);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BarState, FADE, HIDE_AFTER, Instant, ListOffset, Step, THUMB_INSET, px, rows_above, split,
        thumb_extent,
    };

    /// The stacked player page and its tab scroll as the web's one page: the media and tabs
    /// leave before the queue moves, and come back only once the queue is at its top.
    #[test]
    fn the_stacked_page_scrolls_away_before_its_tab_and_back_after_it() {
        let split = |page: f32, tab: f32, distance: f32| {
            let (page, tab) = split(px(page), px(200.), px(tab), px(distance));
            (f32::from(page), f32::from(tab))
        };
        assert_eq!(split(0., 0., 150.), (150., 0.));
        assert_eq!(split(150., 0., 100.), (50., 50.));
        assert_eq!(split(200., 30., -100.), (-70., -30.));
        assert_eq!(split(20., 0., -100.), (-20., 0.));
    }

    #[test]
    fn always_shown_thumbs_stay_without_a_scroll_while_overlays_fade_after_one() {
        let now = Instant::now();
        let idle = BarState::default();
        assert_eq!(
            idle.opacity(now, false),
            0.,
            "an overlay waits for a scroll"
        );
        assert_eq!(
            idle.opacity(now, true),
            1.,
            "a mouse can grab it before scrolling"
        );

        let scrolled = BarState {
            scrolled: now.checked_sub(HIDE_AFTER + FADE),
            ..BarState::default()
        };
        assert_eq!(scrolled.opacity(now, false), 0.);
        assert_eq!(scrolled.opacity(now, true), 1.);
    }

    #[test]
    fn page_up_through_rows_not_yet_laid_out_moves_by_whole_rows_of_the_visible_height() {
        let start = ListOffset {
            item_ix: 40,
            offset_in_item: px(20.),
        };
        let up = |distance: f32| {
            let top = rows_above(start, px(distance), px(56.));
            (top.item_ix, f32::from(top.offset_in_item))
        };
        // Within the top row, it only moves inside that row.
        assert_eq!(up(15.), (40, 5.));
        // 720px is the top row's 20px plus 12.5 rows of 56px, so it lands 28px into row 27.
        assert_eq!(up(720.), (27, 28.));
        // Near the top it stops at the first row instead of wrapping.
        assert_eq!(up(5000.), (0, 0.));
    }

    #[test]
    fn thumb_matches_chrome_on_a_playlist_page() {
        // Painted thumb top and length, as measured on music.youtube.com in Chrome on macOS
        // (to the half pixel a 2x screenshot resolves): a 704px window over a 7,858px
        // playlist page, then the same page grown to 61,367px.
        let assert_painted = |document: f32, scrolled: f32, top: f32, length: f32| {
            let (start, extent) = thumb_extent(px(704.), px(scrolled), px(document - 704.));
            let painted_top = f32::from(start) + THUMB_INSET;
            let painted_length = f32::from(extent) - 2. * THUMB_INSET;
            assert!(
                (painted_top - top).abs() <= 0.5 && (painted_length - length).abs() <= 0.5,
                "{document}px page scrolled {scrolled}px: {painted_top}, {painted_length}"
            );
        };
        assert_painted(7858., 400., 37.5, 59.);
        assert_painted(7858., 5400., 485.5, 59.);
        // Long pages stop at Chrome's shortest thumb instead of shrinking to a sliver.
        assert_painted(61367., 1010., 13., 22.);
        assert_painted(61367., 20010., 225.5, 22.);
    }

    #[test]
    fn scroll_keys_page_by_most_of_the_viewport_and_step_by_a_line() {
        assert_eq!(Step::for_key("space"), None, "Space plays or pauses");
        assert_eq!(
            Step::for_key("pagedown").unwrap().distance(px(800.)),
            px(700.)
        );
        assert_eq!(
            Step::for_key("pageup").unwrap().distance(px(800.)),
            px(-700.)
        );
        assert_eq!(Step::for_key("down").unwrap().distance(px(800.)), px(40.));
        assert_eq!(Step::for_key("up").unwrap().distance(px(800.)), px(-40.));
    }
}
