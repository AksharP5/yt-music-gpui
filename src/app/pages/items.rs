//! Catalog cards and track/collection rows shared across pages.

use super::super::*;
use super::{
    PageLayout, Tier,
    shelves::{CARD_TEXT_LINES, ShelfSize},
};
use crate::catalog::{ChartMovement, ChartRank, CreditRun};
use std::cmp::Ordering;
use unicode_segmentation::UnicodeSegmentation;

/// Web row thumbnails dim to this on hover behind the play glyph.
pub(in crate::app) const THUMBNAIL_SCRIM: u32 = 0x000000cc;
/// The web rounds the shade over a picture less than the picture itself.
pub(in crate::app) const THUMBNAIL_SCRIM_RADIUS: f32 = 2.;

struct RowFrame {
    hovered: bool,
    bottom: Pixels,
}

impl Item {
    pub(in crate::app) fn track(&self) -> Option<&Track> {
        Row::from(self).track()
    }

    pub(in crate::app) fn explicit(&self) -> bool {
        match self {
            Self::Track(track) => track.details.explicit,
            Self::Collection(collection) => collection.details.explicit,
            Self::Navigation(_) => false,
        }
    }

    /// The width a card's subtitle leaves to the pin and explicit marks before it.
    pub(super) fn badge_width(&self) -> f32 {
        let pin = if self.pinned() { 18. } else { 0. };
        let explicit = if self.explicit() { 20. } else { 0. };
        pin + explicit
    }

    /// Blank text as wide as the marks before a card's subtitle. Like the web's text indent,
    /// it keeps only the first line clear of them.
    fn badge_indent(&self, text_size: f32) -> String {
        const HAIR_SPACE_EM: f32 = 0.1021;
        let spaces = self.badge_width() / (HAIR_SPACE_EM * text_size);
        "\u{200a}".repeat(spaces.round() as usize)
    }

    pub(super) fn pinned(&self) -> bool {
        match self {
            Self::Collection(collection) => collection.details.pinned,
            Self::Track(_) | Self::Navigation(_) => false,
        }
    }

    /// What pressing this item's row or card does for assistive technology: a song plays,
    /// anything else opens its page.
    pub(in crate::app) fn role(&self) -> Role {
        match self {
            Self::Track(_) => Role::Button,
            _ => Role::Link,
        }
    }

    /// What assistive technology calls this item's row or card: its title, and a song's artist.
    pub(in crate::app) fn spoken_name(&self) -> SharedString {
        match self.track() {
            Some(track) => spoken_track_name(track),
            None => self.title().to_owned().into(),
        }
    }

    pub(super) fn artwork_shape(&self) -> ArtworkShape {
        match self {
            Self::Collection(collection) if collection.id.starts_with("UC") => ArtworkShape::Circle,
            _ => ArtworkShape::Square,
        }
    }
}

#[derive(IntoElement)]
struct CardSubtitle {
    runs: Vec<CreditRun>,
    indent: String,
    width: Pixels,
    hanging: bool,
    view: WeakEntity<Music>,
}

/// The text with a joiner at each place a line could break.
fn glued(text: &str) -> String {
    let part_of_word = |part: &str| {
        part.chars()
            .all(|ch| ch.is_alphanumeric() && ch < '\u{2e80}')
    };
    let mut glued = String::with_capacity(text.len());
    let mut in_word = true;
    for part in text.graphemes(true) {
        let was_in_word = std::mem::replace(&mut in_word, part_of_word(part));
        if !glued.is_empty() && !(was_in_word && in_word) {
            glued.push('\u{feff}');
        }
        glued.push_str(if part == " " { "\u{a0}" } else { part });
    }
    glued
}

/// The web moves a link to the next line whole, and breaks inside it only when it is wider
/// than a line, which it then starts.
fn unbroken_link(label: &str, starts_text: bool, width: Pixels, window: &Window) -> String {
    let style = window.text_style();
    let label_width = window
        .text_system()
        .layout_line(
            label,
            style.font_size.to_pixels(window.rem_size()),
            &[style.to_run(label.len())],
            None,
        )
        .width;
    if label_width <= width {
        glued(label)
    } else if starts_text {
        label.to_owned()
    } else {
        format!("\n{label}")
    }
}

impl RenderOnce for CardSubtitle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let hover = window.use_keyed_state("card-subtitle-hover", cx, |_, _| None::<usize>);
        let hovered = *hover.read(cx);
        let full: String = self.runs.iter().map(CreditRun::label).collect();
        let right_to_left = reads_right_to_left(&full);
        // The mark goes in first, so the link ranges count it.
        let mut text = format!("{}{}", ltr_mark(&full), self.indent);
        let mut ranges = Vec::new();
        let mut links = Vec::new();
        for run in self.runs {
            let start = text.len();
            match run {
                CreditRun::Plain(label) if right_to_left => {
                    text.push_str(&parts_in_order(&label));
                }
                CreditRun::Plain(label) => text.push_str(&label),
                CreditRun::Link(link) => {
                    // The web wraps links like plain text on a line that starts with marks.
                    if self.indent.is_empty() {
                        let label = unbroken_link(&link.title, start == 0, self.width, window);
                        text.push_str(&label);
                    } else {
                        text.push_str(&link.title);
                    }
                    ranges.push(start..text.len());
                    links.push(link);
                }
            }
        }
        if self.hanging {
            text.push(' ');
        }
        let style = window.text_style();
        let space = if self.hanging {
            let size = style.font_size.to_pixels(window.rem_size());
            px(hanging_space(size.into()))
        } else {
            px(0.)
        };
        let text = clamp_lines(
            text.into(),
            &style,
            self.width + space,
            space,
            CARD_TEXT_LINES,
            window,
        );
        for range in &mut ranges {
            *range = text.range(range.clone());
        }
        let focus =
            window.use_keyed_state("card-subtitle-links", cx, |_, _| Vec::<FocusHandle>::new());
        focus.update(cx, |handles, cx| {
            handles.resize_with(links.len(), || {
                cx.focus_handle().tab_index(0).tab_stop(true)
            });
        });
        let handles = focus.read(cx);
        let text = StyledText::new(text.text).with_highlights(
            ranges
                .iter()
                .zip(handles)
                .enumerate()
                .filter(|(index, (_, focus))| hovered == Some(*index) || focus.is_focused(window))
                .map(|(_, (range, _))| {
                    (
                        range.clone(),
                        HighlightStyle {
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )
                }),
        );
        let view = self.view;
        let (pressed_view, pressed_links) = (view.clone(), links.clone());
        let pressed = hover.clone();
        let (rested_view, rested_links, rested) = (view.clone(), links.clone(), hover.clone());
        let follow = move |link: &BrowseLink, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            let _ = view.update(cx, |view, cx| {
                window.focus(&view.focus, cx);
                view.navigate(Route::Browse(link.clone()), cx);
            });
        };
        let controls: Vec<_> = links
            .iter()
            .zip(handles)
            .enumerate()
            .map(|(index, (link, handle))| {
                let link = link.clone();
                let follow = follow.clone();
                // It takes no room, so assistive technology presses it directly.
                let (pressed, press) = (link.clone(), follow.clone());
                div()
                    .id(("card-subtitle-link", index))
                    .role(Role::Link)
                    .aria_label(link.title.clone())
                    .track_focus(handle)
                    .absolute()
                    .size(px(0.))
                    .on_click(move |_, window, cx| follow(&link, window, cx))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        press(&pressed, window, cx)
                    })
            })
            .collect();
        #[cfg(all(test, unix))]
        {
            let handles = handles.clone();
            crate::app::native_tests::layout::observe_card_subtitle(&handles, text.layout(), cx);
        }
        let update_hover = hover.clone();
        div()
            .id("card-subtitle")
            .relative()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let Some(link) = pressed
                    .read(cx)
                    .and_then(|index| pressed_links.get(index))
                    .cloned()
                else {
                    return;
                };
                // The card behind the link would load its own page.
                cx.stop_propagation();
                let _ =
                    pressed_view.update(cx, |view, cx| view.press_link(Route::Browse(link), cx));
            })
            .on_mouse_move(move |_, _, cx| {
                let link = rested.read(cx).and_then(|index| rested_links.get(index));
                if let Some(link) = link.cloned() {
                    let _ = rested_view.update(cx, |view, _| {
                        view.touch(&Rc::new(Destination::Page(Route::Browse(link))))
                    });
                }
            })
            .on_hover(move |inside, _, cx| {
                if !inside && hover.read(cx).is_some() {
                    hover.update(cx, |index, cx| {
                        *index = None;
                        cx.notify();
                    });
                }
            })
            .child(
                InteractiveText::new("text", text)
                    .on_hover({
                        let ranges = ranges.clone();
                        move |offset, _, _, cx| {
                            let next = offset.and_then(|offset| {
                                ranges.iter().position(|range| range.contains(&offset))
                            });
                            if *update_hover.read(cx) != next {
                                update_hover.update(cx, |index, cx| {
                                    *index = next;
                                    cx.notify();
                                });
                            }
                        }
                    })
                    .on_click(ranges, move |index, window, cx| {
                        if let Some(link) = links.get(index) {
                            follow(link, window, cx);
                        }
                    }),
            )
            // Keep both focus and pointer targets on the single wrapped text layout.
            .children(controls)
    }
}

/// Each span sits beside everything after it, and that tail shrinks to nothing
/// before the span shrinks at all.
fn give_way_from_end(mut spans: Vec<AnyElement>) -> Option<AnyElement> {
    let mut line = spans.pop()?;
    while let Some(span) = spans.pop() {
        let mut tail = div().flex().min_w_0().clip_sides().child(line);
        tail.style().flex_shrink = Some(1e9);
        line = div()
            .flex()
            .min_w_0()
            .clip_sides()
            .child(span)
            .child(tail)
            .into_any_element();
    }
    Some(line)
}

struct CreditSpan {
    text: SharedString,
    element: Stateful<Div>,
    link: bool,
}

impl CreditSpan {
    /// Moves each span to its place in the line, and tells where it ends.
    fn place(spans: Vec<Self>, window: &Window) -> impl Iterator<Item = PlacedSpan> {
        let style = window.text_style();
        let size = style.font_size.to_pixels(window.rem_size());
        let mut line = TextLine::new(window);
        spans.into_iter().map(move |span| {
            let width = text_width(&span.text, style.font(), size, window);
            PlacedSpan {
                element: span.element.ml(line.push(width)),
                end: line.drawn_width(),
                link: span.link,
            }
        })
    }
}

struct PlacedSpan {
    element: Stateful<Div>,
    end: Pixels,
    link: bool,
}

/// How many spans ending at `ends` stay whole in a line this wide, when a cut line also needs
/// room for its ellipsis.
fn whole_spans(ends: &[Pixels], width: Pixels, ellipsis: Pixels) -> usize {
    // Layout can round a line that fits down by a fraction of a pixel.
    if ends.last().is_none_or(|end| *end <= width + px(0.5)) {
        return ends.len();
    }
    ends.iter()
        .take_while(|end| **end + ellipsis <= width)
        .count()
}

/// Spans on one line that ends in an ellipsis where it is cut, even between two of them.
fn cut_line(spans: Vec<AnyElement>, ends: Vec<Pixels>, window: &Window) -> Div {
    let style = window.text_style();
    let size = style.font_size.to_pixels(window.rem_size());
    let ellipsis = text_width("…", style.font(), size, window);
    div()
        .w(ends.last().copied().unwrap_or_default())
        .max_w_full()
        .min_w_0()
        .h(style.line_height.to_pixels(size.into(), window.rem_size()))
        .child(
            canvas(
                move |bounds, window, cx| {
                    // As layout rounds them.
                    let above = window.pixel_snap(TALL_LETTERS);
                    let after = window.pixel_snap(LAST_MARK);
                    let whole = whole_spans(&ends, bounds.size.width, ellipsis);
                    let start = whole.checked_sub(1).map_or(px(0.), |last| ends[last]);
                    let mut line = div()
                        .flex()
                        .size_full()
                        .overflow_hidden()
                        .py(above)
                        .pr(after)
                        .whitespace_nowrap()
                        .children(spans.into_iter().enumerate().map(|(index, span)| {
                            let span = div().child(span);
                            match index.cmp(&whole) {
                                Ordering::Less => span.flex_shrink_0(),
                                // Short of its text, in case only the next span is cut.
                                Ordering::Equal => {
                                    span.min_w_0().max_w(ends[index] - start - px(1.))
                                }
                                Ordering::Greater => span.w_0().flex_shrink_0().overflow_hidden(),
                            }
                        }))
                        .into_any_element();
                    line.prepaint_as_root(
                        bounds.origin - point(px(0.), above),
                        gpui::size(bounds.size.width + after, bounds.size.height + above * 2.)
                            .map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    line
                },
                |_, mut line, window, cx| line.paint(window, cx),
            )
            .size_full(),
        )
}

const EXPLICIT_MARK: f32 = 16.;
const EXPLICIT_GAP: f32 = 4.;

/// Credits on one line. It ends in an ellipsis where the web clips every run but the
/// last, as half an artist's name can read as another's.
/// While a link has keyboard focus it takes priority, so a clipped name comes into view:
/// the runs after it give way first, then the runs before it ellipsize from their end,
/// and the link itself last.
#[derive(IntoElement)]
struct CreditLine {
    key: SharedString,
    spans: Vec<CreditSpan>,
}

impl RenderOnce for CreditLine {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let links = self.spans.iter().filter(|span| span.link).count();
        let focus = window.use_keyed_state(self.key, cx, |_, _| Vec::<FocusHandle>::new());
        focus.update(cx, |handles, cx| {
            handles.resize_with(links, || cx.focus_handle().tab_index(0).tab_stop(true));
        });
        let mut handles = focus.read(cx).clone().into_iter();
        let mut focused = None;
        let mut spans = Vec::with_capacity(self.spans.len());
        let mut ends = Vec::with_capacity(self.spans.len());
        for PlacedSpan { element, end, link } in CreditSpan::place(self.spans, window) {
            let handle = link.then(|| handles.next()).flatten();
            if window.last_input_was_keyboard()
                && handle
                    .as_ref()
                    .is_some_and(|handle| handle.is_focused(window))
            {
                focused = Some(spans.len());
            }
            ends.push(end);
            spans.push(
                element
                    .when_some(handle, |span, handle| span.track_focus(&handle))
                    .into_any_element(),
            );
        }
        let Some(focused) = focused else {
            return cut_line(spans, ends, window);
        };
        let mut after = spans.split_off(focused);
        let link = after.remove(0);
        let after_ends = ends[focused + 1..].iter().map(|end| *end - ends[focused]);
        let mut tail = cut_line(after, after_ends.collect(), window);
        tail.style().flex_shrink = Some(1e18);
        let head = give_way_from_end(spans).map(|head| {
            div()
                .flex()
                .min_w_0()
                .clip_sides()
                .flex_shrink(1e9)
                .child(head)
        });
        div()
            .flex()
            .min_w_0()
            .clip_sides()
            .whitespace_nowrap()
            .children(head)
            .child(div().min_w_0().child(link))
            .child(tail)
    }
}

fn row_title(title: impl IntoElement, text: &str, size: f32, gap: f32, theme: Theme) -> Div {
    let line = div()
        .one_line()
        .text_size(px(size))
        .line_height(relative(1.2))
        .font_weight(FontWeight::MEDIUM)
        .child(title);
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .child(full_text(line.id("title"), text.to_owned(), theme))
}

/// A card's title, wrapped onto at most two lines.
pub(in crate::app) fn card_title(title: &str, text_size: f32, artist: bool) -> Div {
    div()
        .max_w_full()
        .text_size(px(text_size))
        .line_height(relative(1.2))
        .font_weight(FontWeight::MEDIUM)
        .map(|line| {
            // The web wraps a long title and hides what falls past two lines,
            // without an ellipsis.
            let text = if artist {
                ClampedText::new(left_to_right(title.to_owned()), usize::MAX)
            } else {
                ClampedText::hanging_title(title, usize::MAX)
            };
            line.when(artist, Styled::text_center)
                .child(text.showing(2))
        })
}

/// The line under a card's picture that holds its title link.
pub(in crate::app) fn card_title_line(
    title: impl IntoElement,
    text_size: f32,
    artist: bool,
) -> Div {
    div()
        .mt(px(16.))
        .flex()
        .map(|line| {
            if artist {
                line.w_full().justify_center()
            } else {
                line.hanging_space(text_size)
            }
        })
        .child(title)
}

/// Charts draws its ranked podcasts larger than songs.
pub(super) fn song_art_edge(item: &Item) -> f32 {
    if item.rank().is_some() && item.id().starts_with("MPSP") {
        56.
    } else {
        48.
    }
}

pub(super) fn thumbnail_size(edge: f32, wide: bool) -> Size<Pixels> {
    size(px(edge), px(if wide { edge * 9. / 16. } else { edge }))
}

pub(in crate::app) fn preload_rows<'a>(
    artwork: &mut Artwork,
    visible: std::ops::Range<usize>,
    edge: f32,
    track: impl Fn(usize) -> Option<&'a Track>,
) {
    let before = visible.start.saturating_sub(2)..visible.start;
    let after = visible.end..visible.end + 2;
    for song in before.chain(after).filter_map(track) {
        if let Some(url) = &song.thumbnail {
            artwork.preload(url, thumbnail_size(edge, song.details.wide_thumbnail));
        }
    }
}

/// The More button of the song in a page's row.
pub(in crate::app) fn track_menu(row: u64) -> ElementId {
    ("track-menu", row).into()
}

impl Music {
    pub(super) fn preload_list_covers(&mut self, visible: std::ops::Range<usize>, window: &Window) {
        let grouped = self.grouped_rows();
        if (!grouped && !self.flat_list()) || self.route.is_podcast_show() {
            return;
        }
        let style = self.row_style(self.page_layout(window), true);
        if style == RowStyle::Album {
            return;
        }
        let header = usize::from(self.detail_list.inline_header);
        preload_rows(&mut self.artwork, visible, style.thumbnail(), |row| {
            let index = if grouped {
                let ListRow::Item(index) = self.list_rows.get(row.checked_sub(header)?)? else {
                    return None;
                };
                *index
            } else {
                row
            };
            self.rows
                .get(&self.page.shelves, index)?
                .track()
                .filter(|track| !track.details.unavailable)
        });
    }

    /// A row thumbnail that swaps to a play glyph while its row is hovered, or
    /// while it holds keyboard focus when `focused` is set, as on the web.
    /// Video and episode frames keep 16:9 instead of being cropped square.
    pub(in crate::app) fn row_thumbnail(
        &mut self,
        url: Option<&str>,
        edge: f32,
        shape: ArtworkShape,
        wide: bool,
        group: Option<&'static str>,
        focused: bool,
    ) -> Div {
        let frame_size = thumbnail_size(edge, wide);
        let image = url.and_then(|url| self.artwork.get(url, frame_size));
        let radius = shape.radius(edge);
        let frame = div()
            .size(px(edge))
            .flex_shrink_0()
            .relative()
            .flex()
            .items_center()
            .justify_center();
        let frame = match image {
            // The web rounds the square frame, leaving letterboxed video corners square.
            Some(image) => frame.child(
                img(image)
                    .w(frame_size.width)
                    .h(frame_size.height)
                    .when(!wide, |image| image.rounded(px(radius)))
                    .when(wide && edge == 48., |image| image.mt(px(1.)))
                    .object_fit(ObjectFit::Cover),
            ),
            None => frame.rounded(px(radius)).bg(self.theme.raised).child(icon(
                "music",
                edge.min(32.) * 0.6,
                self.theme.muted,
            )),
        };
        frame.children(group.map(|group| {
            self.play_scrim(group, 24.)
                .when(focused, |scrim| scrim.visible())
        }))
    }

    pub(super) fn play_scrim(&self, group: &'static str, glyph: f32) -> Div {
        div()
            .invisible()
            .group_hover(group, |style| style.visible())
            .absolute()
            .inset_0()
            .rounded(px(THUMBNAIL_SCRIM_RADIUS))
            .bg(rgba(THUMBNAIL_SCRIM))
            .flex()
            .items_center()
            .justify_center()
            .child(icon("play", glyph, self.theme.text))
    }

    /// Whether the player holds this song or collection, so its play button controls the player.
    pub(in crate::app) fn item_active(&self, item: &Item) -> bool {
        match item {
            Item::Track(track) => self.track_active(track),
            Item::Collection(collection) => {
                (self.active_id.is_some() || self.pending_playback_query().is_some())
                    && self.queue_plays(&collection.id, collection.details.playlist_id.as_deref())
            }
            Item::Navigation(_) => false,
        }
    }

    fn track_active(&self, track: &Track) -> bool {
        self.active_id.is_some()
            && self
                .playing_page_track()
                .is_some_and(|current| track.matches_playback(current))
    }

    pub(super) fn playing_page_track(&self) -> Option<&Track> {
        let queue = &self.library.queue;
        let current = queue.current();
        self.rows
            .restored_row(queue)
            .and_then(|row| self.row_item(row)?.track())
            .filter(|row| current.is_some_and(|track| track.id == row.id))
            .or(current)
    }

    /// The glyph on the play button of what the player holds: a speaker while it plays,
    /// which turns into Pause while `group` is hovered.
    pub(in crate::app) fn active_glyphs(
        &self,
        group: &'static str,
        edge: f32,
        color: Hsla,
    ) -> Vec<Svg> {
        let glyph = |name| icon(name, edge, color).absolute();
        if self.transport().status != media_controls::PlaybackStatus::Playing {
            return vec![glyph("play")];
        }
        vec![
            glyph("volume").group_hover(group, |glyph| glyph.invisible()),
            glyph("pause")
                .invisible()
                .group_hover(group, |glyph| glyph.visible()),
        ]
    }

    /// The round play button in the corner of a card's picture.
    pub(in crate::app) fn card_play_button(
        &self,
        id: impl Into<ElementId>,
        item: &str,
        active: bool,
    ) -> Stateful<Div> {
        let playing = active && self.transport().status == media_controls::PlaybackStatus::Playing;
        div()
            .id(id)
            .group("card-play")
            .role(Role::Button)
            .aria_label(format!("{} {item}", if playing { "Pause" } else { "Play" }))
            .absolute()
            .right(px(12.))
            .bottom(px(12.))
            .size(px(40.))
            .rounded_full()
            .bg(rgba(0x00000099))
            .hover(|style| {
                style
                    .right(px(8.))
                    .bottom(px(8.))
                    .size(px(48.))
                    .bg(gpui::black())
            })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .map(|button| {
                if active {
                    button.children(self.active_glyphs("card-play", 24., self.theme.text))
                } else {
                    button.child(icon("play", 24., self.theme.text))
                }
            })
    }

    /// A chart row's thumbnail followed by its movement arrow and position.
    fn ranked(&self, art: AnyElement, rank: Option<&ChartRank>, text_size: f32) -> AnyElement {
        let Some(rank) = rank else {
            return art;
        };
        let movement = rank.movement.map(|movement| match movement {
            ChartMovement::Up => icon("chart-up", 24., rgb(0x2ba640).into()),
            ChartMovement::Down => icon("chart-down", 24., rgb(0xe1002d).into()),
            ChartMovement::Same => icon("chart-same", 24., rgb(0xaaaaaa).into()),
        });
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .child(art)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().size(px(24.)).flex_shrink_0().children(movement))
                    .child(
                        div()
                            .w(px(28.))
                            .pl(px(4.))
                            .flex_shrink_0()
                            .text_size(px(text_size))
                            .line_height(px(text_size * 1.2))
                            .font_weight(FontWeight::MEDIUM)
                            .child(rank.position.clone()),
                    ),
            )
            .into_any_element()
    }

    /// The explicit badge and secondary line shared by rows and cards.
    pub(in crate::app) fn byline(
        &self,
        explicit: bool,
        runs: Vec<CreditRun>,
        size: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let full: String = runs.iter().map(CreditRun::label).collect();
        let text = self.linked_text(runs, cx);
        let line = div()
            .min_w_0()
            .text_size(px(size))
            .line_height(relative(1.2))
            .text_color(self.theme.muted);
        let line = if explicit {
            line.flex()
                .items_center()
                .gap(px(4.))
                .child(explicit_mark())
                .child(div().flex_1().min_w_0().one_line().child(text))
        } else {
            line.one_line().child(text)
        };
        full_text(line.id("byline"), full, self.theme)
    }

    fn playlist_credits(
        &self,
        artist: Vec<CreditRun>,
        album: CreditRun,
        explicit: bool,
        size: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let full = format!(
            "{} • {}",
            artist.iter().map(CreditRun::label).collect::<String>(),
            album.label()
        );
        let credits = div()
            .grid()
            .grid_cols_max_content(2)
            .min_w_0()
            .gap(px(4.))
            .child(div().one_line().child(self.linked_text(artist, cx)))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .gap(px(4.))
                    .child(div().flex_shrink_0().child("•"))
                    .child(div().one_line().child(self.linked_text(vec![album], cx))),
            );
        let line = div()
            .min_w_0()
            .text_size(px(size))
            .line_height(relative(1.2))
            .text_color(self.theme.muted)
            .when(explicit, |line| {
                line.flex()
                    .items_center()
                    .gap(px(4.))
                    .child(explicit_mark())
            })
            .child(credits);
        full_text(line.id("byline"), full, self.theme)
    }

    pub(super) fn collection_subtitle_runs(&self, item: &Item) -> Vec<CreditRun> {
        match item {
            Item::Collection(collection) if !collection.details.subtitle_runs.is_empty() => {
                collection.details.subtitle_runs.clone()
            }
            _ => vec![CreditRun::Plain(item.subtitle().into())],
        }
    }

    /// Text whose artist, album and show names open their pages, underlined
    /// on hover like the web's links. Clicking elsewhere on the text still
    /// reaches the row.
    pub(in crate::app) fn linked_text(
        &self,
        runs: Vec<CreditRun>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(link) = runs.iter().find_map(CreditRun::link) else {
            let text = runs.iter().map(CreditRun::label).collect::<String>();
            return ClampedText::single_line(left_to_right(text)).into_any_element();
        };
        CreditLine {
            key: format!("credit-line-{}", link.id).into(),
            spans: self.run_spans(runs, cx),
        }
        .into_any_element()
    }

    fn run_spans(&self, runs: Vec<CreditRun>, cx: &Context<Self>) -> Vec<CreditSpan> {
        runs.into_iter()
            .enumerate()
            .map(|(index, run)| {
                let text = left_to_right(run.label().to_owned());
                let span = div()
                    .min_w_0()
                    .one_line()
                    .child(ClampedText::single_line(text.clone()));
                let CreditRun::Link(link) = run else {
                    return CreditSpan {
                        text,
                        element: span.id(("text", index)),
                        link: false,
                    };
                };
                // The line clips each span at its text, which would cut a ring
                // down to a sliver, so focus underlines the link as cards do.
                CreditSpan {
                    text,
                    link: true,
                    element: span
                        .id(SharedString::from(format!("text-link-{}-{index}", link.id)))
                        .role(Role::Link)
                        .aria_label(link.title.clone())
                        .tab_index(0)
                        .focus_visible(|style| style.underline())
                        .cursor_pointer()
                        .hover(|style| style.underline())
                        .page_link(Route::Browse(link.clone()), cx)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            window.focus(&view.focus, cx);
                            view.navigate(Route::Browse(link.clone()), cx);
                        })),
                }
            })
            .collect()
    }

    fn mood_button(
        &self,
        link: BrowseLink,
        id: usize,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let accent = link
            .accent
            .map_or(self.theme.muted, |color| rgb(color).into());
        // The web's focus is a 1px blue line along the button's outer edge, over
        // the color. A border paints after children, so the focus line is this
        // button's border, always 1px and transparent until focused, while the
        // color is a child's border that fills the whole button.
        div()
            .id(("mood", id))
            .role(Role::Link)
            .aria_label(link.title.clone())
            .tab_index(0)
            .w(px(width))
            .h(px(48.))
            .flex_shrink_0()
            .relative()
            .rounded(px(8.))
            .border_1()
            .border_color(gpui::transparent_black())
            .bg(gpui::white().opacity(0.15))
            // The web darkens these on hover and focus rather than lightening them.
            .hover(|style| style.bg(rgb(0x212121)))
            .focus_visible(|style| style.bg(rgb(0x212121)).border_color(rgb(0x3ea6ff)))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px(-1.))
                    .left(px(-1.))
                    .w(px(width))
                    .h(px(48.))
                    .rounded(px(8.))
                    // A border, as on the web, so the fill curves where it meets the color.
                    .border_l(px(6.))
                    .border_color(accent)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(12.))
                            .pr(px(12. - hanging_space(14.)))
                            .pt(px(1.))
                            .text_size(px(14.))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::MEDIUM)
                            .child(ClampedText::hanging(&link.title, 2)),
                    ),
            )
            .page_link(Route::Browse(link.clone()), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.navigate(Route::Browse(link.clone()), cx);
            }))
            .into_any_element()
    }

    pub(super) fn item_row(
        &self,
        row: Stateful<Div>,
        group: &'static str,
        index: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        row.keyboard_control(self.theme)
            .group(group)
            .flex()
            .items_center()
            .gap(px(16.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_item_menu(index, window, cx);
                }),
            )
    }

    /// As on the web, a song row plays only from its title and thumbnail. A click
    /// anywhere else does nothing and keeps the arrow cursor, while Enter on the
    /// focused row still plays it.
    pub(super) fn song_row_click(
        &self,
        row: Stateful<Div>,
        index: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        row.role(Role::ListItem)
            .cursor_default()
            .on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
                if !click.is_keyboard() {
                    return;
                }
                window.focus(&view.focus, cx);
                view.play_item(index, cx);
            }))
    }

    /// The part of song row `index` that plays it on click: its thumbnail, or
    /// its title, which like the web's link reaches only as far as its text.
    pub(super) fn song_play_target(
        &self,
        id: &'static str,
        index: usize,
        content: impl IntoElement,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let track = self.row_item(index).and_then(Row::track);
        self.play_target(id, content, track, cx, move |view, cx| {
            view.play_item(index, cx)
        })
        .page_link(self.row_route(index), cx)
    }

    /// The picture of an album or playlist, which plays it.
    pub(super) fn collection_play_target(
        &self,
        id: impl Into<ElementId>,
        title: &str,
        play: PlaybackQuery,
        art: impl IntoElement,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(format!("Play {title}"))
            .keyboard_control(self.theme)
            .cursor_pointer()
            .queue_press(play.clone(), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                window.focus(&view.focus, cx);
                view.start_queue(play.clone(), cx);
            }))
            .child(art)
    }

    pub(in crate::app) fn play_target(
        &self,
        id: &'static str,
        content: impl IntoElement,
        track: Option<&Track>,
        cx: &Context<Self>,
        play: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .child(content)
            .play_press(track, cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                window.focus(&view.focus, cx);
                play(view, cx);
            }))
    }

    fn song_title(&self, index: usize, title: SharedString, cx: &Context<Self>) -> Div {
        div().flex().child(
            self.song_play_target("song-title", index, ClampedText::single_line(title), cx)
                .min_w_0()
                .one_line(),
        )
    }

    pub(in crate::app) fn current_song_button(
        &self,
        art: AnyElement,
        scrim: bool,
        glyph: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.current_track_control(div().id("current-song").child(art), None, scrim, glyph, cx)
            .into_any_element()
    }

    pub(super) fn episode_play_button(
        &self,
        button: Stateful<Div>,
        track: &Track,
        index: usize,
        group: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if self.track_active(track) {
            return self.current_track_control(button, Some(&track.title), true, 24., cx);
        }
        button
            .role(Role::Button)
            .aria_label(format!("Play {}", track.title))
            .relative()
            .cursor_pointer()
            .child(self.play_scrim(group, 24.))
            .play_press(Some(track), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                window.focus(&view.focus, cx);
                view.play_item(index, cx);
            }))
    }

    fn current_track_control(
        &self,
        button: Stateful<Div>,
        title: Option<&str>,
        scrim: bool,
        glyph: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let action = if self.transport().status == media_controls::PlaybackStatus::Playing {
            "Pause"
        } else {
            "Play"
        };
        let label = match title {
            Some(title) => SharedString::from(format!("{action} {title}")),
            None => SharedString::from(action),
        };
        let overlay = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .when(scrim, |d| {
                d.rounded(px(THUMBNAIL_SCRIM_RADIUS))
                    .bg(rgba(THUMBNAIL_SCRIM))
            })
            .children(self.active_glyphs("current-song", glyph, self.theme.text));
        button
            .group("current-song")
            .role(Role::Button)
            .aria_label(label)
            .relative()
            .cursor_pointer()
            .child(overlay)
            .map(|button| self.toggle_play_target(button, cx))
    }

    /// The play button of what the player holds, as large as its glyph.
    pub(in crate::app) fn active_button(&self, group: &'static str, edge: f32) -> Stateful<Div> {
        let playing = self.transport().status == media_controls::PlaybackStatus::Playing;
        div()
            .id(group)
            .group(group)
            .role(Role::Button)
            .aria_label(if playing { "Pause" } else { "Play" })
            .size(px(edge))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .children(self.active_glyphs(group, edge, self.theme.text))
    }

    /// Makes `button` pause and resume the player.
    pub(in crate::app) fn toggle_play_target(
        &self,
        button: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button.on_click(cx.listener(|view, click: &ClickEvent, window, cx| {
            cx.stop_propagation();
            if !click.is_keyboard() {
                window.focus(&view.focus, cx);
            }
            // The second click of a double-click must not pause the song the first one played.
            if click.click_count() < 2 {
                view.toggle_play(cx);
            }
        }))
    }

    pub(super) fn item_row_menu(
        &self,
        name: &'static str,
        index: usize,
        group: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.row_menu_button((name, index), cx, move |view, window, cx| {
            view.open_item_menu(index, window, cx);
        })
        .opacity(0.)
        .group_hover(group, |style| style.opacity(1.))
        .menu_focus_style(self.theme, self.quiet_menu_button, |style| {
            style.opacity(1.)
        })
    }

    /// Gives a row's menu its room only while the row is hovered. The button stays at the
    /// row's end, so its open menu doesn't move once the pointer leaves the row.
    fn row_menu_slot(
        &self,
        index: usize,
        menu: Stateful<Div>,
        width: f32,
        keyboard_controls: bool,
    ) -> Stateful<Div> {
        div()
            .id(("menu-slot", index))
            .flex_shrink_0()
            .flex()
            .justify_end()
            .overflow_hidden()
            .w(px(width))
            .child(
                menu.size(px(width))
                    .flex_shrink_0()
                    .when(keyboard_controls, |menu| menu.opacity(1.))
                    .when(!self.quiet_menu_button, |menu| {
                        menu.inset_keyboard_control(self.theme)
                    }),
            )
    }

    pub(super) fn episode_menu(
        &self,
        name: &'static str,
        index: usize,
        group: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.item_row_menu(name, index, group, cx)
            .absolute()
            .right(px(16.))
            .size(px(36.))
            .bg(linear_gradient(
                90.,
                linear_color_stop(gpui::black().opacity(0.6), 0.),
                linear_color_stop(self.theme.bg, 1.),
            ))
    }

    pub(super) fn compact_title(
        &self,
        item: &Item,
        index: usize,
        text_size: f32,
        explicit: bool,
        title_route: Option<Route>,
        cx: &Context<Self>,
    ) -> Div {
        let byline = match item.track() {
            Some(track) => track.visible_runs(),
            None => self.collection_subtitle_runs(item),
        };
        self.compact_heading(item, index, text_size, title_route, cx)
            .child(self.byline(explicit, byline, text_size, cx))
    }

    fn compact_heading(
        &self,
        item: &Item,
        index: usize,
        text_size: f32,
        title_route: Option<Route>,
        cx: &Context<Self>,
    ) -> Div {
        let title = left_to_right(item.title().to_owned());
        let heading = match item.track() {
            Some(track) if !track.details.unavailable => {
                self.song_title(index, title, cx).into_any_element()
            }
            _ if let Some(route) = title_route => div()
                .id(("chart-title", index))
                .role(Role::Link)
                .aria_label(item.title().to_owned())
                .tab_index(0)
                .focus_visible(|style| style.underline())
                .hover(|style| style.underline())
                .cursor_pointer()
                .page_link(route.clone(), cx)
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    window.focus(&view.focus, cx);
                    view.navigate(route.clone(), cx);
                }))
                .child(ClampedText::single_line(title))
                .into_any_element(),
            _ => ClampedText::single_line(title).into_any_element(),
        };
        let gap = if text_size >= 16. { 4. } else { 3.75 };
        row_title(heading, item.title(), text_size, gap, self.theme)
    }

    /// A song's artist and album columns, which share the line as on the web. A play count the
    /// line can't hold is left out, as a cut number reads as a different one.
    pub(in crate::app) fn shelf_song_byline(
        &self,
        columns: &[Vec<CreditRun>],
        explicit: bool,
        size: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (line, full, widths) = self.song_columns(columns, explicit, size, window, cx);
        let byline = full_text(div().id("byline").min_w_0(), full, self.theme);
        let Some(uncounted) = without_play_count(columns) else {
            return byline.child(line);
        };
        let (uncounted, ..) = self.song_columns(&uncounted, explicit, size, window, cx);
        byline.child(whole_play_count(line, uncounted, widths, px(size * 1.2)))
    }

    fn song_columns(
        &self,
        columns: &[Vec<CreditRun>],
        explicit: bool,
        size: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> (Div, String, ColumnWidths) {
        let measure = |text: &str| {
            let text = left_to_right(text.to_owned());
            text_width(&text, window.text_style().font(), px(size), window)
        };
        let separator = "•";
        let separator_width = measure(separator);
        let mut placed = TextLine::new(window);
        let mut full = String::new();
        let mut widths = ColumnWidths::default();
        if explicit {
            widths.fixed +=
                window.pixel_snap(px(EXPLICIT_MARK)) + window.pixel_snap(px(EXPLICIT_GAP));
        }
        let mut line = div()
            .min_w_0()
            .flex()
            .items_center()
            .text_size(px(size))
            .line_height(relative(1.2))
            .text_color(self.theme.muted)
            .when(explicit, |line| {
                line.child(
                    icon("explicit", EXPLICIT_MARK, gpui::white().opacity(0.7))
                        .flex_shrink_0()
                        .mr(px(EXPLICIT_GAP)),
                )
            });
        for (index, runs) in columns.iter().enumerate() {
            let label: String = runs.iter().map(CreditRun::label).collect();
            let separated = index > 0;
            let separator_margin = separated.then(|| {
                full.push_str(" • ");
                placed.skip(px(4.));
                let before = placed.push(separator_width);
                placed.skip(px(4.));
                before
            });
            // Linked runs are separate text elements.
            let mut column = TextLine::new(window);
            let mut width = px(0.);
            if runs.iter().any(|run| run.link().is_some()) {
                for run in runs {
                    let run = measure(run.label());
                    column.push(run);
                    width += run;
                }
            } else {
                width = measure(&label);
                column.push(width);
            }
            let after = placed.push_box(width, column.drawn_width());
            full.push_str(&label);
            let drawn = match separator_margin {
                Some(before) => {
                    widths.fixed += before;
                    placed.text_box(separator_width) + after + column.drawn_width()
                }
                None => column.drawn_width(),
            };
            widths.columns.push(drawn);
            line = line.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .clip_sides()
                    .max_w(drawn + LAST_MARK)
                    .when_some(separator_margin, |line, before| {
                        line.ml(before)
                            .child(div().flex_shrink_0().mr(after).child(separator))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .one_line()
                            .child(self.linked_text(runs.clone(), cx)),
                    ),
            );
        }
        (line, full, widths)
    }

    /// A song's Like and Dislike buttons, as every song row shows them.
    fn rating_buttons(
        &self,
        track: Arc<Track>,
        id: u64,
        cx: &Context<Self>,
    ) -> (Stateful<Div>, Stateful<Div>) {
        let liked = self.is_liked(&track);
        let like_track = track.clone();
        let assisted_like = track.clone();
        let like = tinted_button(
            ("like", id),
            if liked { "thumb-up-filled" } else { "thumb-up" },
            if liked {
                "Remove from liked music"
            } else {
                "Like song"
            },
            rgb(0xf1f1f1),
            self.theme,
        )
        .size(px(36.))
        .keyboard_control(self.theme)
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_like(&like_track, cx);
        }))
        .on_a11y_action(
            AccessibleAction::Click,
            assistive_press(cx, move |view, _, cx| view.toggle_like(&assisted_like, cx)),
        );
        let disliked = is_disliked(&self.ratings, &track);
        let bounds = HintAnchor::default();
        let measured = bounds.clone();
        // The web hangs a guest's sign-in prompt from the Like and Dislike pair, which has
        // 7.5px of its own space after it.
        let press_dislike = Rc::new(
            move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                view.toggle_dislike(&track, window, cx);
                if let Some(overlay) = &mut view.overlay
                    && matches!(overlay.kind, Overlay::SignInPrompt(_))
                {
                    let dislike = bounds.get();
                    overlay.placement = Some(OverlayPlacement::Button(Bounds::from_corners(
                        dislike.origin - point(px(36. + 2.5), px(0.)),
                        dislike.bottom_right() + point(px(7.5), px(0.)),
                    )));
                }
            },
        );
        let assisted_dislike = press_dislike.clone();
        let dislike = tinted_button(
            ("dislike", id),
            if disliked {
                "thumb-down-filled"
            } else {
                "thumb-down"
            },
            if disliked {
                "Remove dislike"
            } else {
                "Dislike song"
            },
            rgb(0xf1f1f1),
            self.theme,
        )
        .size(px(36.))
        .keyboard_control(self.theme)
        .when(self.account.is_none(), |button| {
            button.child(
                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
        })
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            press_dislike(view, window, cx);
        }))
        .on_a11y_action(
            AccessibleAction::Click,
            assistive_press(cx, move |view, window, cx| {
                assisted_dislike(view, window, cx)
            }),
        );
        (like, dislike)
    }

    // Group hover changes layout on pointer movement. After a scroll, use
    // this frame's row bounds so a stationary pointer gets the right buttons.
    fn row_with_hover(
        render: impl FnOnce(RowFrame, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Canvas<AnyElement> {
        canvas(
            move |bounds, window, cx| {
                let mouse = window.mouse_position();
                let hovered = !window.last_input_was_keyboard()
                    && !window.last_input_was_touch()
                    && !cx.has_active_drag()
                    && bounds.contains(&mouse)
                    && window.content_mask().bounds.contains(&mouse);
                let mut row = render(
                    RowFrame {
                        hovered,
                        bottom: bounds.bottom(),
                    },
                    window,
                    cx,
                );
                row.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                row
            },
            |_, mut row, window, cx| row.paint(window, cx),
        )
    }

    pub(in crate::app) fn shelf_song_row(
        row: Stateful<Div>,
        controls: Stateful<Div>,
        collapsed: Pixels,
        focused: bool,
    ) -> Canvas<AnyElement> {
        Self::row_with_hover(move |frame, _, _| {
            row.child(controls.when(!focused && !frame.hovered, |slot| slot.w(collapsed)))
                .into_any_element()
        })
    }

    /// A shelf song row's Like, Dislike and More, which the web shows on hover or while
    /// the row holds keyboard focus, taking the title's room only then.
    pub(in crate::app) fn song_row_controls(
        &self,
        track: &Arc<Track>,
        id: usize,
        group: &'static str,
        menu: Stateful<Div>,
        keyboard_controls: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        const WIDTH: f32 = 36. + 2.5 + 36. + 16. + 36. + 8.;
        let (like, dislike) = self.rating_buttons(track.clone(), id as u64, cx);
        div()
            .id(("quick-controls", id))
            .flex_shrink_0()
            .flex()
            .justify_end()
            .items_center()
            .h(px(36.))
            .overflow_hidden()
            .pr(px(8.))
            .w(px(WIDTH))
            .when(!keyboard_controls, |slot| slot.opacity(0.))
            .group_hover(group, |style| style.opacity(1.))
            // The slot clips at the buttons' edges, so their rings sit inside them.
            .child(like.inset_keyboard_control(self.theme))
            .child(dislike.ml(px(2.5)).inset_keyboard_control(self.theme))
            .child(
                menu.size(px(36.))
                    .opacity(1.)
                    .ml(px(16.))
                    .when(!self.quiet_menu_button, |menu| {
                        menu.inset_keyboard_control(self.theme)
                    }),
            )
    }

    /// A shelf arrow pressed from the keyboard focuses the item it brought in, once drawn.
    /// An item that takes no focus still ends the request, so it never fires later.
    pub(super) fn focus_brought_in(
        &mut self,
        id: usize,
        focus: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.card_focus != Some(id) {
            return;
        }
        self.card_focus = None;
        if let Some(focus) = focus.cloned() {
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shelves and grids pass each card's item, position, width and layouts separately"
    )]
    pub(in crate::app) fn card(
        &mut self,
        item: Item,
        id: usize,
        width: f32,
        layout: ShelfLayout,
        page: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Item::Navigation(link) = item {
            return self.mood_button(Arc::unwrap_or_clone(link), id, width, cx);
        }
        let text_size = page.text_size();
        if layout == ShelfLayout::Songs {
            let art_edge = song_art_edge(&item);
            let row_height = if art_edge > 48. { 80. } else { 48. };
            let ranked_collection = match &item {
                Item::Collection(collection) if collection.details.rank.is_some() => {
                    Some(collection)
                }
                _ => None,
            };
            let play = ranked_collection.and_then(|collection| {
                PlaybackQuery::collection(collection, PlaybackOrder::Original)
            });
            let title_route = play.as_ref().and_then(|_| self.row_route(id));
            // As in list rows, a greyed-out song gets no play button and no hover controls.
            let unavailable = item.track().is_some_and(|track| track.details.unavailable);
            let group = if unavailable {
                "unavailable-row"
            } else {
                "music-row"
            };
            let has_play = !unavailable && (ranked_collection.is_none() || play.is_some());
            let song = item.track().is_some() && !unavailable;
            let active = (song || play.is_some()) && self.item_active(&item);
            let art = if unavailable {
                unavailable_art(art_edge)
            } else {
                self.row_thumbnail(
                    item.thumbnail(),
                    art_edge,
                    item.artwork_shape(),
                    item.wide_thumbnail(),
                    (has_play && !active).then_some("music-row"),
                    false,
                )
                .into_any_element()
            };
            let art = if active {
                self.current_song_button(art, true, 24., cx)
            } else if song {
                self.song_play_target("song-art", id, art, cx)
                    .role(Role::Button)
                    .aria_label(format!("Play {}", item.title()))
                    .into_any_element()
            } else if let Some(play) = play {
                self.collection_play_target(("chart-cover-play", id), item.title(), play, art, cx)
                    .into_any_element()
            } else {
                art
            };
            let columns = item
                .track()
                .and_then(|track| track.details.byline_columns.as_deref());
            let text = match columns {
                Some(columns) => self
                    .compact_heading(&item, id, text_size, title_route.clone(), cx)
                    .child(self.shelf_song_byline(columns, item.explicit(), text_size, window, cx)),
                None => self.compact_title(
                    &item,
                    id,
                    text_size,
                    item.explicit(),
                    title_route.clone(),
                    cx,
                ),
            };
            let rated = match &item {
                Item::Track(track) if song => Some(track),
                _ => None,
            };
            let focus = (!unavailable).then(|| {
                window
                    .use_keyed_state(("quick-pick-focus", id), cx, |_, cx| {
                        cx.focus_handle().tab_index(0)
                    })
                    .read(cx)
                    .clone()
                    .tab_stop(title_route.is_none())
            });
            self.focus_brought_in(id, focus.as_ref(), window, cx);
            let keyboard_controls = window.last_input_was_keyboard()
                && focus
                    .as_ref()
                    .is_some_and(|focus| focus.contains_focused(window, cx));
            let row = self
                .item_row(
                    div()
                        .id(("quick-pick", id))
                        .aria_label(item.spoken_name())
                        .when_some(focus.as_ref(), |row, focus| row.track_focus(focus)),
                    group,
                    id,
                    cx,
                )
                .when(unavailable, |row| row.opacity(0.6).cursor_default())
                .when(title_route.is_some(), |row| row.tab_stop(false))
                .w(px(width))
                .h(px(row_height))
                .pl(px(8.))
                .rounded(px(4.))
                .when(active, |row| row.bg(gpui::white().opacity(0.1)))
                .child(self.ranked(art, item.rank(), text_size))
                .child(text);
            let row = if song {
                self.song_row_click(row, id, cx)
            } else {
                row.role(Role::Link)
                    .page_link(self.row_route(id), cx)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus, cx);
                        view.play_item(id, cx);
                    }))
            };
            if unavailable {
                return row.into_any_element();
            }
            let menu = self.item_row_menu("quick-menu", id, group, cx);
            let (controls, collapsed) = if let Some(track) = rated {
                (
                    self.song_row_controls(track, id, group, menu, keyboard_controls, cx),
                    px(8.),
                )
            } else {
                (self.row_menu_slot(id, menu, 40., keyboard_controls), px(0.))
            };
            return Self::shelf_song_row(row, controls, collapsed, keyboard_controls)
                .w(px(width))
                .h(px(row_height))
                .into_any_element();
        }
        let title = item.title().to_owned();
        let spoken_name = item.spoken_name();
        let role = item.role();
        let card_size = ShelfSize::new(width, text_size, layout);
        let subtitle = self.card_subtitle(&item, width, text_size, cx);
        let track = matches!(item, Item::Track(_));
        let height = card_size.art_height;
        let image = item
            .thumbnail()
            .and_then(|url| self.artwork.get(url, size(px(width), px(height))));
        let artist = matches!(item.artwork_shape(), ArtworkShape::Circle);
        let play = match &item {
            Item::Collection(collection) => {
                PlaybackQuery::collection(collection, PlaybackOrder::Original)
            }
            _ => None,
        };
        let active = (track || play.is_some()) && self.item_active(&item);
        let link_route = Route::of_item(&item);
        let collection = match item {
            Item::Collection(collection) => Some(collection),
            _ => None,
        };
        let controls = play.as_ref().map(|_| {
            window
                .use_keyed_state(("card-controls", id), cx, |_, cx| {
                    (
                        cx.focus_handle().tab_index(0).tab_stop(true),
                        cx.focus_handle().tab_index(0).tab_stop(true),
                    )
                })
                .read(cx)
                .clone()
        });
        let card_focus_key = if controls.is_some() {
            "card-group-focus"
        } else {
            "card-focus"
        };
        let focus = window
            .use_keyed_state((card_focus_key, id), cx, |_, cx| {
                cx.focus_handle().tab_index(0).tab_stop(controls.is_none())
            })
            .read(cx)
            .clone();
        self.focus_brought_in(id, Some(&focus), window, cx);
        let creator_focus = window
            .use_keyed_state(("card-creator-focus", id), cx, |_, cx| {
                cx.focus_handle().tab_index(0).tab_stop(true)
            })
            .read(cx)
            .clone();
        let play_focused = window.last_input_was_keyboard()
            && controls
                .as_ref()
                .is_some_and(|(play, _)| play.is_focused(window));
        let keyboard_focus = window.last_input_was_keyboard()
            && match &controls {
                Some((_, menu)) => {
                    play_focused || menu.is_focused(window) || focus.is_focused(window)
                }
                None => focus.contains_focused(window, cx) && !creator_focus.is_focused(window),
            };
        let menu_collection = collection.clone();
        let open_menu = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            match &menu_collection {
                Some(collection) => view.open_collection_menu((**collection).clone(), window, cx),
                None => view.open_item_menu(id, window, cx),
            }
        };
        let radius = if artist { width / 2. } else { 8. };
        let mut art = div()
            .relative()
            .w(px(width))
            .h(px(height))
            .flex()
            .items_center()
            .justify_center()
            .when(!track && image.is_none(), |art| {
                art.child(icon("music", 32., self.theme.muted))
            })
            .picture(image, radius, self.theme.raised);
        let scrim = linear_gradient(
            180.,
            linear_color_stop(rgba(0x00000080), 0.),
            linear_color_stop(rgba(0x00000000), 0.5),
        );
        // One hover layer holds the web's top scrim and play button.
        let mut hover = div()
            .when(!keyboard_focus && !active, |layer| {
                if controls.is_some() {
                    layer.opacity(0.)
                } else {
                    layer.invisible()
                }
            })
            .group_hover("music-card", |style| {
                let style = style.visible().opacity(1.);
                if artist {
                    return style;
                }
                style.bg(scrim)
            })
            .when(active, |layer| layer.bg(scrim))
            .absolute()
            .inset_0()
            .rounded(px(radius));
        if let (Some(query), Some((play_focus, _))) = (play, &controls) {
            let button = self
                .card_play_button(("card-play", id), &title, active)
                .track_focus(play_focus)
                .when(play_focused, |button| {
                    button.child(
                        div()
                            .absolute()
                            .top(px(-4.))
                            .left(px(-4.))
                            .size(px(48.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(gpui::white())
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(0.), rgb(0x3ea6ff).into())
                                    .spread_radius(px(2.))
                                    .inset(),
                            ]),
                    )
                });
            hover = hover.child(if active {
                self.toggle_play_target(button, cx)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            } else {
                button.queue_press(query.clone(), cx).on_click(cx.listener(
                    move |view, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(&view.focus, cx);
                        view.start_queue(query.clone(), cx);
                    },
                ))
            });
        }
        if track {
            art = art.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius))
                    .when(active, |layer| layer.bg(rgba(0x00000080)))
                    .group_hover("music-card", |layer| layer.bg(rgba(0x00000080)))
                    .play_press(self.row_item(id).and_then(Row::track), cx)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if active {
                        self.toggle_play_target(self.active_button("card-play", 48.), cx)
                            .into_any_element()
                    } else {
                        icon("play", 48., self.theme.text).into_any_element()
                    }),
            );
        } else if controls.is_some() || !artist {
            art = art.child(hover);
        }
        if collection
            .as_ref()
            .is_some_and(|collection| collection.details.upcoming)
        {
            art = art.child(
                badge("Coming soon", 20., gpui::white(), rgb(0x030303).into())
                    .absolute()
                    .left(px(8.))
                    .top(px(8.))
                    .px(px(4.))
                    .rounded(px(4.)),
            );
        }
        if let Some(collection) = &collection {
            art = art.children(self.card_creator(
                collection,
                ("card-creator", id),
                &creator_focus,
                cx,
            ));
        }
        let open = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            window.focus(&view.focus, cx);
            if let Some(collection) = &collection {
                view.navigate(
                    Route::Browse(BrowseLink::new(
                        collection.id.clone(),
                        collection.title.clone(),
                    )),
                    cx,
                );
            } else {
                view.play_item(id, cx);
            }
        };
        // As on the web, a card opens from its picture or its title, which reaches only as far
        // as its text. The rest of the card does nothing.
        let press = |target: Stateful<Div>| {
            let open = open.clone();
            target
                .cursor_pointer()
                .page_link(link_route.clone(), cx)
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    open(view, window, cx);
                }))
        };
        let heading = press(card_title(&title, text_size, artist).id(("card-title", id)))
            .play_press(self.row_item(id).and_then(Row::track), cx)
            .hover(|title| title.underline())
            .when(controls.is_some(), |heading| {
                heading
                    .when(focus.contains_focused(window, cx), |title| {
                        title.playlist_enter(link_route.clone(), cx)
                    })
                    .role(Role::Link)
                    .aria_label(title)
                    .tab_index(0)
                    .focus_visible(|style| {
                        style.shadow(vec![
                            BoxShadow::new(px(0.), px(0.), rgb(0x3ea6ff).into())
                                .spread_radius(px(1.))
                                .inset(),
                        ])
                    })
            });
        let reveal = self
            .detail_list
            .reveal_card
            .take_if(|target| target.is_focused(window) && focus.contains(target, window))
            .is_some();
        div()
            .when(reveal, |card| {
                let menu = keyboard_focus && !play_focused && !focus.is_focused(window);
                let on_art = play_focused || creator_focus.is_focused(window);
                card.on_children_prepainted(move |parts, window, _| {
                    let [art, title, subtitle] = parts.as_slice() else {
                        return;
                    };
                    let mut area = art.union(subtitle).dilate(px(8.));
                    let height = window.content_mask().bounds.size.height;
                    // More sits at the top. Play and the title sit at the bottom.
                    if area.size.height > height && !menu {
                        let bottom = if on_art {
                            (title.bottom() + px(4.))
                                .min(art.bottom() + (height - px(64.)).max(px(0.)))
                        } else {
                            area.bottom()
                        };
                        area.origin.y = bottom - height;
                    }
                    area.size.height = area.size.height.min(height);
                    window.request_autoscroll(area);
                })
            })
            .id(("card", id))
            // A playable collection's card leaves its play button and title link to speak.
            .when(controls.is_none(), |card| {
                card.role(role).aria_label(spoken_name)
            })
            .track_focus(&focus)
            .when(focus.is_focused(window), |card| {
                card.playlist_enter(link_route.clone(), cx)
            })
            .keyboard_focus_style(self.theme, |style| style)
            .w(px(width))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .when(artist, |card| card.items_center())
            .child(
                press(art.id(("card-art", id)).group("music-card")).when(!artist, |art| {
                    art.child(
                        div()
                            .absolute()
                            .right(px(4.))
                            .top(px(8.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                self.menu_button(("card-menu", id), cx, open_menu.clone())
                                    .when_some(controls.as_ref(), |button, (_, menu)| {
                                        button.track_focus(menu)
                                    })
                                    .size(px(36.))
                                    .opacity(0.)
                                    .group_hover("music-card", |style| style.opacity(1.))
                                    .when(keyboard_focus && !play_focused, |menu| menu.opacity(1.))
                                    .menu_focus_style(
                                        self.theme,
                                        self.quiet_menu_button,
                                        |style| style.opacity(1.),
                                    ),
                            ),
                    )
                }),
            )
            .child(card_title_line(heading, text_size, artist))
            .child(subtitle)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    open_menu(view, window, cx);
                }),
            )
            .on_click(cx.listener(move |view, click: &ClickEvent, window, cx| {
                if click.is_keyboard() {
                    open(view, window, cx);
                }
            }))
            .into_any_element()
    }

    /// A card's muted second text: its marks, then the credits, whose names open their pages.
    pub(in crate::app) fn card_subtitle(
        &self,
        item: &Item,
        width: f32,
        text_size: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let credits = item.card_subtitle().to_owned();
        let centered = matches!(item.artwork_shape(), ArtworkShape::Circle);
        let indent = item.badge_indent(text_size);
        let subtitle = match item {
            Item::Collection(collection) if !collection.details.subtitle_runs.is_empty() => {
                CardSubtitle {
                    runs: collection.details.subtitle_runs.clone(),
                    indent,
                    width: px(width),
                    hanging: !centered,
                    view: cx.weak_entity(),
                }
                .into_any_element()
            }
            _ => {
                let text = format!("{indent}{}", item.card_subtitle());
                if centered {
                    ClampedText::new(left_to_right(text), CARD_TEXT_LINES)
                } else {
                    ClampedText::hanging(&text, CARD_TEXT_LINES)
                }
                .into_any_element()
            }
        };
        let (pinned, explicit) = (item.pinned(), item.explicit());
        let badge = |name, size| {
            div()
                .h(px(text_size * 1.2))
                .flex()
                .items_center()
                .child(icon(name, size, self.theme.muted))
        };
        div()
            .id("subtitle")
            .spoken(credits)
            .relative()
            .mt(px(if text_size < 16. { 3. } else { 3.4 }))
            .w_full()
            .text_size(px(text_size))
            .line_height(relative(1.2))
            .text_color(self.theme.muted)
            .when(centered, |line| line.text_center())
            .when(pinned || explicit, |line| {
                line.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .flex()
                        .gap(px(4.))
                        .when(pinned, |line| line.child(badge("playlist-pin", 14.)))
                        .when(explicit, |line| line.child(badge("explicit", 16.))),
                )
            })
            .child(
                div()
                    .when(!centered, |line| line.hanging_space(text_size))
                    .child(subtitle),
            )
    }

    /// The round picture of a playlist's owner in its artwork's corner, which opens their page.
    pub(in crate::app) fn card_creator(
        &mut self,
        collection: &Collection,
        id: impl Into<ElementId>,
        focus: &FocusHandle,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (url, owner) = collection.details.thumbnail_corner.as_deref()?;
        let image = self.artwork.get(url, size(px(24.), px(24.)))?;
        let owner = owner.clone();
        Some(
            div()
                .id(id)
                .role(Role::Link)
                .aria_label(owner.title.clone())
                .track_focus(focus)
                .keyboard_focus_style(self.theme, |style| style)
                .absolute()
                .left(px(8.))
                .bottom(px(8.))
                .size(px(24.))
                .rounded_full()
                .border_1()
                .border_color(gpui::white().opacity(0.5))
                .cursor_pointer()
                .child(
                    img(image)
                        .size_full()
                        .rounded_full()
                        .object_fit(ObjectFit::Cover),
                )
                .page_link(Route::Browse(owner.clone()), cx)
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.navigate(Route::Browse(owner.clone()), cx);
                })),
        )
    }

    fn row_style(&self, page: PageLayout, track: bool) -> RowStyle {
        if self.route.is_artist() || self.song_table() {
            // Below 936px the web stacks Top songs' columns under the title.
            if page.tier == Tier::Narrow {
                RowStyle::ArtistStacked
            } else {
                RowStyle::ArtistTable
            }
        } else if self.route.is_album() && track {
            RowStyle::Album
        } else if self.page.header.is_some() {
            RowStyle::Playlist
        } else if matches!(self.route, Route::Search(_)) {
            RowStyle::Search
        } else {
            RowStyle::List
        }
    }

    pub(in crate::app) fn row(
        &mut self,
        index: usize,
        has_next_item: bool,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = self.row_at(index);
        if let Row::Navigation(link) = item {
            return self
                .navigation(link.as_ref().clone(), ("browse-link", index), cx)
                .w_full()
                .h(px(64.))
                .px(px(inset))
                .into_any_element();
        }
        let track = item.track().is_some();
        let page = self.page_layout(window);
        let song_table = self.song_table();
        let style = self.row_style(page, track);
        let divider = track
            && if song_table {
                index + 1 < self.rows.len()
            } else {
                style.artist() && has_next_item
            };
        let divided =
            matches!(&self.route, Route::Search(search) if search.filter != SearchFilter::All);
        let render = cx.processor(move |view, frame, window, cx| {
            view.row_content(index, style, page, frame, window, cx)
        });
        let row = Self::row_with_hover(render).w_full().h(px(style.height()));
        div()
            .w_full()
            .px(px(inset))
            .child(row)
            // The web's Find in playlist results sit edge to edge.
            .when(
                track && style.gap() > 0. && self.playlist_find.is_none(),
                |d| d.pb(px(style.gap())),
            )
            .when(divided || divider, |d| {
                d.child(div().h(px(1.)).bg(gpui::white().opacity(0.1)))
            })
            .into_any_element()
    }

    fn row_content(
        &mut self,
        index: usize,
        style: RowStyle,
        page: PageLayout,
        RowFrame { hovered, bottom }: RowFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = self.row_at(index).into_item();
        let hovered = hovered && self.overlay.is_none();
        let text_size = page.text_size();
        let song_table = self.song_table();
        let track = item.track();
        let explicit = item.explicit();
        let wide = item.wide_thumbnail();
        // A greyed-out song uses its own hover group so it never shows a play
        // button or rating controls, while editable playlists can still reveal its menu.
        let unavailable = track.is_some_and(|track| track.details.unavailable);
        let song = track.is_some() && !unavailable;
        // Album and playlist songs can be selected, like the web's.
        let selectable = !unavailable
            && track.is_some()
            && (song_table || matches!(style, RowStyle::Album | RowStyle::Playlist));
        // While songs are selected, a click anywhere on a row selects it, so its play
        // button and controls stay away.
        let selecting = selectable && !self.selected_songs.is_empty();
        let group = if unavailable {
            "unavailable-row"
        } else if selecting {
            "selecting-row"
        } else {
            "music-row"
        };
        // Guest likes move when a song is inserted or removed above them. The list
        // moves its handle with the song, including a focused row outside the viewport.
        let guest_likes = self.guest_likes();
        let key = if guest_likes {
            ElementId::from(&self.detail_list.handle(index, cx))
        } else {
            ("song-focus", index).into()
        };
        let focus = window.use_keyed_state(key, cx, |_, cx| {
            cx.focus_handle().tab_index(0).tab_stop(true)
        });
        let row_id = if guest_likes {
            focus.entity_id().as_u64()
        } else {
            index as u64
        };
        let focus = focus.read(cx);
        let row_focused = window.last_input_was_keyboard() && focus.contains_focused(window, cx);
        let keyboard_controls = !unavailable && !selecting && row_focused;
        // Like the web's, an artist's or profile's row has nothing to play.
        let play = match &item {
            Item::Collection(collection) => {
                PlaybackQuery::collection(collection, PlaybackOrder::Original)
            }
            _ => None,
        };
        let active = (track.is_some() || play.is_some()) && self.item_active(&item);
        let art = if style == RowStyle::Album {
            div()
                // Below 616px the web narrows the track number column to 32px.
                .size(px(if page.window < 616. { 32. } else { 48. }))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(text_size))
                .line_height(relative(1.2))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xaaaaaa))
                .when(!active, |d| {
                    d.child(
                        div()
                            .when(keyboard_controls, |d| d.invisible())
                            .group_hover("music-row", |d| d.invisible())
                            .child((index + 1).to_string()),
                    )
                    .child(
                        div()
                            .when(!keyboard_controls, |d| d.invisible())
                            .group_hover("music-row", |d| d.visible())
                            .absolute()
                            .child(icon("play", 24., self.theme.text)),
                    )
                })
                .relative()
                .into_any_element()
        } else {
            let thumbnail = item.thumbnail().map(str::to_owned).or_else(|| {
                self.page
                    .header
                    .as_ref()
                    .and_then(|header| header.thumbnail.clone())
            });
            if unavailable {
                unavailable_art(style.thumbnail())
            } else {
                self.row_thumbnail(
                    thumbnail.as_deref(),
                    style.thumbnail(),
                    item.artwork_shape(),
                    wide,
                    (!active && !selecting && (track.is_some() || play.is_some())).then_some(group),
                    keyboard_controls,
                )
                .into_any_element()
            }
        };
        let art = if active {
            self.current_song_button(art, style != RowStyle::Album, 24., cx)
        } else if let Some(play) = play {
            self.collection_play_target(("row-play", index), item.title(), play, art, cx)
                .into_any_element()
        } else if !song || selecting {
            art
        } else {
            let id = if style == RowStyle::Album {
                "song-number"
            } else {
                "song-art"
            };
            self.song_play_target(id, index, art, cx)
                .role(Role::Button)
                .aria_label(format!("Play {}", item.title()))
                .into_any_element()
        };
        let art = self.ranked(art, item.rank(), text_size);
        let title = item.title().to_owned();
        let shown = left_to_right(title.clone());
        let badge = match &item {
            Item::Track(track) if track.details.live => Some(live_badge()),
            Item::Collection(collection)
                if style == RowStyle::Search && collection.details.new_release =>
            {
                Some(badge(
                    "NEW",
                    14.4,
                    gpui::white().opacity(0.667),
                    gpui::black(),
                ))
            }
            _ => None,
        };
        let plays = track.and_then(|track| track.details.plays.clone());
        let (subtitle, album_column) = match (style, track) {
            (RowStyle::Search | RowStyle::Album, Some(t)) if t.details.byline.is_some() => {
                (t.visible_runs(), None)
            }
            (RowStyle::Album, _) => (
                plays.clone().map(CreditRun::Plain).into_iter().collect(),
                None,
            ),
            (_, Some(t)) => {
                let artist = t.artist_runs();
                let album = t
                    .album
                    .as_deref()
                    .filter(|album| {
                        !album.is_empty()
                            && matches!(
                                style,
                                RowStyle::Playlist | RowStyle::ArtistStacked | RowStyle::List
                            )
                    })
                    .map(|album| t.album_run(album));
                let credits = match style {
                    RowStyle::Playlist => plays.is_none(),
                    RowStyle::List => album.is_some(),
                    _ => false,
                };
                if credits && !t.artist.is_empty() {
                    (artist, album)
                } else {
                    (
                        CreditRun::join(artist, [plays.clone().map(CreditRun::Plain), album]),
                        None,
                    )
                }
            }
            (_, None) => (self.collection_subtitle_runs(&item), None),
        };
        let selected = selecting && track.is_some_and(|track| self.is_selected(track));
        let mut row = self
            .item_row(
                div()
                    .id(("song", row_id))
                    .aria_label(item.spoken_name())
                    .track_focus(focus),
                group,
                index,
                cx,
            )
            .when(unavailable, |row| row.opacity(0.6).cursor_default())
            .relative()
            .w_full()
            .h(px(style.height()))
            .pl(px(style.padding()))
            // Search rows end in their menu 8px from the edge, as on the web.
            .pr(px(if style == RowStyle::Search || song_table {
                8.
            } else {
                16.
            }))
            .when(
                page.window < 616. && matches!(style, RowStyle::Album | RowStyle::Playlist),
                |row| row.px(px(8.)).gap(px(8.)),
            )
            .when(style == RowStyle::ArtistTable, |row| row.gap(px(24.)))
            .rounded(px(4.))
            .when(style.artist(), |row| row.rounded_none())
            .when(active, |d| {
                d.bg(gpui::white().opacity(0.1))
                    .when(matches!(style, RowStyle::Album | RowStyle::Playlist), |d| {
                        d.rounded(px(8.))
                    })
            })
            .when(selected, |d| {
                d.rounded(px(8.)).bg(gpui::white().opacity(0.2))
            });
        let toggle = move |view: &mut Self, cx: &mut Context<Self>| {
            view.toggle_row_selection(index, bottom + px(style.gap()), cx);
        };
        row = if selecting {
            row.role(Role::ListItem)
                .cursor_default()
                .on_click(cx.listener(move |view, _, _, cx| toggle(view, cx)))
        } else if song {
            self.song_row_click(row, index, cx)
        } else {
            row.role(Role::Link)
                .page_link(self.row_route(index), cx)
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.focus, cx);
                    view.play_item(index, cx);
                }))
        };
        row = row
            .when_some(track, |row, track| {
                self.playlist_order_controls(row, index, track, cx)
            })
            .child(art);
        row = if style == RowStyle::ArtistTable {
            // Show all leaves room for a duration and a checkbox after the row actions.
            let trailing = if song_table { 220.5 } else { 150.5 };
            let columns = (page.column - 64. - trailing).max(0.);
            let column = |id: &'static str, runs: Vec<CreditRun>| {
                let full: String = runs.iter().map(CreditRun::label).collect();
                let line = div()
                    .w(px((columns / 5. - 16.).max(0.)))
                    .flex_shrink_0()
                    .one_line()
                    .text_color(self.theme.muted)
                    .child(self.linked_text(runs, cx));
                full_text(line.id(id), full, self.theme)
            };
            let artist = track.map(Track::artist_runs).unwrap_or_default();
            let album = track
                .and_then(|t| Some(t.album_run(t.album.as_deref()?)))
                .into_iter()
                .collect();
            row.child(
                div()
                    .w(px(columns))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .pt(px(1.))
                    .text_size(px(text_size))
                    .line_height(relative(1.2))
                    .child(full_text(
                        div()
                            .id("title")
                            .w(px(columns * 0.4))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .font_weight(FontWeight::MEDIUM)
                            .child(div().flex_1().min_w_0().one_line().map(|column| {
                                if song && !selecting {
                                    column.child(self.song_title(index, shown.clone(), cx))
                                } else {
                                    column.child(ClampedText::single_line(shown.clone()))
                                }
                            }))
                            // The web ends the title column with its badge, a column gap
                            // before the artist.
                            .when(explicit, |column| {
                                column.child(div().flex_shrink_0().pl(px(16.)).child(icon(
                                    "explicit",
                                    16.,
                                    self.theme.muted,
                                )))
                            }),
                        title,
                        self.theme,
                    ))
                    .child(column("artist", artist))
                    .child(column(
                        "plays",
                        plays.map(CreditRun::Plain).into_iter().collect(),
                    ))
                    .child(column("album", album)),
            )
        } else {
            let heading = if let Some(episode) =
                track.filter(|track| style == RowStyle::Search && track.details.episode.is_some())
            {
                let link = BrowseLink::new(format!("MPED{}", episode.id), title.clone());
                div()
                    .id(("search-episode-title", index))
                    .role(Role::Link)
                    .aria_label(title.clone())
                    .keyboard_control(self.theme)
                    .one_line()
                    .cursor_pointer()
                    .hover(|title| title.underline())
                    .child(ClampedText::single_line(shown.clone()))
                    .page_link(Route::Browse(link.clone()), cx)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.navigate(Route::Browse(link.clone()), cx);
                    }))
                    .into_any_element()
            } else if song && !selecting {
                self.song_title(index, shown.clone(), cx).into_any_element()
            } else {
                ClampedText::single_line(shown.clone()).into_any_element()
            };
            // The web gives each column of a song its own ellipsis in search results, albums,
            // and below 936px in Top songs.
            let columns = track
                .filter(|_| {
                    matches!(
                        style,
                        RowStyle::Search | RowStyle::ArtistStacked | RowStyle::Album
                    )
                })
                .and_then(|track| track.details.byline_columns.as_deref());
            row.child(
                row_title(
                    heading,
                    &title,
                    text_size,
                    match style {
                        RowStyle::Search => 4.,
                        RowStyle::ArtistStacked => 3.,
                        _ => 8.,
                    },
                    self.theme,
                )
                // Centered whole-pixel lines sit half a pixel above the web's.
                .when(style == RowStyle::ArtistStacked, |text| text.pt(px(1.)))
                .when(
                    subtitle.iter().any(|r| !r.label().is_empty()) || explicit || badge.is_some(),
                    |d| {
                        if let Some(album) = album_column {
                            return d.child(
                                self.playlist_credits(subtitle, album, explicit, text_size, cx),
                            );
                        }
                        // Album bylines stay 14px when the web enlarges titles.
                        let size = if style == RowStyle::Album {
                            14.
                        } else {
                            text_size
                        };
                        if let Some(columns) = columns {
                            return d.child(
                                self.shelf_song_byline(columns, explicit, size, window, cx),
                            );
                        }
                        let Some(badge) = badge else {
                            return d.child(self.byline(explicit, subtitle, size, cx));
                        };
                        d.child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap(px(4.))
                                .map(|line| {
                                    if explicit {
                                        line.child(explicit_mark()).child(badge)
                                    } else {
                                        line.child(badge.ml(px(4.)))
                                    }
                                })
                                .child(self.byline(false, subtitle, size, cx).flex_1()),
                        )
                    },
                ),
            )
        };
        const MENU_WIDTH: f32 = 36.;
        let Item::Track(track) = item else {
            // The web gives titles the menu's room until the row is hovered.
            let menu = self.item_row_menu("collection-menu", index, "music-row", cx);
            let slot = self.row_menu_slot(index, menu, MENU_WIDTH, keyboard_controls);
            row = row.child(slot.when(!keyboard_controls && !hovered, |slot| slot.w(px(0.))));
            return row.into_any_element();
        };
        let artist_table = style.artist();
        let controls_mode = if selecting {
            TrackControls::None
        } else {
            track_controls(
                unavailable,
                self.account.is_some(),
                self.page.editable,
                style == RowStyle::Search && track.details.episode.is_none(),
            )
        };
        let menu_id = track_menu(row_id);
        let show_controls = row_focused || hovered || self.open_menu_anchor(&menu_id).is_some();
        let table_controls = song_table && style == RowStyle::ArtistTable;
        let narrow = page.tier == Tier::Narrow;
        let duration = (style != RowStyle::Search && !(artist_table && !song_table)).then(|| {
            // An unavailable song keeps its duration beside More, even while the menu is open.
            let show_ratings = show_controls && controls_mode == TrackControls::Full;
            let duration = track.duration.map(|s| clock(s as f64)).unwrap_or_else(|| {
                track
                    .details
                    .episode
                    .as_ref()
                    .map(|episode| episode.duration_text.clone())
                    .unwrap_or_default()
            });
            // The checkbox takes the duration's place on hover and
            // while any song is selected.
            let checkbox = selectable.then(|| {
                div()
                    .id(("select-song", index))
                    .role(Role::CheckBox)
                    .aria_label(format!("Select {}", track.title))
                    .aria_toggled(selected.into())
                    .on_a11y_action(
                        AccessibleAction::Click,
                        assistive_press(cx, move |view, _, cx| toggle(view, cx)),
                    )
                    .keyboard_control(self.theme)
                    .absolute()
                    .top_0()
                    .right(px(2.))
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|checkbox| checkbox.bg(gpui::white().opacity(0.1)))
                    .when(!selecting && !show_ratings, |checkbox| {
                        checkbox
                            .invisible()
                            .group_hover("music-row", |style| style.visible())
                    })
                    .child(self.checkbox(selected))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        toggle(view, cx);
                    }))
            });
            let cell = div()
                .relative()
                .w(px(58.))
                .when(table_controls, |cell| cell.ml(px(16.)).w(px(54.)))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_end()
                .text_size(px(text_size))
                .line_height(relative(1.2))
                .text_color(self.theme.muted)
                .child(
                    div()
                        .when(show_ratings || selecting, |text| text.invisible())
                        .group_hover("music-row", |style| style.invisible())
                        .child(duration),
                )
                .children(checkbox);
            if !narrow {
                return cell.into_any_element();
            }
            // Only the checkbox needs the duration's space while the buttons show.
            let width = px(if selectable { 28. } else { 0. });
            cell.when(show_ratings, |cell| cell.w(width))
                .into_any_element()
        });
        // Wide album and playlist rows reserve the controls' space even
        // when the pointer leaves. Narrower rows give it back to the text.
        let menu_gap = if narrow { 2.5 } else { 16. };
        let controls_width = 36. + 2.5 + 36. + menu_gap + MENU_WIDTH;
        let reserve = table_controls
            || (matches!(style, RowStyle::Album | RowStyle::Playlist) && page.tier >= Tier::Large);
        let control_slot = |width| {
            div()
                .id(("track-controls", row_id))
                .h(px(36.))
                .overflow_hidden()
                .flex()
                .items_center()
                .w(px(if show_controls || reserve { width } else { 0. }))
                .when(reserve && !show_controls, |slot| slot.opacity(0.))
                .group_hover(group, |style| style.opacity(1.))
        };
        let controls = match controls_mode {
            TrackControls::None => None,
            TrackControls::MenuOnly => {
                let menu_track = track;
                let menu = self
                    .row_menu_button(menu_id, cx, move |view, window, cx| {
                        view.open_track_menu((*menu_track).clone(), Some(index), window, cx);
                    })
                    .size(px(36.));
                let width = if reserve { controls_width } else { MENU_WIDTH };
                Some(control_slot(width).justify_end().child(
                    menu.when(!self.quiet_menu_button, |menu| {
                        menu.inset_keyboard_control(self.theme)
                    }),
                ))
            }
            TrackControls::Full => {
                let like_focus = window
                    .use_keyed_state(("song-like-focus", row_id), cx, |_, cx| {
                        cx.focus_handle().tab_index(0).tab_stop(true)
                    })
                    .read(cx)
                    .clone();
                let menu_track = track.clone();
                let menu_like = like_focus.clone();
                let menu = self
                    .row_menu_button(menu_id, cx, move |view, window, cx| {
                        view.open_track_menu((*menu_track).clone(), Some(index), window, cx);
                        if let Some(overlay) = &mut view.overlay {
                            overlay.menu_tab_target = Some(menu_like.clone());
                        }
                    })
                    .size(px(36.));
                let (like, dislike) = self.rating_buttons(track, row_id, cx);
                let like = like.track_focus(&like_focus);
                if artist_table && !song_table {
                    let controls = div()
                        .id(("track-controls", row_id))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .child(like)
                        .child(dislike.ml(px(2.5)))
                        .child(menu.ml(px(16.)));
                    if style == RowStyle::ArtistStacked {
                        // The text gives up this room, each column with its own ellipsis.
                        let controls = controls.mr(px(-8.)).when(!show_controls, |hidden| {
                            hidden.absolute().w(px(0.)).overflow_hidden()
                        });
                        return row.child(controls).into_any_element();
                    }
                    // The table leaves the controls their own space at the row's end.
                    let controls = controls
                        .pr(px(8.))
                        .bg(if active {
                            self.theme.bg.blend(self.theme.selection)
                        } else {
                            self.theme.bg
                        })
                        .opacity(if show_controls { 1. } else { 0. })
                        .group_hover("music-row", |style| style.opacity(1.));
                    return row
                        .child(controls.absolute().right_0().top_0().h_full())
                        .into_any_element();
                }
                // The slot clips at the buttons' edges, so their rings sit inside them.
                Some(
                    control_slot(controls_width)
                        .child(like.inset_keyboard_control(self.theme))
                        .child(dislike.ml(px(2.5)).inset_keyboard_control(self.theme))
                        .child(menu.ml(px(menu_gap)).when(!self.quiet_menu_button, |menu| {
                            menu.inset_keyboard_control(self.theme)
                        })),
                )
            }
        };
        if reserve || controls.is_some() || duration.is_some() {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(table_controls, |slot| slot.ml(px(-8.)))
                    .when(reserve && controls.is_none(), |slot| {
                        slot.pl(px(controls_width))
                    })
                    .children(controls)
                    .children(duration),
            );
        }
        row.into_any_element()
    }
}

pub(super) const PLAYLIST_ROW_HEIGHT: f32 = 68.;

/// Row geometry per page, measured from music.youtube.com.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStyle {
    /// Search results: 56px art in an 80px row, plus a 1px separator.
    Search,
    /// Album tracks: an index column instead of art.
    Album,
    /// Playlist and other collection tracks.
    Playlist,
    /// The artist page's Top songs table.
    ArtistTable,
    /// Top songs below 936px: artist, plays and album in one line under the title.
    ArtistStacked,
    /// Library, history, charts and other plain lists.
    List,
}

impl RowStyle {
    fn artist(self) -> bool {
        matches!(self, Self::ArtistTable | Self::ArtistStacked)
    }

    fn height(self) -> f32 {
        match self {
            Self::Search => 80.,
            Self::Album | Self::Playlist => PLAYLIST_ROW_HEIGHT,
            Self::ArtistTable => 48.,
            Self::ArtistStacked => 56.,
            Self::List => 64.,
        }
    }

    /// Space below each row; uniform lists need the gap inside the row slot.
    fn gap(self) -> f32 {
        match self {
            Self::Album | Self::Playlist => 8.,
            _ => 0.,
        }
    }

    fn padding(self) -> f32 {
        match self {
            Self::Album | Self::Playlist => 16.,
            _ => 8.,
        }
    }

    fn thumbnail(self) -> f32 {
        match self {
            Self::Search => 56.,
            Self::ArtistTable | Self::ArtistStacked => 32.,
            _ => 48.,
        }
    }
}

/// The web marks a song it won't play with an error sign in place of its art.
fn unavailable_art(edge: f32) -> AnyElement {
    div()
        .size(px(edge))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(icon("error-filled", 24., rgb(0xaaaaaa).into()))
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackControls {
    None,
    MenuOnly,
    Full,
}

fn track_controls(
    unavailable: bool,
    signed_in: bool,
    editable: bool,
    searched_song: bool,
) -> TrackControls {
    if unavailable {
        if signed_in && editable {
            TrackControls::MenuOnly
        } else {
            TrackControls::None
        }
    } else if searched_song && !signed_in {
        // The web hides Like and Dislike from guests on searched songs, but not on episodes.
        TrackControls::MenuOnly
    } else {
        TrackControls::Full
    }
}

fn explicit_mark() -> impl IntoElement {
    icon("explicit", 16., gpui::white().opacity(0.7)).flex_shrink_0()
}

fn badge(label: &'static str, height: f32, fill: Hsla, color: Hsla) -> Div {
    div()
        .px(px(6.))
        .rounded(px(2.))
        .flex_shrink_0()
        .bg(fill)
        .text_color(color)
        .text_size(px(12.))
        .line_height(px(height))
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}

/// Marks a video that is streaming live, before its byline.
pub(in crate::app) fn live_badge() -> Div {
    badge("LIVE", 16., rgb(0xe1002d).into(), gpui::white())
}

/// A song as assistive technology names it: its title, and its artist when it has one.
pub(in crate::app) fn spoken_track_name(track: &Track) -> SharedString {
    if track.artist.is_empty() {
        return track.title.clone().into();
    }
    format!("{}, {}", track.title, track.artist).into()
}
#[cfg(test)]
mod tests {
    use super::{TrackControls, track_controls, whole_spans};
    use gpui::px;

    #[test]
    fn a_cut_artist_list_always_has_room_for_its_ellipsis() {
        // "Travis Scott", " & ", "Southside" with a 10px ellipsis.
        let ends = [px(90.), px(105.), px(170.)];
        let whole = |width| whole_spans(&ends, px(width), px(10.));
        assert_eq!(whole(170.), 3);
        assert_eq!(whole(169.7), 3);
        assert_eq!(whole(169.), 2);
        assert_eq!(whole(114.), 1);
        // The separator fits but not its ellipsis, so the name before it gives way.
        assert_eq!(whole(99.), 0);
        assert_eq!(whole(5.), 0);
    }

    #[test]
    fn unavailable_rows_mount_controls_only_for_signed_in_editable_playlists() {
        assert_eq!(
            track_controls(true, true, true, false),
            TrackControls::MenuOnly
        );
        assert_eq!(
            track_controls(true, false, true, false),
            TrackControls::None
        );
        for searched_song in [false, true] {
            for signed_in in [false, true] {
                assert_eq!(
                    track_controls(true, signed_in, false, searched_song),
                    TrackControls::None
                );
            }
        }
        assert_eq!(
            track_controls(false, false, false, true),
            TrackControls::MenuOnly
        );
        assert_eq!(
            track_controls(false, true, false, true),
            TrackControls::Full
        );
        // A guest's search result that is an episode.
        assert_eq!(
            track_controls(false, false, false, false),
            TrackControls::Full
        );
        assert_eq!(
            track_controls(false, true, true, false),
            TrackControls::Full
        );
    }
}
