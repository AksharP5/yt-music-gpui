//! The library's filter chips, sort menu and empty state, shaped like the web's.

use super::super::*;
use super::search::search_chip;

impl Music {
    pub(in crate::app) fn library_filters(
        &mut self,
        mut content: Div,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(filters) = self.page.library.clone() else {
            return content;
        };
        let chips = chip_row("library-chips", self.theme)
            .flex_1()
            .min_w_0()
            .when_some(filters.clear, |chips, landing| {
                chips.child(
                    search_chip("library-clear", None, false, self.theme).on_click(cx.listener(
                        move |view, _, _, cx| {
                            view.navigate(Route::library_chip(landing.clone()), cx)
                        },
                    )),
                )
            })
            .children(
                filters
                    .chips
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let target = choice.target;
                        search_chip(
                            ("library-chip", index),
                            Some(choice.label.into()),
                            choice.selected,
                            self.theme,
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.navigate(Route::library_chip(target.clone()), cx)
                        }))
                    }),
            );
        let sort = self.page.selected_sort().map(|current| {
            self.page_sort_menu(
                PageSort::Library,
                menu_chip("library-sort", current.label.clone(), self.theme),
                &filters.sort,
                cx,
            )
        });
        // Measured on the web: chips sit 32px under the header and the grid
        // starts 42px below them.
        content = content.child(
            div()
                .mx(px(inset))
                .mt(px(29.))
                .mb(px(39.))
                .h(px(38.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(24.))
                .child(chips)
                .children(sort),
        );
        content
    }

    /// The web's centered empty library message.
    pub(in crate::app) fn library_empty(&self) -> Option<AnyElement> {
        let (title, detail) = self.page.library.as_ref()?.empty.clone()?;
        Some(super::empty_state(
            "music",
            100.,
            32.,
            title,
            None,
            detail,
            self.theme.muted,
        ))
    }
}
