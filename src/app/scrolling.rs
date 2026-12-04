//! Keyboard scrolling, as a browser scrolls music.youtube.com: Page Up and Page Down move
//! most of a screen, Home and End reach either end, and the up and down arrows move a line.

use super::*;

/// Chrome's arrow-key step.
const LINE: f32 = 40.;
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
    /// A stacked album or playlist header taller than the window, which scrolls on its own.
    pub(in crate::app) header: Option<Scroller>,
}

/// A vertical scroll area: a `list`, or a scrolling div or `uniform_list`.
#[derive(Clone)]
pub(in crate::app) enum Scroller {
    List(ListState),
    Div(ScrollHandle),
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
            Self::Div(handle) => handle.bounds(),
        }
    }

    /// Moves at once, like the app's other programmatic scrolls. The next frame renders the
    /// rows now in view, which loads the next page just as the wheel does.
    pub(in crate::app) fn scroll(&self, step: Step) {
        let distance = step.distance(self.bounds().size.height);
        match self {
            Self::Div(handle) => {
                let offset = handle.offset();
                let end = -handle.max_offset().y.max(px(0.));
                let y = match step {
                    Step::Top => px(0.),
                    Step::Bottom => end,
                    _ => (offset.y - distance).clamp(end, px(0.)),
                };
                handle.set_offset(point(offset.x, y));
            }
            Self::List(list) => match step {
                Step::Top => list.scroll_to(ListOffset::default()),
                Step::Bottom => list.scroll_to_end(),
                _ => scroll_list(list, distance),
            },
        }
    }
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

impl Music {
    /// The area a scroll key moves: an open dialog's body; the guide while one of its
    /// playlists has focus; with no control focused, the guide or a scrolling album header
    /// under the pointer; otherwise the page, or the player page's open tab.
    fn scroll_target(&mut self, window: &Window, cx: &App) -> Option<Scroller> {
        if let Some(overlay) = &self.overlay {
            // Menus move between their items, and text fields keep the keys.
            return match overlay {
                Overlay::PlaylistPicker { .. } => Some(Scroller::from(&self.picker_scroll)),
                Overlay::Help
                | Overlay::Settings
                | Overlay::SongText { .. }
                | Overlay::Description { .. }
                | Overlay::Chapters(_)
                | Overlay::AlreadyAdded { .. }
                | Overlay::DeletePlaylist { .. }
                | Overlay::NoKeyring(_) => Some(Scroller::Div(self.overlay_scroll.clone())),
                _ => None,
            };
        }
        let guide = Scroller::from(&self.sidebar_scroll);
        let control_focused = window
            .focused(cx)
            .is_some_and(|focused| focused != self.focus);
        self.guide_takes_scroll_keys = self.sidebar_focus.focused(window).is_some()
            || (self.guide_takes_scroll_keys && !control_focused);
        if self.guide_drawer || self.guide_takes_scroll_keys {
            return Some(guide);
        }
        let page = self.scroll_areas.page.clone();
        if control_focused {
            return page;
        }
        let guide_shown = !self.sidebar_compact(f32::from(window.viewport_size().width))
            && !(self.player_open && self.library.video && window.is_fullscreen());
        let pointer = window.mouse_position();
        guide_shown
            .then_some(guide)
            .into_iter()
            .chain(self.scroll_areas.header.clone())
            .find(|area| area.bounds().contains(&pointer))
            .or(page)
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
        if let Some(scroller) = self.scroll_target(window, cx) {
            scroller.scroll(step);
            cx.notify();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ListOffset, Step, px, rows_above};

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
