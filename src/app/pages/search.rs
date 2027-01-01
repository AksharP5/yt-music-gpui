//! Search scopes, category filters, and featured results.

use super::super::*;
use super::artist::{WASH_OVERSCAN, soft_edges};
use crate::catalog::{CardAction, CreditRun};
use crate::search::{Correction, FilterChip};

/// A top result action: the web fills the first and outlines the second.
fn result_action(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
    filled: bool,
    width: Option<Pixels>,
    theme: Theme,
) -> Stateful<Div> {
    let ink: Hsla = if filled {
        rgb(0x0f0f0f).into()
    } else {
        rgb(0xf1f1f1).into()
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .keyboard_control(theme)
        .when_some(width, |action, width| action.w(width))
        .when(width.is_none(), |action| {
            action.px(px(if filled { 16. } else { 15. }))
        })
        .h(px(36.))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .cursor_pointer()
        .when(filled, |action| {
            action
                .bg(rgb(0xf1f1f1))
                .hover(|style| style.bg(rgb(0xd9d9d9)))
                .active(|style| style.bg(rgb(0xacacac)))
        })
        .when(!filled, |action| {
            action
                .border_1()
                .border_color(gpui::white().opacity(0.2))
                .hover(|style| {
                    style
                        .bg(gpui::white().opacity(0.2))
                        .border_color(gpui::transparent_black())
                })
                .active(|style| {
                    style
                        .bg(gpui::white().opacity(0.28))
                        .border_color(gpui::transparent_black())
                })
        })
        .child(icon(glyph, 24., ink).ml(px(-6.)))
        .child(label)
}

impl Music {
    pub(in crate::app) fn featured_result(
        &mut self,
        shelf: usize,
        index: usize,
        inset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.page_layout(window);
        let stacked = layout.tier < pages::Tier::Wide;
        // Below 480px the web shrinks the art to 56px and runs the actions full width under it.
        let phone = layout.window < 480.;
        let art_size = if phone { 56. } else { 100. };
        let item = self.row_at(index).into_item();
        let artist =
            matches!(&item, Item::Collection(collection) if collection.id.starts_with("UC"));
        // The web's play button covers the picture while the pointer is on it or on the title.
        let title_hovered =
            window.use_keyed_state(("featured-title-hovered", shelf), cx, |_, _| false);
        let play = match &item {
            Item::Collection(collection) => {
                PlaybackQuery::collection(collection, PlaybackOrder::Original)
            }
            _ => None,
        };
        let active = (item.track().is_some() || play.is_some()) && self.item_active(&item);
        let art = if artist {
            self.art(item.thumbnail(), art_size, ArtworkShape::Circle)
        } else {
            // The web fits a video's 16:9 still inside the square, as rows do.
            let wide = item
                .track()
                .is_some_and(|track| track.details.wide_thumbnail);
            let shape = ArtworkShape::Rounded(2.);
            self.row_thumbnail(item.thumbnail(), art_size, shape, wide, None, false)
                .into_any_element()
        };
        let art = div()
            .relative()
            .flex_shrink_0()
            .group("featured-art")
            .child(art)
            .when(
                !active && (item.track().is_some() || play.is_some()),
                |art| {
                    art.child(
                        self.play_scrim("featured-art", 32.)
                            .when(*title_hovered.read(cx), |scrim| scrim.visible()),
                    )
                },
            );
        let title = item.title().to_owned();
        let subtitle = match &item {
            Item::Collection(_) => self.collection_subtitle_runs(&item),
            _ => vec![CreditRun::Plain(item.card_subtitle().to_owned())],
        };
        let heading = self.page.shelves[shelf].title.clone();
        // Their margins collapse into one.
        let corrected = self.page.correction.is_some();
        let mut related = Vec::new();
        for offset in 1..self.page.shelves[shelf].items.len().min(4) {
            let id = index + offset;
            let item = self.row_at(id).into_item();
            let track = item.track();
            let song = track.is_some_and(|track| !track.details.unavailable);
            let active = song && self.item_active(&item);
            let focus = window
                .use_keyed_state(("featured-focus", id), cx, |_, cx| {
                    cx.focus_handle().tab_index(0).tab_stop(true)
                })
                .read(cx)
                .clone();
            // Keyboard focus anywhere in the row reveals what hovering it does.
            let focused = window.last_input_was_keyboard() && focus.contains_focused(window, cx);
            let art = self
                .row_thumbnail(
                    item.thumbnail(),
                    56.,
                    ArtworkShape::Square,
                    track.is_some_and(|track| track.details.wide_thumbnail),
                    (!active).then_some("featured-row"),
                    focused,
                )
                .into_any_element();
            let art = if active {
                self.current_song_button(art, true, 24., cx)
            } else if song {
                self.song_play_target("song-art", id, art, cx)
                    .role(Role::Button)
                    .aria_label(format!("Play {}", item.title()))
                    .into_any_element()
            } else {
                art
            };
            let text = self.compact_title(
                &item,
                id,
                layout.text_size(),
                track.is_some_and(|track| track.details.explicit),
                None,
                cx,
            );
            // Like the web, a hovered row gains its menu at the row's end and its title
            // makes room, with no highlight.
            let menu = self
                .item_row_menu("featured-menu", id, "featured-row", cx)
                .when(focused, |menu| menu.opacity(1.))
                .absolute()
                .top(px(18.))
                .right_0()
                .size(px(36.));
            let row = self
                .item_row(
                    div()
                        .id(("featured-related", id))
                        .aria_label(item.spoken_name())
                        .track_focus(&focus),
                    "featured-row",
                    id,
                    cx,
                )
                .relative()
                .w_full()
                .h(px(72.))
                .when(active, |row| row.bg(gpui::white().opacity(0.1)))
                .child(art)
                .child(
                    text.mr(px(if focused { 36. } else { 14. }))
                        .group_hover("featured-row", |style| style.mr(px(36.))),
                )
                .child(menu);
            let row = if song {
                self.song_row_click(row, id, cx)
            } else {
                row.role(Role::Link)
                    .page_link(self.row_route(id), cx)
                    .on_click(cx.listener(move |view, _, _, cx| view.play_item(id, cx)))
            };
            let row = div().w_full().child(row);
            related.push(self.reveal_on_tab(("featured-row-focus", id), row, window, cx));
        }
        // Without related songs the web lays the card out as one 132px row:
        // art, text, then the actions and the end control.
        let compact = related.is_empty();
        let inline_track = compact && !stacked && matches!(&item, Item::Track(_));
        let share_action_width = inline_track
            || (compact
                && !stacked
                && matches!(&item, Item::Collection(collection) if collection.details.card.actions.len() == 2));
        // The web shows each card's own buttons and sizes them per layout.
        // In one wide row, a radio's lone Play is 180px and two actions share
        // up to 290px with their gap.
        // Beside related songs: artists 125px, songs and videos 119px, or less
        // where two no longer fit the card's half. Stacked below 800px: 137px.
        let half = layout.search_width() / 2.;
        let button_width = match (&item, compact, stacked) {
            (Item::Track(_), true, false) => None,
            (Item::Track(_), false, false) => Some(px(((half - 192.) / 2.).min(119.))),
            (Item::Collection(collection), true, false)
                if collection.details.card.actions.len() == 1 =>
            {
                Some(px(180.))
            }
            (Item::Collection(_), true, false) => None,
            (_, false, false) if artist => Some(px(((half - 174.) / 2.).min(125.))),
            _ if phone => None,
            _ => Some(px(137.)),
        };
        let mut actions =
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .when(share_action_width, |actions| {
                    actions
                        .flex_auto()
                        .min_w(px(if inline_track { 185. } else { 180. }))
                        .max_w(px(290.))
                        .ml(px(-4.))
                });
        match &item {
            Item::Collection(collection) => {
                for (position, action) in collection.details.card.actions.iter().enumerate() {
                    let (id, glyph, label, query) = match action {
                        CardAction::Play => (
                            "featured-play",
                            "play",
                            "Play",
                            PlaybackQuery::collection(collection, PlaybackOrder::Original),
                        ),
                        CardAction::Shuffle => (
                            "featured-shuffle",
                            "shuffle",
                            "Shuffle",
                            PlaybackQuery::collection(collection, PlaybackOrder::Shuffled),
                        ),
                        CardAction::Mix => {
                            ("featured-mix", "mix", "Mix", PlaybackQuery::mix(collection))
                        }
                    };
                    let Some(query) = query else { continue };
                    actions = actions.child(
                        result_action(id, glyph, label, position == 0, button_width, self.theme)
                            .when(phone || share_action_width, |action| action.flex_1())
                            .queue_press(query.clone(), cx)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&view.focus, cx);
                                view.start_queue(query.clone(), cx);
                            })),
                    );
                }
            }
            Item::Track(track) => {
                let track = track.clone();
                let save_bounds = HintAnchor::default();
                let measured = save_bounds.clone();
                actions = actions
                    .child(
                        result_action(
                            "featured-play",
                            "play",
                            "Play",
                            true,
                            button_width,
                            self.theme,
                        )
                        .when(phone, |action| action.flex_1())
                        .when(inline_track, |action| {
                            action.flex_1().min_w(px(83.)).px(px(12.))
                        })
                        .page_link(self.row_route(index), cx)
                        .play_press(item.track(), cx)
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                cx.stop_propagation();
                                window.focus(&view.focus, cx);
                                view.play_item(index, cx);
                            },
                        )),
                    )
                    .child(
                        result_action(
                            "featured-save",
                            "save-playlist",
                            "Save",
                            false,
                            button_width,
                            self.theme,
                        )
                        .when(phone, |action| action.flex_1())
                        .when(inline_track, |action| {
                            action.flex_1().min_w(px(86.)).px(px(12.))
                        })
                        .when(self.account.is_none(), |action| {
                            action.relative().child(
                                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                                    .absolute()
                                    .inset_0(),
                            )
                        })
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                cx.stop_propagation();
                                if view.account.is_none() {
                                    view.open_sign_in_prompt(
                                        SignInPrompt::SaveToPlaylist,
                                        window,
                                        cx,
                                    );
                                    if let Some(overlay) = &mut view.overlay {
                                        overlay.placement =
                                            Some(OverlayPlacement::Button(save_bounds.get()));
                                    }
                                    return;
                                }
                                view.playlist_picker(vec![track.as_ref().clone()], window, cx);
                            },
                        )),
                    );
            }
            Item::Navigation(_) => {}
        }
        let open = |part: Stateful<Div>| {
            part.cursor_pointer()
                .page_link(self.row_route(index), cx)
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.play_item(index, cx);
                }))
        };
        let art = match play {
            _ if active => self.current_song_button(art.into_any_element(), true, 32., cx),
            Some(play) => self
                .collection_play_target("featured-art", item.title(), play, art, cx)
                .into_any_element(),
            None => open(div().id("featured-art").child(art))
                .play_press(item.track(), cx)
                .into_any_element(),
        };
        let text = div()
            .flex_1()
            .when(share_action_width, |text| text.flex_auto())
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div().flex().child(
                    open(full_text(
                        div()
                            .id("title")
                            .min_w_0()
                            // The web steps the title down to 20px below 1150px, where the card stacks.
                            .text_size(px(if stacked { 20. } else { 24. }))
                            .line_height(relative(1.2))
                            .font_weight(FontWeight::BOLD)
                            .child(ClampedText::new(left_to_right(title.clone()), 2)),
                        title,
                        self.theme,
                    ))
                    .play_press(item.track(), cx)
                    .on_hover(move |hovered, _, cx| {
                        title_hovered.update(cx, |shown, cx| {
                            *shown = *hovered;
                            cx.notify();
                        })
                    }),
                ),
            )
            .child(
                self.byline(item.explicit(), subtitle, layout.text_size(), cx)
                    .when(stacked && !phone, |line| line.relative().top(px(0.75))),
            );
        // Cards with a page end in a chevron to it; songs, videos and radios
        // end in their menu.
        let chevron =
            matches!(&item, Item::Collection(collection) if collection.details.card.chevron);
        // On phones the web centers only an album or playlist's arrow on the picture.
        let end_drop = if chevron && !matches!(item.artwork_shape(), ArtworkShape::Circle) {
            0.
        } else {
            4.
        };
        // The menu's 40px button centers its dots where the web's 36px one does.
        let menu_inset = if chevron { 0. } else { 2. };
        let end = if chevron {
            details_chevron(("featured-details", shelf), self.theme)
                .aria_label(item.title().to_owned())
                .page_link(self.row_route(index), cx)
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.play_item(index, cx);
                }))
        } else {
            self.menu_button(("featured-menu", index), cx, move |view, window, cx| {
                view.open_item_menu(index, window, cx);
            })
        };
        let card = self
            .item_row(
                div()
                    .id(("featured-result", shelf))
                    .role(item.role())
                    .aria_label(item.spoken_name()),
                "featured-result",
                index,
                cx,
            )
            // The panel clips at the card's edges, so its ring runs along the inside.
            .inset_keyboard_control(self.theme)
            .relative()
            .flex_1()
            .when(!stacked, |card| card.min_w(px(280.)))
            .cursor_default()
            .on_click(cx.listener(move |view, click: &ClickEvent, _, cx| {
                if click.is_keyboard() {
                    view.play_item(index, cx);
                }
            }))
            // Assistive technology presses the middle, where the card has nothing to press.
            .on_a11y_action(
                AccessibleAction::Click,
                assistive_press(cx, move |view, _, cx| view.play_item(index, cx)),
            );
        let card = if phone {
            card.flex_col()
                .items_stretch()
                .p(px(16.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(art)
                        .child(text.ml(px(16.)).relative().top(px(0.75)))
                        .child(end.mt(px(end_drop)).mr(px(-8. - menu_inset))),
                )
                .child(actions)
        } else if compact && !stacked {
            // The menu matches the buttons' height, 8px past the last one.
            card.pl(px(16.))
                .child(art)
                .h(px(132.))
                .pr(px(8.))
                .child(text)
                .child(actions)
                .child(end.max_w(px(36.)).max_h(px(36.)).ml(px(-8.)))
        } else if compact {
            card.pl(px(16.))
                .child(art)
                .min_h(px(132.))
                .py(px(16.))
                .pr(px(8.))
                .child(text.child(actions.mt(px(4.))))
                .child(
                    end.max_w(px(36.))
                        .max_h(px(36.))
                        .self_start()
                        .mt(px(-16.))
                        .ml(px(-8.)),
                )
        } else {
            // Beside related songs the card grows with them, as it does when
            // the web heads them "More from YouTube".
            card.pl(px(16.))
                .child(art)
                .when(stacked, |card| card.h(px(164.)))
                .when(!stacked, |card| card.min_h(px(232.)))
                .pr(px(16.))
                .child(text.child(actions.mt(px(4.))))
                .child(
                    div()
                        .absolute()
                        .top(px(4. - menu_inset))
                        .right(px(8. - menu_inset))
                        .child(end),
                )
        };
        let card =
            card.bg(gpui::white().opacity(0.1))
                .rounded(px(8.))
                .when(!related.is_empty(), |card| {
                    if stacked {
                        card.rounded_b(px(0.))
                    } else {
                        card.rounded_r(px(0.))
                    }
                });
        let card = if stacked {
            let card = div().w_full().child(card.w_full());
            self.reveal_on_tab(("featured-card-focus", shelf), card, window, cx)
                .into_any_element()
        } else {
            card.into_any_element()
        };
        // The web lays the result over its own art, blurred by 60px at 70%
        // under a gradient to black, then lightens the card by 10% and the
        // related songs by 5%. Both halves pad 16px, so they split evenly.
        let backdrop = item.thumbnail().and_then(|url| self.artwork.get_wash(url));
        let panel = div()
            .relative()
            .w_full()
            .rounded(px(8.))
            .overflow_hidden()
            .bg(self.theme.bg)
            .when_some(backdrop, |panel, image| {
                panel
                    .child(
                        img(image)
                            .absolute()
                            .top(relative(-WASH_OVERSCAN))
                            .left(relative(-WASH_OVERSCAN))
                            .size(relative(1. + 2. * WASH_OVERSCAN))
                            .object_fit(ObjectFit::Cover)
                            .opacity(0.7),
                    )
                    .children(soft_edges(self.theme.bg, 120.))
            })
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x0000000d), 0.),
                linear_color_stop(gpui::black(), 0.8667),
            )))
            .flex()
            .when(stacked, |panel| panel.flex_col())
            .child(card)
            .when(!related.is_empty(), |body| {
                body.child(
                    div()
                        .flex_1()
                        .when(stacked, |songs| {
                            songs.flex_none().w_full().rounded_b(px(8.))
                        })
                        .when(!stacked, |songs| songs.min_w(px(280.)).rounded_r(px(8.)))
                        .px(px(16.))
                        .py(px(8.))
                        .bg(gpui::white().opacity(0.05))
                        .when(!heading.is_empty(), |songs| {
                            songs.child(
                                div()
                                    .mt(px(8.))
                                    .mb(px(8.))
                                    .text_size(px(14.))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(gpui::white().opacity(0.7))
                                    .child(heading.to_uppercase()),
                            )
                        })
                        .children(related),
                )
            });
        div()
            .w_full()
            .px(px(inset))
            .pt(px(if corrected { 0. } else { 24. }))
            .pb(px(24.))
            .child(panel)
            .into_any_element()
    }
}

/// The 24px chevron the web puts on a top result to open its page.
fn details_chevron(id: impl Into<ElementId>, theme: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Link)
        .keyboard_control(theme)
        .size(px(24.))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.bg(gpui::white().opacity(0.1)))
        .child(icon("forward", 16., rgb(0xf1f1f1).into()))
}

impl Music {
    /// The signed-in YT Music and Library tabs, which stay pinned on the web.
    pub(in crate::app) fn search_scopes(
        &mut self,
        mut content: Div,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Route::Search(search) = &self.route
            && self.account.is_some()
        {
            content =
                content.child(
                    div()
                        .id("search-scopes")
                        .mx(px(inset))
                        .mb(px(24.))
                        .flex()
                        .gap(px(32.))
                        .children(SearchScope::ALL.into_iter().enumerate().map(
                            |(index, scope)| {
                                let mut next = Search {
                                    scope,
                                    params: None,
                                    ..search.clone()
                                };
                                if !scope.supports(next.filter) {
                                    next.filter = SearchFilter::All;
                                }
                                div()
                                    .id(("search-scope", index))
                                    .role(Role::Tab)
                                    .aria_label(scope.label())
                                    .aria_selected(scope == search.scope)
                                    .keyboard_control(self.theme)
                                    .pb(px(12.))
                                    .border_b_2()
                                    .border_color(if scope == search.scope {
                                        self.theme.text
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .text_color(if scope == search.scope {
                                        self.theme.text
                                    } else {
                                        self.theme.muted
                                    })
                                    .cursor_pointer()
                                    .child(scope.label())
                                    .page_link(Route::Search(next.clone()), cx)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.navigate(Route::Search(next.clone()), cx)
                                    }))
                            },
                        )),
                );
        }
        content
    }

    /// The category chips, which scroll with the results on the web.
    pub(in crate::app) fn search_filters(
        &mut self,
        mut content: Div,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Route::Search(search) = &self.route {
            let empty_unfiltered = self.rows.is_empty()
                && !self.catalog_requests.is_loading(CatalogTarget::Page)
                && self.page.search_filters.is_empty()
                && search.filter == SearchFilter::All;
            if !empty_unfiltered {
                let filters = if self.page.search_filters.is_empty() {
                    search
                        .scope
                        .supported_filters()
                        .iter()
                        .map(|&filter| FilterChip {
                            filter,
                            params: None,
                        })
                        .collect()
                } else {
                    self.page.search_filters.clone()
                }
                .into_iter()
                .filter(|chip| chip.filter != SearchFilter::All)
                .collect::<Vec<_>>();
                content = content.child(
                    chip_row(("search-filters", self.list_id))
                        .mx(px(inset))
                        .mt(px(6.))
                        .mb(px(6.))
                        .flex_shrink_0()
                        .when(search.filter != SearchFilter::All, |chips| {
                            let clear = Search::new(search.query.clone(), search.scope);
                            chips.clear(
                                search_chip("search-filter-clear", None, false, self.theme)
                                    .keyboard_focus_style(self.theme, |style| {
                                        style.bg(gpui::white().opacity(0.8))
                                    })
                                    .page_link(Route::Search(clear.clone()), cx)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.navigate(Route::Search(clear.clone()), cx)
                                    })),
                            )
                        })
                        .labeled(filters.into_iter().enumerate().map(|(index, chip)| {
                            let selected = chip.filter == search.filter;
                            let label = SharedString::from(chip.filter.label());
                            let control = search_chip(
                                ("search-filter", index),
                                Some(label.clone()),
                                selected,
                                self.theme,
                            )
                            .keyboard_focus_style(self.theme, |style| {
                                style
                                    .bg(gpui::white().opacity(0.3))
                                    .text_color(gpui::white())
                            })
                            .on_hover(cx.listener(|_, hovered: &bool, _, cx| {
                                if !hovered {
                                    cx.notify();
                                }
                            }))
                            .when(!selected, |control| {
                                let next = Search {
                                    filter: chip.filter,
                                    params: chip.params,
                                    ..search.clone()
                                };
                                control.page_link(Route::Search(next.clone()), cx).on_click(
                                    cx.listener(move |view, _, _, cx| {
                                        view.navigate(Route::Search(next.clone()), cx)
                                    }),
                                )
                            });
                            (label, control)
                        })),
                );
            }
            if let Some(correction) = self.page.correction.clone() {
                content = content.child(self.spelling_correction(correction, inset, cx));
            }
            if let Some(notice) = self.page.results_notice.clone() {
                content = content.child(
                    div().mx(px(inset)).py(px(8.)).flex().child(
                        div()
                            .id("results-notice")
                            .role(Role::Link)
                            .aria_label(notice.label.clone())
                            .keyboard_control(self.theme)
                            .h(px(36.))
                            .pl(px(16.))
                            .pr(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded_full()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf1f1f1))
                            .cursor_pointer()
                            .hover(|link| link.bg(gpui::white().opacity(0.2)))
                            .child(notice.label)
                            .child(icon("info", 24., rgb(0xf1f1f1).into()))
                            .on_click(move |_, _, cx| cx.open_url(notice.url.as_str())),
                    ),
                );
            }
        }
        content
    }

    /// The empty search message starts at the top of the results column.
    pub(in crate::app) fn search_empty(&self, inset: f32) -> Option<AnyElement> {
        let Route::Search(search) = &self.route else {
            return None;
        };
        let (title, detail) = self.page.search_empty.clone().unwrap_or_else(|| {
            (
                format!("No results for \"{}\".", search.query.trim()),
                "Try different keywords".into(),
            )
        });
        Some(
            div()
                .px(px(inset))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .text_color(rgb(0x717171))
                .child(icon("search", 96., rgb(0x606060).into()))
                .child(
                    div()
                        .mt(px(16.))
                        .max_w_full()
                        .text_size(px(20.))
                        .line_height(px(24.))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_normal()
                        .child(title),
                )
                .when(!detail.is_empty(), |empty| {
                    empty.child(
                        div()
                            .mt(px(8.))
                            .max_w_full()
                            .text_size(px(14.))
                            .line_height(px(19.6))
                            .whitespace_normal()
                            .child(detail),
                    )
                })
                .into_any_element(),
        )
    }

    /// The web's line under the chips: "Showing results for" the corrected
    /// query with a link to the spelling as typed, or "Did you mean".
    fn spelling_correction(
        &self,
        correction: Correction,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = |text: &'static str| {
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(rgb(0xf1f1f1))
                .child(text)
        };
        let link =
            |id: &'static str, text: StyledText, name: String, target: Search, color: Hsla| {
                div()
                    .id(id)
                    .role(Role::Link)
                    .aria_label(name)
                    .keyboard_control(self.theme)
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .cursor_pointer()
                    .child(text)
                    .page_link(Route::Search(target.clone()), cx)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.navigate(Route::Search(target.clone()), cx)
                    }))
            };
        let italic = correction.italic.iter().map(|range| {
            (
                range.clone(),
                HighlightStyle {
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                },
            )
        });
        let corrected = link(
            "search-corrected",
            StyledText::new(correction.label.clone()).with_highlights(italic),
            correction.label,
            correction.corrected,
            gpui::white(),
        );
        // The web separates the parts with a space at 10px, and the second
        // label with 8px more.
        let line = div().flex().items_center().gap(px(2.5));
        let line = match correction.original {
            Some(original) => line
                .child(label("Showing results for"))
                .child(corrected)
                .child(label("Search instead for").ml(px(8.)))
                .child(link(
                    "search-original",
                    StyledText::new(original.query.clone()),
                    original.query.clone(),
                    original,
                    rgb(0xf1f1f1).into(),
                )),
            None => line.child(label("Did you mean:")).child(corrected),
        };
        div().mx(px(inset)).py(px(24.)).child(line)
    }
}

/// The web's 32px search and library chip; with no label it is the clear chip.
pub(in crate::app) fn search_chip(
    id: impl Into<ElementId>,
    label: Option<SharedString>,
    selected: bool,
    theme: Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone().unwrap_or_else(|| "Clear filter".into()))
        .when(label.is_some(), |chip| chip.aria_toggled(selected.into()))
        .keyboard_control(theme)
        .h(px(32.))
        .px(px(if label.is_some() { 12. } else { 4. }))
        .flex_shrink_0()
        .rounded(px(8.))
        .flex()
        .items_center()
        .text_size(px(14.))
        .cursor_pointer()
        .when(selected || label.is_none(), |chip| {
            chip.bg(theme.text)
                .text_color(theme.bg)
                .active(|style| style.bg(chip_pressed(true)))
        })
        .when(!selected && label.is_some(), |chip| {
            chip.bg(gpui::white().opacity(0.1))
                .hover(|style| style.bg(gpui::white().opacity(0.2)))
                .active(|style| style.bg(chip_pressed(false)))
        })
        .map(|chip| match label {
            Some(label) => chip.child(label),
            None => chip.child(icon("close", 24., theme.bg)),
        })
}
