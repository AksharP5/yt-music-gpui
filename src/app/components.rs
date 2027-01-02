//! Shared artwork, icons, buttons, sliders, and time formatting.

use super::*;
use crate::app::player_bar::hover_fill;
use gpui::accesskit::ActionData;
pub(in crate::app) use gpui::accesskit::Live;
use std::cell::{OnceCell, RefCell};

pub(in crate::app) fn text_link_hover(
    id: impl Into<ElementId>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Option<usize>> {
    window.use_keyed_state(id, cx, |_, _| None)
}

/// The web's keyboard focus ring around a link in text, drawn over that text.
pub(in crate::app) fn link_focus_ring(
    layout: TextLayout,
    range: std::ops::Range<usize>,
) -> impl IntoElement {
    canvas(
        move |_, _, _| text_range_bounds(&layout, range),
        move |_, fragments, window, _| {
            if !window.last_input_was_keyboard() {
                return;
            }
            for bounds in fragments {
                for (spread, radius, width, color) in [
                    (2., 5., 1., gpui::white()),
                    (1., 4., 2., rgb(0x3ea6ff).into()),
                ] {
                    window.paint_quad(quad(
                        bounds.dilate(px(spread)),
                        px(radius),
                        gpui::transparent_black(),
                        px(width),
                        color,
                        BorderStyle::Solid,
                    ));
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Where `range` of laid out text is on screen, one piece for each row it runs over.
pub(in crate::app) fn text_range_bounds(
    layout: &TextLayout,
    range: std::ops::Range<usize>,
) -> Vec<Bounds<Pixels>> {
    let mut fragments = Vec::new();
    let origin = layout.bounds().origin;
    let height = layout.line_height();
    let mut y = origin.y;
    let mut line_start = 0;
    for line in layout.line_layouts() {
        let line_end = line_start + line.len();
        if line_end > range.start && line_start < range.end {
            let raw = &line.unwrapped_layout;
            let mut fragment_start = 0;
            let fragment_ends = line
                .wrap_boundaries
                .iter()
                .map(|wrap| raw.runs[wrap.run_ix].glyphs[wrap.glyph_ix].index);
            for (row, fragment_end) in fragment_ends.chain([line.len()]).enumerate() {
                let start = range.start.saturating_sub(line_start).max(fragment_start);
                let end = (range.end - line_start).min(fragment_end);
                if start < end {
                    let left = raw.x_for_index(start);
                    let right = raw.x_for_index(end);
                    fragments.push(Bounds::new(
                        point(
                            origin.x + left.min(right) - raw.x_for_index(fragment_start),
                            y + height * row,
                        ),
                        size((right - left).abs(), height),
                    ));
                }
                fragment_start = fragment_end;
            }
        }
        if line_end >= range.end {
            break;
        }
        y += line.size(height).height;
        line_start = line_end + 1;
    }
    fragments
}

pub(in crate::app) fn primary_text_links<T: 'static>(
    id: impl Into<ElementId>,
    text: StyledText,
    links: Vec<(std::ops::Range<usize>, T)>,
    follow: impl Fn(&T, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let hovered = text_link_hover(id.clone(), window, cx);
    let pointing = hovered.read(cx).is_some();
    let set_hovered = move |over_link, cx: &mut App| {
        if *hovered.read(cx) != over_link {
            hovered.update(cx, |hovered, cx| {
                *hovered = over_link;
                cx.notify();
            });
        }
    };
    let leave = set_hovered.clone();
    let layout = text.layout().clone();
    let hit_test = layout.clone();
    let links = Rc::new(links);
    let hover_links = links.clone();
    div()
        .id(id)
        .when(pointing, |text| text.cursor_pointer())
        .child(text)
        .on_mouse_move(move |event, _, cx| {
            let over_link = layout
                .index_for_position(event.position)
                .ok()
                .and_then(|index| {
                    hover_links
                        .iter()
                        .position(|(range, _)| range.contains(&index))
                });
            set_hovered(over_link, cx);
        })
        .on_hover(move |inside, _, cx| {
            if !inside {
                leave(None, cx);
            }
        })
        .on_click(move |click, _, cx| {
            let ClickEvent::Mouse(mouse) = click else {
                return;
            };
            if click.standard_click()
                && let Ok(down) = hit_test.index_for_position(mouse.down.position)
                && let Ok(up) = hit_test.index_for_position(mouse.up.position)
                && let Some((_, destination)) = links
                    .iter()
                    .find(|(range, _)| range.contains(&down) && range.contains(&up))
            {
                follow(destination, cx);
            }
        })
}

/// [`primary_text_links`] that Tab reaches and scrolls to, one link for each of the `focus`
/// handles.
#[expect(clippy::too_many_arguments, reason = "each is a part of one text")]
pub(in crate::app) fn keyboard_text_links<T: Clone + 'static>(
    id: impl Into<ElementId>,
    text: StyledText,
    spoken: SharedString,
    links: Vec<(std::ops::Range<usize>, T)>,
    focus: Vec<FocusHandle>,
    follow: impl Fn(&T, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id = id.into();
    let layout = text.layout().clone();
    let moved = keyboard_focus_moved((id.clone(), "focus"), window, cx).is_some();
    let ring = focus
        .iter()
        .zip(&links)
        .find(|(focus, _)| focus.is_focused(window))
        .map(|(_, (range, _))| {
            let (shown, range) = (layout.clone(), range.clone());
            let reveal = canvas(
                {
                    let range = range.clone();
                    move |_, window, _| {
                        let rows = text_range_bounds(&shown, range).into_iter();
                        if let Some(link) = rows.reduce(|link, row| link.union(&row))
                            && moved
                        {
                            window.request_autoscroll(link.dilate(FOCUS_RING));
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute();
            [
                reveal.into_any_element(),
                link_focus_ring(layout, range).into_any_element(),
            ]
        });
    let controls: Vec<_> = focus
        .iter()
        .zip(&links)
        .enumerate()
        .map(|(index, (focus, (range, link)))| {
            let (link, follow) = (link.clone(), follow.clone());
            div()
                .id(("text-link", index))
                .role(Role::Link)
                .aria_label(spoken.get(range.clone()).unwrap_or_default().to_owned())
                .track_focus(focus)
                .absolute()
                .size(px(0.))
                .on_click(move |_, _, cx| follow(&link, cx))
        })
        .collect();
    div()
        .id((id.clone(), "links"))
        .relative()
        .child(primary_text_links(id, text, links, follow, window, cx).spoken(spoken))
        .children(ring.into_iter().flatten())
        .children(controls)
        .into_any_element()
}

pub(in crate::app) trait PageLink: InteractiveElement + Sized {
    /// Starts reading `route` when the pointer rests on this link, or at the latest
    /// when the left button goes down on it, so the page arrives sooner. The link's
    /// click still opens it, and a release anywhere else drops the press's read.
    fn page_link(self, route: impl Into<Option<Route>>, cx: &Context<Music>) -> Self {
        let Some(route) = route.into() else {
            return self;
        };
        let rested = Rc::new(Destination::Page(route.clone()));
        self.on_mouse_move(cx.listener(move |view, _, _, _| view.touch(&rested)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| view.press_link(route.clone(), cx)),
            )
    }

    /// GPUI clicks on release. Only attach to the link itself, since keys
    /// from a nested Play or More button also bubble through its parent.
    fn playlist_enter(self, route: Option<Route>, cx: &Context<Music>) -> Self {
        let Some(route) = route else { return self };
        self.on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "enter"
                && !event.is_held
                && !event.keystroke.modifiers.modified()
                && !window.default_prevented()
            {
                view.prepare_link(route.clone(), cx);
            }
        }))
    }

    /// Starts finding `track`'s stream when the pointer rests here, or at the latest when the
    /// left button goes down, so the click that plays it starts sooner.
    fn play_press(self, track: Option<&Track>, cx: &Context<Music>) -> Self {
        let Some(track) = track.filter(|track| !track.details.unavailable) else {
            return self;
        };
        let id = track.id.clone();
        let rested = Rc::new(Destination::Song(id.clone()));
        self.on_mouse_move(cx.listener(move |view, _, _, _| view.touch(&rested)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, _| view.press_song(&id)),
            )
    }

    /// Starts fetching `query`'s queue when the pointer rests here, or at the latest when the
    /// left button goes down, so the click that plays it starts sooner. The page behind the
    /// button isn't fetched.
    fn queue_press(self, query: PlaybackQuery, cx: &Context<Music>) -> Self {
        let rested = Rc::new(Destination::Queue(query.clone()));
        self.on_mouse_move(cx.listener(move |view, _, _, _| view.touch(&rested)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.press_queue(&query);
                }),
            )
    }
}

impl<T: InteractiveElement> PageLink for T {}

/// An action that assistive technology requests on a control, such as a press or a slider
/// step. GPUI presses a control by clicking its middle, which misses one that takes no room or
/// stays clipped until hovered, so such a control takes its press here too.
pub(in crate::app) fn assistive_press(
    cx: &Context<Music>,
    press: impl Fn(&mut Music, &mut Window, &mut Context<Music>) + 'static,
) -> impl FnMut(Option<&ActionData>, &mut Window, &mut App) + 'static {
    let music = cx.weak_entity();
    move |_, window, cx| {
        music.update(cx, |view, cx| press(view, window, cx)).ok();
    }
}

pub(crate) trait KeyboardControl: StatefulInteractiveElement + Styled + Sized {
    fn keyboard_control(self, theme: Theme) -> Self {
        self.keyboard_control_on(theme, theme.bg)
    }

    /// [`Self::keyboard_control`] for a control on a menu or dialog, which keeps showing
    /// that `surface` inside its ring instead of the page color.
    fn keyboard_control_on(self, theme: Theme, surface: impl Into<Hsla>) -> Self {
        self.tab_index(0)
            .focus_ring(theme, surface.into(), |style| style)
    }

    /// The web's keyboard focus for an icon button: its circle filled with white at 10%,
    /// the same fill a press shows, and no ring.
    fn icon_keyboard_control(self) -> Self {
        self.tab_index(0)
            .focus_visible(|style| style.bg(gpui::white().opacity(0.1)))
    }

    /// The web's keyboard focus for a guide entry: a square 2px white border inside it.
    fn guide_keyboard_control(self, theme: Theme) -> Self {
        self.tab_index(0).focus_visible(move |style| {
            style.rounded(px(0.)).shadow(vec![
                BoxShadow::new(px(0.), px(0.), theme.text)
                    .spread_radius(px(2.))
                    .inset(),
            ])
        })
    }

    /// A ring along the inside of the control, for one whose container clips at
    /// its edges, such as a tab in a scrolling strip.
    fn inset_keyboard_control(self, theme: Theme) -> Self {
        self.tab_index(0).focus_visible(move |style| {
            style.shadow(vec![
                BoxShadow::new(px(0.), px(0.), theme.text)
                    .spread_radius(px(2.))
                    .inset(),
            ])
        })
    }

    /// [`Self::keyboard_focus_style`] for a More button, whose ring stays hidden while
    /// `quiet`: back on the button from a menu opened with the pointer, as on the web.
    fn menu_focus_style(
        self,
        theme: Theme,
        quiet: bool,
        update: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        if quiet {
            self.focus_visible(update)
        } else {
            self.keyboard_focus_style(theme, update)
        }
    }

    fn keyboard_focus_style(
        self,
        theme: Theme,
        update: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        self.focus_ring(theme, theme.bg, update)
    }

    fn focus_ring(
        self,
        theme: Theme,
        surface: Hsla,
        update: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        self.focus_visible(move |style| update(style).shadow(focus_ring_shadows(theme, surface)))
    }
}

/// Chrome's focus ring, which the web uses for links and buttons: a 2px #3ea6ff band
/// centered on the edge with a 1px white line outside it. Shadows leave inline text and
/// control sizes unchanged, and the inner half stays visible when an ancestor clips the
/// outer ring. GPUI fills outer shadows edge to edge, so the surface behind the control
/// covers the blue under a transparent control.
pub(in crate::app) fn focus_ring_shadows(theme: Theme, surface: Hsla) -> Vec<BoxShadow> {
    let blue: Hsla = rgb(0x3ea6ff).into();
    vec![
        BoxShadow::new(px(0.), px(0.), theme.text).spread_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), blue).spread_radius(px(1.)),
        BoxShadow::new(px(0.), px(0.), surface),
        BoxShadow::new(px(0.), px(0.), blue)
            .spread_radius(px(1.))
            .inset(),
    ]
}

impl<T: StatefulInteractiveElement + Styled> KeyboardControl for T {}

#[derive(Default)]
struct ChipRowFocus {
    scroll: ScrollHandle,
    controls: Vec<FocusHandle>,
    focused: Option<usize>,
}

/// Horizontal filters reveal each chip when it receives keyboard focus. Like the web's, the row
/// has no arrows: a sideways wheel or swipe scrolls it.
#[derive(IntoElement)]
pub(in crate::app) struct ChipRow {
    id: ElementId,
    style: StyleRefinement,
    /// Each chip, with the text of one sized to its label.
    chips: Vec<(Option<SharedString>, Stateful<Div>)>,
    handles: Option<Vec<FocusHandle>>,
}

pub(in crate::app) fn chip_row(id: impl Into<ElementId>) -> ChipRow {
    ChipRow {
        id: id.into(),
        style: StyleRefinement::default(),
        chips: Vec::new(),
        handles: None,
    }
}

impl Styled for ChipRow {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ChipRow {
    /// Adds the chip that clears the others.
    pub(in crate::app) fn clear(mut self, chip: Stateful<Div>) -> Self {
        self.chips.push((None, chip));
        self
    }

    pub(in crate::app) fn labeled(
        mut self,
        chips: impl IntoIterator<Item = (SharedString, Stateful<Div>)>,
    ) -> Self {
        self.chips
            .extend(chips.into_iter().map(|(label, chip)| (Some(label), chip)));
        self
    }

    /// Chips inside a virtual list take their keyboard stops from it.
    pub(in crate::app) fn focus_handles(mut self, handles: Vec<FocusHandle>) -> Self {
        self.handles = Some(handles);
        self
    }
}

impl RenderOnce for ChipRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window.use_keyed_state(self.id.clone(), cx, |_, _| ChipRowFocus::default());
        let (scroll, focused, chips) = focus.update(cx, |focus, cx| {
            if let Some(handles) = self.handles {
                focus.controls = handles;
            }
            focus.controls.truncate(self.chips.len());
            let mut line = TextLine::new(window);
            let chips = self
                .chips
                .into_iter()
                .enumerate()
                .map(|(index, (label, chip))| {
                    let chip = match label {
                        Some(label) => {
                            let text = text_width(&label, roboto(), CHIP_TEXT_SIZE, window);
                            chip.ml(line.push(text + CHIP_PADDING * 2.))
                        }
                        None => chip,
                    };
                    if focus.controls.len() <= index {
                        focus
                            .controls
                            .push(cx.focus_handle().tab_index(0).tab_stop(true));
                    }
                    chip.track_focus(&focus.controls[index])
                })
                .collect::<Vec<_>>();
            let focused = focus
                .controls
                .iter()
                .position(|handle| handle.is_focused(window));
            if focused != focus.focused {
                if let Some(index) = focused {
                    reveal_in_strip(&focus.scroll, index, FOCUS_RING);
                }
                focus.focused = focused;
            }
            #[cfg(all(test, unix))]
            if self.id == ElementId::from("home-filters") {
                super::native_tests::layout::observe_home_chips(&focus.scroll, &focus.controls, cx);
            }
            (focus.scroll.clone(), focused, chips)
        });
        let ringed = focused.is_some() && window.last_input_was_keyboard();
        let row = div()
            .id("chips")
            .flex_1()
            .min_w_0()
            .flex()
            .gap(px(12.))
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&scroll)
            // The ring extends outside a chip. Its room is kept outside layout flow, so the
            // first chip still lines up with the page.
            .when(ringed, |row| row.p(FOCUS_RING).m(-FOCUS_RING))
            .children(chips)
            .child(touch::end_row_flings(&scroll));
        let mut container = div()
            .id(self.id)
            .min_w_0()
            .flex()
            .items_center()
            .when_some(focused, |container, index| {
                // Before the row prepaints, its parent has the new width and
                // the scroll handle still knows which chips were visible.
                let inset = if ringed { FOCUS_RING } else { px(0.) };
                container.child(
                    canvas(
                        move |bounds, window, _| {
                            scrolling::keep_scroll_focus(
                                window,
                                &scroll,
                                Axis::Horizontal,
                                bounds.size.width + inset * 2.,
                                inset,
                                || Some(index),
                            );
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .child(row);
        container.style().refine(&self.style);
        container
    }
}

/// Room kept around a control for its keyboard focus ring, which reaches 2px outside it.
pub(in crate::app) const FOCUS_RING: Pixels = px(4.);

/// Leave room for the focus ring at either edge of a horizontal strip.
pub(in crate::app) fn reveal_in_strip(scroll: &ScrollHandle, index: usize, inset: Pixels) {
    let Some(item) = scroll.bounds_for_item(index) else {
        return;
    };
    let strip = scroll.bounds();
    let mut offset = scroll.offset();
    if item.left() - inset + offset.x < strip.left() {
        offset.x = strip.left() - item.left() + inset;
    } else if item.right() + inset + offset.x > strip.right() {
        offset.x = strip.right() - item.right() - inset;
    }
    scroll.set_offset(point(
        offset.x.clamp(-scroll.max_offset().x, px(0.)),
        offset.y,
    ));
}

/// Scrolls a vertical scroller to show `shown`, bounds on screen, and whether it had to.
pub(in crate::app) fn reveal_in_column(scroll: &ScrollHandle, shown: Bounds<Pixels>) -> bool {
    let view = scroll.bounds();
    let shift = if shown.top() < view.top() {
        view.top() - shown.top()
    } else if shown.bottom() > view.bottom() {
        (view.bottom() - shown.bottom()).max(view.top() - shown.top())
    } else {
        return false;
    };
    let offset = scroll.offset();
    scroll.set_offset(point(
        offset.x,
        (offset.y + shift).clamp(-scroll.max_offset().y, px(0.)),
    ));
    true
}

/// The focused control, when the keyboard has moved focus since `key` was last drawn. Scrolling
/// it into view only then lets the wheel and arrows move on from it.
pub(in crate::app) fn keyboard_focus_moved(
    key: impl Into<ElementId>,
    window: &mut Window,
    cx: &mut App,
) -> Option<FocusHandle> {
    let followed = window
        .use_keyed_state(key, cx, |_, _| {
            Rc::<std::cell::RefCell<Option<WeakFocusHandle>>>::default()
        })
        .read(cx)
        .clone();
    if !window.last_input_was_keyboard() {
        return None;
    }
    let focused = window.focused(cx)?;
    followed
        .replace(Some(focused.downgrade()))
        .is_none_or(|last| last != focused)
        .then_some(focused)
}

/// Keep handles for rendered controls and the next keyboard target. Tab creates its handle before
/// scrolling it into the virtualized tree, without constructing offscreen rows.
pub(in crate::app) struct VirtualListFocus<K = usize> {
    handles: HashMap<K, FocusHandle>,
    revealing: Option<(K, Rc<Cell<bool>>)>,
}

impl<K> Default for VirtualListFocus<K> {
    fn default() -> Self {
        Self {
            handles: HashMap::new(),
            revealing: None,
        }
    }
}

impl<K: Clone + Eq + std::hash::Hash> VirtualListFocus<K> {
    pub(in crate::app) fn handle(&mut self, key: K, cx: &App) -> FocusHandle {
        self.handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone()
    }

    pub(in crate::app) fn retain_visible(
        &mut self,
        window: &Window,
        is_visible: impl Fn(&K) -> bool,
    ) {
        if self
            .revealing
            .as_ref()
            .is_some_and(|(key, _)| is_visible(key))
        {
            self.revealing = None;
        }
        self.handles
            .retain(|key, handle| is_visible(key) || handle.is_focused(window));
    }

    /// Follows controls that moved. One without a new key is gone.
    pub(in crate::app) fn rekey(&mut self, key: impl Fn(K) -> Option<K>) {
        self.handles = std::mem::take(&mut self.handles)
            .into_iter()
            .filter_map(|(old, handle)| Some((key(old)?, handle)))
            .collect();
        self.revealing = self
            .revealing
            .take()
            .and_then(|(old, pending)| Some((key(old)?, pending)));
    }

    pub(in crate::app) fn focused(&self, window: &Window) -> Option<K> {
        self.handles
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(key, _)| key.clone())
    }

    pub(in crate::app) fn reveal_pending(&self, window: &Window) -> bool {
        self.revealing.as_ref().is_some_and(|(index, pending)| {
            pending.get()
                && self
                    .handles
                    .get(index)
                    .is_some_and(|handle| handle.is_focused(window))
        })
    }

    pub(in crate::app) fn focus(&mut self, key: K, window: &mut Window, cx: &mut App) {
        let pending = Rc::new(Cell::new(true));
        self.revealing = Some((key.clone(), pending.clone()));
        window.focus(&self.handle(key, cx), cx);
        // The measurement pass can be the only 0..1 range in a one-row list.
        // Expire protection after presentation even when retain cannot clear it.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| pending.set(false));
        });
    }
}

impl VirtualListFocus {
    pub(in crate::app) fn retain(
        &mut self,
        rows: std::ops::Range<usize>,
        window: &Window,
        row_for: impl Fn(usize) -> usize,
    ) {
        // UniformList can request row zero for measurement before the viewport.
        if rows != (0..1) {
            self.retain_visible(window, |index| rows.contains(&row_for(*index)));
        }
    }

    fn advance(&mut self, reverse: bool, count: usize, window: &mut Window, cx: &mut App) -> bool {
        let Some(current) = self.focused(window) else {
            return false;
        };
        if current >= count {
            return false;
        }
        let next = if reverse {
            current.checked_sub(1)
        } else {
            current.checked_add(1).filter(|next| *next < count)
        };
        let Some(next) = next else {
            return false;
        };
        self.focus(next, window, cx);
        true
    }
}

pub(super) struct PendingDetailTabs {
    list_id: usize,
    focus: FocusHandle,
    directions: VecDeque<bool>,
    /// The item last brought into view for the first of `directions`.
    revealed: Option<usize>,
}

impl PendingDetailTabs {
    fn is_current(&self, list_id: usize, window: &Window) -> bool {
        self.list_id == list_id && self.focus.is_focused(window)
    }
}

impl Music {
    pub(super) fn move_keyboard_focus(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = &mut self.pending_detail_tabs
            && pending.is_current(self.list_id, window)
        {
            pending.directions.push_back(reverse);
            return;
        }
        if self.detail_tab_reveal(reverse, window, cx).is_none() {
            self.step_keyboard_focus(reverse, window, cx);
            return;
        }
        let Some(focus) = window.focused(cx) else {
            return;
        };
        // Another key can open a dialog or leave the page before the next frame.
        if self.pending_detail_tabs.is_none() {
            Self::schedule_detail_tab(window, cx);
        }
        self.pending_detail_tabs = Some(PendingDetailTabs {
            list_id: self.list_id,
            focus,
            directions: VecDeque::from([reverse]),
            revealed: None,
        });
    }

    fn schedule_detail_tab(window: &Window, cx: &Context<Self>) {
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |view, cx| view.advance_detail_tab(window, cx));
        });
    }

    fn advance_detail_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut pending) = self.pending_detail_tabs.take() else {
            return;
        };
        if (self.overlay.is_some() && !self.focus_left_prompt(window, cx))
            || !pending.is_current(self.list_id, window)
        {
            return;
        }
        let Some(&reverse) = pending.directions.front() else {
            return;
        };
        // A revealed heading has no Tab stops, so keep going until Tab finds one.
        let reveal = self
            .detail_tab_reveal(reverse, window, cx)
            .filter(|(_, next)| match pending.revealed {
                Some(last) if reverse => *next < last,
                Some(last) => *next > last,
                None => true,
            });
        if let Some((item, next)) = reveal {
            self.reveal_detail_tab_origin(item, next);
            pending.revealed = Some(next);
            cx.notify();
        } else {
            pending.revealed = None;
            pending.directions.pop_front();
            self.step_keyboard_focus(reverse, window, cx);
            if pending.directions.is_empty() {
                return;
            }
            let Some(focus) = window.focused(cx) else {
                return;
            };
            pending.focus = focus;
        }
        // Draw the revealed rows, or the newly focused row's controls, before the next step.
        self.pending_detail_tabs = Some(pending);
        Self::schedule_detail_tab(window, cx);
    }

    /// The detail list item holding focus and the next one in Tab's direction, when both
    /// must come into view before Tab moves on: the focused item has scrolled away, or Tab
    /// is about to leave the visible items with more of the list off screen. GPUI's list
    /// gives Tab stops only to the items it renders, so stepping on from either would skip
    /// the rest of the page.
    fn detail_tab_reveal(
        &self,
        reverse: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<(usize, usize)> {
        let list = &self.detail_list;
        let item = list.focused_item(window, cx)?;
        let beyond = |item: usize| {
            if reverse {
                item.checked_sub(1)
            } else {
                Some(item + 1).filter(|next| *next < list.state.item_count())
            }
        };
        if !list.shows(item) {
            return Some((item, beyond(item).unwrap_or(item)));
        }
        let hidden = std::iter::successors(beyond(item), |item| beyond(*item))
            .find(|next| !list.shows(*next))?;
        // Whether Tab leaves the visible items is up to the stops GPUI rendered, so try the
        // step.
        let focused = window.focused(cx)?;
        if reverse {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        let stays = list.focused_item(window, cx).is_some_and(|landed| {
            if reverse {
                landed <= item
            } else {
                landed >= item
            }
        });
        window.focus(&focused, cx);
        (!stays).then_some((item, hidden))
    }

    fn reveal_detail_tab_origin(&self, item: usize, next: usize) {
        // GPUI paints a focused row that has scrolled away after the visible ones. Bring
        // it and the next one back into the rendered Tab order before moving focus.
        let list = &self.detail_list;
        list.state.scroll_to_reveal_item(item);
        if list.shows(next) {
            return;
        }
        list.state.scroll_to_reveal_item(next);
        if list.shows(item) {
            return;
        }
        // Too tall to fit on screen together: meet them in the middle of it.
        let upper = item.min(next);
        list.state.scroll_to(ListOffset {
            item_ix: upper,
            offset_in_item: px(0.),
        });
        let height = list
            .state
            .bounds_for_item(upper)
            .map_or(px(0.), |bounds| bounds.size.height);
        list.state.scroll_to(ListOffset {
            item_ix: upper,
            offset_in_item: (height - list.state.viewport_bounds().size.height / 2.).max(px(0.)),
        });
    }

    /// Scrolls the page to show all of `group` when Tab lands on one of its controls, for
    /// parts of a header or card that can be taller than the window.
    pub(in crate::app) fn reveal_on_tab(
        &self,
        id: impl Into<ElementId>,
        group: Div,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        let id = id.into();
        let focus = window
            .use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let reveal = keyboard_focus_moved(id, window, cx)
            .is_some_and(|target| focus.contains(&target, window));
        // A header beside the songs scrolls on its own. One above them scrolls with the list.
        let column =
            (!self.detail_list.inline_header).then(|| self.collection_header_scroll.clone());
        group.track_focus(&focus).when(reveal, |group| {
            group.on_children_prepainted(move |parts, window, _| {
                let Some(area) = parts.into_iter().reduce(|area, part| area.union(&part)) else {
                    return;
                };
                let area = area.dilate(px(8.));
                let Some(column) = &column else {
                    window.request_autoscroll(area);
                    return;
                };
                if reveal_in_column(column, area) {
                    window.request_animation_frame();
                }
            })
        })
    }

    fn step_keyboard_focus(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.move_comments_focus(reverse, window, cx) {
            return;
        }
        if self.move_suggestions_focus(reverse, window, cx)
            || (self.route.is_podcast_show() && self.move_episode_focus(reverse, window, cx))
        {
            return;
        }
        let sidebar_count = self.sidebar_playlist_count();
        let up_next = self.up_next_layout();
        let queue_count = up_next.stops();
        let advanced = self
            .sidebar_focus
            .advance(reverse, sidebar_count, window, cx)
            || self.queue_focus.advance(reverse, queue_count, window, cx);
        if !advanced {
            if self.focus_scope(window) == &self.guide_focus {
                self.move_overlay_focus(reverse, window, cx);
            } else {
                self.step_focus_past_player_tabs(reverse, window, cx);
            }
            self.enter_comments_focus(reverse, window, cx);
        }
        if let Some(mut index) = self
            .sidebar_focus
            .focused(window)
            .filter(|index| *index < sidebar_count)
        {
            if !advanced {
                index = if reverse { sidebar_count - 1 } else { 0 };
                self.sidebar_focus.focus(index, window, cx);
            }
            self.sidebar_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
        if let Some(mut index) = self
            .queue_focus
            .focused(window)
            .filter(|index| *index < queue_count)
        {
            if !advanced {
                index = if reverse { queue_count - 1 } else { 0 };
                self.queue_focus.focus(index, window, cx);
            }
            // On the stacked page, focus scrolls the media and tabs away first.
            if self.player_page.stacked {
                let page = &self.player_page.page_scroll;
                page.set_offset(point(px(0.), -page.max_offset().y));
            }
            self.player_page
                .queue_scroll
                .scroll_to_item(up_next.stop_row(index), ScrollStrategy::Nearest);
            cx.notify();
        }
        if self.route.is_podcast_show() {
            self.reveal_episode_focus(window, cx);
        }
        // Request this once per keypress so the wheel can still move the card away.
        if self.detail_list.focused_item(window, cx).is_some() {
            self.detail_list.reveal_card = window.focused(cx);
        }
        // The selection toolbar can cover a row that still has Tab stops.
        let selecting = !self.selected_songs.is_empty();
        let reveal = if selecting {
            self.detail_list.focused_item(window, cx)
        } else {
            self.detail_list.cut_off_focus(window, cx)
        };
        if let Some(item) = reveal {
            let list = &self.detail_list.state;
            list.scroll_to_reveal_item(item);
            // The last row already includes the toolbar's height.
            if selecting
                && item + 1 < list.item_count()
                && let Some(row) = list.bounds_for_item(item)
            {
                self.reveal_above_selection_bar(row.bottom());
            }
            cx.notify();
        }
        // GPUI reports the field's blur only in an active window, and not when
        // focus leaves from the clear button.
        if self.search_open && !self.search.read(cx).has_focus(window, cx) {
            self.close_narrow_search(cx);
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) enum ArtworkShape {
    Square,
    Circle,
    /// A square with corners of this radius.
    Rounded(f32),
}

pub(in crate::app) trait PictureFrame {
    /// Fills this frame with a picture, or with `placeholder` until the picture arrives.
    /// The color under a picture would show as a thin line around it.
    fn picture(self, image: Option<Arc<RenderImage>>, radius: f32, placeholder: Hsla) -> Self;
}

impl<E: Styled + ParentElement> PictureFrame for E {
    fn picture(self, image: Option<Arc<RenderImage>>, radius: f32, placeholder: Hsla) -> Self {
        let frame = self.rounded(px(radius)).overflow_hidden();
        match image {
            // GPUI clips children to rectangles, so the picture carries its own corners.
            Some(image) => frame.child(
                img(image)
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover),
            ),
            None => frame.bg(placeholder),
        }
    }
}

impl ArtworkShape {
    pub(in crate::app) fn radius(self, edge: f32) -> f32 {
        match self {
            Self::Square => 4.,
            Self::Circle => edge / 2.,
            Self::Rounded(radius) => radius,
        }
    }
}

impl Music {
    pub(in crate::app) fn art(
        &mut self,
        url: Option<&str>,
        edge: f32,
        shape: ArtworkShape,
    ) -> AnyElement {
        let bounds = size(px(edge), px(edge));
        let image = url.and_then(|url| self.artwork.get(url, bounds));
        self.cover_art(image, bounds, shape.radius(edge))
    }

    pub(in crate::app) fn cover_art(
        &self,
        image: Option<Arc<RenderImage>>,
        bounds: Size<Pixels>,
        radius: f32,
    ) -> AnyElement {
        div()
            .w(bounds.width)
            .h(bounds.height)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(image.is_none(), |frame| {
                let edge = f32::from(bounds.width.min(bounds.height));
                frame.child(icon("music", edge.min(32.) * 0.6, self.theme.muted))
            })
            .picture(image, radius, self.theme.raised)
            .into_any_element()
    }
}

pub(crate) fn icon(name: &'static str, edge: f32, color: Hsla) -> Svg {
    svg().path(name).size(px(edge)).text_color(color)
}

/// An embedded SVG drawn in its own colors.
pub(crate) fn picture(name: &'static str, width: f32, height: f32) -> Img {
    img(move |window: &mut Window, cx: &mut App| {
        let scale = window.scale_factor();
        let edge = |length: f32| DevicePixels((length * scale).round() as i32);
        window.use_asset::<crate::assets::Picture>(&(name, size(edge(width), edge(height))), cx)
    })
    .w(px(width))
    .h(px(height))
}

/// The window bounds of the control a tooltip describes, measured as it paints.
pub(crate) type HintAnchor = Rc<Cell<Bounds<Pixels>>>;

/// GPUI saves the tooltip builder when the pointer arrives. While the delay runs,
/// a resize can move the button and a click can change its label.
#[derive(Default)]
struct HintState {
    anchor: HintAnchor,
    text: RefCell<SharedString>,
    /// When the control was last pressed, and its text then.
    pressed: RefCell<Option<(Instant, SharedString)>>,
}

/// How long after a press a tooltip stays away: the half second GPUI waits before it shows
/// one, and as much again in case the frame that shows it comes late.
const PRESS_HIDES_HINT: Duration = Duration::from_secs(1);

pub(crate) trait OneLine: Styled + Sized {
    /// Keeps text on one line, cut with an ellipsis. GPUI's `truncate` also hides what falls
    /// outside the line's height, such as the dots below Arabic letters.
    fn one_line(self) -> Self {
        self.min_w_0().whitespace_nowrap().text_ellipsis()
    }

    /// Hides what runs past the sides, but not the marks above, below and after the letters.
    fn clip_sides(self) -> Self {
        self.overflow_hidden()
            .py(TALL_LETTERS)
            .my(-TALL_LETTERS)
            .pr(LAST_MARK)
            .mr(-LAST_MARK)
    }
}

/// Room for the marks that Arabic or Thai letters carry outside the line's height.
pub(in crate::app) const TALL_LETTERS: Pixels = px(6.);

/// Room for a mark over the last letter. Fonts place some marks from where the letter ends, and
/// GPUI leaves out a glyph that starts at the edge.
pub(in crate::app) const LAST_MARK: Pixels = px(1.);

impl<E: Styled> OneLine for E {}

pub(crate) trait Hinted: Sized {
    /// Show `build`'s view as this control's tooltip, placed by [`HintPlacement`].
    fn anchored_tooltip<V: Render>(self, build: impl Fn(HintAnchor) -> V + 'static) -> Self;

    /// Show `text` as this control's tooltip, updated whenever the control renders new text.
    /// It also names the control for assistive technology.
    fn hint(self, text: impl Into<SharedString>, theme: Theme) -> Self;
}

/// Text for screen readers, which otherwise only find the controls.
pub(in crate::app) trait Spoken: Sized {
    fn spoken(self, text: impl Into<SharedString>) -> Self;

    /// Reads the element's label out when it appears or changes, wherever the user is.
    fn announced(self, live: Live) -> Self;
}

impl Spoken for Stateful<Div> {
    fn spoken(self, text: impl Into<SharedString>) -> Self {
        self.role(Role::Label).aria_value(text)
    }

    fn announced(self, live: Live) -> Self {
        self.a11y_synthetic_children(move |tree| tree.parent_node().set_live(live))
    }
}

impl Hinted for Stateful<Div> {
    fn anchored_tooltip<V: Render>(self, build: impl Fn(HintAnchor) -> V + 'static) -> Self {
        measured_tooltip(self, None, move |state| build(state.anchor.clone()))
    }

    fn hint(self, text: impl Into<SharedString>, theme: Theme) -> Self {
        let text = text.into();
        measured_tooltip(self.aria_label(text.clone()), Some(text), move |state| {
            let dismissed = state
                .pressed
                .borrow()
                .clone()
                .and_then(|(at, text)| (at.elapsed() < PRESS_HIDES_HINT).then_some(text));
            Hint {
                state,
                dismissed,
                theme,
            }
        })
    }
}

fn measured_tooltip<V: Render>(
    control: Stateful<Div>,
    text: Option<SharedString>,
    build: impl Fn(Rc<HintState>) -> V + 'static,
) -> Stateful<Div> {
    let state = Rc::<OnceCell<Rc<HintState>>>::default();
    let stored = state.clone();
    let pressed = state.clone();
    control
        .capture_any_mouse_down(move |_, _, _| {
            if let Some(state) = pressed.get() {
                let text = state.text.borrow().clone();
                state.pressed.replace(Some((Instant::now(), text)));
            }
        })
        .child(
            canvas(
                move |bounds, window, _| {
                    let current = window.with_global_id("hint".into(), |id, window| {
                        window.with_element_state(id, |state: Option<Rc<HintState>>, _| {
                            let state = state.unwrap_or_default();
                            state.anchor.set(bounds);
                            if let Some(text) = text {
                                state.text.replace(text);
                            }
                            (state.clone(), state)
                        })
                    });
                    stored.set(current).ok();
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .tooltip(move |_, cx| {
            let state = state.get().cloned().unwrap_or_default();
            cx.new(|_| build(state)).into()
        })
}

struct Hint {
    state: Rc<HintState>,
    /// The text that stays hidden because the control was pressed first.
    dismissed: Option<SharedString>,
    theme: Theme,
}
impl Render for Hint {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Revealing buttons can shrink a song's text while its tooltip is pending.
        // GPUI checks the bounds from the original mouse move.
        if !window.last_input_was_touch()
            && !self.state.anchor.get().contains(&window.mouse_position())
        {
            return Empty.into_any_element();
        }
        let text = self.state.text.borrow().clone();
        if self.dismissed.as_ref() == Some(&text) {
            return Empty.into_any_element();
        }
        #[cfg(all(test, unix))]
        crate::app::native_tests::layout::observe_hint(&text, _cx);
        HintPlacement::new(
            &self.state.anchor,
            window,
            div()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(5.))
                .bg(self.theme.raised)
                .text_color(self.theme.text)
                .text_size(px(12.))
                .child(wrapping_text(text)),
        )
        .into_any_element()
    }
}

/// Like the web's tooltips: centered below the control, above it when the
/// window's bottom edge leaves no room, and shifted sideways to stay inside
/// the window. GPUI places tooltips at the pointer, where they can cover the
/// control or its neighbor.
pub(in crate::app) struct HintPlacement {
    anchor: Bounds<Pixels>,
    child: AnyElement,
}

impl HintPlacement {
    const GAP: Pixels = px(8.);
    const MARGIN: Pixels = px(8.);

    pub(in crate::app) fn new(anchor: &HintAnchor, window: &Window, child: Div) -> Self {
        let width = (window.viewport_size().width - Self::MARGIN * 2.).clamp(px(0.), px(480.));
        Self {
            anchor: anchor.get(),
            // Tooltips render outside the window's element tree and don't inherit its font.
            child: child.max_w(width).font(roboto()).into_any_element(),
        }
    }

    fn place(anchor: Bounds<Pixels>, size: Size<Pixels>, viewport: Size<Pixels>) -> Point<Pixels> {
        let x = (anchor.center().x - size.width / 2.)
            .min(viewport.width - Self::MARGIN - size.width)
            .max(Self::MARGIN);
        let below = anchor.bottom() + Self::GAP;
        let above = anchor.top() - Self::GAP - size.height;
        let y = if below + size.height <= viewport.height - Self::MARGIN || above < Self::MARGIN {
            below
        } else {
            above
        };
        point(x, y)
    }
}

impl Element for HintPlacement {
    type RequestLayoutState = LayoutId;
    type PrepaintState = Bounds<Pixels>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, LayoutId) {
        let child = self.child.request_layout(window, cx);
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        (window.request_layout(style, [child], cx), child)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut LayoutId,
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let size = window.layout_bounds(*child).size;
        let origin = Self::place(self.anchor, size, window.viewport_size());
        #[cfg(all(test, unix))]
        crate::app::native_tests::layout::observe_hint_bounds(
            self.anchor,
            Bounds::new(origin, size),
            cx,
        );
        let offset = origin - bounds.origin;
        window.with_element_offset(point(offset.x.round(), offset.y.round()), |window| {
            self.child.prepaint(window, cx)
        });
        Bounds::new(origin, size)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut LayoutId,
        bounds: &mut Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        lifecycle::cover_video(*bounds, cx);
    }
}

/// Text for display, led by a left-to-right mark when its first strong letter reads
/// right to left, as Arabic and Hebrew do. The web lays every title and byline out
/// left to right, but CoreText and cosmic-text take a line's direction from that
/// letter, which moves the trailing "Lyrics" of "מילים - Lyrics" to the left end.
/// Never store the result: the mark must not reach a saved name, Now Playing or the
/// window title.
pub(crate) fn left_to_right(text: impl Into<SharedString>) -> SharedString {
    let text = text.into();
    if !reads_right_to_left(&text) {
        return text;
    }
    format!("{}{}", ltr_mark(&text), parts_in_order(&text)).into()
}

/// Keeps the parts of a byline in order. A number after a Hebrew or Arabic name joins it, which
/// takes "54M views" apart, so a mark ends each part.
pub(in crate::app) fn parts_in_order(text: &str) -> String {
    text.replace(" • ", "\u{200E} • ")
}

/// The left-to-right mark that text needs in front, if any. See [`left_to_right`].
pub(in crate::app) fn ltr_mark(text: &str) -> &'static str {
    if unicode_bidi::get_base_direction(text) == unicode_bidi::Direction::Rtl {
        "\u{200E}"
    } else {
        ""
    }
}

/// Like the web's title attribute: hovering a line that may be cut short shows all of it.
/// Chrome lays that tooltip out in its line's direction, so it reads left to right too.
/// Each line needs its own ID, even when the title and the artist are identical.
pub(in crate::app) fn full_text(
    line: Stateful<Div>,
    text: impl Into<SharedString>,
    theme: Theme,
) -> Stateful<Div> {
    let text = text.into();
    line.when(!text.trim().is_empty(), |line| {
        line.hint(left_to_right(text.clone()), theme).spoken(text)
    })
}
/// A round icon button. Its tooltip names what it does, which the icon alone can't:
/// one icon serves several controls, and one control swaps icons with its state.
pub(in crate::app) fn button(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    theme: Theme,
) -> Stateful<Div> {
    tinted_button(id, name, label, theme.text, theme)
}
/// An icon button drawn in `color`, such as the web's grey for inactive player controls.
pub(in crate::app) fn tinted_button(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    color: impl Into<Hsla>,
    theme: Theme,
) -> Stateful<Div> {
    tinted_button_with_hover(id, name, label, color, hover_fill(), theme)
}

pub(in crate::app) fn tinted_button_with_hover(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    color: impl Into<Hsla>,
    hover: Hsla,
    theme: Theme,
) -> Stateful<Div> {
    let label = label.into();
    // Like the web's empty title, an empty label shows no tooltip.
    icon_button(id, icon(name, 24., color.into()), hover, theme)
        .when(!label.is_empty(), |button| button.hint(label, theme))
}

/// A round icon button without a tooltip.
pub(in crate::app) fn icon_button(
    id: impl Into<ElementId>,
    glyph: Svg,
    hover: impl Into<Option<Hsla>>,
    theme: Theme,
) -> Stateful<Div> {
    round_button(id, glyph, hover.into(), theme, PressFeedback::default())
}

/// An [`icon_button`] drawn the way the web draws its newer button shapes, such as More
/// and the player bar's thumbs: the press fill goes once a held pointer leaves them, and
/// keyboard focus rings them.
pub(in crate::app) fn shape_button(
    id: impl Into<ElementId>,
    glyph: Svg,
    hover: Hsla,
    theme: Theme,
) -> Stateful<Div> {
    round_button(id, glyph, Some(hover), theme, PressFeedback::Shape).keyboard_control(theme)
}

pub(in crate::app) fn round_button(
    id: impl Into<ElementId>,
    glyph: Svg,
    hover: Option<Hsla>,
    theme: Theme,
    press: PressFeedback,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .icon_keyboard_control()
        .relative()
        .size(px(40.))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.text)
        .cursor_pointer()
        .when_some(hover, |button, hover| button.hover(move |d| d.bg(hover)))
        .child(glyph)
        .child(press)
}

/// How long a released icon button's press fill and ring take to fade, as on the web.
const PRESS_FADE: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Default)]
enum Press {
    #[default]
    Idle,
    Down,
    Released(Instant),
}

/// The web's button press fill and release ring. Only the release requests animation frames.
#[derive(Default)]
pub(in crate::app) enum PressFeedback {
    #[default]
    Icon,
    Shape,
    OnLight,
}

impl Element for PressFeedback {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some("press-feedback".into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            size: Size::full(),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) -> Hitbox {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(id) = id else {
            return;
        };
        let press = window.with_element_state(id, |press: Option<Rc<Cell<Press>>>, _| {
            let press = press.unwrap_or_default();
            (press.clone(), press)
        });
        let view = window.current_view();
        let pressed = hitbox.clone();
        let down = press.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && pressed.is_hovered(window) {
                down.set(Press::Down);
                cx.notify(view);
            }
        });
        let up = press.clone();
        let released = hitbox.clone();
        let while_pointed = !matches!(self, Self::Icon);
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase.bubble()
                && event.button == MouseButton::Left
                && matches!(up.get(), Press::Down)
            {
                // A button shape released away from the pointer has nothing left to fade.
                up.set(if while_pointed && !released.is_hovered(window) {
                    Press::Idle
                } else {
                    Press::Released(Instant::now())
                });
                cx.notify(view);
            }
        });
        let (ink, opacity) = if matches!(self, Self::OnLight) {
            (gpui::black(), 0.2)
        } else {
            (gpui::white(), 0.1)
        };
        let (fill, ring) = match press.get() {
            Press::Idle => return,
            Press::Down if while_pointed && !hitbox.is_hovered(window) => return,
            Press::Down => (opacity, 0.),
            Press::Released(at) => {
                let progress = at.elapsed().as_secs_f32() / PRESS_FADE.as_secs_f32();
                if progress >= 1. {
                    press.set(Press::Idle);
                    return;
                }
                window.request_animation_frame();
                (
                    opacity * (1. - cubic_bezier(0.05, 0., 0., 1., progress)),
                    0.2 * (1. - cubic_bezier(0.2, 0., 0.6, 1., progress)),
                )
            }
        };
        let radius = bounds.size.width.min(bounds.size.height) / 2.;
        window.paint_quad(quad(
            bounds,
            radius,
            ink.opacity(fill),
            px(1.),
            ink.opacity(ring),
            BorderStyle::Solid,
        ));
    }
}

impl Music {
    /// A "More options" button whose menu opens against the button, as on the web. Its
    /// tooltip is withheld while a menu is open, since GPUI keeps an occluded tooltip visible.
    pub(in crate::app) fn menu_button(
        &self,
        id: impl Into<ElementId>,
        cx: &Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.hinted_menu_button(id, self.theme.text, cx, open)
    }

    /// [`Self::menu_button`] on a list row, drawn as the web's row menus: #f1f1f1 dots, and
    /// a translucent white hover fill that lets a tinted row backdrop show through.
    pub(in crate::app) fn row_menu_button(
        &self,
        id: impl Into<ElementId>,
        cx: &Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.hinted_menu_button(id, rgb(0xf1f1f1).into(), cx, open)
    }

    fn hinted_menu_button(
        &self,
        id: impl Into<ElementId>,
        dots: Hsla,
        cx: &Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let menu_open = self.overlay_kind().is_some_and(Overlay::is_more_menu);
        let theme = self.theme;
        self.more_trigger(id, dots, hover_fill(), cx, open)
            .when(!menu_open, |button| button.hint("More options", theme))
    }

    /// [`Self::menu_button`] without a tooltip, hovering in `hover`, as the web's player bar draws it.
    pub(in crate::app) fn menu_trigger(
        &self,
        id: impl Into<ElementId>,
        hover: Hsla,
        cx: &Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.more_trigger(id, self.theme.text, hover, cx, open)
    }

    pub(in crate::app) fn open_menu_anchor(&self, id: &ElementId) -> Option<&HintAnchor> {
        match self.overlay.as_ref()?.placement.as_ref()? {
            OverlayPlacement::MoreButton(opener, bounds) if opener == id => Some(bounds),
            _ => None,
        }
    }

    fn more_trigger(
        &self,
        id: impl Into<ElementId>,
        dots: Hsla,
        hover: Hsla,
        cx: &Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let id = id.into();
        let anchor = self.open_menu_anchor(&id);
        let menu_open = anchor.is_some();
        let bounds = anchor.cloned().unwrap_or_default();
        let measured = bounds.clone();
        let music = cx.entity_id();
        let press = Rc::new({
            let id = id.clone();
            move |view: &mut Self, by_pointer: bool, window: &mut Window, cx: &mut Context<Self>| {
                open(view, window, cx);
                if let Some(overlay) = &mut view.overlay {
                    overlay.placement =
                        Some(OverlayPlacement::MoreButton(id.clone(), bounds.clone()));
                    overlay.opened_by_click = by_pointer;
                }
            }
        });
        let clicked = press.clone();
        let expanded = press.clone();
        shape_button(id, icon("more", 24., dots), hover, self.theme)
            .aria_label("More options")
            .aria_expanded(menu_open)
            .child(
                canvas(
                    move |rect, _, cx| {
                        if measured.replace(rect) != rect && menu_open {
                            cx.notify(music);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            // Either way the menu closes, focus returns to this button, as on the web. Only
            // a menu opened with a key leaves the button showing keyboard focus.
            .when(self.quiet_menu_button, |button| {
                button.focus_visible(|style| style)
            })
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                press(view, !matches!(event, ClickEvent::Keyboard(_)), window, cx);
            }))
            // Windows offers a button that opens a menu as Expand and Collapse, not Invoke.
            .on_a11y_action(
                AccessibleAction::Click,
                assistive_press(cx, move |view, window, cx| clicked(view, false, window, cx)),
            )
            .on_a11y_action(
                AccessibleAction::Expand,
                assistive_press(cx, move |view, window, cx| {
                    expanded(view, false, window, cx)
                }),
            )
            .on_a11y_action(
                AccessibleAction::Collapse,
                assistive_press(cx, Self::close_overlay),
            )
    }
}

const CHIP_PADDING: Pixels = px(12.);
const CHIP_TEXT_SIZE: Pixels = px(14.);

/// How wide text is before GPUI rounds its box up to whole pixels.
pub(in crate::app) fn text_width(text: &str, font: Font, size: Pixels, window: &Window) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font,
        ..Default::default()
    };
    window
        .text_system()
        .layout_line(text, size, &[run], None)
        .width
}

/// Room for the space after a line's last word. GPUI takes that word to the next line when only
/// the space doesn't fit, while a browser lets the space hang past the edge.
pub(in crate::app) trait HangingSpace: Styled + Sized {
    fn hanging_space(self, text_size: f32) -> Self {
        self.mr(px(-hanging_space(text_size)))
    }
}

impl<E: Styled> HangingSpace for E {}

/// Text for a [`HangingSpace`] box. Its last word gets a space too, or it would fit a box that is
/// a space too narrow for it.
pub(in crate::app) fn hanging_text(text: &str) -> SharedString {
    format!("{}{text} ", ltr_mark(text)).into()
}

pub(in crate::app) fn hanging_space(text_size: f32) -> f32 {
    const ROBOTO_SPACE: f32 = 507. / 2048.;
    (text_size * ROBOTO_SPACE).ceil()
}

/// The text cut to `lines` lines, with an ellipsis after the last line's words as in a browser.
/// GPUI would fill the line with the start of the next word instead. `hanging` is the part of
/// `wrap_width` that only a space may use.
pub(in crate::app) fn clamp_lines(
    text: SharedString,
    style: &TextStyle,
    wrap_width: Pixels,
    hanging: Pixels,
    lines: usize,
    window: &Window,
) -> BrokenText {
    let room = wrap_width - hanging;
    if reads_right_to_left(&text) {
        return BrokenText::clamped(&text, style, room, lines, window);
    }
    let size = style.font_size.to_pixels(window.rem_size());
    let run = style.to_run(text.len());
    let Ok(shaped) =
        window
            .text_system()
            .shape_text(text.clone(), size, &[run], Some(wrap_width), None)
    else {
        return BrokenText::unbroken(text);
    };
    let mut start = 0;
    let mut ends = Vec::new();
    for line in &shaped {
        ends.extend(
            line.wrap_boundaries().iter().map(|boundary| {
                start + line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index
            }),
        );
        ends.push(start + line.len());
        start += line.len() + 1;
    }
    if ends.len() <= lines {
        return BrokenText::unbroken(text);
    }
    let last_start = lines.checked_sub(2).map_or(0, |line| {
        ends[line] + usize::from(text.as_bytes().get(ends[line]) == Some(&b'\n'))
    });
    let Some((kept, last)) = text
        .get(..ends[lines - 1])
        .and_then(|shown| shown.split_at_checked(last_start))
    else {
        return BrokenText::unbroken(text);
    };
    // Centered lines all end in a space then, so none sits off to the side.
    let space = if hanging > px(0.) { " " } else { "" };
    let text = format!(
        "{kept}{}{space}",
        end_with_ellipsis(last.trim_end(), style, room, window)
    );
    let mut text = BrokenText::unbroken(text.into());
    text.cut = true;
    text
}

/// Lays out a single line, cutting it at any letter with an ellipsis when it exceeds `width`,
/// as CSS's `text-overflow: ellipsis` does.
fn layout_single_line(
    text: &SharedString,
    style: &TextStyle,
    font_size: Pixels,
    width: Option<Pixels>,
    window: &Window,
) -> Arc<LineLayout> {
    let line = window
        .text_system()
        .layout_line(text, font_size, &[style.to_run(text.len())], None);
    match width {
        Some(width) if line.width > width => {
            end_with_ellipsis_layout(text, &line, style, width, window)
        }
        _ => line,
    }
}

/// Text that ends in an ellipsis where a browser would put it. GPUI's own ellipsis drops
/// punctuation before it and letters that would still fit.
pub(in crate::app) struct ClampedText {
    text: SharedString,
    /// `None` keeps the text on one line and cuts it at any letter.
    lines: Option<usize>,
    hanging: bool,
    /// Lines that read right to left start at the right edge.
    from_right: bool,
    /// The lines past this many are hidden.
    shown: usize,
}

impl ClampedText {
    pub(in crate::app) fn new(text: impl Into<SharedString>, lines: usize) -> Self {
        Self {
            text: text.into(),
            lines: Some(lines),
            hanging: false,
            from_right: false,
            shown: usize::MAX,
        }
    }

    pub(in crate::app) fn single_line(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        // GPUI treats a newline as a paragraph even in a non-wrapping label.
        let text = if text.contains(['\r', '\n']) {
            text.split(['\r', '\n'])
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .into()
        } else {
            text
        };
        Self {
            text,
            lines: None,
            hanging: false,
            from_right: false,
            shown: usize::MAX,
        }
    }

    /// The text in a [`HangingSpace`] box.
    pub(in crate::app) fn hanging(text: &str, lines: usize) -> Self {
        Self {
            hanging: true,
            ..Self::new(hanging_text(text), lines)
        }
    }

    /// A title in a [`HangingSpace`] box that is laid out in its own direction, unlike most.
    pub(in crate::app) fn hanging_title(title: &str, lines: usize) -> Self {
        Self {
            hanging: true,
            from_right: !ltr_mark(title).is_empty(),
            ..Self::new(format!("{title} "), lines)
        }
    }

    /// Hides the lines past the first `shown`, without an ellipsis.
    pub(in crate::app) fn showing(self, shown: usize) -> Self {
        Self { shown, ..self }
    }
}

/// All of the text, on as many lines as it needs.
pub(in crate::app) fn wrapping_text(text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    if reads_right_to_left(&text) {
        ClampedText::new(text, usize::MAX).into_any_element()
    } else {
        text.into_any_element()
    }
}

#[derive(Default)]
enum ClampedLines {
    #[default]
    Empty,
    Single {
        line: Arc<LineLayout>,
        decoration: DecorationRun,
    },
    Wrapped(Vec<WrappedLine>),
}

impl ClampedLines {
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

#[derive(Default)]
pub(in crate::app) struct ClampedLayout {
    /// Kept free at the right.
    margin: Pixels,
    wrap_width: Option<Pixels>,
    line_height: Pixels,
    size: Size<Pixels>,
    lines: ClampedLines,
    /// Whether some lines are hidden.
    cut: bool,
}

impl Element for ClampedText {
    type RequestLayoutState = Rc<RefCell<ClampedLayout>>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = Self::RequestLayoutState::default();
        let measured = state.clone();
        let (text, max_lines) = (self.text.clone(), self.lines);
        // Only wrapped lines lose their trailing space. A single line must measure
        // the same text with or without a width, including spaces between credits.
        let right_to_left = max_lines.is_some() && reads_right_to_left(&text);
        let (hanging, from_right, shown) = (self.hanging, self.from_right, self.shown);
        let style = window.text_style();
        let id =
            window.request_measured_layout(Style::default(), move |known, available, window, _| {
                let wrap_width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let mut layout = measured.borrow_mut();
                if !layout.lines.is_empty() && layout.wrap_width == wrap_width {
                    return layout.size;
                }
                let font_size = style.font_size.to_pixels(window.rem_size());
                let line_height = window.pixel_snap(
                    style
                        .line_height
                        .to_pixels(font_size.into(), window.rem_size()),
                );
                let Some(max_lines) = max_lines else {
                    let line = layout_single_line(&text, &style, font_size, wrap_width, window);
                    let run = style.to_run(line.len);
                    let decoration = DecorationRun {
                        len: run.len as u32,
                        color: run.color,
                        background_color: run.background_color,
                        underline: run.underline,
                        strikethrough: run.strikethrough,
                    };
                    let full_height = line_height;
                    let size = Size {
                        width: px(0.).max(line.width).ceil(),
                        height: full_height.min(line_height * shown as f32),
                    };
                    *layout = ClampedLayout {
                        margin: px(0.),
                        wrap_width,
                        line_height,
                        size,
                        lines: ClampedLines::Single { line, decoration },
                        cut: size.height < full_height,
                    };
                    return size;
                };
                let space = px(if hanging {
                    hanging_space(font_size.into())
                } else {
                    0.
                });
                let text = match wrap_width {
                    Some(width) => {
                        clamp_lines(text.clone(), &style, width, space, max_lines, window).text
                    }
                    None if right_to_left => text.trim_end().to_owned().into(),
                    None => text.clone(),
                };
                let run = style.to_run(text.len());
                let lines = window
                    .text_system()
                    .shape_text(
                        text,
                        font_size,
                        &[run],
                        wrap_width.filter(|_| !right_to_left),
                        None,
                    )
                    .unwrap_or_default();
                let mut size = Size::<Pixels>::default();
                for line in &lines {
                    let line = line.size(line_height);
                    size.height += line.height;
                    size.width = size.width.max(line.width).ceil();
                }
                let full_height = size.height;
                size.height = full_height.min(line_height * shown as f32);
                // Its lines have lost the space at their end, which others count.
                let margin = if right_to_left { space } else { px(0.) };
                size.width += margin;
                if from_right
                    && lines.len() > 1
                    && let Some(width) = wrap_width
                {
                    size.width = width;
                }
                let lines = if lines.is_empty() {
                    ClampedLines::Empty
                } else {
                    ClampedLines::Wrapped(lines.into_vec())
                };
                *layout = ClampedLayout {
                    margin,
                    wrap_width,
                    line_height,
                    size,
                    lines,
                    cut: size.height < full_height,
                };
                size
            });
        (id, state)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = layout.borrow();
        let align = if self.from_right {
            TextAlign::Right
        } else {
            window.text_style().text_align
        };
        let bounds = Bounds {
            size: size(bounds.size.width - layout.margin, bounds.size.height),
            ..bounds
        };
        let mask = layout.cut.then_some(ContentMask { bounds });
        window.with_content_mask(mask, |window| match &layout.lines {
            ClampedLines::Empty => {}
            ClampedLines::Single { line, decoration } => {
                if let Err(error) = line.paint(
                    bounds.origin,
                    layout.line_height,
                    align,
                    Some(bounds.size.width),
                    std::slice::from_ref(decoration),
                    window,
                    cx,
                ) {
                    eprintln!("Could not draw text: {error:#}");
                }
            }
            ClampedLines::Wrapped(lines) => {
                let mut origin = bounds.origin;
                for line in lines {
                    if let Err(error) =
                        line.paint(origin, layout.line_height, align, Some(bounds), window, cx)
                    {
                        eprintln!("Could not draw text: {error:#}");
                    }
                    origin.y += line.size(layout.line_height).height;
                }
            }
        });
    }
}

/// Places a line of text boxes. GPUI rounds each box up to whole pixels, which would push the
/// last ones several pixels right of the web's, so each starts at the screen pixel nearest its
/// place.
pub(in crate::app) struct TextLine {
    scale: f32,
    end: Pixels,
    drawn_end: Pixels,
}

impl TextLine {
    pub(in crate::app) fn new(window: &Window) -> Self {
        Self {
            scale: window.scale_factor(),
            end: px(0.),
            drawn_end: px(0.),
        }
    }

    pub(in crate::app) fn skip(&mut self, gap: Pixels) {
        self.end += gap;
    }

    /// The left margin of the next box, for text this wide.
    pub(in crate::app) fn push(&mut self, width: Pixels) -> Pixels {
        self.push_box(width, self.text_box(width))
    }

    /// The left margin of the next box, for texts this wide drawn in a box `drawn` wide.
    pub(in crate::app) fn push_box(&mut self, width: Pixels, drawn: Pixels) -> Pixels {
        let start = px((self.end.as_f32() * self.scale).round() / self.scale);
        let margin = start - self.drawn_end;
        self.drawn_end = start + drawn;
        self.end += width;
        margin
    }

    /// How wide GPUI makes the box of text this wide: whole layout pixels, then whole screen
    /// pixels.
    pub(in crate::app) fn text_box(&self, width: Pixels) -> Pixels {
        px((width.ceil().as_f32() * self.scale).ceil() / self.scale)
    }

    pub(in crate::app) fn drawn_width(&self) -> Pixels {
        self.drawn_end
    }
}

pub(in crate::app) fn filter_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    theme: Theme,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .keyboard_control(theme)
        .h(px(36.))
        .px(CHIP_PADDING)
        .flex_shrink_0()
        .rounded(px(8.))
        .flex()
        .items_center()
        .bg(if selected {
            theme.text
        } else {
            gpui::white().opacity(0.1)
        })
        .text_color(if selected { theme.bg } else { theme.text })
        .text_size(CHIP_TEXT_SIZE)
        .cursor_pointer()
        .hover(move |style| {
            style.bg(if selected {
                theme.text
            } else {
                gpui::white().opacity(0.2)
            })
        })
        .active(move |style| style.bg(chip_pressed(selected)))
        .child(label)
}
/// While held, the web lightens a chip to 30% white, or darkens a selected one by a fifth.
pub(in crate::app) fn chip_pressed(selected: bool) -> Hsla {
    if selected {
        rgb(0xcdcdcd).into()
    } else {
        gpui::white().opacity(0.3)
    }
}
/// The web's translucent pill that opens a menu, such as Library's sort and
/// the Charts country. Unlike the chips, it doesn't change on hover or press.
pub(in crate::app) fn menu_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: Theme,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .keyboard_control(theme)
        .h(px(38.))
        .pl(px(16.))
        .pr(px(12.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(gpui::white().opacity(0.1))
        .bg(gpui::white().opacity(0.1))
        .flex()
        .items_center()
        .gap(px(8.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(label)
        .child(icon("expand-more", 18., theme.text))
}

/// How a player bar slider holds focus. Either focus takes the slider's keys, as on the
/// web, but only keyboard focus shows the web's grey circle around the knob.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum SliderFocus {
    None,
    Pointer,
    Keyboard,
}

/// All slider knobs sit 16px down their 32px hit area.
pub(in crate::app) fn slider_ring(diameter: f32, ratio: f32) -> Div {
    div()
        .absolute()
        .top(px(16. - diameter / 2.))
        .left(relative(ratio))
        .ml(px(-diameter / 2.))
        .size(px(diameter))
        .rounded_full()
        .bg(rgb(0x909090))
        .opacity(0.25)
}

/// The volume slider, drawn as the web's: a 2 px track inset 16 px on each
/// side of its 100 px box, grey with a white fill, and a 12 px round knob
/// that grows by half while `dragging`. `bounds` receives the track, so drags
/// map onto the painted width.
pub(in crate::app) fn slider(
    ratio: f32,
    dragging: bool,
    focus: SliderFocus,
    bounds: Rc<Cell<Bounds<Pixels>>>,
) -> impl IntoElement {
    let knob = if dragging { 18. } else { 12. };
    div().size_full().px(px(16.)).child(
        div()
            .size_full()
            .relative()
            .child(
                canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(0.5))
                    .mt(px(-1.))
                    .h(px(2.))
                    .bg(rgb(0x909090))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(relative(ratio))
                            .bg(gpui::white()),
                    ),
            )
            .when(focus == SliderFocus::Keyboard, |slider| {
                slider.child(slider_ring(32., ratio))
            })
            .child(
                div()
                    .absolute()
                    .top(relative(0.5))
                    .mt(px(-knob / 2.))
                    .left(relative(ratio))
                    .ml(px(-knob / 2.))
                    .size(px(knob))
                    .rounded_full()
                    .bg(gpui::white()),
            ),
    )
}
/// The time the seek bar previews at a fraction of its width. Like the web,
/// it counts whole elapsed seconds.
pub(in crate::app) fn seek_label(at: f32, duration: f64) -> String {
    clock(elapsed_seconds(f64::from(at) * duration))
}

/// The time under the pointer, shown above the seek bar.
pub(in crate::app) struct SeekPreview {
    /// How far along the bar the pointer is.
    pub at: f32,
    pub label: String,
    pub chapter: Option<String>,
    pub music: WeakEntity<Music>,
}

/// The player bar's progress line: 2 px at rest, 4 px while hovered, dragged or
/// focused. The buffered range shows in a lighter grey, and `preview`, set
/// while the pointer is on the bar, floats the time under it above the bar. Like the
/// web's, its 32 px hit area is centered on the line's top edge.
pub(in crate::app) struct SeekTrack<'a> {
    pub ratio: f32,
    pub buffered: f32,
    pub chapter_marks: &'a [f32],
}

pub(in crate::app) fn seek_bar(
    progress: SeekTrack<'_>,
    preview: Option<SeekPreview>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    focus: SliderFocus,
    theme: Theme,
) -> impl IntoElement {
    let SeekTrack {
        ratio,
        buffered,
        chapter_marks,
    } = progress;
    let active = preview.is_some() || dragging || focus != SliderFocus::None;
    // The web shows a 12 px knob while the pointer is anywhere on the player
    // bar, 14 px on the seek bar, and scales that by 1.5 while dragging.
    let knob = if dragging {
        21.
    } else if active {
        14.
    } else {
        12.
    };
    let track = || div().absolute().top_0().left_0().h_full();
    let width = f32::from(bounds.get().size.width);
    div()
        .size_full()
        .relative()
        .child(
            canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                .absolute()
                .inset_0(),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(15.))
                .h(px(2.))
                .bg(gpui::white().opacity(0.1))
                .when(active, |track| track.top(px(14.)).h(px(4.)))
                .child(track().w(relative(buffered)).bg(gpui::white().opacity(0.1)))
                .child(track().w(relative(ratio)).bg(linear_gradient(
                    90.,
                    linear_color_stop(theme.accent, 0.8),
                    linear_color_stop(rgb(0xff2791), 1.),
                )))
                .children(chapter_marks.iter().map(|&mark| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(mark))
                        .ml(px(-1.))
                        .w(px(2.))
                        .bg(rgb(0x212121))
                })),
        )
        .when(focus == SliderFocus::Keyboard, |bar| {
            bar.child(slider_ring(34., ratio))
        })
        .child(
            div()
                .absolute()
                .top(px(16. - knob / 2.))
                .left(relative(ratio))
                .ml(px(-knob / 2.))
                .size(px(knob))
                .rounded_full()
                .bg(theme.accent)
                .when(!active, |knob| {
                    knob.invisible()
                        .group_hover("player-bar", |knob| knob.visible())
                }),
        )
        .when_some(
            preview,
            |bar,
             SeekPreview {
                 at,
                 label,
                 chapter,
                 music,
             }| {
                // A zero-width anchor at the pointer centers the label on it. Like the web's, it
                // stays inside either edge while the time follows the pointer.
                let edge = if chapter.is_some() {
                    (width * 0.5).min(130.)
                } else {
                    30.
                };
                let center = (at * width).clamp(edge, (width - edge).max(edge));
                let pill = if let Some(chapter) = chapter {
                    div()
                        .id("seek-chapter-preview")
                        .flex_none()
                        .max_w(px(240.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(2.))
                        .bg(rgb(0x212121))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            div()
                                .max_w_full()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(gpui::white())
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(chapter),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(13.2))
                                .text_color(gpui::white().opacity(0.75))
                                .whitespace_nowrap()
                                .child(label),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_none()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(2.))
                        .bg(rgb(0x212121))
                        .text_size(px(12.))
                        .line_height(px(14.4))
                        .text_color(gpui::white())
                        .whitespace_nowrap()
                        .child(label)
                        .into_any_element()
                };
                bar.child(
                    div()
                        .absolute()
                        .on_children_prepainted(move |label, window, cx| {
                            let _ = music.update(cx, |view, _| {
                                view.set_video_cover_slot(
                                    VideoCoverSlot::SeekPreview,
                                    label.first().copied(),
                                    window,
                                );
                            });
                        })
                        .bottom(px(25.))
                        .left(px(center))
                        .w_0()
                        .flex()
                        .justify_center()
                        .child(pill),
                )
            },
        )
}

/// libmpv can land one sample before a whole second. Count elapsed time
/// to millisecond precision so a seek to 0:43 still reads 0:43.
pub(in crate::app) fn elapsed_seconds(position: f64) -> f64 {
    (position + 0.0005).floor()
}

/// Formats a time the way music.youtube.com does. A partial second rounds up,
/// as the web does for a video's measured length (230.1 s reads 3:51), so
/// pass elapsed times through `elapsed_seconds` first.
pub(in crate::app) fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.).ceil() as u64;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// CSS's `cubic-bezier(x1, y1, x2, y2)` timing function at progress `x`.
pub(in crate::app) fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let at = |t: f32, a: f32, b: f32| {
        3. * a * t * (1. - t).powi(2) + 3. * b * t * t * (1. - t) + t.powi(3)
    };
    // x(t) rises monotonically from 0 to 1, so bisect for the t that reaches x.
    let (mut low, mut high) = (0f32, 1f32);
    for _ in 0..24 {
        let mid = (low + high) / 2.;
        if at(mid, x1, x2) < x {
            low = mid;
        } else {
            high = mid;
        }
    }
    at((low + high) / 2., y1, y2)
}

#[cfg(test)]
mod tests {
    use super::HintPlacement;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn single_line_titles_keep_words_after_a_line_break() {
        let title = super::ClampedText::single_line("Vienna \r\n  After\nDark");
        assert_eq!(title.text, "Vienna After Dark");
    }

    #[test]
    fn titles_led_by_arabic_or_hebrew_read_left_to_right_like_the_web() {
        use super::left_to_right;
        assert_eq!(
            left_to_right("מילים - Lyrics").as_ref(),
            "\u{200E}מילים - Lyrics"
        );
        assert_eq!(
            left_to_right("2024 حفلة").as_ref(),
            "\u{200E}2024 حفلة",
            "Digits don't set a direction, so the Arabic after them does"
        );
        assert_eq!(left_to_right("Mazzika - مزيكا").as_ref(), "Mazzika - مزيكا");

        let byline = left_to_right("Video • ששון • 54M views");
        let bidi = unicode_bidi::BidiInfo::new(&byline, None);
        assert_eq!(
            bidi.reorder_line(&bidi.paragraphs[0], 0..byline.len())
                .replace('\u{200E}', ""),
            "Video • ןושש • 54M views"
        );
    }

    #[test]
    fn hints_sit_under_their_control_and_stay_inside_the_window() {
        let viewport = size(px(1000.), px(700.));
        let hint = size(px(100.), px(30.));
        let place = |x: f32, y: f32| {
            let control = Bounds::new(point(px(x), px(y)), size(px(40.), px(40.)));
            (
                control,
                Bounds::new(HintPlacement::place(control, hint, viewport), hint),
            )
        };

        let (control, shown) = place(400., 300.);
        assert_eq!(shown.center().x, control.center().x, "centered");
        assert_eq!(shown.top(), control.bottom() + px(8.), "below");

        let (control, shown) = place(400., 650.);
        assert_eq!(
            shown.bottom(),
            control.top() - px(8.),
            "above at the bottom edge"
        );

        let (control, shown) = place(955., 0.);
        assert_eq!(shown.right(), px(992.), "shifted left at the right edge");
        assert_eq!(
            shown.top(),
            control.bottom() + px(8.),
            "below at the top edge"
        );

        let (_, shown) = place(0., 300.);
        assert_eq!(shown.left(), px(8.), "shifted right at the left edge");
    }
}
