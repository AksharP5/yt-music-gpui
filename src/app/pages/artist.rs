//! Artist hero background, heading, and artist actions.

use super::super::*;
use super::{PageLayout, Tier};
use crate::catalog::{ArtistRecommendations, CollectionDetails, PageHeader};
use std::ops::Range;

struct ArtistBiography {
    open: bool,
    focus_first_link: bool,
    toggle: FocusHandle,
    links: Vec<FocusHandle>,
    /// How far the open biography's clamped box has scrolled to show a focused
    /// link past its last line, as the web's does; `None` while it stays clamped.
    /// Like the web's, the box keeps its scroll when focus leaves the links.
    scroll: Option<Pixels>,
}

#[derive(Default)]
struct AboutLinkFocus {
    toggle: Option<FocusHandle>,
    links: Vec<FocusHandle>,
    focused: Option<usize>,
    hovered: Option<usize>,
}

pub(super) struct ArtistAbout {
    // YouTube chooses the four-line control at page load, not when the footer
    // first comes into view. A wide page resized to narrow shows plain text.
    initial: PageLayout,
    expanded: bool,
    scroll: ScrollHandle,
}

impl ArtistAbout {
    pub(super) fn new(initial: PageLayout) -> Self {
        Self {
            initial,
            expanded: false,
            scroll: ScrollHandle::new(),
        }
    }
}

/// The web clamps a narrow About biography to four lines when it runs longer.
const ABOUT_LINES: usize = 4;
const ABOUT_LINE_HEIGHT: f32 = 14. * 1.4;

/// The narrow About biography as the web lays it out: its links are inline blocks that
/// move whole to the next line, where GPUI would wrap a URL at `/`, so a word joiner
/// holds each link together. Clamped, every run of spaces and line breaks becomes one
/// space, as CSS does by default. Returns the text and where each link moved to.
fn about_text(
    text: &str,
    links: &[(Range<usize>, reqwest::Url)],
    collapse: bool,
) -> (SharedString, Vec<Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut ranges = Vec::with_capacity(links.len());
    let mut gap = false;
    let mut append = |part: &str, link: bool| {
        let mut start = None;
        for ch in part.chars() {
            if collapse && matches!(ch, ' ' | '\t' | '\n' | '\r') {
                gap = !out.is_empty();
                continue;
            }
            if std::mem::take(&mut gap) {
                out.push(' ');
            }
            if link && start.is_some() {
                out.push('\u{2060}');
            }
            start.get_or_insert(out.len());
            out.push(ch);
        }
        if link {
            ranges.push(start.unwrap_or(out.len())..out.len());
        }
    };
    let mut previous = 0;
    for (range, _) in links {
        append(text.get(previous..range.start).unwrap_or_default(), false);
        append(text.get(range.clone()).unwrap_or_default(), true);
        previous = range.end;
    }
    append(text.get(previous..).unwrap_or_default(), false);
    (out.into(), ranges)
}

/// How many lines `text` wraps to in the About biography's style at `width`.
fn about_rows(text: &SharedString, width: Pixels, window: &Window) -> usize {
    if reads_right_to_left(text) {
        return BrokenText::new(text.clone(), &sized_style(14., window), width, window).rows();
    }
    let run = window.text_style().to_run(text.len());
    window
        .text_system()
        .shape_text(text.clone(), px(14.), &[run], Some(width), None)
        .map_or(0, |lines| {
            lines
                .iter()
                .map(|line| line.wrap_boundaries.len() + 1)
                .sum()
        })
}

/// Chrome's keyboard focus ring: 2px of the link blue inside 1px of white.
fn paint_focus_ring(bounds: Bounds<Pixels>, window: &mut Window) {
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

/// Chrome's four-line clamp ends the fourth line with an ellipsis, after its last word
/// when that leaves room and over its last characters when not. The lines past it stay
/// laid out, for a focused link to scroll into view.
fn paint_clamp_ellipsis(layout: &TextLayout, background: Hsla, window: &mut Window, cx: &mut App) {
    let Some(line) = layout.line_layouts().into_iter().next() else {
        return;
    };
    if line.wrap_boundaries.len() < ABOUT_LINES {
        return;
    }
    let raw = &line.unwrapped_layout;
    let row_start = |row: usize| {
        let wrap = &line.wrap_boundaries[row - 1];
        raw.runs[wrap.run_ix].glyphs[wrap.glyph_ix].index
    };
    let (start, end) = (row_start(ABOUT_LINES - 1), row_start(ABOUT_LINES));
    let text = layout.text();
    let x = |index: usize| raw.x_for_index(index) - raw.x_for_index(start);
    let bounds = layout.bounds();
    let ellipsis = window.text_system().shape_line(
        "…".into(),
        px(14.),
        &[window.text_style().to_run("…".len())],
        None,
    );
    let mut at = start + text.get(start..end).unwrap_or_default().trim_end().len();
    while at > start && x(at) + ellipsis.width > bounds.size.width {
        at = text
            .get(..at)
            .and_then(|text| text.char_indices().last())
            .map_or(start, |(index, _)| index);
    }
    let top = bounds.top() + layout.line_height() * (ABOUT_LINES - 1) as f32;
    let left = bounds.left() + x(at);
    window.paint_quad(fill(
        Bounds::from_corners(
            point(left, top),
            point(bounds.right(), top + layout.line_height()),
        ),
        background,
    ));
    let _ = ellipsis.paint(
        point(left, top),
        layout.line_height(),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn open_biography_link(url: &reqwest::Url, cx: &mut App) {
    #[cfg(all(test, unix))]
    if crate::app::native_tests::render::record_biography_open(url, cx) {
        return;
    }
    cx.open_url(url.as_str());
}

fn biography_link_controls(
    id: &'static str,
    description: &str,
    links: &[(Range<usize>, reqwest::Url)],
    handles: &[FocusHandle],
) -> Vec<Stateful<Div>> {
    links
        .iter()
        .zip(handles)
        .enumerate()
        .filter_map(|(index, ((range, url), focus))| {
            let label = description.get(range.clone())?.to_owned();
            let url = url.clone();
            Some(
                div()
                    .id((id, index))
                    .track_focus(focus)
                    .role(Role::Link)
                    .aria_label(label)
                    .absolute()
                    .size(px(0.))
                    .on_click(move |_, _, cx| open_biography_link(&url, cx)),
            )
        })
        .collect()
}

fn citation_bounds(layout: &TextLayout, range: Range<usize>) -> Vec<Bounds<Pixels>> {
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

/// The web clamps the open biography to 15 lines too, but cuts through the last one.
const BIOGRAPHY_LINES: usize = 15;
const BIOGRAPHY_LINE_HEIGHT: f32 = 20.;

impl Music {
    /// Hides the artist from the account's recommendations, or brings it back.
    /// Only YouTube's confirmation changes the menu and shows the toast.
    pub(in crate::app) fn hide_artist(
        &mut self,
        artist: String,
        toggle: ArtistRecommendations,
        hide: bool,
        cx: &mut Context<Self>,
    ) {
        let session = self
            .account
            .as_ref()
            .map(|connection| connection.session.clone());
        let sent = toggle.clone();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Catalog::with_session(session)?.hide_artist(&sent, hide) })
                .await;
            let _ = view.update(cx, |view, cx| {
                if let Err(error) = result {
                    view.error = Some(format!("{error:#}"));
                    cx.notify();
                    return;
                }
                view.patch_artist_recommendations(&artist, hide);
                if hide {
                    view.show_action_toast(
                        "Artist will be hidden from your recommendations",
                        ToastAction::UnhideArtist { artist, toggle },
                        cx,
                    );
                } else {
                    view.show_toast("Artist added to your recommendations", cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::app) fn artist_heading(
        &mut self,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(header), Route::Browse(link)) = (self.page.header.clone(), &self.route) else {
            return div().into_any_element();
        };
        if header.profile {
            return self.profile_heading(&header, &link.id.clone(), inset, window, cx);
        }
        let layout = self.page_layout(window);
        let tier = layout.tier;
        let (_, top) = hero_lines(tier);
        // Below 616px the web shrinks the title, Subscribe and the buttons' group to 204px,
        // and sizes Shuffle and Mix to their labels.
        let phone = layout.window < 616.;
        // Below 936px the web hides the description and stacks a wide
        // Subscribe above Shuffle and Mix.
        let narrow = tier == Tier::Narrow;
        let artist = Collection {
            id: link.id.clone(),
            title: self.page.title.clone(),
            subtitle: header.subtitle.clone(),
            thumbnail: header.thumbnail.clone(),
            details: CollectionDetails {
                shuffle: header.shuffle.clone(),
                mix: header.mix.clone(),
                saved: header.subscribed,
                ..Default::default()
            },
        };
        let biography = window.use_keyed_state(
            SharedString::from(format!("artist-description-{}", link.id)),
            cx,
            |_, cx| ArtistBiography {
                open: false,
                focus_first_link: false,
                toggle: cx.focus_handle().tab_index(0).tab_stop(true),
                links: Vec::new(),
                scroll: None,
            },
        );
        let mut actions = div().flex().items_center().flex_wrap().gap(px(8.));
        for (id, label, glyph, query) in [
            (
                "artist-shuffle",
                "Shuffle",
                "shuffle",
                PlaybackQuery::collection(&artist, PlaybackOrder::Shuffled),
            ),
            ("artist-mix", "Mix", "mix", PlaybackQuery::mix(&artist)),
        ] {
            if let Some(query) = query {
                actions = actions.child(
                    div()
                        .id(id)
                        .role(Role::Button)
                        .aria_label(label)
                        .keyboard_control(self.theme)
                        .map(|button| {
                            if phone {
                                button.min_w(px(88.)).pl(px(10.)).pr(px(16.)).gap(px(6.))
                            } else {
                                button.w(px(136.)).pr(px(4.)).gap(px(6.))
                            }
                        })
                        .h(px(36.))
                        .rounded_full()
                        .bg(rgb(0xf1f1f1))
                        .hover(|style| style.bg(rgb(0xd9d9d9)))
                        .text_color(rgb(0x0f0f0f))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child(icon(glyph, 24., rgb(0x0f0f0f).into()))
                        .child(label)
                        .child(PressFeedback::OnLight)
                        .queue_press(query.clone(), cx)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus, cx);
                            view.start_queue(query.clone(), cx);
                        })),
                );
            }
        }
        let subscription = self.subscribe_button(&header, cx);
        let menu = self
            .menu_trigger(
                "artist-menu",
                gpui::white().opacity(0.2),
                cx,
                move |view, window, cx| {
                    view.open_collection_menu(artist.clone(), window, cx);
                },
            )
            .size(px(36.));
        // Shuffle and Mix are 136px with 8px after each, and the narrow
        // Subscribe spans both.
        let described = !narrow && !self.page.description.is_empty();
        let open = biography.read(cx).open;
        let toggle = biography.read(cx).toggle.clone();
        let (preview, preview_links) =
            collapse_spaces(&self.page.description, header.description_links.clone());
        let preview_width = px(layout.column.min(640.) + hanging_space(14.));
        let expandable = described && (open || about_rows(&preview, preview_width, window) > 2);
        let gap = px(match (described, expandable) {
            (_, true) => 26.,
            (true, false) => 18.,
            (false, false) => 16.,
        });
        let actions = match subscription {
            Some(subscribe) if narrow => div()
                .mt(gap)
                .flex()
                .flex_col()
                .child(subscribe.w(px(if phone { 204. } else { 288. })).mb(px(18.)))
                .child(actions.child(menu)),
            Some(subscribe) => div().mt(gap).child(actions.child(subscribe).child(menu)),
            None => div().mt(gap).child(actions.child(menu)),
        };
        let mut scroll = None;
        // The photo behind this heading is sized from the height the list
        // measured for it last frame. When a resize or a loaded description
        // changes that height, draw once more so the photo follows.
        let drawn = self.hero_heading;
        let music = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, window, _| {
                if drawn.is_some_and(|drawn| (drawn - bounds.size.height).abs() > px(0.5)) {
                    let music = music.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = music.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let blue = rgb(0x3ea6ff).into();
        let description = if !open {
            // The web shows and opens links in the clamped two lines too.
            #[cfg(all(test, unix))]
            crate::app::native_tests::render::observe_biography(Some(&toggle), &[], None, cx);
            if preview_links.is_empty() {
                div()
                    .id("artist-biography")
                    .spoken(preview.clone())
                    .child(ClampedText::hanging(&preview, 2))
                    .into_any_element()
            } else {
                let style = sized_style(14., window);
                let space = px(hanging_space(14.));
                let preview = clamp_lines(preview, &style, preview_width, space, 2, window);
                let links = preview.links(preview_links);
                let text = StyledText::new(preview.text).with_highlights(links.iter().map(
                    |(range, _)| {
                        (
                            range.clone(),
                            HighlightStyle {
                                color: Some(blue),
                                ..Default::default()
                            },
                        )
                    },
                ));
                primary_text_links(
                    "artist-biography",
                    text,
                    links,
                    open_biography_link,
                    window,
                    cx,
                )
                .spoken(self.page.description.clone())
                .into_any_element()
            }
        } else if header.description_links.is_empty() {
            #[cfg(all(test, unix))]
            crate::app::native_tests::render::observe_biography(Some(&toggle), &[], None, cx);
            div()
                .id("artist-biography")
                .spoken(self.page.description.clone())
                .child(wrapping_text(self.page.description.clone()))
                .into_any_element()
        } else {
            let width = px(layout.column.min(640.));
            let style = sized_style(14., window);
            let description =
                BrokenText::new(self.page.description.clone().into(), &style, width, window);
            let links: Vec<_> = header
                .description_links
                .into_iter()
                .map(|(range, url)| (description.range(range), url))
                .collect();
            let focus_first_link = biography.update(cx, |state, cx| {
                state.links.resize_with(links.len(), || {
                    cx.focus_handle().tab_index(0).tab_stop(true)
                });
                std::mem::take(&mut state.focus_first_link)
            });
            let link_id = ("artist-biography", self.list_id);
            let hovered = *text_link_hover(link_id, window, cx).read(cx);
            let handles = &biography.read(cx).links;
            scroll = biography.read(cx).scroll;
            let text = StyledText::new(description.text.clone()).with_highlights(
                links.iter().enumerate().map(|(index, (range, _))| {
                    (
                        range.clone(),
                        HighlightStyle {
                            color: (hovered != Some(index)).then_some(blue),
                            ..Default::default()
                        },
                    )
                }),
            );
            let layout = text.layout().clone();
            let ring = handles
                .iter()
                .position(|focus| focus.is_focused(window))
                .map(|index| {
                    let layout = layout.clone();
                    let range = links[index].0.clone();
                    canvas(
                        move |_, _, _| citation_bounds(&layout, range),
                        move |_, fragments, window, _| {
                            if !window.last_input_was_keyboard() {
                                return;
                            }
                            for bounds in fragments {
                                for (spread, radius, width, color) in
                                    [(2., 5., 1., gpui::white()), (1., 4., 2., blue)]
                                {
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
                });
            let reveal = if focus_first_link {
                handles
                    .first()
                    .zip(links.first())
                    .map(|(focus, (range, _))| (focus.clone(), range.start))
            } else {
                None
            };
            let controls = biography_link_controls(
                "artist-biography-link",
                &description.text,
                &links,
                handles,
            );
            // A focused link past the clamp lays the whole text out, scrolled just
            // enough to show the link.
            let focused = links
                .iter()
                .zip(handles)
                .find(|(_, focus)| focus.is_focused(window))
                .map(|((range, _), _)| (range.start, range.end.saturating_sub(1)));
            let fit = layout.clone();
            let state = biography.clone();
            let clamped = scroll.is_none();
            let follow_focus = move |_: Vec<Bounds<Pixels>>, window: &mut Window, _: &mut App| {
                let Some((start, end)) = focused else {
                    return;
                };
                let cap = px(BIOGRAPHY_LINE_HEIGHT * BIOGRAPHY_LINES as f32);
                let next = match (fit.position_for_index(start), fit.position_for_index(end)) {
                    (Some(top), Some(bottom)) => {
                        let top = top.y - fit.bounds().top();
                        let bottom = bottom.y - fit.bounds().top() + fit.line_height();
                        let shown = scroll.unwrap_or_default();
                        if bottom > shown + cap {
                            Some(bottom - cap)
                        } else if top < shown {
                            Some(top)
                        } else {
                            scroll
                        }
                    }
                    _ if clamped => Some(px(0.)),
                    _ => scroll,
                };
                if next != scroll {
                    let state = state.clone();
                    window.on_next_frame(move |_, cx| {
                        state.update(cx, |state, cx| {
                            state.scroll = next;
                            cx.notify();
                        });
                    });
                }
            };
            #[cfg(all(test, unix))]
            {
                let handles = handles.clone();
                crate::app::native_tests::render::observe_biography(
                    Some(&toggle),
                    &handles,
                    Some(&layout),
                    cx,
                );
            }
            div()
                .relative()
                .on_children_prepainted(follow_focus)
                .child(
                    primary_text_links(link_id, text, links, open_biography_link, window, cx)
                        .spoken(self.page.description.clone()),
                )
                .children(ring)
                .children(controls)
                .when_some(reveal, |body, (focus, offset)| {
                    let list = self.detail_list.state.clone();
                    body.on_children_prepainted(move |_, window, _| {
                        let position = layout.position_for_index(offset);
                        let list = list.clone();
                        let focus = focus.clone();
                        window.on_next_frame(move |window, cx| {
                            window.focus(&focus, cx);
                            if let Some(position) = position {
                                let viewport = list.viewport_bounds();
                                let top = viewport.top() + px(8.);
                                let bottom = (viewport.bottom() - px(28.)).max(top);
                                let distance = position.y - position.y.clamp(top, bottom);
                                if distance != px(0.) {
                                    list.scroll_by(distance);
                                    window.refresh();
                                }
                            }
                        });
                    })
                })
                .into_any_element()
        };
        let details = div()
            .flex()
            .flex_col()
            .child(
                // Unlike Home and album pages, the web keeps this title at 28px, 24px on phones.
                div()
                    .id("artist-name")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(self.page.title.clone())
                    .text_size(px(if phone { 24. } else { 28. }))
                    .line_height(px(if phone { 32. } else { 38. }))
                    .font_weight(FontWeight::BOLD)
                    .child(self.page.title.clone()),
            )
            .when(!header.subtitle.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(self.theme.muted)
                        .child(text!(header.subtitle)),
                )
            })
            .when(described, |d| {
                let lines = if open { BIOGRAPHY_LINES } else { 2 };
                d.child(
                    div()
                        .mt(px(16.))
                        .max_w(px(640. + hanging_space(14.)))
                        .hanging_space(14.)
                        .max_h(px(BIOGRAPHY_LINE_HEIGHT * lines as f32))
                        .overflow_hidden()
                        .text_size(px(14.))
                        .line_height(px(BIOGRAPHY_LINE_HEIGHT))
                        .map(|text| match scroll {
                            Some(scroll) => {
                                text.child(div().relative().top(-scroll).child(description))
                            }
                            None => text.line_clamp(lines).text_ellipsis().child(description),
                        }),
                )
            })
            .when(expandable, |d| {
                d.child(
                    div()
                        .id("artist-description-more")
                        .role(Role::Button)
                        .aria_label(if open { "Less" } else { "More" })
                        .keyboard_control(self.theme)
                        .track_focus(&toggle)
                        .self_start()
                        .mt(px(8.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .active(|style| style.bg(rgba(0x71717140)))
                        .child(if open { "LESS" } else { "MORE" })
                        .on_click(move |click, _, cx| {
                            biography.update(cx, |state, cx| {
                                state.open = !state.open;
                                state.scroll = None;
                                state.focus_first_link = state.open && click.is_keyboard();
                                cx.notify();
                            });
                        }),
                )
            })
            .child(actions);
        div()
            .relative()
            .child(measure)
            .w_full()
            .px(px(inset))
            .pt(px(if phone { 26. } else { top }))
            .pb(px(if phone { 36. } else { 32. }))
            .child(self.reveal_on_tab(("artist-heading-focus", self.list_id), details, window, cx))
            .into_any_element()
    }

    /// The web's Subscribe button with its count; a guest is asked to sign in.
    fn subscribe_button(
        &self,
        header: &PageHeader,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let subscribed = header.subscribed?;
        let label = subscription_text(header, subscribed);
        let accent: Hsla = rgb(0xff5577).into();
        let bounds = HintAnchor::default();
        let measured = bounds.clone();
        let subscribe = div()
            .id("artist-subscribe")
            .role(Role::Button)
            .aria_label(label.clone())
            .keyboard_control(self.theme)
            .h(px(36.))
            .px(px(15.))
            .rounded_full()
            .border_1()
            .border_color(if subscribed { self.theme.muted } else { accent })
            .text_color(if subscribed { self.theme.muted } else { accent })
            .font_weight(FontWeight::MEDIUM)
            .when(subscribed, |button| {
                button.hover(|style| style.bg(gpui::white().opacity(0.1)))
            })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(self.account.is_none(), |button| {
                button.relative().child(
                    canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            })
            .child(label)
            .child(PressFeedback::Shape)
            .on_click(cx.listener(move |view, _, window, cx| {
                if view.account.is_none() {
                    view.open_sign_in_prompt(SignInPrompt::Subscribe, window, cx);
                    if let Some(overlay) = &mut view.overlay {
                        overlay.placement =
                            Some(OverlayPlacement::Button(bounds.get().dilate(px(1.))));
                    }
                    return;
                }
                let Route::Browse(link) = &view.route else {
                    return;
                };
                let collection = Collection {
                    id: link.id.clone(),
                    title: view.page.title.clone(),
                    subtitle: String::new(),
                    thumbnail: None,
                    details: Default::default(),
                };
                if subscribed {
                    view.error = None;
                    view.open_overlay(Overlay::Unsubscribe(collection), window, cx);
                    return;
                }
                window.focus(&view.focus, cx);
                view.mutate(
                    Mutation::CollectionLibrary {
                        collection,
                        save: true,
                    },
                    cx,
                );
            }));
        Some(subscribe)
    }

    /// A user's channel: their round photo beside the name, Subscribe and
    /// Share, below any banner. Below 616px the buttons move under
    /// the name, and the photo shrinks to leave them their width.
    fn profile_heading(
        &mut self,
        header: &PageHeader,
        id: &str,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.page_layout(window);
        let phone = layout.window < 616.;
        let title_size = layout.heading_size();
        let photo = if layout.tier >= Tier::Medium {
            140.
        } else if phone {
            // The web's photo yields to the wider of the name and the buttons,
            // which keep 8px clear of the edge.
            let measure = |text: String, size: f32, weight: FontWeight| {
                let font = Font {
                    weight,
                    ..window.text_style().font()
                };
                let run = TextRun {
                    len: text.len(),
                    font,
                    ..Default::default()
                };
                f32::from(
                    window
                        .text_system()
                        .shape_line(text.into(), px(size), &[run], None)
                        .width,
                )
            };
            let title = measure(self.page.title.to_string(), title_size, FontWeight::BOLD);
            let share = 10. + 24. + 6. + measure("Share".into(), 14., FontWeight::MEDIUM) + 16.;
            let subscribe = header.subscribed.map_or(0., |subscribed| {
                let label = subscription_text(header, subscribed);
                32. + measure(label, 14., FontWeight::MEDIUM) + 8.
            });
            let details = title.max(subscribe + share + 8.);
            (layout.column - 24. - details).clamp(48., 112.)
        } else {
            112.
        };
        let channel = Collection {
            id: id.to_owned(),
            title: self.page.title.to_string(),
            subtitle: String::new(),
            thumbnail: header.thumbnail.clone(),
            details: Default::default(),
        };
        let ink: Hsla = rgb(0x0f0f0f).into();
        let share = round_button(
            "profile-share",
            icon("menu-share", 24., ink),
            Some(rgb(0xd9d9d9).into()),
            self.theme,
            PressFeedback::OnLight,
        )
        .w_auto()
        .h(px(36.))
        .pl(px(10.))
        .pr(px(16.))
        .gap(px(6.))
        .bg(rgb(0xf1f1f1))
        .keyboard_control(self.theme)
        .text_color(ink)
        .font_weight(FontWeight::MEDIUM)
        .aria_label("Share")
        .child("Share")
        .on_click(cx.listener(move |view, _, window, cx| {
            view.share_collection(&channel, window, cx);
        }));
        let buttons = div()
            .flex()
            .flex_shrink_0()
            .gap(px(8.))
            .children(self.subscribe_button(header, cx))
            .child(share);
        let title = full_text(
            div().id("profile-name"),
            self.page.title.clone(),
            self.theme,
        )
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(self.page.title.clone())
        .min_w_0()
        .truncate()
        .text_size(px(title_size))
        .line_height(relative(1.2))
        .font_weight(FontWeight::BOLD)
        .child(ClampedText::single_line(left_to_right(
            self.page.title.clone(),
        )));
        // The name and buttons share a 36px row centered on the photo, the
        // buttons 8px in from the column's end.
        let details = if phone {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(title)
                .child(buttons)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .h(px(36.))
                .flex()
                .items_start()
                .justify_between()
                .gap(px(16.))
                .child(title.when(layout.tier >= Tier::Large, |title| title.self_center()))
                .child(buttons.mr(px(8.)))
        };
        let image = header
            .thumbnail
            .as_deref()
            .and_then(|url| self.artwork.get(url, size(px(photo), px(photo))));
        let edge = if phone { 16. } else { 24. };
        let top = match layout.tier {
            _ if header.banner.is_none() => edge,
            _ if phone => 8.,
            Tier::Narrow => 64.,
            _ => 104.,
        };
        div()
            .w_full()
            .px(px(inset))
            .pt(px(top))
            .pb(px(edge))
            .flex()
            .items_center()
            .gap(px(24.))
            .child(div().size(px(photo)).flex_shrink_0().picture(
                image,
                photo / 2.,
                self.theme.raised,
            ))
            .child(details)
            .into_any_element()
    }

    /// Below 936px the web hides the biography in the hero and shows it in an
    /// About section at the bottom of the artist page instead.
    pub(super) fn artist_about(
        &self,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.page_layout(window);
        if layout.tier != Tier::Narrow || self.page.description.is_empty() {
            return div().into_any_element();
        }
        let (Some(header), Some(about)) = (&self.page.header, &self.detail_list.artist_about)
        else {
            return div().into_any_element();
        };
        let links = &header.description_links;
        let state = window.use_keyed_state(("artist-about", self.list_id), cx, |window, cx| {
            let expandable = about.initial.tier == Tier::Narrow
                && about_rows(
                    &about_text(&self.page.description, links, true).0,
                    px(about.initial.column),
                    window,
                ) > ABOUT_LINES;
            AboutLinkFocus {
                toggle: expandable.then(|| cx.focus_handle().tab_index(0).tab_stop(true)),
                ..Default::default()
            }
        });
        let (focused, reveal) = state.update(cx, |state, cx| {
            state.links.resize_with(links.len(), || {
                cx.focus_handle().tab_index(0).tab_stop(true)
            });
            let focused = state.links.iter().position(|link| link.is_focused(window));
            let previous = std::mem::replace(&mut state.focused, focused);
            (focused, focused != previous)
        });
        let focus = state.read(cx);
        let toggle = focus.toggle.clone();
        let collapsed = toggle.is_some() && !about.expanded;
        let scroll = about.scroll.clone();
        let (text, ranges) = about_text(&self.page.description, links, collapsed);
        let (style, width) = (sized_style(14., window), px(layout.column));
        let text = if collapsed && reads_right_to_left(&text) {
            BrokenText::clamped(&text, &style, width, ABOUT_LINES, window)
        } else {
            BrokenText::new(text, &style, width, window)
        };
        let ranges: Vec<_> = ranges.into_iter().map(|range| text.range(range)).collect();
        let text = StyledText::new(text.text).with_highlights(ranges.iter().enumerate().map(
            |(index, range)| {
                let hovered = focus.hovered == Some(index);
                let style = HighlightStyle {
                    color: (toggle.is_some() && !hovered).then(|| rgb(0x3ea6ff).into()),
                    underline: (toggle.is_none() && hovered).then_some(UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                (range.clone(), style)
            },
        ));
        let layout = text.layout().clone();
        let handles = &focus.links;
        let controls =
            biography_link_controls("artist-about-link", &self.page.description, links, handles);
        let outline = focused.map(|index| {
            (
                ranges[index].clone(),
                reveal.then(|| handles[index].clone()),
            )
        });
        #[cfg(all(test, unix))]
        {
            let handles = handles.clone();
            crate::app::native_tests::render::observe_biography(
                toggle.as_ref(),
                &handles,
                Some(&layout),
                cx,
            );
        }
        let body = div()
            .relative()
            .child(primary_text_links(
                "artist-about-biography",
                text,
                ranges
                    .iter()
                    .cloned()
                    .zip(links.iter().map(|(_, url)| url.clone()))
                    .collect(),
                open_biography_link,
                window,
                cx,
            ))
            .children(controls)
            .when(collapsed, |body| {
                let layout = layout.clone();
                let background = self.theme.bg;
                body.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, cx| {
                            paint_clamp_ellipsis(&layout, background, window, cx)
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            });
        let link_at = {
            let layout = layout.clone();
            move |point| {
                let index = layout.index_for_position(point).ok()?;
                ranges.iter().position(|range| range.contains(&index))
            }
        };
        let description = if let Some(toggle) = toggle {
            let link_at = link_at.clone();
            div()
                .id("artist-about-description")
                .track_focus(&toggle)
                .keyboard_focus_style(self.theme, |style| style.rounded(px(3.)))
                .role(Role::Button)
                .aria_label("Description")
                .aria_expanded(!collapsed)
                .cursor_pointer()
                .when(collapsed, |text| {
                    text.max_h(px(ABOUT_LINES as f32 * ABOUT_LINE_HEIGHT))
                        .overflow_hidden()
                        .track_scroll(&scroll)
                })
                .child(body)
                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                    if let ClickEvent::Mouse(mouse) = event
                        && (!event.standard_click()
                            || link_at(mouse.down.position).is_some()
                            || link_at(mouse.up.position).is_some())
                    {
                        return;
                    }
                    if let Some(about) = &mut view.detail_list.artist_about {
                        about.expanded = !about.expanded;
                        cx.notify();
                    }
                }))
                .into_any_element()
        } else {
            body.into_any_element()
        };
        let list = self.detail_list.state.clone();
        let rings = canvas(
            move |bounds, window, _cx| {
                #[cfg(all(test, unix))]
                crate::app::native_tests::render::observe_about_clamp(
                    collapsed.then_some(bounds),
                    _cx,
                );
                let fragments = outline
                    .as_ref()
                    .map(|(range, _)| citation_bounds(&layout, range.clone()))
                    .unwrap_or_default();
                if let Some((_, Some(focus))) = outline
                    && let Some(first) = fragments.first()
                    && let Some(last) = fragments.last()
                {
                    let mut top = first.top();
                    let mut bottom = last.bottom();
                    window.on_next_frame(move |window, _| {
                        if !focus.is_focused(window) {
                            return;
                        }
                        if collapsed
                            && (top.round() < bounds.top() || bottom.round() > bounds.bottom())
                        {
                            let current = scroll.offset().y;
                            let delta = bounds.center().y - (top + bottom) / 2.;
                            let target = (current + delta).clamp(-scroll.max_offset().y, px(0.));
                            scroll.set_offset(point(px(0.), target));
                            top += target - current;
                            bottom += target - current;
                        }
                        let viewport = list.viewport_bounds();
                        if top - px(2.) < viewport.top() || bottom + px(2.) > viewport.bottom() {
                            list.scroll_by((top + bottom) / 2. - viewport.center().y);
                        }
                        window.refresh();
                    });
                }
                fragments
            },
            move |_, fragments, window, _| {
                if !window.last_input_was_keyboard() {
                    return;
                }
                for fragment in fragments {
                    paint_focus_ring(fragment, window);
                }
            },
        )
        .absolute()
        .inset_0();
        let set_hover = move |index, cx: &mut App| {
            if state.read(cx).hovered != index {
                state.update(cx, |state, cx| {
                    state.hovered = index;
                    cx.notify();
                });
            }
        };
        let leave = set_hover.clone();
        let description = div()
            .id("artist-about-text")
            .relative()
            .child(description)
            .child(rings)
            .on_mouse_move(move |event, _, cx| set_hover(link_at(event.position), cx))
            .on_hover(move |inside, _, cx| {
                if !inside {
                    leave(None, cx);
                }
            });
        div()
            .w_full()
            .px(px(inset))
            .pt(px(16.))
            .pb(px(48.))
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(20.))
                    .line_height(relative(1.2))
                    .font_weight(FontWeight::BOLD)
                    .child("About"),
            )
            .when(!header.about_views.is_empty(), |section| {
                section.child(
                    div()
                        .text_size(px(14.))
                        .line_height(relative(1.2))
                        .text_color(self.theme.muted)
                        .child(header.about_views.clone()),
                )
            })
            .child(
                div()
                    .mt(px(16.))
                    .text_size(px(14.))
                    .line_height(relative(1.4))
                    .text_color(self.theme.text)
                    .child(description),
            )
            .into_any_element()
    }
}

impl Music {
    /// Album, playlist and podcast pages sit on a blurred wash of their art.
    fn wash_url(&self) -> Option<String> {
        if self.route.is_artist()
            || (self.page_collection().is_none() && self.page_episode().is_none())
        {
            return None;
        }
        self.page.header.as_ref()?.thumbnail.clone()
    }

    /// The picture across the top of a channel: an artist's photo, or a user's banner if any.
    pub(in crate::app) fn artist_hero(&self) -> Option<&str> {
        let header = self.page.header.as_ref()?;
        let hero = if header.profile {
            &header.banner
        } else {
            &header.thumbnail
        };
        hero.as_deref().filter(|_| self.route.is_artist())
    }

    /// Artwork-backed pages draw behind a transparent header.
    pub(in crate::app) fn immersive_header(&self) -> bool {
        !self.player_open
            && (self.artist_hero().is_some()
                || self.wash_url().is_some()
                || (self.route.is_home() && self.page.background.is_some()))
    }

    /// Artwork behind the page and transparent guide/header scrolls with the page.
    pub(in crate::app) fn page_background(
        &mut self,
        compact: bool,
        width: f32,
        height: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if self.player_open {
            return None;
        }
        let scrolled = f32::from(self.detail_list.state.scroll_px_offset_for_scrollbar().y);
        if self.route.is_home() {
            // Home uses sharp art over 49vh and a 50vh darkening gradient.
            let art = height * 0.49;
            if scrolled <= -art {
                return None;
            }
            let url = self.page.background.as_deref()?;
            let image = self.artwork.get(url, size(px(width), px(art)))?;
            return Some(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(scrolled))
                    .h(px(art))
                    .overflow_hidden()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(height * 0.5))
                            .bg(linear_gradient(
                                180.,
                                linear_color_stop(rgba(0x00000099), 0.),
                                linear_color_stop(self.theme.bg, 1.),
                            )),
                    ),
            );
        }
        let left = self.sidebar_width(width);
        if let Some(url) = self.wash_url() {
            // The web covers the window's top 49vh with the art, blurred by
            // 80px, under a black gradient from 60% to the page color over
            // 122vh. The blur fades the art into the page across about two
            // blur radii at each edge, so the wash is brightest well below the
            // window top and spills past the art's box.
            let art = height * 0.49;
            let fade = 160.;
            let wash = art + fade;
            if scrolled <= -wash {
                return None;
            }
            let image = self.artwork.get_wash(&url)?;
            let bg = self.theme.bg;
            let mut shade = bg;
            shade.a = 0.6 + 0.4 * wash / (height * 1.22);
            return Some(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(scrolled))
                    .h(px(wash))
                    .overflow_hidden()
                    .child(
                        img(image)
                            .absolute()
                            .top(px(-fade))
                            .left(relative(-WASH_OVERSCAN))
                            .w(relative(1. + 2. * WASH_OVERSCAN))
                            .h(px(art + 2. * fade))
                            .object_fit(ObjectFit::Cover),
                    )
                    .children(soft_edges(bg, fade))
                    .child(
                        div()
                            .absolute()
                            .top(px(art - fade))
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .bg(linear_gradient(
                                180.,
                                linear_color_stop(bg.opacity(0.), 0.),
                                linear_color_stop(bg, 1.),
                            )),
                    )
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        180.,
                        linear_color_stop(rgba(0x00000099), 0.),
                        linear_color_stop(shade, 1.),
                    ))),
            );
        }
        let url = self.artist_hero()?.to_owned();
        let profile = self.page.header.as_ref()?.profile;
        // List row 0 includes the gap before Top songs, outside the web's hero.
        let heading = self.detail_list.state.bounds_for_item(0);
        self.hero_heading = heading.map(|heading| heading.size.height);
        let Some(heading) = heading else {
            // Cached artwork has no completion event to redraw the content
            // after the new list measures its heading in this frame.
            if self.detail_list.state.logical_scroll_top().item_ix == 0 {
                let music = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = music.update(cx, |_, cx| cx.notify());
                });
            }
            return None;
        };
        let gap = if width < 616. { 16. } else { 24. };
        let hero = HEADER_HEIGHT + f32::from(heading.size.height) - gap;
        if scrolled <= -hero {
            return None;
        }
        let image = self.artwork.get(&url, size(px(width), px(hero)))?;
        // The mini guide shares the hero; the expanded guide covers its left edge.
        // Keep the photo's position while revealing it behind the mini guide.
        let size = image.size(0);
        let natural = width * size.height.0 as f32 / size.width.0.max(1) as f32;
        // A banner spans the window from its left edge, and fades over its whole height.
        let (offset, fade, dark) = if profile {
            (-left, 0., 1.)
        } else {
            let (fade, _) = hero_lines(PageLayout::new(width, width - left).tier);
            (-72., fade, 0.91)
        };
        Some(
            div()
                .absolute()
                .left(px(if compact { 0. } else { left }))
                .right_0()
                .top(px(scrolled))
                .h(px(hero))
                .overflow_hidden()
                .child(
                    img(image)
                        .absolute()
                        .top_0()
                        .left(px(if compact { 0. } else { offset }))
                        .w(px(width))
                        .h(px(natural.max(hero)))
                        .object_fit(ObjectFit::Cover),
                )
                .child(div().absolute().inset_0().bg(rgba(0x00000066)))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(fade))
                        .bottom_0()
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(rgba(0x03030300), 0.),
                            linear_color_stop(self.theme.bg, dark),
                        )),
                ),
        )
    }
}

/// How far past each edge a stretched wash is drawn, as a share of its box. Its outermost
/// half pixel, 1/128 of its width, blends with whatever sits beside it in GPUI's texture.
pub(super) const WASH_OVERSCAN: f32 = 0.01;

/// Fades a blurred image's top, left and right edges into the page over
/// `fade`, about two blur radii, the way a CSS blur turns its box's edges
/// half transparent.
pub(super) fn soft_edges(bg: Hsla, fade: f32) -> [Div; 3] {
    let band = |angle: f32, from: f32, to: f32| {
        div().absolute().bg(linear_gradient(
            angle,
            linear_color_stop(bg.opacity(from), 0.),
            linear_color_stop(bg.opacity(to), 1.),
        ))
    };
    [
        band(180., 0.5, 0.).top_0().left_0().right_0().h(px(fade)),
        band(90., 0.5, 0.).top_0().bottom_0().left_0().w(px(fade)),
        band(90., 0., 0.5).top_0().bottom_0().right_0().w(px(fade)),
    ]
}

/// Where the web's artist photo starts fading, from the window top, and how
/// far its title sits below the header, by window tier.
fn hero_lines(tier: Tier) -> (f32, f32) {
    match tier {
        Tier::Narrow => (128., 98.),
        Tier::Medium => (168., 148.),
        Tier::Wide => (228., 224.),
        Tier::Large => (288., 299.),
        Tier::Huge => (368., 401.),
    }
}

/// Subscribe's label with the count beside it, as the web writes it.
fn subscription_text(header: &PageHeader, subscribed: bool) -> String {
    let label = if !header.subscription_label.is_empty() {
        header.subscription_label.as_str()
    } else if subscribed {
        "Subscribed"
    } else {
        "Subscribe"
    };
    if header.subscriber_count.is_empty() {
        return label.to_owned();
    }
    format!("{label} {}", header.subscriber_count)
}

/// The web's two-line biography preview collapses each run of spaces and line
/// breaks to one space, as CSS does by default; opened, the biography keeps
/// them. A break before a link stays: GPUI wraps at `/`, so running a link onto
/// the line before splits the URL where the web moves it whole to the next line.
/// Link ranges move with the text they cover.
fn collapse_spaces<T>(
    text: &str,
    links: Vec<(std::ops::Range<usize>, T)>,
) -> (SharedString, Vec<(std::ops::Range<usize>, T)>) {
    let mut out = String::with_capacity(text.len());
    // Where each byte of `text` lands in `out`; only char boundaries are read.
    let mut moved = vec![0; text.len() + 1];
    let mut gap = None;
    for (index, ch) in text.char_indices() {
        moved[index] = out.len();
        if matches!(ch, ' ' | '\t' | '\n' | '\r') {
            if !out.is_empty() {
                let breaks = matches!(ch, '\n' | '\r') || gap == Some('\n');
                gap = Some(if breaks { '\n' } else { ' ' });
            }
            continue;
        }
        if let Some(gap) = gap.take() {
            let before_link = links.iter().any(|(range, _)| range.start == index);
            out.push(if before_link { gap } else { ' ' });
            moved[index] = out.len();
        }
        out.push(ch);
    }
    moved[text.len()] = out.len();
    let links = links
        .into_iter()
        .map(|(range, target)| (moved[range.start]..moved[range.end], target))
        .collect();
    (out.into(), links)
}

#[cfg(test)]
mod tests {
    use super::{about_text, collapse_spaces};

    #[test]
    fn about_text_joins_each_link_and_collapses_only_when_clamped() {
        let text = "Bio.\n\nFrom (https://a.b/c) end ";
        let link = text.find("https").unwrap();
        let url: reqwest::Url = "https://a.b/c".parse().unwrap();
        let links = [(link..link + "https://a.b/c".len(), url)];
        let (clamped, ranges) = about_text(text, &links, true);
        assert_eq!(
            clamped.replace('\u{2060}', ""),
            "Bio. From (https://a.b/c) end"
        );
        let link = clamped.get(ranges[0].clone()).unwrap();
        assert_eq!(link.replace('\u{2060}', ""), "https://a.b/c");
        let (whole, ranges) = about_text(text, &links, false);
        assert_eq!(whole.replace('\u{2060}', ""), text);
        assert_eq!(whole.get(ranges[0].clone()), Some(link));
    }

    #[test]
    fn biography_preview_collapses_spaces_and_keeps_links_on_their_words() {
        let text = "Out\nOctober 3  ❤️‍🔥 \n\nhttps://example.com  Tour\tdates ";
        let link = text.find("https").unwrap();
        let (preview, links) =
            collapse_spaces(text, vec![(link..link + "https://example.com".len(), ())]);
        assert_eq!(
            preview.as_ref(),
            "Out October 3 ❤️‍🔥\nhttps://example.com Tour dates"
        );
        assert_eq!(preview.get(links[0].0.clone()), Some("https://example.com"));
    }
}
