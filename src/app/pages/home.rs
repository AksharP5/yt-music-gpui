//! Home/Explore filters, discovery links, and feed shelves.

use super::super::*;
use super::{PageLayout, Tier};

impl Music {
    pub(in crate::app) fn home_filters(
        &mut self,
        mut content: Div,
        layout: PageLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let home = self.route.is_home() || matches!(self.route, Route::Explore);
        // The web pads its chips 32px above and 16px below, 40/8 from 936px and
        // 48/16 from 1800px, plus the chips' own 6px margins.
        let (above, below) = match layout.window {
            width if width >= 1800. => (54., 22.),
            width if width >= 936. => (46., 14.),
            _ => (38., 22.),
        };
        if !self.page.chips.is_empty() {
            content = content.child(
                chip_row("home-filters")
                    .mx(px(layout.inset))
                    .mt(px(above))
                    .mb(px(below))
                    .flex_shrink_0()
                    .children(self.page.chips.iter().enumerate().map(|(index, choice)| {
                        let target = choice.target.clone();
                        let selected = choice.selected;
                        let width = filter_chip_width(&choice.label, window);
                        filter_chip(
                            ("home-filter", index),
                            choice.label.clone(),
                            selected,
                            self.theme,
                        )
                        .aria_toggled(selected.into())
                        .w(relative(f32::from(width) / layout.column.max(1.)))
                        .whitespace_nowrap()
                        .active(move |style| {
                            style.bg(gpui::white().opacity(if selected { 0.7 } else { 0.2 }))
                        })
                        .page_link(Route::Browse(target.clone()), cx)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.navigate(Route::Browse(target.clone()), cx)
                        }))
                    })),
            );
        } else if home {
            let explore = matches!(self.route, Route::Explore);
            let above = match layout.window {
                width if explore && width >= 1800. => 40.,
                // Below 616 px the web starts Explore's grid 24 px under the header.
                width if explore && width < 616. => 24.,
                _ => 32.,
            };
            content = content.child(div().h(px(above)).flex_shrink_0());
        }
        content
    }

    /// Explore's New releases, Charts, Moods & genres and Podcasts tiles.
    fn explore_tiles(&self, shelf: usize, layout: PageLayout, cx: &Context<Self>) -> AnyElement {
        let gap = if layout.tier >= Tier::Wide { 24. } else { 16. };
        let text_size = match layout.tier {
            Tier::Narrow | Tier::Medium => 16.,
            Tier::Wide => 20.,
            Tier::Large | Tier::Huge => 24.,
        };
        let max_columns = if layout.tier == Tier::Narrow { 2 } else { 4 };
        let columns = self.page.shelves[shelf].items.len().clamp(1, max_columns) as f32;
        let width = (layout.column - (columns - 1.) * gap) / columns;
        let tiles = div().flex().flex_wrap().gap(px(gap)).children(
            self.page.shelves[shelf]
                .items
                .iter()
                .enumerate()
                .filter_map(|(item, link)| {
                    let Item::Navigation(link) = link else {
                        return None;
                    };
                    let glyph = match link.id.as_str() {
                        "FEmusic_new_releases" => "new-releases",
                        "FEmusic_charts" => "trending-up",
                        "FEmusic_moods_and_genres" => "mood",
                        "FEmusic_non_music_audio" | "FEmusic_podcasts" => "podcasts",
                        _ => "explore",
                    };
                    let link = link.clone();
                    Some(
                        div()
                            .id(("discovery-link", shelf * 1000 + item))
                            .role(Role::Link)
                            .aria_label(link.title.clone())
                            .tab_index(0)
                            .focus_visible(|style| {
                                style.bg(rgb(0x212121)).shadow(vec![
                                    BoxShadow::new(px(0.), px(0.), rgb(0x3ea6ff).into())
                                        .spread_radius(px(1.))
                                        .inset(),
                                ])
                            })
                            .w(px(width))
                            .flex_shrink_0()
                            .min_w_0()
                            .min_h(px(text_size * 5.5))
                            .gap(px(text_size * 0.75))
                            .p(px(text_size))
                            .rounded(px(16.))
                            .bg(gpui::white().opacity(0.15))
                            .hover(|style| style.bg(rgb(0x212121)))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .cursor_pointer()
                            .child(icon(glyph, text_size * 1.3, self.theme.text))
                            .child(
                                div()
                                    .whitespace_normal()
                                    .text_size(px(text_size))
                                    .line_height(relative(1.2))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(link.title.clone()),
                            )
                            .page_link(Route::Browse(link.clone()), cx)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                window.focus(&view.focus, cx);
                                view.navigate(Route::Browse(link.clone()), cx);
                            })),
                    )
                }),
        );
        // List items ignore their own margins, so space the grid with padding.
        div()
            .w_full()
            .px(px(layout.inset))
            .pb(px(if layout.tier == Tier::Narrow {
                38.
            } else {
                56.
            }))
            .child(tiles)
            .into_any_element()
    }

    pub(in crate::app) fn home_content(
        &mut self,
        content: Div,
        layout: PageLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = self.page.shelves.len() + 1;
        let items = self.detail_list.state.item_count();
        match items.cmp(&count) {
            std::cmp::Ordering::Less => self.detail_list.splice(items..items, count - items),
            std::cmp::Ordering::Greater => self.detail_list.reset(count),
            std::cmp::Ordering::Equal => {}
        }
        let ahead = if self.route.is_home()
            && self.detail_list.state.logical_scroll_top() == ListOffset::default()
        {
            0
        } else {
            2
        };
        content.child(
            self.page_list(window, cx, move |view, index: usize, window, cx| {
                if index == 0 {
                    return view
                        .home_filters(div(), layout, window, cx)
                        .into_any_element();
                }
                view.prefetch_page(index, view.page.shelves.len(), ahead, cx);
                let shelf = &view.page.shelves[index - 1];
                if shelf.title.is_empty()
                    && shelf
                        .items
                        .iter()
                        .all(|item| matches!(item, Item::Navigation(_)))
                {
                    return view.explore_tiles(index - 1, layout, cx);
                }
                view.shelf(index - 1, layout.inset, window, cx)
            }),
        )
    }
}
