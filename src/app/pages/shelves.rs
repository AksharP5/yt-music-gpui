//! Virtualized shelves, carousel navigation, and discovery links.

use super::super::*;
use super::items::{live_badge, song_art_edge, thumbnail_size};
use super::{PageLayout, SCROLLBAR_WIDTH, Tier};
use crate::catalog::ShelfThumbnail;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::app) struct ShelfSize {
    width: f32,
    text_size: f32,
    pub(super) subtitle_lines: usize,
    pub(super) art_height: f32,
}

impl ShelfSize {
    /// Square cards of a fixed `width`, as in the player page's Related tab.
    pub(in crate::app) fn square(width: f32, text_size: f32) -> Self {
        Self {
            width,
            text_size,
            subtitle_lines: 2,
            art_height: width,
        }
    }

    pub(super) fn new(width: f32, text_size: f32, layout: ShelfLayout, route: &Route) -> Self {
        let album = route.is_album();
        Self {
            width,
            text_size,
            subtitle_lines: if album && layout == ShelfLayout::Cards {
                1
            } else {
                2
            },
            art_height: if layout == ShelfLayout::Videos {
                width * 9. / 16.
            } else {
                width
            },
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ItemWidths {
    title: Option<f32>,
    subtitle: Option<f32>,
}

#[derive(Default)]
struct UnwrappedWidths {
    text_size: f32,
    items: Vec<ItemWidths>,
}

impl UnwrappedWidths {
    fn prepare(&mut self, text_size: f32, item_count: usize) {
        if self.text_size != text_size || self.items.len() != item_count {
            self.text_size = text_size;
            self.items.clear();
            self.items.resize(item_count, ItemWidths::default());
        }
    }
}

pub(in crate::app) struct ShelfHeight {
    size: ShelfSize,
    height: f32,
    widths: UnwrappedWidths,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ArrowScroll {
    visit: usize,
    started: Instant,
    from: Pixels,
    target: Pixels,
    offset: Pixels,
    viewport: f32,
}

/// The scroll a carousel's arrow started and that is still under way.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::app) struct CarouselMotion(Rc<Cell<Option<ArrowScroll>>>);

impl CarouselMotion {
    /// Moves the carousel on, unless something else has moved or resized it since.
    pub(in crate::app) fn advance(
        &self,
        visit: usize,
        viewport: f32,
        scroll: &ScrollHandle,
        window: &Window,
    ) {
        let Some(mut active) = self.0.take() else {
            return;
        };
        let offset = scroll.offset();
        if active.visit != visit || active.viewport != viewport || active.offset != offset.x {
            return;
        }
        let distance = active.target - active.from;
        let duration = f32::from(distance).abs().sqrt() / 60.;
        let progress = active.started.elapsed().as_secs_f32() / duration;
        active.offset = if progress >= 1. {
            active.target
        } else {
            active.from + distance * cubic_bezier(0.4, 0., 0., 1., progress)
        };
        scroll.set_offset(point(active.offset, offset.y));
        if progress < 1. {
            self.0.set(Some(active));
            window.request_animation_frame();
        }
    }

    /// Scrolls to `target` of where the carousel is, or is already heading.
    pub(in crate::app) fn start(
        &self,
        visit: usize,
        viewport: f32,
        scroll: &ScrollHandle,
        animate: bool,
        target: impl FnOnce(f32) -> f32,
    ) {
        let offset = scroll.offset();
        let base = self
            .0
            .take()
            .filter(|active| animate && active.offset == offset.x)
            .map_or(offset.x, |active| active.target);
        let x = px(target(base.into()));
        if animate && x != offset.x {
            self.0.set(Some(ArrowScroll {
                visit,
                started: Instant::now(),
                from: offset.x,
                target: x,
                offset: offset.x,
                viewport,
            }));
        } else {
            scroll.set_offset(point(x, offset.y));
        }
    }
}

fn measure_shelf_height_with(
    shelf: &Shelf,
    size: ShelfSize,
    widths: &mut UnwrappedWidths,
    mut measure_unwrapped: impl FnMut(&str, FontWeight) -> f32,
    mut measure_wrapped: impl FnMut(&str, f32, FontWeight, usize) -> f32,
) -> f32 {
    let line_height = size.text_size * 1.2;
    widths.prepare(size.text_size, shelf.items.len());
    let mut text_height =
        |cached: &mut Option<f32>, text: &str, width: f32, weight: FontWeight, clamp: usize| {
            if clamp <= 1 {
                return line_height * clamp as f32;
            }
            // Printable ASCII in Roboto fits within one em per character. Keep
            // this bound out of the width cache so narrower cards get measured.
            if text.len() as f32 * size.text_size <= width
                && text.bytes().all(|b| (b' '..=b'~').contains(&b))
            {
                return line_height;
            }
            let unwrapped = *cached.get_or_insert_with(|| {
                if text.contains('\n') {
                    f32::INFINITY
                } else {
                    measure_unwrapped(text, weight)
                }
            });
            if unwrapped <= width {
                return line_height;
            }
            measure_wrapped(text, width, weight, clamp)
        };
    // A two-line title with one line of credits is already as tall as any
    // one-line title with two. Only check the latter if no title wraps.
    for title_lines in [2, 1] {
        let mut best = 0_f32;
        for (item, item_widths) in shelf.items.iter().zip(&mut widths.items) {
            if title_lines == 2
                && text_height(
                    &mut item_widths.title,
                    item.title(),
                    size.width,
                    FontWeight::MEDIUM,
                    2,
                ) <= line_height
            {
                continue;
            }
            let subtitle = text_height(
                &mut item_widths.subtitle,
                item.card_subtitle(),
                (size.width - item.badge_width()).max(1.),
                FontWeight::NORMAL,
                size.subtitle_lines,
            );
            best = best.max(size.art_height + 19. + title_lines as f32 * line_height + subtitle);
            if subtitle >= size.subtitle_lines as f32 * line_height {
                return best;
            }
        }
        if best > 0. {
            return best;
        }
    }
    0.
}

/// The height of a shelf's tallest card, measured again only at another size.
pub(in crate::app) fn cards_height(
    shelf: &Shelf,
    size: ShelfSize,
    cached: &mut Option<ShelfHeight>,
    window: &Window,
) -> f32 {
    if let Some(cached) = cached.as_ref().filter(|cached| cached.size == size) {
        return cached.height;
    }
    let mut widths = cached
        .take()
        .map(|cached| cached.widths)
        .unwrap_or_default();
    let height = measure_shelf_height(shelf, size, &mut widths, window);
    *cached = Some(ShelfHeight {
        size,
        height,
        widths,
    });
    height
}

fn measure_shelf_height(
    shelf: &Shelf,
    size: ShelfSize,
    widths: &mut UnwrappedWidths,
    window: &Window,
) -> f32 {
    let line_height = size.text_size * 1.2;
    measure_shelf_height_with(
        shelf,
        size,
        widths,
        |text, weight| {
            let run = TextRun {
                len: text.len(),
                font: Font { weight, ..roboto() },
                ..Default::default()
            };
            f32::from(
                window
                    .text_system()
                    .layout_line(text, px(size.text_size), &[run], None)
                    .width,
            )
        },
        |text, width, weight, clamp| {
            let run = TextRun {
                len: text.len(),
                font: Font { weight, ..roboto() },
                ..Default::default()
            };
            match window.text_system().shape_text(
                text.to_owned().into(),
                px(size.text_size),
                &[run],
                Some(px(width)),
                // GPUI caches a layout without its clamp, and a clamped last line doesn't
                // wrap, so shaping clamped here would leave the card's own text unwrapped.
                None,
            ) {
                Ok(lines) => lines
                    .iter()
                    .map(|line| f32::from(line.size(px(line_height)).height))
                    .sum::<f32>()
                    .min(line_height * clamp as f32),
                Err(error) => {
                    eprintln!("Could not measure shelf text: {error:#}");
                    line_height * clamp as f32
                }
            }
        },
    )
}

/// How a shelf that scrolls sideways lays out its items.
struct Carousel {
    /// The width between the page's margins.
    available: f32,
    width: f32,
    gap: f32,
    rows: usize,
}

fn is_navigation(shelf: &Shelf) -> bool {
    shelf
        .items
        .iter()
        .all(|item| matches!(item, Item::Navigation(_)))
}

/// How many shelves below the page's last rendered one load their covers early.
const SHELVES_AHEAD: usize = 2;

impl Music {
    pub(in crate::app) fn display_shelf(&self, index: usize) -> Option<&Shelf> {
        self.page.shelves.get(index).or_else(|| {
            self.suggestions
                .as_ref()?
                .related
                .get(index.checked_sub(self.page.shelves.len())?)
        })
    }
    pub(in crate::app) fn navigation(
        &self,
        link: BrowseLink,
        id: impl Into<ElementId>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Link)
            .aria_label(link.title.clone())
            .keyboard_control(self.theme)
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(15.))
            .cursor_pointer()
            .hover(|d| d.text_color(self.theme.accent).bg(self.theme.raised))
            .child(div().flex_1().child(link.title.clone()))
            .child(icon("forward", 17., self.theme.muted))
            .page_link(Route::Browse(link.clone()), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.navigate(Route::Browse(link.clone()), cx);
            }))
    }

    /// Home's invitation to name favorite artists, beside its picture or, in a narrow window, below.
    fn taste_builder(
        &mut self,
        shelf: &Shelf,
        inset: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        const PICTURE_ASPECT: f32 = 992. / 304.;
        let page = self.page_layout(window);
        let stacked = page.tier == Tier::Narrow;
        let margin = match page.tier {
            _ if page.window < 616. => 64.,
            Tier::Narrow => 56.,
            _ => 72.,
        };
        let (title_size, title_line) = if page.tier >= Tier::Wide {
            (24., 28.8)
        } else {
            (20., 24.)
        };
        let width = page.column * if stacked { 1. } else { 0.5 };
        let picture = size(px(width), px(width / PICTURE_ASPECT));
        let image = shelf
            .thumbnail
            .as_ref()
            .and_then(|thumbnail| self.artwork.get(&thumbnail.url, picture));
        let bounds = HintAnchor::default();
        let measured = bounds.clone();
        let button = div()
            .id("taste-builder")
            .role(Role::Button)
            .aria_label("Let's go")
            .keyboard_control(self.theme)
            .relative()
            .mt(px(24.))
            .h(px(36.))
            .px(px(16.))
            .flex()
            .items_center()
            .rounded_full()
            .bg(rgb(0xf1f1f1))
            .hover(|button| button.bg(rgb(0xd9d9d9)))
            .text_color(rgb(0x0f0f0f))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .child(
                canvas(move |rect, _, _| measured.set(rect), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child("Let's go")
            .child(PressFeedback::OnLight)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_sign_in_prompt(SignInPrompt::FavoriteArtists, window, cx);
                if let Some(overlay) = &mut view.overlay {
                    overlay.placement = Some(OverlayPlacement::Button(bounds.get()));
                }
            }));
        div()
            .mx(px(inset))
            .py(px(margin))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(if stacked { 24. } else { 48. }))
            .when(stacked, |shelf| shelf.flex_col())
            .child(
                div()
                    .w(picture.width)
                    .h(picture.height)
                    .flex_shrink_0()
                    .children(image.map(|image| img(image).size_full())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .when(stacked, |words| words.items_center())
                    .when(!stacked, |words| words.items_start())
                    .text_size(px(14.))
                    .line_height(px(19.6))
                    .child(
                        div()
                            .text_size(px(title_size))
                            .line_height(px(title_line))
                            .font_weight(FontWeight::BOLD)
                            .child(shelf.title.clone()),
                    )
                    .child(
                        div()
                            .mt(px(8.))
                            .text_color(self.theme.muted)
                            .child(wrapping_text(shelf.strapline.clone())),
                    )
                    .child(button),
            )
            .into_any_element()
    }

    pub(in crate::app) fn shelf(
        &mut self,
        index: usize,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(test)]
        let started = Instant::now();
        let Some(shelf) = self.display_shelf(index) else {
            return div().into_any_element();
        };
        if shelf.layout == ShelfLayout::Grid {
            return self.grid_shelf(index, inset, window, cx);
        }
        if shelf.layout == ShelfLayout::TasteBuilder {
            let shelf = shelf.clone();
            return self.taste_builder(&shelf, inset, window, cx);
        }
        let strapline = shelf.strapline.clone();
        let title = shelf.title.clone();
        let link = shelf.link.clone();
        let header_thumbnail = shelf.thumbnail.clone();
        let more = shelf.more.clone();
        let layout = shelf.layout;
        let start = self.first_item(index);
        let navigation = is_navigation(shelf);
        let page = self.page_layout(window);
        let album = self.route.is_album();
        let related = index >= self.page.shelves.len();
        let Carousel {
            available,
            width,
            gap,
            rows,
        } = self.carousel(index, shelf, page);
        let row_gap = if rows > 1 { 16. } else { 0. };
        // Include offscreen text when sizing the carousel so its height stays
        // steady when a longer title scrolls out of the rendered columns.
        let count = shelf.items.len().div_ceil(rows);
        let card_height =
            if !navigation && !matches!(layout, ShelfLayout::Songs | ShelfLayout::Episodes) {
                let size = ShelfSize::new(width, page.text_size(), layout, &self.route);
                self.shelf_card_height(index, size, window)
            } else {
                0.
            };
        let scroll = self.carousel_scroll(index);
        // Below 936px the web lets cards scroll under the page margins, out to the
        // window's edge, with 56px leading padding on the first card so four whole
        // cards fit at 900px.
        let lead = if page.tier == Tier::Narrow && !related {
            inset
        } else {
            0.
        };
        // Below 616px the cards line up with the 16px page margin instead. A song
        // row's own 8px padding gives way to the lead, so its art lines up too.
        let card_lead = if page.window < 616. {
            lead
        } else {
            (lead - SCROLLBAR_WIDTH / 2.).max(0.)
        } - if layout == ShelfLayout::Songs && lead > 0. {
            8.
        } else {
            0.
        };
        let viewport = available + 2. * lead;
        let stride = width + gap;
        let row_width = (count as f32 * stride - gap).max(0.) + 2. * card_lead;
        let overflows = row_width > viewport + 1.;
        let arrow_scroll = overflows.then(|| {
            window
                .use_keyed_state(("shelf-arrow-scroll", index), cx, |_, _| {
                    CarouselMotion::default()
                })
                .read(cx)
                .clone()
        });
        if let Some(motion) = &arrow_scroll {
            motion.advance(self.list_id, viewport, &scroll, window);
        }
        let end = px((row_width - viewport).max(0.));
        let column_focus = |column: usize, window: &mut Window, cx: &mut Context<Self>| {
            window
                .use_keyed_state(
                    ("carousel-column-focus", start + column * rows),
                    cx,
                    |_, cx| cx.focus_handle(),
                )
                .read(cx)
                .clone()
        };
        // Tabbing onto a clipped column scrolls it into view, as a browser does. Only a
        // change of focus does, so Left, Right and the wheel can still move the shelf on.
        if let Some(focused) = keyboard_focus_moved(("carousel-followed-focus", index), window, cx)
        {
            let shown = -f32::from(scroll.offset().x);
            let rendered = carousel_columns(count, shown - card_lead, viewport, stride);
            if let Some(column) = rendered
                .into_iter()
                .find(|&column| column_focus(column, window, cx).contains(&focused, window))
            {
                let left = card_lead + column as f32 * stride;
                let target = if left - card_lead < shown || width + 2. * card_lead > viewport {
                    left - card_lead
                } else if left + width + card_lead > shown + viewport {
                    left + width + card_lead - viewport
                } else {
                    shown
                };
                let target = target.clamp(0., f32::from(end));
                if target != shown {
                    scroll.set_offset(point(px(-target), scroll.offset().y));
                }
            }
        }
        let offset = -f32::from(scroll.offset().x);
        let range = carousel_columns(count, offset - card_lead, viewport, stride);
        let at_start = offset < 1.;
        let at_end = offset + viewport + 1. >= row_width;
        let page_step = px(carousel_page(viewport, width, gap));
        let first_page_step = card_lead + carousel_page(viewport - card_lead, width, gap);
        // The web scales shelf titles with the window on Home, Explore,
        // Podcasts and album pages; artist, Charts, New releases and genre
        // pages keep them at 24px (20px when narrow), and playlists stop at 28px.
        let compact_shelf_heading = self.route.is_artist()
            || matches!(
                &self.route,
                Route::Browse(link)
                    if matches!(
                        link.id.as_str(),
                        "FEmusic_charts"
                            | "FEmusic_new_releases"
                            | "FEmusic_moods_and_genres_category"
                    )
            );
        let heading_size = match &self.route {
            _ if compact_shelf_heading => {
                if page.tier >= Tier::Wide {
                    24.
                } else {
                    20.
                }
            }
            Route::Browse(_) if self.page.header.is_some() && !album => {
                page.heading_size().min(28.)
            }
            _ => page.heading_size(),
        };
        let column_focus = range
            .clone()
            .map(|column| column_focus(column, window, cx))
            .collect::<Vec<_>>();
        let first = range.start * rows;
        let visible = self
            .display_shelf(index)
            .map(|shelf| {
                shelf
                    .items
                    .iter()
                    .skip(first)
                    .take(range.len() * rows)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut cards = visible.into_iter().enumerate().map(|(offset, item)| {
            let id = start + first + offset;
            if layout == ShelfLayout::Episodes {
                self.episode_row(item, id, width, page, window, cx)
            } else {
                let card = self.card(item, id, width, layout, page, window, cx);
                if rows > 1 && card_height > 0. {
                    div().h(px(card_height)).child(card).into_any_element()
                } else {
                    card
                }
            }
        });
        // GPUI rounds explicit widths to whole pixels before layout, so a card a
        // fraction of a pixel wide would push each later card further from where
        // the web places it. A share of the row keeps the fraction.
        let content = row_width - 2. * card_lead;
        let columns = column_focus
            .iter()
            .map(|focus| {
                div()
                    .track_focus(focus)
                    .w(relative(width / content))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(row_gap))
                    .children(cards.by_ref().take(rows))
            })
            .collect::<Vec<_>>();
        // The web clips cards at the column's edges; a keyboard focus ring needs room past them.
        let ringed = window.last_input_was_keyboard()
            && column_focus
                .iter()
                .any(|focus| focus.contains_focused(window, cx));
        let ring = if ringed { FOCUS_RING } else { px(0.) };
        let contents = div()
            .id(("carousel", index))
            .w(px(viewport) + ring * 2.)
            .min_w_0()
            .p(ring)
            .m(-ring)
            .ml(-ring - px(lead))
            .flex()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&scroll)
            .on_key_down({
                let scroll = scroll.clone();
                // As in a browser, Left and Right scroll the shelf holding focus a line,
                // where elsewhere they seek.
                cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    let step = match event.keystroke.key.as_str() {
                        "left" => px(scrolling::LINE),
                        "right" => px(-scrolling::LINE),
                        _ => return,
                    };
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    cx.stop_propagation();
                    let offset = scroll.offset();
                    scroll.set_offset(point((offset.x + step).clamp(-end, px(0.)), offset.y));
                    view.content_view.update(cx, |_, cx| cx.notify());
                })
            })
            .child(
                div()
                    .flex()
                    .gap(px(gap))
                    .flex_shrink_0()
                    .w(px(row_width))
                    .px(px(card_lead))
                    // Whole-pixel text lines would make the row taller than the web's.
                    .when(card_height > 0., |row| {
                        row.h(px(card_height * rows as f32 + row_gap * (rows - 1) as f32))
                    })
                    .when(range.start > 0, |row| {
                        row.child(
                            div()
                                .w(relative((range.start as f32 * stride - gap) / content))
                                .flex_shrink_0(),
                        )
                    })
                    .children(columns),
            );
        // Below 500px the web shrinks the arrows to 24px, 8px apart, and below
        // 480px its More and Play all buttons to 24px with 12px text.
        let small_arrows = page.window < 500.;
        let small_more = page.window < 480.;
        let title_at_bottom = more.is_some() && !compact_shelf_heading;
        // Without More or arrows the web's header is just the title's line.
        let buttons = if more.is_none() && !overflows {
            0.
        } else if small_more {
            24.
        } else {
            36.
        };
        let header_avatar_size = if page.window < 616. { 48. } else { 56. };
        let header_height = (heading_size * 1.2)
            .max(buttons)
            .max(if header_thumbnail.is_some() {
                header_avatar_size
            } else {
                0.
            });
        let header_avatar = header_thumbnail.map(|thumbnail| {
            self.shelf_avatar(&thumbnail, index, link.clone(), header_avatar_size, cx)
        });
        let arrow = |name, glyph, label, disabled: bool, step: Pixels| {
            let scroll = scroll.clone();
            let motion = arrow_scroll.clone();
            // The web greys a disabled arrow, then still hovers it, all at 40%.
            let color = if disabled {
                rgb(0x9b9b9b).into()
            } else {
                self.theme.text
            };
            icon_button(
                (name, index),
                icon(glyph, 18., color),
                gpui::white().opacity(0.1),
                self.theme,
            )
            .hint(label, self.theme)
            .size(px(if small_arrows { 24. } else { 36. }))
            .tab_stop(!disabled)
            .border_1()
            .border_color(gpui::white().opacity(0.2))
            .opacity(if disabled { 0.4 } else { 1. })
            .when(disabled, |button| button.cursor_default())
            .when(!disabled, |button| {
                button.on_click(cx.listener(move |view, click: &ClickEvent, _, cx| {
                    let offset = scroll.offset();
                    let previous = step > px(0.);
                    let animate = !cfg!(test) && !click.is_keyboard() && !cx.reduce_motion();
                    if let Some(motion) = &motion {
                        motion.start(view.list_id, viewport, &scroll, animate, |base| {
                            carousel_arrow_target(
                                base,
                                step.into(),
                                first_page_step,
                                card_lead,
                                end.into(),
                            )
                        });
                    }
                    // From the keyboard the web focuses the card the arrow brought in: the
                    // first one cut off at the right, or the last one cut off at the left.
                    if click.is_keyboard() {
                        let left = -f32::from(offset.x) - card_lead;
                        let column = if previous {
                            ((left - 0.5) / stride).ceil() - 1.
                        } else {
                            ((left + viewport - width + 0.5) / stride).floor() + 1.
                        };
                        view.card_focus = Some(start + column.max(0.) as usize * rows);
                    }
                    view.content_view.update(cx, |_, cx| cx.notify());
                }))
            })
        };
        let title_link = link.or_else(|| match &more {
            Some(ShelfMore::Browse(link)) => Some(link.clone()),
            _ => None,
        });
        let heading_title = self.shelf_title(index, title, title_link, heading_size, cx);
        let element = div()
            .id(("shelf", index))
            .w_full()
            .min_w_0()
            .px(px(inset))
            // The web starts related playlists 56px below the songs, 8px of which
            // is the last song's own gap.
            .pt(px(if related {
                48.
            } else if page.tier < Tier::Wide {
                16.
            } else {
                32.
            }))
            // The web spaces shelves 8px closer below 616px.
            .pb(px(if page.window < 616. { 40. } else { 48. }))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .min_h(px(header_height))
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            // The web centers a short title beside the arrows, but lines it up
                            // with a More button's bottom on Home and Explore.
                            .when(!title_at_bottom, |heading| heading.self_center())
                            .children(header_avatar)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(!strapline.is_empty(), |heading| {
                                        let size = page.text_size();
                                        heading.child(
                                            div()
                                                .mb(px(2.))
                                                .truncate()
                                                .text_size(px(size))
                                                // Chrome's normal line box for Roboto at 14 and 16px.
                                                .line_height(px(if size >= 16. {
                                                    19.
                                                } else {
                                                    16.
                                                }))
                                                .text_color(rgb(0xaaaaaa))
                                                .child(strapline),
                                        )
                                    })
                                    .child(heading_title),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(if small_arrows { 8. } else { 16. }))
                            .children(more.map(|more| {
                                div()
                                    .id(("carousel-more", index))
                                    .role(Role::Button)
                                    .aria_label(more.title().to_owned())
                                    .keyboard_control(self.theme)
                                    .relative()
                                    .mr(px(if small_arrows { 0. } else { 8. }))
                                    .h(px(if small_more { 24. } else { 36. }))
                                    .px(px(if small_more { 7. } else { 15. }))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(gpui::white().opacity(0.2))
                                    .flex()
                                    .items_center()
                                    .text_size(px(if small_more { 12. } else { 14. }))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xf1f1f1))
                                    .cursor_pointer()
                                    .hover(|button| {
                                        button
                                            .bg(gpui::white().opacity(0.2))
                                            .border_color(gpui::transparent_black())
                                    })
                                    .child(more.title().to_owned())
                                    .child(PressFeedback::default())
                                    .page_link(
                                        match &more {
                                            ShelfMore::Browse(link) => {
                                                Some(Route::Browse(link.clone()))
                                            }
                                            ShelfMore::Play { .. } => None,
                                        },
                                        cx,
                                    )
                                    .on_click(cx.listener(move |view, _, _, cx| match &more {
                                        ShelfMore::Browse(link) => {
                                            view.navigate(Route::Browse(link.clone()), cx)
                                        }
                                        ShelfMore::Play { watch, .. } => {
                                            view.play_shelf(index, watch.clone(), cx)
                                        }
                                    }))
                            }))
                            .when(overflows, |controls| {
                                controls
                                    .child(arrow(
                                        "shelf-previous",
                                        "back",
                                        "Previous",
                                        at_start,
                                        page_step,
                                    ))
                                    .child(arrow(
                                        "shelf-next",
                                        "forward",
                                        "Next",
                                        at_end,
                                        -page_step,
                                    ))
                            }),
                    ),
            )
            .child(contents)
            .into_any_element();
        #[cfg(test)]
        if index == 0 {
            self.shelf_render_times.push(started.elapsed());
        }
        element
    }
}

impl Music {
    pub(in crate::app) fn shelf_title(
        &self,
        index: usize,
        title: String,
        link: Option<BrowseLink>,
        text_size: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let text = div()
            .max_w_full()
            // The web wraps long titles to a second line, then clips them.
            .line_clamp(2)
            .max_h(px((text_size * 1.2).round() * 2.))
            .overflow_hidden()
            .text_size(px(text_size))
            .line_height(relative(1.2))
            .font_weight(FontWeight::BOLD)
            .child(wrapping_text(left_to_right(title.clone())))
            .id(("shelf-title", index))
            .aria_label(title);
        let Some(link) = link else {
            return text.role(Role::Heading).aria_level(2).into_any_element();
        };
        let route = Route::Browse(link);
        div()
            .flex()
            .min_w_0()
            .child(
                text.role(Role::Link)
                    .tab_index(0)
                    .focus_visible(|style| style.underline())
                    .cursor_pointer()
                    .hover(|title| title.underline())
                    .page_link(Some(route.clone()), cx)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus, cx);
                        view.navigate(route.clone(), cx);
                    })),
            )
            .into_any_element()
    }

    pub(in crate::app) fn shelf_avatar(
        &mut self,
        thumbnail: &ShelfThumbnail,
        index: usize,
        link: Option<BrowseLink>,
        edge: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let radius = if thumbnail.circle { edge / 2. } else { 4. };
        let image = self.artwork.get(&thumbnail.url, size(px(edge), px(edge)));
        div()
            .id(("shelf-header-avatar", index))
            .size(px(edge))
            .flex_shrink_0()
            .picture(image, radius, self.theme.raised)
            .when_some(link, |avatar, link| {
                let route = Route::Browse(link);
                avatar
                    .cursor_pointer()
                    .page_link(Some(route.clone()), cx)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus, cx);
                        view.navigate(route.clone(), cx);
                    }))
            })
    }

    fn carousel(&self, index: usize, shelf: &Shelf, page: PageLayout) -> Carousel {
        let layout = shelf.layout;
        let album = self.route.is_album();
        let related = index >= self.page.shelves.len();
        let available = if (album || related) && page.tier >= Tier::Wide {
            page.collection_columns().1
        } else {
            page.column
        };
        let (width, gap) = if album && layout == ShelfLayout::SmallCards {
            (160., if page.tier >= Tier::Large { 24. } else { 16. })
        } else if (album || (related && page.tier >= Tier::Wide)) && layout == ShelfLayout::Cards {
            let cards = if page.tier >= Tier::Large { 5. } else { 4. };
            ((available - (cards - 1.) * 24.) / cards, 24.)
        } else {
            (page.shelf_width(layout), page.card_gap())
        };
        let rows = shelf
            .rows_per_column
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(match layout {
                _ if is_navigation(shelf) => 4,
                ShelfLayout::Songs => 4,
                ShelfLayout::Episodes => 3,
                _ => 1,
            })
            .min(shelf.items.len().max(1));
        Carousel {
            available,
            width,
            gap,
            rows,
        }
    }

    fn carousel_scroll(&mut self, index: usize) -> ScrollHandle {
        if let Some(index) = index.checked_sub(self.page.shelves.len())
            && let Some(suggestions) = &mut self.suggestions
        {
            suggestions.related_scroll.entry(index).or_default().clone()
        } else {
            self.shelf_scroll.entry(index).or_default().clone()
        }
    }

    /// Loads the covers of the shelves below `list_item`, which may be about to scroll into view.
    pub(super) fn preload_shelves_below(&mut self, list_item: usize, window: &Window) {
        let page = self.page_layout(window);
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        let header = usize::from(self.detail_list.inline_header);
        for below in list_item + 1..=list_item + SHELVES_AHEAD {
            let index = if home {
                below - 1
            } else {
                match self.list_rows.get(below - header) {
                    Some(ListRow::Shelf(index)) => *index,
                    Some(ListRow::Related(index)) => self.page.shelves.len() + index,
                    _ => continue,
                }
            };
            let shown = -f32::from(self.carousel_scroll(index).offset().x);
            let Some(shelf) = self.display_shelf(index) else {
                return;
            };
            if matches!(shelf.layout, ShelfLayout::Grid | ShelfLayout::TasteBuilder) {
                continue;
            }
            let Carousel {
                available,
                width,
                gap,
                rows,
            } = self.carousel(index, shelf, page);
            let columns = shelf.items.len().div_ceil(rows);
            let columns = carousel_columns(columns, shown, available, width + gap);
            let covers = shelf
                .items
                .iter()
                .skip(columns.start * rows)
                .take(columns.len() * rows)
                .filter_map(|item| {
                    let size = shelf_cover_size(item, width, shelf.layout, &self.route);
                    Some((item.thumbnail()?.to_owned(), size))
                })
                .collect::<Vec<_>>();
            for (url, size) in covers {
                self.artwork.preload(&url, size);
            }
        }
    }

    fn shelf_card_height(&mut self, index: usize, size: ShelfSize, window: &Window) -> f32 {
        if self.shelf_heights.len() <= index {
            self.shelf_heights.resize_with(index + 1, || None);
        }
        let mut cached = self.shelf_heights[index].take();
        let height = self
            .display_shelf(index)
            .map_or(0., |shelf| cards_height(shelf, size, &mut cached, window));
        self.shelf_heights[index] = cached;
        height
    }

    /// The page-wide index of a shelf's first item.
    fn first_item(&self, index: usize) -> usize {
        self.page.shelves[..index.min(self.page.shelves.len())]
            .iter()
            .map(|shelf| shelf.items.len())
            .sum()
    }

    /// Play all queues the shelf's songs through the service's own playlist,
    /// starting from the song it names.
    fn play_shelf(&mut self, index: usize, watch: Arc<WatchTarget>, cx: &mut Context<Self>) {
        let first = self.display_shelf(index).and_then(|shelf| {
            shelf.items.iter().find_map(|item| {
                item.playable_track()
                    .filter(|track| watch.video_id() == Some(track.id.as_str()))
                    .map(|track| track.as_ref().clone())
            })
        });
        let Some(mut track) = first else {
            return;
        };
        track.details.watch = Some(watch);
        self.play_track(track, cx);
    }

    pub(in crate::app) fn capture_grid_viewport(&mut self) {
        let viewport = self.detail_list.state.viewport_bounds();
        let top = self.detail_list.state.logical_scroll_top();
        let mut item_bounds = std::mem::take(&mut self.detail_list.viewport_snapshot.item_bounds);
        item_bounds.clear();
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        if home {
            for (shelf_index, shelf) in self.page.shelves.iter().enumerate() {
                if shelf.layout == ShelfLayout::Grid {
                    let list_item = shelf_index + 1;
                    if let Some(bounds) = self.detail_list.state.bounds_for_item(list_item) {
                        item_bounds.push((list_item, bounds));
                    }
                }
            }
        } else if self.detail_list.has_grid_shelf {
            let header = usize::from(self.detail_list.inline_header);
            for (row_index, row) in self.list_rows.iter().enumerate() {
                let shelf_index = match *row {
                    ListRow::Shelf(index) => index,
                    ListRow::Related(index) => self.page.shelves.len() + index,
                    _ => continue,
                };
                if self
                    .display_shelf(shelf_index)
                    .is_some_and(|shelf| shelf.layout == ShelfLayout::Grid)
                {
                    let list_item = row_index + header;
                    if let Some(bounds) = self.detail_list.state.bounds_for_item(list_item) {
                        item_bounds.push((list_item, bounds));
                    }
                }
            }
        }
        self.detail_list.viewport_snapshot.viewport = viewport;
        self.detail_list.viewport_snapshot.top = top;
        self.detail_list.viewport_snapshot.item_bounds = item_bounds;
    }

    fn shelf_list_item(&self, shelf_index: usize) -> Option<usize> {
        if self.route.is_home() || matches!(self.route, Route::Explore) {
            return Some(shelf_index + 1);
        }
        let row = self.list_rows.iter().position(|row| match *row {
            ListRow::Shelf(index) => index == shelf_index,
            ListRow::Related(index) => self.page.shelves.len() + index == shelf_index,
            _ => false,
        })?;
        Some(row + usize::from(self.detail_list.inline_header))
    }

    /// A shelf the web lays out in rows that wrap: Moods & genres' buttons,
    /// or the cards that open New releases. Only visible rows (plus one above
    /// and below for scrolling and keyboard focus) are cloned and built.
    fn grid_shelf(
        &mut self,
        index: usize,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(shelf) = self.display_shelf(index) else {
            return div().into_any_element();
        };
        let title = shelf.title.clone();
        let item_count = shelf.items.len();
        let is_moods = is_navigation(shelf);
        let start = self.first_item(index);
        let page = self.page_layout(window);
        let (columns, width, gap, row_height) = if is_moods {
            let columns = page.mood_columns();
            let width = (page.column - (columns - 1) as f32 * 16.) / columns as f32;
            (columns, width, 16., 48.)
        } else {
            let (width, gap) = (page.card_width(), page.card_gap());
            let columns = ((page.column + gap) / (width + gap)).floor().max(1.) as usize;
            let size = ShelfSize::new(width, page.text_size(), ShelfLayout::Cards, &self.route);
            let height = self.shelf_card_height(index, size, window);
            (columns, width, gap, height.max(1.))
        };
        let rows = item_count.div_ceil(columns);
        let narrow = page.tier == Tier::Narrow;
        let heading_size = if page.tier < Tier::Wide { 20. } else { 24. };
        let heading_height = if title.is_empty() {
            0.
        } else {
            heading_size * 1.2 + 24.
        };
        let stride = row_height + gap;
        let viewport = self.detail_list.viewport_snapshot.viewport;
        let top = self.detail_list.viewport_snapshot.top;
        let measured_height = f32::from(viewport.size.height);
        let viewport_height = if measured_height > 0. {
            measured_height
        } else {
            f32::from(window.viewport_size().height)
        };
        let (top_offset, visible_height) = self
            .shelf_list_item(index)
            .map(|list_item| {
                let item_bounds = self
                    .detail_list
                    .viewport_snapshot
                    .item_bounds
                    .iter()
                    .find_map(|&(item, bounds)| (item == list_item).then_some(bounds));
                if top.item_ix == list_item {
                    let offset = (f32::from(top.offset_in_item) - heading_height).max(0.);
                    (offset, viewport_height)
                } else if let Some(bounds) = item_bounds
                    && measured_height > 0.
                {
                    let rows_top = f32::from(bounds.top()) + heading_height;
                    let offset = (f32::from(viewport.top()) - rows_top).max(0.);
                    let visible = (f32::from(viewport.bottom())
                        - rows_top.max(f32::from(viewport.top())))
                    .clamp(0., viewport_height);
                    (offset, visible)
                } else if top.item_ix > list_item {
                    let total = (rows as f32 * stride - gap).max(0.);
                    ((total - viewport_height).max(0.), viewport_height)
                } else {
                    (0., viewport_height)
                }
            })
            .unwrap_or((0., viewport_height));
        let visible_rows = visible_grid_rows(rows, top_offset, visible_height, stride);
        #[cfg(all(test, unix))]
        LAST_GRID_ROWS_RENDERED.store(visible_rows.len(), std::sync::atomic::Ordering::Relaxed);
        let first_item = visible_rows.start * columns;
        let visible_items = self
            .display_shelf(index)
            .map(|shelf| {
                shelf
                    .items
                    .iter()
                    .skip(first_item)
                    .take(visible_rows.len() * columns)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut cards = visible_items.into_iter().enumerate().map(|(offset, item)| {
            self.card(
                item,
                start + first_item + offset,
                width,
                ShelfLayout::Cards,
                page,
                window,
                cx,
            )
        });
        let top_spacer =
            (visible_rows.start > 0).then(|| (visible_rows.start as f32 * stride - gap).max(0.));
        let bottom_spacer = (visible_rows.end < rows)
            .then(|| ((rows - visible_rows.end) as f32 * stride - gap).max(0.));
        let mut body = div().flex().flex_col().gap(px(gap));
        if visible_rows.is_empty() && rows > 0 {
            let total = (rows as f32 * row_height + (rows - 1) as f32 * gap).max(0.);
            body = body.child(div().h(px(total)).flex_shrink_0());
        } else {
            body = body
                .when_some(top_spacer, |body, height| {
                    body.child(div().h(px(height)).flex_shrink_0())
                })
                .children(visible_rows.map(|_| {
                    div()
                        .h(px(row_height))
                        .flex()
                        .items_start()
                        .gap(px(gap))
                        .children(cards.by_ref().take(columns).map(|card| {
                            div()
                                .w(relative(width / page.column))
                                .flex_shrink_0()
                                .child(card)
                        }))
                }))
                .when_some(bottom_spacer, |body, height| {
                    body.child(div().h(px(height)).flex_shrink_0())
                });
        }
        div()
            .id(("grid-shelf", index))
            .w_full()
            .px(px(inset))
            .pb(px(if narrow { 38. } else { 56. }))
            .when(!title.is_empty(), |grid| {
                grid.child(
                    div()
                        .id("grid-title")
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(title.clone())
                        .mb(px(24.))
                        .text_size(px(heading_size))
                        .line_height(relative(1.2))
                        .font_weight(FontWeight::BOLD)
                        .child(left_to_right(title)),
                )
            })
            .child(body)
            .into_any_element()
    }
}

/// How large a shelf draws `item`'s cover in a column of `width`.
fn shelf_cover_size(item: &Item, width: f32, layout: ShelfLayout, route: &Route) -> Size<Pixels> {
    match layout {
        ShelfLayout::Songs => thumbnail_size(song_art_edge(item), item.wide_thumbnail()),
        ShelfLayout::Episodes if matches!(item, Item::Track(_)) => EPISODE_FRAME,
        _ => size(
            px(width),
            px(ShelfSize::new(width, 0., layout, route).art_height),
        ),
    }
}

/// Explore's episode rows: a 120x68 frame beside three lines of text.
const EPISODE_ROW: f32 = 120.;
const EPISODE_FRAME: Size<Pixels> = size(px(120.), px(68.));
/// How much wider a row's views, age and length can be than their text, as GPUI rounds each up.
const ROUNDED_BOXES: f32 = 3.;

impl Music {
    pub(super) fn episode_row(
        &mut self,
        item: Item,
        id: usize,
        width: f32,
        page: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Item::Track(track) = item else {
            return self.card(item, id, width, ShelfLayout::Cards, page, window, cx);
        };
        let episode = track.details.episode.as_deref();
        let subtitle = track.details.byline.as_deref().unwrap_or_default();
        let duration = episode
            .map(|episode| episode.duration_text.as_str())
            .filter(|duration| !duration.is_empty())
            .map(|duration| {
                if subtitle.is_empty() {
                    duration.to_owned()
                } else {
                    format!(" • {duration}")
                }
            });
        let all_stats = format!("{subtitle}{}", duration.as_deref().unwrap_or_default());
        // The web squeezes the age to a letter or nothing between its two bullets.
        let subtitle = match subtitle.rsplit_once(" • ") {
            Some((views, _))
                if duration.is_some()
                    && text_width(&all_stats, window.text_style().font(), px(14.), window)
                        > px(width - EPISODE_FRAME.width.as_f32() - 32. - ROUNDED_BOXES) =>
            {
                views
            }
            _ => subtitle,
        };
        let (views, age) = subtitle.rsplit_once(" • ").unwrap_or(("", subtitle));
        let stats = div()
            .id(("episode-row-stats", id))
            .flex()
            .min_w_0()
            .text_size(px(14.))
            // Its 19.6px lines round up to 20.
            .mt(px(-0.6))
            .mb(px(0.6))
            .line_height(px(19.6))
            .text_color(self.theme.muted)
            .when(track.details.live, |line| {
                line.child(live_badge().mr(px(6.)))
            })
            .when(!subtitle.is_empty(), |line| {
                line.child(
                    div()
                        .flex()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(0xaaaaaa))
                        .when(!views.is_empty(), |line| {
                            line.child(div().flex_shrink_0().child(format!("{views} • ")))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(left_to_right(age.to_owned())),
                        ),
                )
            })
            .children(duration.map(|duration| {
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .truncate()
                    .child(left_to_right(duration))
            }));
        let frame = EPISODE_FRAME;
        let image = track
            .thumbnail
            .as_deref()
            .and_then(|url| self.artwork.get(url, frame));
        let focus = window
            .use_keyed_state(("episode-row-focus", id), cx, |_, cx| {
                cx.focus_handle().tab_index(0).tab_stop(true)
            })
            .read(cx)
            .clone();
        self.focus_brought_in(id, Some(&focus), window, cx);
        let play = div()
            .id(("episode-row-play", id))
            .track_focus(&focus)
            .keyboard_control(self.theme)
            .w(frame.width)
            .h(frame.height)
            .flex_shrink_0()
            .picture(image, 4., self.theme.raised);
        let play = self.episode_play_button(play, &track, id, "episode-row", cx);
        let title = div()
            .font_weight(FontWeight::MEDIUM)
            .hanging_space(page.text_size())
            .child(ClampedText::hanging(&track.title, 2));
        let title = if let Some(link) = episode.and_then(|episode| episode.page_link.clone()) {
            title
                .id(("episode-row-title", id))
                .keyboard_control(self.theme)
                .role(Role::Link)
                .aria_label(track.title.clone())
                .cursor_pointer()
                .hover(|title| title.underline())
                .page_link(Route::Browse(link.clone()), cx)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.navigate(Route::Browse(link.clone()), cx);
                }))
                .into_any_element()
        } else {
            title.into_any_element()
        };
        // A channel's own episodes leave their show out, as the web does.
        let show: Option<crate::catalog::CreditRun> = episode
            .filter(|episode| episode.show_id.is_some())
            .map(|episode| match &episode.show_link {
                Some(link) => crate::catalog::CreditRun::Link(link.clone()),
                None => crate::catalog::CreditRun::Plain(track.artist.clone()),
            });
        div()
            .id(("episode-row", id))
            .relative()
            .group("episode-row")
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_item_menu(id, window, cx);
                }),
            )
            .flex()
            .items_center()
            .gap(px(16.))
            .w(px(width))
            .h(px(EPISODE_ROW))
            .px(px(8.))
            .rounded(px(4.))
            .child(play)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    // The web keeps its title's 2px margin when no show follows.
                    .when(show.is_none(), |text| text.pb(px(2.)))
                    .text_size(px(page.text_size()))
                    .line_height(relative(1.2))
                    .child(full_text(stats, all_stats, self.theme))
                    .child(title)
                    .children(show.map(|show| {
                        div()
                            .text_color(self.theme.muted)
                            .child(self.linked_text(vec![show], cx))
                    })),
            )
            .child(self.episode_menu("episode-row-menu", id, "episode-row", cx))
            .into_any_element()
    }
}

/// How far Previous and Next move a carousel: every card that fits in its
/// viewport, as the web pages its shelves.
pub(in crate::app) fn carousel_page(viewport: f32, width: f32, gap: f32) -> f32 {
    let stride = width + gap;
    // A viewport holding exactly five cards and their gaps can land a hair under
    // five strides in floating point.
    ((viewport + gap) / stride + 0.001).floor().max(1.) * stride
}

/// The offset an arrow scrolls a carousel to from `base`, by `step`: positive for Previous.
/// Next from the start also scrolls past the card lead. Previous back onto that lead goes on
/// to the start, as the first page is a lead wider than the others.
fn carousel_arrow_target(base: f32, step: f32, first_page: f32, lead: f32, end: f32) -> f32 {
    if step > 0. {
        let x = base + step;
        return if x > -lead - 1. { 0. } else { x };
    }
    if base > -1. {
        return (-first_page).max(-end);
    }
    (base + step).max(-end)
}

/// The columns a carousel renders: those in view, plus one hidden on either side so Tab
/// and Shift+Tab can reach the next one and bring it into view.
fn carousel_columns(
    count: usize,
    offset: f32,
    viewport: f32,
    stride: f32,
) -> std::ops::Range<usize> {
    let range = visible_cards(count, offset, viewport, stride);
    range.start.saturating_sub(1)..range.end
}

#[cfg(all(test, unix))]
pub(in crate::app) static LAST_GRID_ROWS_RENDERED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(in crate::app) fn visible_grid_rows(
    rows: usize,
    offset: f32,
    viewport: f32,
    stride: f32,
) -> std::ops::Range<usize> {
    if rows == 0 || stride <= 0. {
        return 0..0;
    }
    let offset = offset.max(0.);
    let start = ((offset / stride).floor() as usize).saturating_sub(1);
    let end = ((offset + viewport.max(0.)) / stride).ceil() as usize + 1;
    start.min(rows)..end.min(rows)
}

pub(in crate::app) fn visible_cards(
    count: usize,
    offset: f32,
    viewport: f32,
    stride: f32,
) -> std::ops::Range<usize> {
    let offset = offset
        .max(0.)
        .min((count as f32 * stride - CARD_GAP - viewport).max(0.));
    let start = (offset / stride) as usize;
    let end = ((offset + viewport) / stride).ceil() as usize + 1;
    start.min(count)..end.min(count)
}

#[cfg(test)]
mod tests {
    use super::{
        ShelfSize, UnwrappedWidths, carousel_arrow_target, carousel_page,
        measure_shelf_height_with, visible_grid_rows,
    };
    use crate::{
        app::Route,
        catalog::{BrowseLink, Collection, CollectionDetails, Item, Shelf, ShelfLayout},
    };

    #[test]
    fn previous_after_next_returns_a_narrow_carousel_to_its_start() {
        // A 900px window: 180px cards with 16px gaps in an 828px bleed, a 56px card lead.
        let (viewport, width, gap, lead, end) = (828., 180., 16., 56., 2000.);
        let page = carousel_page(viewport, width, gap);
        let first_page = lead + carousel_page(viewport - lead, width, gap);
        let next = carousel_arrow_target(0., -page, first_page, lead, end);
        assert_eq!(next, -840.);
        assert_eq!(carousel_arrow_target(next, page, first_page, lead, end), 0.);
        // Further along, Previous steps back a page at a time.
        let third = carousel_arrow_target(next, -page, first_page, lead, end);
        assert_eq!(
            carousel_arrow_target(third, page, first_page, lead, end),
            next
        );
    }

    #[test]
    fn visible_grid_rows_limits_rendered_rows_to_viewport_plus_overdraw() {
        assert_eq!(visible_grid_rows(0, 0., 640., 64.), 0..0);
        assert_eq!(visible_grid_rows(100, 0., 640., 64.), 0..11);
        assert_eq!(visible_grid_rows(100, 2560., 640., 64.), 39..51);
        assert_eq!(visible_grid_rows(100, 6000., 640., 64.), 92..100);
    }

    #[test]
    fn credits_can_set_the_height_when_all_titles_fit() {
        let shelf = Shelf {
            items: vec![Item::from(Collection {
                id: "MPRE1".into(),
                title: "Album".into(),
                subtitle: "One very long artist name".into(),
                thumbnail: None,
                details: CollectionDetails {
                    explicit: true,
                    ..Default::default()
                },
            })],
            ..Default::default()
        };
        let mut widths = UnwrappedWidths::default();
        // The 200px credit fits beside the 20px badge at 240px, but wraps at 210px.
        for (width, lines) in [(420., 2.), (240., 2.), (210., 3.), (420., 2.)] {
            let height = measure_shelf_height_with(
                &shelf,
                ShelfSize::square(width, 16.),
                &mut widths,
                |text, _| text.len() as f32 * 8.,
                |_, _, _, _| 2. * 19.2,
            );
            assert!((height - (width + 19. + lines * 19.2)).abs() < 1e-3);
        }
    }

    #[test]
    fn measure_shelf_height_caches_unwrapped_widths_and_only_shapes_wrapping_cards() {
        let shelf = Shelf {
            layout: ShelfLayout::Cards,
            items: vec![
                Item::Collection(
                    serde_json::from_value(serde_json::json!({
                        "id": "MPRE1",
                        "title": "Café",
                        "subtitle": "Björk"
                    }))
                    .unwrap(),
                ),
                Item::Collection(
                    serde_json::from_value(serde_json::json!({
                        "id": "MPRE2",
                        "title": "Longer Title That Wraps When Narrow",
                        "subtitle": "Rosalía"
                    }))
                    .unwrap(),
                ),
                Item::Collection(
                    serde_json::from_value(serde_json::json!({
                        "id": "MPRE3",
                        "title": "Line1\nLine2",
                        "subtitle": "坂本龍一"
                    }))
                    .unwrap(),
                ),
            ],
            ..Default::default()
        };
        let char_px = 8.;
        let mut widths = UnwrappedWidths::default();
        let mut layout_calls = 0usize;
        let mut shape_calls = 0usize;
        let route = Route::Home;

        // Wide width: only item 2 (explicit newline) shapes; items 0 and 1 fit on 1 line.
        let size_wide = ShelfSize::new(320., 16., ShelfLayout::Cards, &route);
        let h_wide = measure_shelf_height_with(
            &shelf,
            size_wide,
            &mut widths,
            |text, _| {
                layout_calls += 1;
                text.len() as f32 * char_px
            },
            |text, width, _, clamp| {
                shape_calls += 1;
                let lines = text
                    .split('\n')
                    .map(|part| ((part.len() as f32 * char_px) / width).ceil().max(1.))
                    .sum::<f32>()
                    .min(clamp as f32);
                lines * (16. * 1.2)
            },
        );
        // Measure both single-line titles and only the subtitle under the two-line title.
        assert_eq!(layout_calls, 3);
        assert_eq!(shape_calls, 1);
        assert!((h_wide - (320. + 19. + (16. * 1.2) * 3.)).abs() < 1e-3);

        // The narrower card wraps a second title. Only its subtitle needs a new width.
        layout_calls = 0;
        shape_calls = 0;
        let size_mid = ShelfSize::new(220., 16., ShelfLayout::Cards, &route);
        let h_mid = measure_shelf_height_with(
            &shelf,
            size_mid,
            &mut widths,
            |text, _| {
                layout_calls += 1;
                text.len() as f32 * char_px
            },
            |text, width, _, clamp| {
                shape_calls += 1;
                let lines = text
                    .split('\n')
                    .map(|part| ((part.len() as f32 * char_px) / width).ceil().max(1.))
                    .sum::<f32>()
                    .min(clamp as f32);
                lines * (16. * 1.2)
            },
        );
        assert_eq!(layout_calls, 1);
        // Item 1's title (35 * 8 = 280 > 220) and Item 2's newline title wrap; item 0 stays skipped.
        assert_eq!(shape_calls, 2);
        assert!((h_mid - (220. + 19. + (16. * 1.2) * 3.)).abs() < 1e-3);

        // Changing text_size invalidates cached widths; album route clamps subtitles to 1 line without shaping.
        layout_calls = 0;
        shape_calls = 0;
        let album_route = Route::Browse(BrowseLink::new("MPREalbum", "Album"));
        let size_narrow = ShelfSize::new(320., 14., ShelfLayout::Cards, &album_route);
        let h_narrow = measure_shelf_height_with(
            &shelf,
            size_narrow,
            &mut widths,
            |text, _| {
                layout_calls += 1;
                text.len() as f32 * char_px
            },
            |text, width, _, clamp| {
                shape_calls += 1;
                let lines = text
                    .split('\n')
                    .map(|part| ((part.len() as f32 * char_px) / width).ceil().max(1.))
                    .sum::<f32>()
                    .min(clamp as f32);
                lines * (14. * 1.2)
            },
        );
        // Only non-newline titles are measured (items 0 & 1); subtitles have clamp=1 and skip layout_line.
        assert_eq!(layout_calls, 2);
        assert_eq!(shape_calls, 1);
        assert!((h_narrow - (320. + 19. + (14. * 1.2) * 3.)).abs() < 1e-3);
    }
}
