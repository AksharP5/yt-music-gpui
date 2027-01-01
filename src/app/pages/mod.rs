//! Page layout, list state, and dispatch to the page-specific renderers.

pub(in crate::app) mod artist;
pub(in crate::app) mod collection;
pub(in crate::app) mod home;
pub(in crate::app) mod items;
pub(in crate::app) mod library;
mod playlist_order;
pub(in crate::app) mod search;
pub(in crate::app) mod shelves;

pub(in crate::app) use collection::PlaylistFind;

use super::*;

const OFFLINE_SUMMARY: &str =
    "Could not connect to YouTube Music. Check your connection and try again.";

pub(super) const DETAILS_UNAVAILABLE: &str = "Playback details are unavailable: ";

/// Whether a message says nothing more than that YouTube could not be reached. The
/// offline page and the connection's return cover it; a failed action that happens to
/// have a connection error behind it keeps its own message.
pub(super) fn only_offline(message: &str) -> bool {
    let message = message.strip_prefix(DETAILS_UNAVAILABLE).unwrap_or(message);
    [OFFLINE_SUMMARY, crate::player::CONNECTION_FAILED].contains(&message)
}

/// Whether an error means YouTube Music could not be reached at all.
pub(crate) fn is_offline(error: &str) -> bool {
    [
        "error sending request",
        "dns error",
        "Connection refused",
        "operation timed out",
        "network is unreachable",
    ]
    .iter()
    .any(|cause| error.contains(cause))
}

pub(super) fn error_summary(error: &str) -> String {
    if is_offline(error) {
        return OFFLINE_SUMMARY.into();
    }
    let message = error.lines().next().unwrap_or("Could not load music");
    let message = message.split(": ").next().unwrap_or(message);
    let mut summary: String = message.chars().take(160).collect();
    if message.chars().count() > 160 {
        summary.push('…');
    }
    summary
}

pub(super) fn error_message(error: &str, theme: Theme) -> Stateful<Div> {
    error_with_details(error_summary(error), error, theme)
}

fn error_with_details(
    summary: impl Into<SharedString>,
    detail: &str,
    theme: Theme,
) -> Stateful<Div> {
    let summary = summary.into();
    let detail = SharedString::from(detail.to_owned());
    div()
        .id("error-message")
        .role(Role::Alert)
        .aria_label(summary.clone())
        .announced(Live::Assertive)
        .min_w_0()
        .whitespace_normal()
        .child(summary)
        .anchored_tooltip(move |anchor| ErrorDetails {
            text: detail.clone(),
            theme,
            anchor,
        })
}

pub(super) fn error_banner(
    message: Stateful<Div>,
    retry: Option<Stateful<Div>>,
    close: Stateful<Div>,
) -> Div {
    div()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(16.))
        .text_color(rgb(0xf1a6ae))
        .text_size(px(14.))
        .child(message.flex_1())
        .children(retry)
        .child(close.flex_shrink_0())
}

struct ErrorDetails {
    text: SharedString,
    theme: Theme,
    anchor: HintAnchor,
}

impl Render for ErrorDetails {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        HintPlacement::new(
            &self.anchor,
            window,
            div()
                .p(px(12.))
                .max_h(px(280.))
                .overflow_hidden()
                .bg(self.theme.raised)
                .text_color(self.theme.text)
                .text_size(px(12.))
                .whitespace_normal()
                .child(self.text.clone()),
        )
    }
}

pub(in crate::app) enum GuestRows {
    Likes(Arc<Vec<Arc<Track>>>),
    Saved(Vec<Arc<Collection>>),
}

/// Local rows share the library's items. Catalog rows index the page's shelves.
#[derive(Default)]
pub(in crate::app) struct Rows {
    guest: Option<GuestRows>,
    /// The row number of each shelf's first item, for the shelves numbered so far.
    starts: Vec<usize>,
    len: usize,
    /// First shelf containing a non-collection item, if any.
    first_non_collection: Option<usize>,
    /// Queue index to original playlist row, excluding unavailable songs.
    restored_rows: Option<(u64, Vec<usize>)>,
}

impl Rows {
    pub(in crate::app) fn set_guest(&mut self, rows: GuestRows) {
        self.clear();
        self.guest = Some(rows);
    }

    pub(in crate::app) fn len(&self) -> usize {
        match &self.guest {
            Some(GuestRows::Likes(songs)) => songs.len(),
            Some(GuestRows::Saved(cards)) => cards.len(),
            None => self.len,
        }
    }

    pub(in crate::app) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(in crate::app) fn all_collections(&self) -> bool {
        match &self.guest {
            Some(GuestRows::Likes(_)) => false,
            Some(GuestRows::Saved(cards)) => !cards.is_empty(),
            None => self.len > 0 && self.first_non_collection.is_none(),
        }
    }

    /// Keeps the numbering of the first `shelves` shelves.
    pub(in crate::app) fn truncate(&mut self, shelves: usize) {
        if let Some(&start) = self.starts.get(shelves) {
            self.len = start;
            self.starts.truncate(shelves);
            if self
                .first_non_collection
                .is_some_and(|index| index >= shelves)
            {
                self.first_non_collection = None;
            }
        }
    }

    pub(in crate::app) fn clear(&mut self) {
        self.guest = None;
        self.starts.clear();
        self.len = 0;
        self.first_non_collection = None;
        self.restored_rows = None;
    }

    /// Saved queues omit playlist entry IDs. Recover positions only when the
    /// playlist still has the same playable songs in the same order.
    pub(in crate::app) fn match_restored_queue(&mut self, id: &str, page: &Page, queue: &Queue) {
        self.restored_rows = None;
        let Some(current) = queue.current() else {
            return;
        };
        if current.details.playlist_row.is_some() || queue.shuffled || queue.tracks.len() > self.len
        {
            return;
        }
        let source = queue
            .collection
            .as_ref()
            .map(|c| c.id())
            .or_else(|| queue.source.as_ref()?.browse_id());
        let same = match source {
            Some(source) => source == id,
            None => queue.playing_from.as_deref() == Some(&page.title),
        };
        let songs = page.playable_tracks().map(|t| &t.id);
        if !same || !songs.eq(queue.iter().map(|t| &t.id)) {
            return;
        }
        let positions = self
            .shelf_items(&page.shelves)
            .enumerate()
            .filter_map(|(row, item)| item.playable_track().map(|_| row))
            .collect();
        self.restored_rows = Some((queue.arrangement, positions));
    }

    fn restored_row(&self, queue: &Queue) -> Option<usize> {
        let (arrangement, positions) = self.restored_rows.as_ref()?;
        if *arrangement != queue.arrangement {
            return None;
        }
        positions.get(queue.index?).copied()
    }

    /// Numbers the next shelf's items.
    pub(in crate::app) fn push(&mut self, shelf: &Shelf) {
        self.guest = None;
        let index = self.starts.len();
        self.starts.push(self.len);
        self.len += shelf.items.len();
        if self.first_non_collection.is_none()
            && shelf
                .items
                .iter()
                .any(|item| !matches!(item, Item::Collection(_)))
        {
            self.first_non_collection = Some(index);
        }
    }

    pub(in crate::app) fn get<'a>(&'a self, shelves: &'a [Shelf], row: usize) -> Option<Row<'a>> {
        match &self.guest {
            Some(GuestRows::Likes(songs)) => songs.get(row).map(Row::Track),
            Some(GuestRows::Saved(cards)) => cards.get(row).map(Row::Collection),
            None => self.shelf_item(shelves, row).map(Row::from),
        }
    }

    /// Rows requested by the list are always within its current bounds.
    pub(in crate::app) fn at<'a>(&'a self, shelves: &'a [Shelf], row: usize) -> Row<'a> {
        match &self.guest {
            Some(GuestRows::Likes(songs)) => Row::Track(&songs[row]),
            Some(GuestRows::Saved(cards)) => Row::Collection(&cards[row]),
            None => {
                let shelf = self.starts.partition_point(|start| *start <= row) - 1;
                Row::from(&shelves[shelf].items[row - self.starts[shelf]])
            }
        }
    }

    pub(in crate::app) fn guest_items_from(&self, start: usize) -> impl Iterator<Item = Row<'_>> {
        let (songs, cards): (&[_], &[_]) = match &self.guest {
            Some(GuestRows::Likes(songs)) => (songs, &[]),
            Some(GuestRows::Saved(cards)) => (&[], cards),
            None => (&[], &[]),
        };
        songs
            .iter()
            .skip(start)
            .map(Row::Track)
            .chain(cards.iter().skip(start).map(Row::Collection))
    }

    pub(in crate::app) fn iter<'a>(
        &'a self,
        shelves: &'a [Shelf],
    ) -> impl Iterator<Item = Row<'a>> {
        self.guest_items_from(0)
            .chain(self.shelf_items(shelves).map(Row::from))
    }

    pub(in crate::app) fn shelf_item<'a>(
        &self,
        shelves: &'a [Shelf],
        row: usize,
    ) -> Option<&'a Item> {
        if row >= self.len {
            return None;
        }
        let shelf = self.starts.partition_point(|start| *start <= row) - 1;
        shelves.get(shelf)?.items.get(row - self.starts[shelf])
    }

    pub(in crate::app) fn shelf_items<'a>(
        &self,
        shelves: &'a [Shelf],
    ) -> impl Iterator<Item = &'a Item> {
        shelves
            .iter()
            .take(self.starts.len())
            .flat_map(|shelf| &shelf.items)
    }

    pub(in crate::app) fn shelf_items_from<'a>(
        &self,
        shelves: &'a [Shelf],
        start: usize,
    ) -> impl Iterator<Item = &'a Item> {
        let shelf = if start < self.len {
            self.starts.partition_point(|offset| *offset <= start) - 1
        } else {
            self.starts.len()
        };
        let offset = start.saturating_sub(self.starts.get(shelf).copied().unwrap_or(0));
        shelves
            .iter()
            .take(self.starts.len())
            .skip(shelf)
            .enumerate()
            .flat_map(move |(i, shelf)| {
                shelf
                    .items
                    .get(if i == 0 { offset } else { 0 }..)
                    .unwrap_or(&[])
            })
    }
}

pub(in crate::app) enum ListRow {
    Featured { shelf: usize, first: usize },
    Heading(usize),
    Item(usize),
    Shelf(usize),
    More(usize),
    EmptyPlaylist,
    EmptyPodcast,
    SuggestionsHeading,
    Suggestion(usize),
    SuggestionsFooter,
    Related(usize),
    ArtistAbout,
}

impl ListRow {
    pub(in crate::app) fn is_suggestion(&self) -> bool {
        matches!(
            self,
            Self::EmptyPlaylist
                | Self::SuggestionsHeading
                | Self::Suggestion(_)
                | Self::SuggestionsFooter
                | Self::Related(_)
        )
    }
}

/// Space above stacked album and playlist columns: the old back-button row
/// plus the web's 40px top padding.
const STACKED_TOP: f32 = 64.;
const DETAIL_OVERDRAW: f32 = 128.;
/// Position of the web's offline heading, measured from the top of the window.
const OFFLINE_TITLE_TOP: f32 = 348.;
const EPISODE_CONTROLS: usize = 3;
/// Like the web, a list asks for its next page while about 3,000 px (39 rows) of
/// loaded rows remain below the view, so a quick scroll doesn't stall.
const LIST_ROWS_AHEAD: usize = 39;

/// Scroll and item-bounds snapshot captured before GPUI's `List::prepaint`
/// borrows `ListState`'s internal `RefCell` while invoking item renderers.
#[derive(Default)]
pub(in crate::app) struct ListViewportSnapshot {
    pub(in crate::app) viewport: Bounds<Pixels>,
    pub(in crate::app) top: ListOffset,
    pub(in crate::app) item_bounds: Vec<(usize, Bounds<Pixels>)>,
}

struct GridAnchor {
    columns: usize,
    card: usize,
}

pub(in crate::app) struct DetailList {
    grid_anchor: Option<GridAnchor>,
    pub(in crate::app) state: ListState,
    pub(in crate::app) inline_header: bool,
    pub(in crate::app) reveal_card: Option<FocusHandle>,
    pub(in crate::app) has_grid_shelf: bool,
    pub(in crate::app) roboto_share_cache: std::cell::RefCell<Option<(String, u32, f32)>>,
    pub(in crate::app) episode_focus: VirtualListFocus,
    pub(in crate::app) viewport_snapshot: ListViewportSnapshot,
    artist_about: Option<artist::ArtistAbout>,
    /// Focus handles for visible items and the currently focused item, so
    /// `focused_item` and off-screen focus retention never allocate O(N) handles.
    handles: HashMap<usize, FocusHandle>,
    /// At most one item index currently spliced into `state` with `Some(FocusHandle)`,
    /// keeping GPUI's `ListState` unfocusable (O(1) layout) when focus is outside the list.
    attached_focus: Option<usize>,
    estimate: RowEstimate,
}
impl DetailList {
    pub(in crate::app) fn new() -> Self {
        Self {
            grid_anchor: None,
            state: ListState::new(0, ListAlignment::Top, px(DETAIL_OVERDRAW)),
            inline_header: false,
            reveal_card: None,
            has_grid_shelf: false,
            roboto_share_cache: std::cell::RefCell::new(None),
            episode_focus: VirtualListFocus::default(),
            viewport_snapshot: ListViewportSnapshot::default(),
            artist_about: None,
            handles: HashMap::new(),
            attached_focus: None,
            estimate: RowEstimate::default(),
        }
    }

    pub(in crate::app) fn reset(&mut self, items: usize) {
        self.state.reset(items);
        self.reveal_card = None;
        self.handles.clear();
        self.attached_focus = None;
        self.estimate.invalidate();
    }

    pub(in crate::app) fn splice(&mut self, range: std::ops::Range<usize>, items: usize) {
        let old_count = self.state.item_count();
        let start = range.start.min(old_count);
        let end = range.end.min(old_count).max(start);
        let show_first =
            items == 1 && start == 0 && self.state.logical_scroll_top() == ListOffset::default();
        self.state.splice(range, items);
        if show_first {
            self.state.scroll_to(ListOffset::default());
        }
        if start < old_count {
            if !self.handles.is_empty() {
                let mut updated = HashMap::with_capacity(self.handles.len());
                for (index, handle) in self.handles.drain() {
                    if let Some(next) = remap_index(index, start, end, items) {
                        updated.insert(next, handle);
                    }
                }
                self.handles = updated;
            }
            self.attached_focus = self
                .attached_focus
                .and_then(|index| remap_index(index, start, end, items));
        }
        // A removal preserves all the surviving sizes. At the top the next
        // layout measures the first row, so it doesn't need a size hint either.
        if items != 0 && !show_first {
            self.estimate.invalidate();
        }
    }

    fn handle(&mut self, item: usize, cx: &App) -> FocusHandle {
        self.handles
            .entry(item)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn set_item_focus(&self, item: usize, focus: Option<FocusHandle>) {
        let top = self.state.logical_scroll_top();
        self.state.splice_focusable(item..item + 1, [focus]);
        if top.item_ix == item && top.offset_in_item != px(0.) {
            self.state.scroll_to(top);
        }
    }

    /// Drops off-screen row handles while GPUI's measured item bounds from the previous frame are
    /// still intact, before `RowEstimate::apply` unmeasures items.
    fn prune_handles(&mut self, window: &Window, cx: &App) {
        let count = self.state.item_count();
        let focused = self.focused_item(window, cx).filter(|&item| item < count);
        let attached = self.attached_focus;
        let state = &self.state;
        let viewport = state.viewport_bounds();
        self.handles.retain(|&index, _| {
            Some(index) == attached
                || Some(index) == focused
                || (index < count
                    && state
                        .bounds_for_item(index)
                        .is_some_and(|bounds| bounds.intersects(&viewport)))
        });
    }

    pub(in crate::app) fn prepare_layout(&mut self, resizing: bool, window: &Window, cx: &App) {
        if resizing {
            // GPUI discards all size hints when it lays out the new width.
            self.estimate.invalidate();
        } else {
            self.estimate.apply(&self.state, window);
        }
        self.sync_attached_focus(window, cx);
    }

    /// Attaches at most one focus handle to GPUI's `ListState` — for the item currently
    /// holding focus — so GPUI keeps rendering it after it scrolls out of view, while
    /// leaving all other items unfocusable so `List::layout_items` stays O(1) when focus
    /// is outside the list. Runs after `RowEstimate::apply` because `splice_focusable`
    /// unmeasures the updated item.
    fn sync_attached_focus(&mut self, window: &Window, cx: &App) {
        let count = self.state.item_count();
        let focused = self.focused_item(window, cx).filter(|&item| item < count);
        if self.attached_focus != focused {
            if let Some(old) = self.attached_focus.take()
                && old < count
            {
                self.set_item_focus(old, None);
            }
            if let Some(new) = focused
                && let Some(focus) = self.handles.get(&new).cloned()
            {
                self.set_item_focus(new, Some(focus));
                self.attached_focus = Some(new);
            }
        }
    }

    /// Focuses the item itself rather than a control in it, so the next Tab reaches its
    /// first control. GPUI's list keeps drawing the item while it holds focus.
    fn focus_item(&mut self, item: usize, window: &mut Window, cx: &mut App) {
        if item < self.state.item_count() {
            let focus = self.handle(item, cx);
            window.focus(&focus, cx);
        }
    }

    /// Whether the item itself, not a control in it, holds keyboard focus.
    fn item_focused(&self, item: usize, window: &Window) -> bool {
        self.handles
            .get(&item)
            .is_some_and(|focus| focus.is_focused(window))
    }

    /// The item holding keyboard focus.
    pub(in crate::app) fn focused_item(&self, window: &Window, cx: &App) -> Option<usize> {
        let focused = window.focused(cx)?;
        if let Some(item) = self.attached_focus
            && self
                .handles
                .get(&item)
                .is_some_and(|focus| focus.contains(&focused, window))
        {
            return Some(item);
        }
        self.handles
            .iter()
            .find(|(_, focus)| focus.contains(&focused, window))
            .map(|(&item, _)| item)
    }

    /// Whether the item is on screen, which is what gives its controls Tab stops: GPUI's
    /// list renders only the items in view, plus one that holds focus.
    pub(in crate::app) fn shows(&self, item: usize) -> bool {
        self.state.bounds_for_item(item).is_some_and(|bounds| {
            // At fractional scales a row just outside the list can overlap it by a
            // rounding error. Reveal it before tabbing to controls GPUI hasn't drawn.
            let visible = bounds.intersect(&self.state.viewport_bounds());
            visible.size.width > px(0.) && visible.size.height >= px(1.)
        })
    }

    /// The item holding keyboard focus while the list's edge cuts it off, unless it is
    /// too tall to ever show whole.
    pub(in crate::app) fn cut_off_focus(&self, window: &Window, cx: &App) -> Option<usize> {
        let viewport = self.state.viewport_bounds();
        self.focused_item(window, cx).filter(|item| {
            let fits = self
                .state
                .bounds_for_item(*item)
                .is_some_and(|bounds| bounds.size.height <= viewport.size.height);
            fits || !self.shows(*item)
        })
    }

    pub(in crate::app) fn retain_episode_focus(&mut self, window: &Window) {
        let list = &self.state;
        let header = usize::from(self.inline_header);
        let bottom = list.viewport_bounds().bottom() + px(DETAIL_OVERDRAW);
        self.episode_focus.retain_visible(window, |control| {
            list.bounds_for_item(control / EPISODE_CONTROLS + header)
                .is_some_and(|bounds| bounds.top() < bottom)
        });
    }
    pub(in crate::app) fn reset_rows(&mut self, rows: usize) {
        let top = self.state.logical_scroll_top();
        self.reset(rows + usize::from(self.inline_header));
        self.state.scroll_to(top);
    }
    /// Sizes the list to `rows` plus its inline header, keeping its position. Rows added
    /// at the end, such as the next page of a library, keep the earlier rows' sizes and
    /// keyboard focus.
    pub(in crate::app) fn set_rows(&mut self, rows: usize) {
        let count = self.state.item_count();
        let wanted = rows + usize::from(self.inline_header);
        if wanted > count {
            self.splice(count..count, wanted - count);
        } else if wanted < count {
            self.reset_rows(rows);
        }
    }
    fn set_grid(&mut self, cards: usize, columns: usize, inline_header: bool) -> usize {
        self.set_inline_header(inline_header);
        let rows = cards.div_ceil(columns);
        let anchor = self
            .grid_anchor
            .get_or_insert(GridAnchor { columns, card: 0 });
        let previous = std::mem::replace(&mut anchor.columns, columns);
        if previous == columns {
            self.set_rows(rows);
            return rows;
        }

        let header = usize::from(inline_header);
        let mut top = self.state.logical_scroll_top();
        if let Some(row) = top.item_ix.checked_sub(header) {
            // Rounding to the first card at every breakpoint would drift toward
            // the start of the grid. Pick a new anchor only after scrolling.
            if anchor.card / previous != row || anchor.card >= cards {
                anchor.card = row * previous;
            }
            top.item_ix = header + anchor.card / columns;
        }
        self.set_rows(rows);
        self.state.scroll_to(top);
        rows
    }
    pub(in crate::app) fn replace_tail(&mut self, start: usize, rows: usize) {
        let top = self.state.logical_scroll_top();
        let end = self.state.item_count();
        self.splice(start + usize::from(self.inline_header)..end, rows);
        self.state.scroll_to(top);
    }
    pub(in crate::app) fn set_inline_header(&mut self, inline: bool) {
        if self.inline_header == inline {
            return;
        }
        if inline {
            self.splice(0..0, 1);
        } else {
            self.splice(0..1, 0);
        }
        self.inline_header = inline;
        self.state.remeasure();
    }
}

fn remap_index(index: usize, start: usize, end: usize, inserted: usize) -> Option<usize> {
    if index < start {
        Some(index)
    } else if index < end {
        None
    } else {
        Some(index - (end - start) + inserted)
    }
}

/// Window-width tiers from music.youtube.com's media queries. The web keys its
/// breakpoints on the whole window, not the content area beside the guide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::app) enum Tier {
    Narrow,
    Medium,
    Wide,
    Large,
    Huge,
}

/// The web keeps this strip of the window's right edge for its page scrollbar,
/// beside the page and the header alike.
pub(in crate::app) const SCROLLBAR_WIDTH: f32 = 12.;

/// The centered content column every browse page shares, and the type and
/// card sizes the web derives from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct PageLayout {
    pub(in crate::app) window: f32,
    pub(in crate::app) tier: Tier,
    pub(in crate::app) inset: f32,
    pub(in crate::app) column: f32,
}

impl PageLayout {
    pub(in crate::app) fn new(window: f32, available: f32) -> Self {
        let tier = match window {
            width if width < 936. => Tier::Narrow,
            width if width < 1150. => Tier::Medium,
            width if width < 1364. => Tier::Wide,
            width if width < 1578. => Tier::Large,
            _ => Tier::Huge,
        };
        // The web's content width subtracts its 12px scrollbar token, then centers
        // that column in the full area beside the guide. Below 616px it keeps
        // just 16px each side and no scrollbar token.
        let page = available - SCROLLBAR_WIDTH;
        let column = if tier >= Tier::Wide {
            (page - 200.).min(1478.)
        } else if window < 616. {
            available - 32.
        } else {
            page - 112.
        }
        .max(0.);
        Self {
            window,
            tier,
            inset: (available - column) / 2.,
            column,
        }
    }

    pub(in crate::app) fn heading_size(self) -> f32 {
        match self.tier {
            Tier::Narrow | Tier::Medium => 24.,
            Tier::Wide => 28.,
            Tier::Large => 34.,
            Tier::Huge => 45.,
        }
    }

    /// Size and line height of the title above Explore's pages and grids.
    pub(in crate::app) fn title(self) -> (f32, f32) {
        if self.window < 600. {
            (24., 32.)
        } else {
            (28., 38.)
        }
    }

    pub(in crate::app) fn text_size(self) -> f32 {
        if self.tier >= Tier::Large { 16. } else { 14. }
    }

    pub(in crate::app) fn card_gap(self) -> f32 {
        if self.tier >= Tier::Wide { 24. } else { 16. }
    }

    /// Edge of the picture beside a shelf's title, and the gap after it.
    pub(in crate::app) fn shelf_avatar(window: f32) -> (f32, f32) {
        match window {
            ..=480. => (40., 8.),
            ..1150. => (48., 16.),
            _ => (56., 16.),
        }
    }

    /// Square card edge: five across on wide windows, six on large ones.
    pub(in crate::app) fn card_width(self) -> f32 {
        let gap = self.card_gap();
        match self.tier {
            Tier::Narrow if self.window < 616. => 160.,
            Tier::Narrow | Tier::Medium => 180.,
            Tier::Wide => (self.column - 4. * gap) / 5.,
            Tier::Large | Tier::Huge => (self.column - 5. * gap) / 6.,
        }
    }

    /// Quick picks column: fixed below the large breakpoint, three across above.
    pub(in crate::app) fn song_width(self) -> f32 {
        if self.tier >= Tier::Large {
            (self.column - 2. * self.card_gap()) / 3.
        } else {
            self.column.min(436.)
        }
    }

    /// Width of one carousel column for a shelf layout.
    pub(in crate::app) fn shelf_width(self, layout: ShelfLayout) -> f32 {
        match layout {
            ShelfLayout::Songs | ShelfLayout::Episodes => self.song_width(),
            ShelfLayout::Videos => self.card_width() * 16. / 9.,
            ShelfLayout::Cards
            | ShelfLayout::SmallCards
            | ShelfLayout::Featured
            | ShelfLayout::Grid
            | ShelfLayout::TasteBuilder => self.card_width(),
        }
    }

    /// Art, track column and cover widths shared by collection headers and shelves.
    fn collection_columns(self) -> (f32, f32, f32) {
        let (header, tracks, cover): (f32, f32, f32) = match self.tier {
            Tier::Huge => (333., 921., 264.),
            Tier::Large => (261., 779., 245.),
            _ => (280., 546., 240.),
        };
        (
            header,
            tracks.min(self.column + 2. * self.inset - header - 56.),
            cover,
        )
    }

    /// Left edges of a stacked collection page's header column and of its rows,
    /// which sit side by side, centered in the page.
    pub(in crate::app) fn stacked_columns(self) -> (f32, f32) {
        let (header, tracks, _) = self.collection_columns();
        let header_left =
            ((self.column + 2. * self.inset - header - 40. - tracks) / 2. + 8.).max(0.);
        (header_left, header_left + header + 40.)
    }

    /// How much higher than an album's the web starts a stacked episode page's
    /// header. Its notes rise by the same amount.
    pub(in crate::app) fn episode_lift(self) -> f32 {
        match self.tier {
            Tier::Huge => 0.,
            Tier::Large => 8.,
            _ => 16.,
        }
    }

    /// Side margin of a narrow album, playlist or podcast show track list
    /// (`#secondary` uses `margin: 0 56px` instead of centering the browse
    /// column). Below 616px the web keeps albums 16px and other lists 22px
    /// from the edges, centering them at most 555 or 549px wide.
    pub(in crate::app) fn collection_inset(self, album: bool) -> f32 {
        if self.window >= 616. {
            return 56.;
        }
        let (edge, widest) = if album { (16., 555.) } else { (22., 549.) };
        ((self.window - widest) / 2.).max(edge)
    }

    /// Left margin of the centered search column.
    pub(in crate::app) fn search_inset(self) -> f32 {
        (self.column + 2. * self.inset - self.search_width()) / 2.
    }

    /// The web narrows search results, and the header's field above them, to a centered
    /// column at most 112px narrower than the page.
    pub(in crate::app) fn search_width(self) -> f32 {
        let page = self.column + 2. * self.inset - SCROLLBAR_WIDTH;
        let width: f32 = match self.tier {
            // Below 616px the web keeps results 22px from each edge.
            Tier::Narrow if self.window < 616. => return self.window - 44.,
            Tier::Narrow => 560.,
            Tier::Medium => 720.,
            _ => 860.,
        };
        width.min(page - 112.)
    }

    /// The small-card grid of the library and of pages that are a single
    /// grid of albums or playlists: columns, gap, card edge, and the layout
    /// its cards use. The web keeps these cards' text at 14px.
    pub(in crate::app) fn small_grid(self) -> (usize, f32, f32, Self) {
        // The web's library column count and small-card margin.
        let (columns, gap) = match self.tier {
            Tier::Narrow if self.window < 440. => (2, 16.),
            Tier::Narrow if self.window < 616. => (3, 16.),
            Tier::Narrow if self.window < 760. => (4, 16.),
            Tier::Narrow | Tier::Medium => (5, 16.),
            Tier::Wide => (6, 16.),
            Tier::Large => (7, 24.),
            Tier::Huge if self.window < 1800. => (8, 24.),
            Tier::Huge => (9, 24.),
        };
        let width = (self.column - (columns - 1) as f32 * gap) / columns as f32;
        let cards = Self {
            tier: self.tier.min(Tier::Wide),
            ..self
        };
        (columns, gap, width, cards)
    }

    pub(in crate::app) fn video_grid(self) -> (usize, f32, f32, Self) {
        // Measured on music.youtube.com/new_releases/videos: 1 column below 616px,
        // 2 when narrow and 4 from 936px at any width, all with a 24px gap.
        let (columns, gap) = match self.tier {
            Tier::Narrow if self.window < 616. => (1, 24.),
            Tier::Narrow => (2, 24.),
            _ => (4, 24.),
        };
        let width = (self.column - (columns - 1) as f32 * gap) / columns as f32;
        (columns, gap, width, self)
    }

    fn episode_grid(self) -> (usize, f32, f32, Self) {
        let columns = match self.window {
            width if width < 936. => 1,
            width if width <= 1150. => 2,
            _ => 3,
        };
        let gap = 16.;
        let width = (self.column - (columns - 1) as f32 * gap) / columns as f32;
        (columns, gap, width, self)
    }

    /// Mood and genre buttons per row in the web's Moods & genres grid.
    pub(in crate::app) fn mood_columns(self) -> usize {
        match self.tier {
            Tier::Narrow if self.window < 616. => 2,
            Tier::Narrow => 3,
            Tier::Medium | Tier::Wide | Tier::Large => 4,
            Tier::Huge => 5,
        }
    }

    /// Card title and subtitle each reserve two lines, like the web's line clamp.
    pub(in crate::app) fn card_text_height(self) -> f32 {
        16. + 3. + 4. * self.text_size() * 1.2
    }
}

impl Music {
    fn page_sort_menu(
        &self,
        kind: PageSort,
        button: Stateful<Div>,
        choices: &[crate::catalog::SortChoice],
        cx: &Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let playlist = kind == PageSort::Playlist;
        let open = matches!(self.overlay_kind(), Some(Overlay::PageSort(open)) if *open == kind);
        let owner = open.then(|| cx.weak_entity());
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = bounds.clone();
        let button = button
            .track_focus(&self.sort_focus)
            .relative()
            .child(
                canvas(
                    move |rect, window, cx| {
                        measured.set(rect);
                        // A focused list row can stay in the dispatch tree off screen.
                        if let Some(owner) = &owner
                            && !window.content_mask().bounds.intersects(&rect)
                        {
                            let owner = owner.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    if let Some(overlay) = &mut view.overlay
                                        && matches!(overlay.kind, Overlay::PageSort(open) if open == kind)
                                    {
                                        overlay.opener = None;
                                        view.close_overlay(window, cx);
                                    }
                                });
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                if matches!(view.overlay_kind(), Some(Overlay::PageSort(open)) if *open == kind) {
                    view.close_overlay(window, cx);
                } else {
                    view.open_overlay(Overlay::PageSort(kind), window, cx);
                }
            }));
        let anchor = div()
            .relative()
            .when(playlist, |anchor| anchor.flex())
            .when(!playlist, |anchor| anchor.flex_shrink_0())
            .child(button);
        if !open {
            return anchor;
        }
        let (menu_id, option_id) = if playlist {
            ("playlist-sort-menu", "playlist-sort-option")
        } else {
            ("library-sort-menu", "library-sort-option")
        };
        let highlight = gpui::white().opacity(0.1);
        let surface = if playlist {
            rgb(0x282828)
        } else {
            rgb(0x212121)
        };
        let options = choices.iter().enumerate().map(|(index, choice)| {
            let reload = choice.reload.clone();
            let selected = choice.selected;
            div()
                .id((option_id, index))
                .role(Role::MenuItemRadio)
                .aria_label(choice.label.clone())
                .aria_toggled(selected.into())
                .keyboard_control_on(theme, surface)
                .h(px(48.))
                .px(px(16.))
                .flex()
                .items_center()
                .text_size(px(14.))
                .cursor_pointer()
                .hover(move |row| row.bg(highlight))
                .when(playlist, |row| {
                    row.whitespace_nowrap()
                        .line_height(px(20.))
                        .text_color(rgb(0xf1f1f1))
                        .when(selected, |row| row.bg(highlight))
                })
                .when(!playlist, |row| {
                    row.gap(px(14.)).child(
                        div()
                            .size(px(24.))
                            .flex_shrink_0()
                            .when(selected, |mark| mark.child(icon("check", 24., theme.text))),
                    )
                })
                .child(choice.label.clone())
                .on_click(cx.listener(move |view, _, window, cx| {
                    if selected {
                        view.close_overlay(window, cx);
                    } else if let Some(reload) = &reload {
                        view.close_overlay(window, cx);
                        view.request(Query::Reload(reload.clone()), cx);
                    }
                }))
        });
        let menu = div()
            .id(menu_id)
            .role(Role::Menu)
            .track_focus(&self.overlay_focus)
            .tab_group()
            .tab_stop(false)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if !bounds.get().contains(&event.position) {
                        view.close_overlay(window, cx);
                    }
                }),
            );
        let menu = if playlist {
            menu.py(px(8.))
                .rounded(px(12.))
                .bg(surface)
                .children(options)
        } else {
            menu.w(px(307.))
                .rounded(px(2.))
                .bg(surface)
                .border_1()
                .border_color(highlight)
                .child(
                    div()
                        .h(px(64.))
                        .px(px(28.))
                        .flex()
                        .items_center()
                        .text_size(px(14.))
                        .border_b_1()
                        .border_color(highlight)
                        .child("Sort by"),
                )
                .child(div().py(px(8.)).children(options))
        };
        let (origin, corner) = if playlist {
            (div().absolute().left_0().top(px(36.)), Anchor::TopLeft)
        } else {
            (div().absolute().right_0().top(px(46.)), Anchor::TopRight)
        };
        let popup = anchored()
            .anchor(corner)
            .snap_to_window_with_margin(px(8.))
            .child(menu);
        anchor.child(deferred(origin.child(popup)).with_priority(1))
    }

    pub(in crate::app) fn page_layout(&self, window: &Window) -> PageLayout {
        let width = f32::from(window.viewport_size().width);
        PageLayout::new(width, width - self.sidebar_width(width))
    }

    pub(in crate::app) fn history_groups(&self) -> bool {
        matches!(self.route, Route::Recent | Route::Library(Section::History))
    }

    /// Explore pages such as Charts and moods arrive as titled shelves, shown like Home's.
    pub(in crate::app) fn browse_sections(&self) -> bool {
        self.page.header.is_none()
            && matches!(self.route, Route::Browse(_))
            && self
                .page
                .shelves
                .iter()
                .filter(|shelf| !shelf.title.is_empty())
                .nth(1)
                .is_some()
    }

    pub(in crate::app) fn grouped_rows(&self) -> bool {
        self.page.header.is_some()
            || self.song_table()
            || self.route.is_podcast_show()
            || self.browse_sections()
            || self.history_groups()
            || matches!(self.route, Route::Search(_))
    }

    pub(in crate::app) fn song_table(&self) -> bool {
        self.page.header.is_none() && !self.page.playlist_sort.is_empty()
    }

    /// A page that is one grid of albums or playlists, such as a library
    /// section or New releases' Albums & singles.
    pub(in crate::app) fn collection_grid(&self) -> bool {
        !self.route.is_home()
            && !matches!(self.route, Route::Explore | Route::Search(_))
            && !self.grouped_rows()
            && self.rows.all_collections()
    }

    /// A page that lists its rows one per list item, such as Liked songs.
    pub(in crate::app) fn flat_list(&self) -> bool {
        !self.route.is_home()
            && !matches!(self.route, Route::Explore)
            && !self.grouped_rows()
            && !self.collection_grid()
            && self.media_grid().is_none()
    }

    fn media_grid(&self) -> Option<ShelfLayout> {
        let [shelf] = &self.page.shelves[..] else {
            return None;
        };
        (!self.route.is_home()
            && !matches!(self.route, Route::Explore | Route::Search(_))
            && !self.grouped_rows()
            && !self.rows.is_empty()
            && matches!(shelf.layout, ShelfLayout::Videos | ShelfLayout::Episodes))
        .then_some(shelf.layout)
    }

    /// Gives the page scroller and each focusable row the same virtual list.
    fn page_list(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        render: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) -> AnyElement + 'static,
    ) -> List {
        self.capture_grid_viewport();
        self.detail_list.prune_handles(window, cx);
        self.detail_list.state.set_scroll_handler(cx.listener(
            |view, event: &gpui::ListScrollEvent, window, _| {
                view.preload_list_covers(event.visible_range.clone(), window);
            },
        ));
        self.scroll_areas.page = Some(Scroller::List(self.detail_list.state.clone()));
        // GPUI appends a focused offscreen row after the visible rows. List padding
        // would expose it as a duplicate, so reserve the toolbar space on the last row.
        let count = self.detail_list.state.item_count();
        list(
            self.detail_list.state.clone(),
            cx.processor(move |view, index: usize, window, cx| {
                let item = render(view, index, window, cx);
                view.preload_shelves_below(index, window);
                let focus = view.detail_list.handle(index, cx);
                div()
                    .track_focus(&focus)
                    .when(
                        index + 1 == count && !view.selected_songs.is_empty(),
                        |row| row.pb(px(selection::BAR_CLEARANCE)),
                    )
                    .child(item)
                    .into_any_element()
            }),
        )
        .flex_1()
        .min_h_0()
    }

    pub(in crate::app) fn list_row(
        &mut self,
        index: usize,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Like the web, Find in playlist searches only the songs already loaded.
        if self.playlist_find.is_none() {
            let playlist_end = self.playlist_rows_end();
            self.prefetch_page(index.min(playlist_end), playlist_end, LIST_ROWS_AHEAD, cx);
            if index + 1 == playlist_end && !self.catalog_requests.is_loading(CatalogTarget::Page) {
                self.prefetch_related(cx);
            }
        }
        if let Some(episode) = self.page_episode() {
            return self.episode_notes(episode, inset, window, cx);
        }
        // Like the web, a list of songs keeps 32px below it before a carousel.
        let after_list = matches!(
            self.list_rows[index],
            ListRow::Shelf(_) | ListRow::Related(_)
        ) && index
            .checked_sub(1)
            .is_some_and(|previous| matches!(self.list_rows[previous], ListRow::Item(_)));
        let row = match self.list_rows[index] {
            ListRow::Featured { shelf, first } => {
                self.featured_result(shelf, first, inset, window, cx)
            }
            ListRow::Heading(shelf) => {
                // A search page opened from the keyboard focuses the heading over its
                // results, as the web does, though the heading isn't a Tab stop.
                let item = index + usize::from(self.detail_list.inline_header);
                let focused =
                    window.last_input_was_keyboard() && self.detail_list.item_focused(item, window);
                div()
                    .h(px(64.))
                    .px(px(inset))
                    .flex()
                    .items_center()
                    .text_size(px(24.))
                    .when(self.history_groups(), |heading| {
                        heading.line_height(px(32.))
                    })
                    .font_weight(FontWeight::BOLD)
                    .child(
                        div()
                            .id(("section-title", shelf))
                            .role(Role::Heading)
                            .aria_level(2)
                            .aria_label(self.page.shelves[shelf].title.clone())
                            .flex_1()
                            .min_w_0()
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .when(focused, |title| {
                                title.shadow(focus_ring_shadows(self.theme, self.theme.bg))
                            })
                            .child(self.page.shelves[shelf].title.clone()),
                    )
                    .into_any_element()
            }
            ListRow::Item(track_index) => {
                if self.route.is_podcast_show()
                    && let Some(track) = self.row_at(track_index).track().cloned()
                    && track.details.episode.is_some()
                {
                    let text_size = self.page_layout(window).text_size();
                    return self.show_episode_row(index, track_index, inset, text_size, &track, cx);
                }
                // The web keeps 32px below search's top result before the other results.
                let below_top_result = matches!(&self.route, Route::Search(search) if search.filter == SearchFilter::All)
                    && self.page.shelves.first().is_some_and(|top| {
                        top.layout != ShelfLayout::Featured && top.items.len() == track_index
                    });
                let has_next_item = matches!(self.list_rows.get(index + 1), Some(ListRow::Item(_)));
                let row = self.row(track_index, has_next_item, inset, window, cx);
                if below_top_result {
                    return div().pt(px(32.)).child(row).into_any_element();
                }
                row
            }
            ListRow::Shelf(index) => self.shelf(index, inset, window, cx),
            ListRow::EmptyPlaylist
                if let Some(find) = self.playlist_find.as_ref().filter(|find| find.filtering()) =>
            {
                let query = find.text(cx);
                div()
                    .px(px(inset))
                    .py(px(16.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .mb(px(4.))
                            .text_size(px(16.))
                            .line_height(px(22.))
                            .child(text!(format!("No results for \"{query}\""))),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .child(text!("Check the spelling, or try different words")),
                    )
                    .into_any_element()
            }
            ListRow::EmptyPlaylist => div()
                .px(px(inset + 16.))
                .py(px(24.))
                .text_color(self.theme.muted)
                .child(text!("No songs here yet."))
                .into_any_element(),
            ListRow::EmptyPodcast => {
                let Some(podcast) = self.page.podcast.as_ref() else {
                    return div().into_any_element();
                };
                let reset = match &self.route {
                    Route::Browse(link) if podcast.chips.iter().any(|chip| chip.selected) => Some(
                        Route::Browse(BrowseLink::new(link.id.clone(), self.page.title.clone())),
                    ),
                    _ => None,
                };
                div()
                    .px(px(inset))
                    .pt(px(56.))
                    .pb(px(20.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(20.))
                    .child(
                        div()
                            .text_center()
                            .text_size(px(18.))
                            .line_height(px(20.))
                            .text_color(self.theme.muted)
                            .children(podcast.empty.clone()),
                    )
                    .when_some(reset, |empty, route| {
                        empty.child(
                            div()
                                .id("podcast-clear-filters")
                                .role(Role::Link)
                                .aria_label("Clear filters")
                                .keyboard_control(self.theme)
                                .h(px(36.))
                                .px(px(15.))
                                .rounded_full()
                                .border_1()
                                .border_color(gpui::white().opacity(0.2))
                                .flex()
                                .items_center()
                                .text_size(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(|button| button.bg(gpui::white().opacity(0.1)))
                                .child("Clear filters")
                                .page_link(route.clone(), cx)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.navigate(route.clone(), cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
            ListRow::SuggestionsHeading => div()
                .h(px(96.))
                .px(px(inset))
                .flex()
                .items_center()
                .text_size(px(28.))
                .font_weight(FontWeight::BOLD)
                .id("suggestions-heading")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label("Suggestions")
                .child("Suggestions")
                .into_any_element(),
            ListRow::Suggestion(index) => self.suggestion_row(index, inset, cx),
            ListRow::SuggestionsFooter => self.suggestions_footer(inset, cx),
            ListRow::Related(index) => {
                self.shelf(self.page.shelves.len() + index, inset, window, cx)
            }
            ListRow::ArtistAbout => self.artist_about(inset, window, cx),
            ListRow::More(index) => {
                let Some(ShelfMore::Browse(link)) = self.page.shelves[index].more.clone() else {
                    return div().into_any_element();
                };
                div()
                    .px(px(inset))
                    .pb(px(32.))
                    .flex()
                    .child(
                        div()
                            .id(("shelf-more", index))
                            .role(Role::Link)
                            .aria_label(link.title.clone())
                            .keyboard_control(self.theme)
                            .h(px(36.))
                            .px(px(15.))
                            .rounded_full()
                            .border_1()
                            .border_color(gpui::white().opacity(0.2))
                            .flex()
                            .items_center()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf1f1f1))
                            .cursor_pointer()
                            .hover(|button| {
                                button
                                    .bg(gpui::white().opacity(0.2))
                                    .border_color(gpui::transparent_black())
                            })
                            .child(link.title.clone())
                            .page_link(Route::Browse(link.clone()), cx)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.navigate(Route::Browse(link.clone()), cx);
                            })),
                    )
                    .into_any_element()
            }
        };
        if after_list {
            div().pt(px(32.)).child(row).into_any_element()
        } else {
            row
        }
    }

    pub(super) fn library_warning(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let detail = self.library_error.as_deref()?;
        let message = if self.store.is_some() {
            "Could not save your library."
        } else {
            "Could not load your library. Local changes are temporary."
        };
        let retry = self.store.as_ref().map(|_| {
            div()
                .id("retry-library-save")
                .role(Role::Button)
                .aria_label("Retry saving your library")
                .keyboard_control(self.theme)
                .flex_shrink_0()
                .px(px(8.))
                .py(px(8.))
                .rounded(px(3.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0x3ea6ff))
                .cursor_pointer()
                .hover(|style| style.bg(gpui::white().opacity(0.1)))
                .child("Retry")
                .on_click(cx.listener(|view, _, window, cx| {
                    window.focus(&view.focus, cx);
                    view.save();
                }))
        });
        Some(
            error_banner(
                error_with_details(message, detail, self.theme),
                retry,
                button(
                    "dismiss-library-error",
                    "close",
                    "Dismiss library warning",
                    self.theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.library_error = None;
                    cx.notify();
                })),
            )
            .id("library-warning"),
        )
    }

    fn visible_page_error(&self) -> Option<&str> {
        let page = self.sync.page_error.as_deref();
        let offline = self.sync.page_failed_offline();
        if let Some(error) = self.error.as_deref()
            && Some(error) != page
            && !(offline && only_offline(error))
        {
            return Some(error);
        }
        // The network banner covers a failed refresh. Keep the error for
        // automatic retry without pushing cached music down the page.
        if offline && !self.rows.is_empty() && matches!(self.network, Network::Offline(_)) {
            return None;
        }
        page
    }

    pub(in crate::app) fn content(
        &mut self,
        width: f32,
        available: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = PageLayout::new(width, available);
        let search = matches!(self.route, Route::Search(_));
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        let collection = !home && self.page.header.is_some();
        let artist = collection && self.route.is_artist();
        if artist && !self.page.description.is_empty() {
            self.detail_list
                .artist_about
                .get_or_insert_with(|| artist::ArtistAbout::new(layout));
        }
        let stacked = collection && !artist && layout.tier >= Tier::Wide;
        let inset = if search {
            layout.search_inset()
        } else if collection && !artist && !stacked {
            layout.collection_inset(self.route.is_album())
        } else {
            layout.inset
        };
        enum BannerAction {
            Install(updates::ReleaseInfo),
            OpenUrl(String),
            Restart,
            Busy,
        }
        let banner = match &self.update_status {
            UpdateStatus::Available(release) if self.update_dismissed != Some(release.version) => {
                Some((
                    release.version,
                    format!("Version {} is available.", release.version),
                    if self.update_install_kind.supports_self_update() {
                        Some(("Install update", BannerAction::Install(release.clone())))
                    } else {
                        Some(("Open release", BannerAction::OpenUrl(release.url.clone())))
                    },
                ))
            }
            UpdateStatus::Installing(release) if self.update_dismissed != Some(release.version) => {
                Some((
                    release.version,
                    format!("Installing version {}…", release.version),
                    Some(("Installing…", BannerAction::Busy)),
                ))
            }
            UpdateStatus::ReadyToRestart(release)
                if self.update_dismissed != Some(release.version) =>
            {
                Some((
                    release.version,
                    format!("Version {} is installed.", release.version),
                    Some(("Restart to update", BannerAction::Restart)),
                ))
            }
            UpdateStatus::ManualRequired { release, retry, .. }
                if self.update_dismissed != Some(release.version) =>
            {
                Some((
                    release.version,
                    format!("Version {} is available.", release.version),
                    Some(if *retry {
                        ("Install update", BannerAction::Install(release.clone()))
                    } else {
                        ("Open release", BannerAction::OpenUrl(release.url.clone()))
                    }),
                ))
            }
            _ => None,
        };
        let notice = self
            .notice
            .as_ref()
            .filter(|message| {
                !matches!(self.network, Network::Offline(_)) || !only_offline(message)
            })
            .cloned();
        let floating_back = stacked
            && self.library_error.is_none()
            && self.visible_page_error().is_none()
            && notice.is_none()
            && banner.is_none();
        // Library pages open on their chips, without a back button or heading.
        let library = !collection && matches!(self.route, Route::Saved | Route::Library(_));
        let mut content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .relative()
            .flex()
            .flex_col();
        // Stacked album and playlist rows scroll up to the header, so their
        // back button floats over the top of the art column instead.
        if floating_back && !self.back.is_empty() {
            content = content.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(inset))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .child(
                        button("back", "back", "Go back", self.theme)
                            .on_click(cx.listener(|view, _, _, cx| view.go_back(cx))),
                    ),
            );
        }
        if collection && !artist && !floating_back {
            content = content.child(
                div()
                    .h(px(24.))
                    .px(px(inset))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(!self.back.is_empty(), |d| {
                        d.child(
                            button("back", "back", "Go back", self.theme)
                                .on_click(cx.listener(|view, _, _, cx| view.go_back(cx))),
                        )
                    }),
            );
        }
        // The page's content starts past its back button, which the web keeps outside it.
        content = content.child(div().track_focus(&self.page_start));
        // Like the web, Explore pages such as Charts and Moods & genres have no
        // back button, and their title scrolls away with the page.
        let guest_empty = self.guest_empty_prompt();
        let titled = !home && !search && !collection && !library && !guest_empty;
        let media_grid = self.media_grid();
        let collection_grid = self.collection_grid();
        let title_scrolls =
            titled && (self.grouped_rows() || collection_grid || media_grid.is_some());
        if titled && !title_scrolls {
            content = content.child(self.browse_heading(layout, cx));
        }
        if !home {
            content = self.home_filters(content, layout, cx);
        }
        // With results, the search chips scroll away as the list's first row.
        content = self.search_scopes(content, inset, cx);
        if self.rows.is_empty() {
            content = self.search_filters(content, inset, cx);
        }
        // A guest's filtered Library keeps its chips above the prompt, so a filter is
        // never a dead end.
        let filtered = matches!(self.route, Route::Library(section) if section != Section::History);
        if (!guest_empty || filtered) && !title_scrolls {
            content = self.library_filters(content, layout, false, cx);
        }
        let signing_in = matches!(self.overlay_kind(), Some(Overlay::SignIn { .. }));
        if !signing_in && let Some(warning) = self.library_warning(cx) {
            content = content.child(warning.mx(px(inset)).mb(px(16.)));
        }
        if !signing_in && let Some(error) = self.visible_page_error() {
            let theme = self.theme;
            let page_error = self.sync.page_error.as_deref() == Some(error);
            // Retry reloads the page, so it only belongs under the page's own error.
            if page_error && self.rows.is_empty() && !collection {
                let offline = is_offline(error);
                let message = if offline {
                    div()
                        .child(
                            div()
                                .text_size(px(20.))
                                .line_height(px(28.))
                                .font_weight(FontWeight::BOLD)
                                .child(text!("Can’t reach YouTube Music")),
                        )
                        .child(
                            div()
                                .mt(px(8.))
                                .text_color(theme.muted)
                                .child(text!("This page will reload when you reconnect.")),
                        )
                } else {
                    div().child(error_message(error, theme))
                };
                return content
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .mx(px(inset))
                            .flex()
                            .flex_col()
                            .justify_center()
                            // Center in the space above the player. On tall screens
                            // keep the heading at the same height as on the web.
                            .when(offline, |page| {
                                page.absolute().inset_0().child(
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .max_h(px(OFFLINE_TITLE_TOP - HEADER_HEIGHT)),
                                )
                            })
                            .items_center()
                            .text_center()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .child(message.flex_shrink_0())
                            .child(
                                div()
                                    .id("retry-page")
                                    .flex_shrink_0()
                                    .role(Role::Button)
                                    .aria_label("Retry")
                                    .keyboard_control(theme)
                                    .mt(px(24.))
                                    .h(px(36.))
                                    .px(px(16.))
                                    .flex()
                                    .items_center()
                                    .rounded_full()
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .bg(theme.text)
                                    .text_color(theme.bg)
                                    .hover(|button| button.bg(rgb(0xe6e6e6)))
                                    .active(|button| button.bg(rgb(0xcccccc)))
                                    .child("Retry")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        window.focus(&view.focus, cx);
                                        view.reload_current_page(cx);
                                    })),
                            )
                            .when(offline, |page| page.child(div().flex_1().min_h_0())),
                    )
                    .into_any_element();
            }
            content = content.child(
                error_banner(
                    error_message(error, theme),
                    None,
                    button("dismiss-error", "close", "Close or remove", self.theme).on_click(
                        cx.listener(move |view, _, _, cx| {
                            if page_error {
                                view.sync.page_error = None;
                            }
                            view.error = None;
                            cx.notify();
                        }),
                    ),
                )
                .mx(px(inset))
                .mb(px(16.)),
            );
        }
        if let Some(notice) = notice {
            content = content.child(
                div()
                    .px(px(inset))
                    .pb(px(16.))
                    .text_size(px(14.))
                    .text_color(self.theme.muted)
                    .child(notice),
            );
        }
        if let Some((version, text, action)) = banner {
            content = content.child(
                div()
                    .mx(px(inset))
                    .mb(px(16.))
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .text_size(px(14.))
                    .text_color(self.theme.text)
                    .child(
                        div()
                            .id("update-message")
                            .role(Role::Status)
                            .aria_label(text.clone())
                            .announced(Live::Polite)
                            .flex_1()
                            .child(text),
                    )
                    .when_some(action, |row, (label, action)| {
                        let busy = matches!(action, BannerAction::Busy);
                        row.child(
                            div()
                                .id("open-update-release")
                                .role(Role::Button)
                                .aria_label(label)
                                .keyboard_control(self.theme)
                                .flex_shrink_0()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(3.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if busy { rgb(0x909090) } else { rgb(0x3ea6ff) })
                                .when(!busy, |control| {
                                    control
                                        .cursor_pointer()
                                        .hover(|style| style.bg(gpui::white().opacity(0.08)))
                                        .on_click(cx.listener(
                                            move |view, _, _, cx| match &action {
                                                BannerAction::Install(release) => {
                                                    view.install_update(release.clone(), cx);
                                                }
                                                BannerAction::OpenUrl(url) => cx.open_url(url),
                                                BannerAction::Restart => view.restart_to_update(cx),
                                                BannerAction::Busy => {}
                                            },
                                        ))
                                })
                                .child(label),
                        )
                    })
                    .child(
                        button("dismiss-update", "close", "Dismiss", self.theme)
                            .flex_shrink_0()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.update_dismissed = Some(version);
                                cx.notify();
                            })),
                    ),
            );
        }
        // Like the web, a page with nothing to show yet stays empty under the
        // loading bar.
        if self.page_blank() {
            return content.into_any_element();
        }
        // The web focuses the first control of a page that loads while the keyboard is in
        // use. The control is the first Tab stop after the page's start once it has drawn.
        // Search results start past their chips: the web focuses the heading over the
        // first result, or with none leaves Tab's starting point there, so the next Tab
        // reaches the first result.
        if self.focus_page && !self.page_loading() {
            self.focus_page = false;
            if search {
                if let Some(first) = self
                    .list_rows
                    .iter()
                    .position(|row| !matches!(row, ListRow::Heading(_)))
                {
                    let start = first.saturating_sub(1);
                    cx.defer_in(window, move |view, window, cx| {
                        let item = start + usize::from(view.detail_list.inline_header);
                        view.detail_list.focus_item(item, window, cx);
                    });
                }
            } else {
                let start = self.page_start.clone();
                window.defer(cx, move |window, cx| {
                    window.focus(&start, cx);
                    window.focus_next(cx);
                });
            }
        }
        let (header_width, list_width, cover) = layout.collection_columns();
        // Stacked pages scroll from anywhere in the page, like the web's document: the
        // list spans the page and its rows start past the header column. A header taller
        // than the window scrolls on its own, so the list then starts past it instead.
        let (header_left, rows_left) = layout.stacked_columns();
        let header_overflows = self.collection_header_scroll.max_offset().y > px(0.);
        let list_left = if header_overflows {
            header_left + header_width + 20.
        } else {
            0.
        };
        let left = px(rows_left - list_left);
        let right = px(available - rows_left - list_width);
        let heading = stacked.then(|| self.page_heading(cover, layout, window, cx));
        let header_top = if self.page_episode().is_some() {
            STACKED_TOP - layout.episode_lift()
        } else {
            STACKED_TOP
        };
        if self.rows.is_empty()
            && !collection
            && let Some(empty) = self
                .guest_empty_state(layout, cx)
                .or_else(|| self.library_empty())
                .or_else(|| self.search_empty(inset))
        {
            return content.child(empty).into_any_element();
        }
        if self.rows.is_empty() && !collection {
            let message = match self.route {
                Route::Liked => "Music you like will appear here.",
                Route::Recent => "Your listening history will appear here.",
                Route::Saved | Route::Library(_) => "Nothing saved yet.",
                Route::Search(_) => "No results. Try a different search.",
                _ => "No music to show yet.",
            };
            return content
                .child(
                    div()
                        .px(px(inset))
                        .py(px(24.))
                        .text_color(self.theme.muted)
                        .child(message),
                )
                .into_any_element();
        }
        if home {
            content = self.home_content(content, layout, window, cx);
        } else {
            let grouped = self.grouped_rows();
            let empty_collection =
                collection && self.list_rows.is_empty() && self.suggestions.is_none();
            let list = if stacked && empty_collection {
                div()
                    .flex_1()
                    .pl(left)
                    .pr(right)
                    .pt(px(STACKED_TOP))
                    .children(self.playlist_find_bar(cx))
                    .child(
                        div()
                            .px(px(24.))
                            .py(px(32.))
                            .text_color(self.theme.muted)
                            .child(text!("No songs here yet.")),
                    )
                    .into_any_element()
            } else if collection {
                self.detail_list.set_inline_header(!stacked);
                self.page_list(window, cx, move |view, index: usize, window, cx| {
                    if artist {
                        return if index == 0 {
                            view.artist_heading(inset, window, cx)
                        } else {
                            view.list_row(index - 1, inset, window, cx)
                        };
                    }
                    // Stacked rows scroll up to the header, so the space
                    // above them scrolls with the first row.
                    if stacked {
                        let row = view.list_row(index, 0., window, cx);
                        return if index == 0 {
                            div()
                                .pt(px(STACKED_TOP))
                                .children(
                                    view.playlist_find_bar(cx)
                                        .or_else(|| view.playlist_sort(cx)),
                                )
                                .child(row)
                                .into_any_element()
                        } else {
                            row
                        };
                    }
                    if index == 0 {
                        let cover = if layout.tier >= Tier::Medium {
                            240.
                        } else {
                            200.
                        };
                        let heading = view.page_heading(cover, layout, window, cx);
                        let episode = view.page_episode().is_some();
                        let phone = layout.window < 616.;
                        let header = div()
                            .w_full()
                            .px(px(inset))
                            .pb(px(match (episode, phone) {
                                (true, true) => 14.,
                                (true, false) => 22.,
                                (false, _) => 36.,
                            }))
                            .flex()
                            .justify_center()
                            .child(div().w_full().max_w(px(500.)).child(heading).when(
                                empty_collection,
                                |d| {
                                    d.child(
                                        div()
                                            .mt(px(24.))
                                            .text_color(view.theme.muted)
                                            .child(text!("No songs here yet.")),
                                    )
                                },
                            ));
                        return div()
                            .child(header)
                            .children(
                                view.playlist_find_bar(cx)
                                    .map(|find| find.mx(px(inset)))
                                    .or_else(|| {
                                        let sort = view.playlist_sort(cx)?.ml(px(inset));
                                        let id = ("sort-focus", view.list_id);
                                        Some(view.reveal_on_tab(id, sort, window, cx))
                                    }),
                            )
                            .into_any_element();
                    }
                    view.list_row(index - 1, inset, window, cx)
                })
                .when(stacked, |list| list.pl(left).pr(right))
                .into_any_element()
            } else if grouped {
                // Search results carry their chips as the first row, and other
                // pages their title.
                let inline = search || title_scrolls;
                self.detail_list.set_inline_header(inline);
                self.page_list(window, cx, move |view, index: usize, window, cx| {
                    if search && index == 0 {
                        return view
                            .search_filters(div().w_full().flex().flex_col(), inset, cx)
                            .into_any_element();
                    }
                    if title_scrolls && index == 0 {
                        let header = div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(view.browse_heading(layout, cx))
                            .when(view.song_table(), |heading| {
                                heading
                                    .children(view.playlist_sort(cx).map(|sort| sort.ml(px(inset))))
                            });
                        return view
                            .library_filters(header, layout, true, cx)
                            .into_any_element();
                    }
                    let row = view.list_row(index - usize::from(inline), inset, window, cx);
                    // The web leaves 112px under the last result, above the player bar.
                    if search && index == view.list_rows.len() {
                        return div().pb(px(112.)).child(row).into_any_element();
                    }
                    row
                })
                .into_any_element()
            } else if library && collection_grid {
                let (columns, gap, card_width, layout) = layout.small_grid();
                let row_height = card_width + layout.card_text_height() + 24.;
                let grid = CardGrid {
                    columns,
                    width: card_width,
                    gap,
                    layout,
                    shelf: ShelfLayout::Cards,
                };
                let rows = self.detail_list.set_grid(self.rows.len(), columns, false);
                self.page_list(window, cx, move |view, row: usize, window, cx| {
                    view.prefetch_page(row + 1, rows, 2, cx);
                    view.card_row(row, grid, window, cx)
                        .h(px(row_height))
                        .px(px(inset))
                        .into_any_element()
                })
                .into_any_element()
            } else if title_scrolls {
                // A grid page such as Albums & singles or Music videos: its
                // title scrolls with the rows, so one list row holds one row
                // of cards.
                let shelf = media_grid.unwrap_or(ShelfLayout::Cards);
                let (columns, gap, card_width, cards) = match shelf {
                    ShelfLayout::Videos => layout.video_grid(),
                    ShelfLayout::Episodes => layout.episode_grid(),
                    _ => layout.small_grid(),
                };
                // The web spaces music video rows 20px apart below 616px, 44px
                // when narrow and 74px from 936px.
                let row_gap = match shelf {
                    ShelfLayout::Episodes => 24.,
                    ShelfLayout::Videos if layout.window < 616. => 20.,
                    ShelfLayout::Videos if layout.tier == Tier::Narrow => 44.,
                    ShelfLayout::Videos => 74.,
                    // Whole-pixel lines of 14px text make a row 1px taller than the web's.
                    _ if cards.text_size() < 16. => 39.,
                    _ => 40.,
                };
                let grid = CardGrid {
                    columns,
                    width: card_width,
                    gap,
                    layout: cards,
                    shelf,
                };
                let rows = self.detail_list.set_grid(self.rows.len(), columns, true);
                self.page_list(window, cx, move |view, index: usize, window, cx| {
                    let Some(row) = index.checked_sub(1) else {
                        let header = div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(view.browse_heading(layout, cx));
                        return view
                            .library_filters(header, layout, true, cx)
                            .into_any_element();
                    };
                    view.prefetch_page(row + 1, rows, 2, cx);
                    view.card_row(row, grid, window, cx)
                        .px(px(inset))
                        .pb(px(row_gap))
                        .into_any_element()
                })
                .into_any_element()
            } else {
                let rows = self.rows.len();
                self.detail_list.set_inline_header(false);
                self.detail_list.set_rows(rows);
                self.page_list(window, cx, move |view, index: usize, window, cx| {
                    view.prefetch_page(index + 1, rows, LIST_ROWS_AHEAD, cx);
                    view.row(index, false, inset, window, cx)
                })
                .into_any_element()
            };
            if stacked && header_overflows {
                self.scroll_areas.header =
                    Some(Scroller::Div(self.collection_header_scroll.clone()));
            }
            content = if stacked {
                // The header paints before the list so Tab reaches it before the rows.
                content.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .relative()
                        .flex()
                        .child(
                            div()
                                .id("collection-header")
                                .absolute()
                                .top_0()
                                .bottom_0()
                                // Half the gap to the rows on each side, so
                                // a title wider than the column is not cut off.
                                .left(px(header_left - 20.))
                                .w(px(header_width + 40.))
                                .px(px(20.))
                                .pt(px(header_top))
                                .overflow_y_scroll()
                                .track_scroll(&self.collection_header_scroll)
                                .children(heading),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .pl(px(list_left))
                                .child(list),
                        ),
                )
            } else {
                content.child(list)
            };
        }
        if self.page.continuation.is_some()
            && self.pending_navigation.is_none()
            && self.catalog_requests.is_loading(CatalogTarget::Page)
        {
            content = content.child(
                div()
                    .h(px(32.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(self.theme.muted)
                    .child(text!("Loading…")),
            );
        }
        content.id(("page", self.list_id)).into_any_element()
    }
}

impl Music {
    /// One row of a collection grid's cards.
    fn card_row(
        &mut self,
        row: usize,
        grid: CardGrid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let first = row * grid.columns;
        let items = self
            .rows
            .guest_items_from(first)
            .chain(self.shelf_items_from(first).map(Row::from))
            .take(grid.columns)
            .map(Row::into_item)
            .collect::<Vec<_>>();
        // Shares of the row, not pixels, so a fractional card width or gap
        // doesn't round and push later columns off the web's positions.
        let share = grid.width / grid.layout.column;
        div()
            .w_full()
            .flex()
            .items_start()
            .gap_x(relative(grid.gap / grid.layout.column))
            .children(items.into_iter().enumerate().map(|(column, item)| {
                let index = first + column;
                let card = if grid.shelf == ShelfLayout::Episodes {
                    self.episode_row(item, index, grid.width, grid.layout, window, cx)
                } else {
                    self.card(item, index, grid.width, grid.shelf, grid.layout, window, cx)
                };
                div().w(relative(share)).flex_shrink_0().child(card)
            }))
    }

    pub(in crate::app) fn prefetch_page(
        &mut self,
        visible_end: usize,
        count: usize,
        ahead: usize,
        cx: &mut Context<Self>,
    ) {
        if visible_end.saturating_add(ahead) < count
            || self.catalog_requests.is_loading(CatalogTarget::Page)
            || self.sync.page_error.is_some()
        {
            return;
        }
        if let Some(token) = self.page.continuation.clone() {
            self.request(
                Query::More {
                    token,
                    search: match &self.route {
                        Route::Search(search) => Some(search.clone()),
                        _ => None,
                    },
                },
                cx,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct CardGrid {
    columns: usize,
    width: f32,
    gap: f32,
    layout: PageLayout,
    shelf: ShelfLayout,
}

#[cfg(test)]
mod tests {
    use super::{DetailList, Rows, remap_index};
    use crate::catalog::{Collection, Item, Row, Shelf, ShelfLayout, Track};
    use gpui::{ListOffset, px};

    fn collection_item(id: &str) -> Item {
        Item::from(Collection {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            thumbnail: None,
            details: Default::default(),
        })
    }

    fn track_item(id: &str) -> Item {
        Item::from(Track {
            id: id.into(),
            title: id.into(),
            artist: String::new(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        })
    }

    fn shelf(items: Vec<Item>) -> Shelf {
        Shelf {
            rows_per_column: None,
            strapline: String::new(),
            link: None,
            title: String::new(),
            thumbnail: None,
            layout: ShelfLayout::Cards,
            more: None,
            items,
        }
    }

    #[test]
    fn rows_iter_from_and_all_collections_match_linear_scan() {
        let shelves = vec![
            shelf(vec![collection_item("a0"), collection_item("a1")]),
            shelf(vec![]),
            shelf(vec![
                collection_item("b0"),
                collection_item("b1"),
                collection_item("b2"),
            ]),
            shelf(vec![track_item("t0")]),
        ];
        let mut rows = Rows::default();
        assert!(!rows.all_collections());
        for s in &shelves[..3] {
            rows.push(s);
        }
        assert!(rows.all_collections());
        rows.push(&shelves[3]);
        assert!(!rows.all_collections());

        for start in 0..=rows.len() + 1 {
            let expected: Vec<_> = rows.iter(&shelves).skip(start).map(Row::id).collect();
            let actual: Vec<_> = rows
                .shelf_items_from(&shelves, start)
                .map(Item::id)
                .collect();
            assert_eq!(actual, expected, "start={start}");
        }

        rows.truncate(3);
        assert!(rows.all_collections());
        assert_eq!(rows.len(), 5);

        rows.clear();
        assert!(!rows.all_collections());
        assert_eq!(rows.shelf_items_from(&shelves, 0).count(), 0);
    }

    #[test]
    fn detail_list_remaps_and_clears_attached_focus_on_splice_and_reset() {
        assert_eq!(remap_index(2, 5, 8, 1), Some(2));
        assert_eq!(remap_index(5, 5, 8, 1), None);
        assert_eq!(remap_index(7, 5, 8, 1), None);
        assert_eq!(remap_index(8, 5, 8, 1), Some(6));
        assert_eq!(remap_index(0, 0, 0, 1), Some(1));
        assert_eq!(remap_index(0, 0, 1, 0), None);
        assert_eq!(remap_index(1, 0, 1, 0), Some(0));

        let mut details = DetailList::new();
        details.reset_rows(100);
        details.attached_focus = Some(5);

        // Appending rows at the tail leaves earlier attached focus intact.
        details.set_rows(200);
        assert_eq!(details.attached_focus, Some(5));

        // Toggling the inline header shifts the attached focus index with its row.
        details.set_inline_header(true);
        assert_eq!(details.attached_focus, Some(6));
        details.set_inline_header(false);
        assert_eq!(details.attached_focus, Some(5));

        // Replacing a range strictly after the focused row preserves it.
        details.replace_tail(10, 20);
        assert_eq!(details.attached_focus, Some(5));

        // Replacing a range that includes the focused row clears it.
        details.replace_tail(5, 20);
        assert_eq!(details.attached_focus, None);

        // Removing the inline header while the header itself is attached clears it.
        details.set_inline_header(true);
        details.attached_focus = Some(0);
        details.set_inline_header(false);
        assert_eq!(details.attached_focus, None);

        // Detaching a focused item at the scroll top preserves its pixel offset.
        details.state.scroll_to(ListOffset {
            item_ix: 4,
            offset_in_item: px(12.),
        });
        details.set_item_focus(4, None);
        assert_eq!(
            details.state.logical_scroll_top(),
            ListOffset {
                item_ix: 4,
                offset_in_item: px(12.),
            }
        );

        // Reset always clears attached focus.
        details.attached_focus = Some(3);
        details.reset(50);
        assert_eq!(details.attached_focus, None);
    }
}
