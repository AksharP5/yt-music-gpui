//! Artist hero background, heading, and artist actions.

use super::super::*;
use super::{PageLayout, Tier};
use crate::catalog::CollectionDetails;

impl Music {
    pub(in crate::app) fn artist_heading(
        &mut self,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(header), Route::Browse(link)) = (self.page.header.clone(), &self.route) else {
            return div().into_any_element();
        };
        let tier = self.page_layout(window).tier;
        let (_, top) = hero_lines(tier);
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
        let expanded = window.use_keyed_state(
            SharedString::from(format!("artist-description-{}", link.id)),
            cx,
            |_, _| false,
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
                        .keyboard_control(self.theme)
                        .w(px(136.))
                        .h(px(36.))
                        .rounded_full()
                        .bg(rgb(0xf1f1f1))
                        .hover(|style| style.bg(rgb(0xd9d9d9)))
                        .text_color(rgb(0x0f0f0f))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child(icon(glyph, 24., rgb(0x0f0f0f).into()))
                        .child(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.start_queue(query.clone(), cx);
                        })),
                );
            }
        }
        let mut subscription = None;
        if let Some(subscribed) = header.subscribed {
            let label = if header.subscription_label.is_empty() {
                if subscribed {
                    "Subscribed"
                } else {
                    "Subscribe"
                }
                .to_owned()
            } else {
                header.subscription_label
            };
            let label = if header.subscriber_count.is_empty() {
                label
            } else {
                format!("{label} {}", header.subscriber_count)
            };
            let accent: Hsla = rgb(0xff5577).into();
            let subscribe = div()
                .id("artist-subscribe")
                .keyboard_control(self.theme)
                .h(px(36.))
                .px(px(15.))
                .rounded_full()
                .border_1()
                .border_color(if subscribed { self.theme.muted } else { accent })
                .text_color(if subscribed { self.theme.muted } else { accent })
                .font_weight(FontWeight::MEDIUM)
                .hover(|style| style.bg(gpui::white().opacity(0.1)))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.focus, cx);
                    if view.account.is_none() {
                        view.connect_account(window, cx);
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
                    view.mutate(
                        Mutation::CollectionLibrary {
                            collection,
                            save: !subscribed,
                        },
                        cx,
                    );
                }));
            subscription = Some(subscribe);
        }
        let menu = self
            .menu_button("artist-menu", cx, move |view, window, cx| {
                view.open_collection_menu(artist.clone(), window, cx);
            })
            .size(px(36.));
        // Shuffle and Mix are 136px with 8px after each, and the narrow
        // Subscribe spans both.
        let actions = match subscription {
            Some(subscribe) if narrow => div()
                .mt(px(16.))
                .flex()
                .flex_col()
                .child(subscribe.w(px(288.)).mb(px(18.)))
                .child(actions.child(menu)),
            Some(subscribe) => div()
                .mt(px(24.))
                .child(actions.child(subscribe).child(menu)),
            None => div()
                .mt(px(if narrow { 16. } else { 24. }))
                .child(actions.child(menu)),
        };
        let open = *expanded.read(cx);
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
        let description = if open && !header.biography_links.is_empty() {
            let focus =
                window.use_keyed_state(("artist-biography-links", self.list_id), cx, |_, _| {
                    Vec::<FocusHandle>::new()
                });
            focus.update(cx, |handles, cx| {
                handles.resize_with(header.biography_links.len(), || {
                    cx.focus_handle().tab_index(0).tab_stop(true)
                });
            });
            let handles = focus.read(cx);
            let blue = rgb(0x3ea6ff).into();
            let text = StyledText::new(self.page.description.clone()).with_highlights(
                header
                    .biography_links
                    .iter()
                    .zip(handles)
                    .map(|((range, _), focus)| {
                        let focused = focus.is_focused(window);
                        (
                            range.clone(),
                            HighlightStyle {
                                color: Some(if focused { self.theme.bg } else { blue }),
                                background_color: focused.then_some(blue),
                                ..Default::default()
                            },
                        )
                    }),
            );
            let controls = header
                .biography_links
                .iter()
                .zip(handles)
                .enumerate()
                .filter_map(|(index, ((range, url), focus))| {
                    let label = self.page.description.get(range.clone())?.to_owned();
                    let url = url.clone();
                    Some(
                        div()
                            .id(("artist-biography-link", index))
                            .track_focus(focus)
                            .role(Role::Link)
                            .aria_label(label)
                            .absolute()
                            .size(px(0.))
                            .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                    )
                })
                .collect::<Vec<_>>();
            let (ranges, urls): (Vec<_>, Vec<_>) = header.biography_links.into_iter().unzip();
            div()
                .relative()
                .child(InteractiveText::new("artist-biography", text).on_click(
                    ranges,
                    move |index, _, cx| {
                        if let Some(url) = urls.get(index) {
                            cx.open_url(url.as_str());
                        }
                    },
                ))
                .children(controls)
                .into_any_element()
        } else {
            self.page.description.clone().into_any_element()
        };
        div()
            .relative()
            .child(measure)
            .w_full()
            .px(px(inset))
            .pt(px(top))
            .pb(px(32.))
            .flex()
            .flex_col()
            .child(
                // Unlike Home and album pages, the web keeps this title at 28px.
                div()
                    .text_size(px(28.))
                    .line_height(px(38.))
                    .font_weight(FontWeight::BOLD)
                    .child(self.page.title.clone()),
            )
            .when(!header.subtitle.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(14.))
                        .line_height(relative(1.2))
                        .text_color(self.theme.muted)
                        .child(header.subtitle),
                )
            })
            .when(!narrow && !self.page.description.is_empty(), |d| {
                d.child(
                    div()
                        .mt(px(16.))
                        .max_w(px(640.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .when(!open, |text| text.line_clamp(2).text_ellipsis())
                        .child(description),
                )
                .child(
                    div()
                        .id("artist-description-more")
                        .keyboard_control(self.theme)
                        .mt(px(8.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child(if open { "LESS" } else { "MORE" })
                        .on_click(move |_, _, cx| {
                            expanded.update(cx, |open, cx| {
                                *open = !*open;
                                cx.notify();
                            });
                        }),
                )
            })
            .child(actions)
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

    /// Artwork-backed pages draw behind a transparent header.
    pub(in crate::app) fn immersive_header(&self) -> bool {
        !self.player_open
            && (self.route.is_artist()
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
        let left = if compact { 72. } else { 240. };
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
                            .left_0()
                            .w_full()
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
        if !self.route.is_artist() {
            return None;
        }
        // The hero spans the header and the artist heading in list row 0.
        let heading = self.detail_list.state.bounds_for_item(0);
        self.hero_heading = heading.map(|heading| heading.size.height);
        let url = self.page.header.as_ref()?.thumbnail.clone()?;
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
        let hero = 64. + f32::from(heading.size.height);
        if scrolled <= -hero {
            return None;
        }
        let image = self.artwork.get(&url, size(px(width), px(hero)))?;
        // The mini guide shares the hero; the expanded guide covers its left edge.
        // Keep the photo's position while revealing it behind the mini guide.
        let size = image.size(0);
        let natural = width * size.height.0 as f32 / size.width.0.max(1) as f32;
        let (fade, _) = hero_lines(PageLayout::new(width, width - left).tier);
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
                        .left(px(if compact { 0. } else { -72. }))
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
                            linear_color_stop(self.theme.bg, 0.91),
                        )),
                ),
        )
    }
}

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
        Tier::Narrow => (128., 102.),
        Tier::Medium => (168., 152.),
        Tier::Wide => (228., 228.),
        Tier::Large => (288., 303.),
        Tier::Huge => (368., 405.),
    }
}
