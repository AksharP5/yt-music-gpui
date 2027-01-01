//! The library's filter chips, sort menu and empty state, shaped like the web's.

use super::super::*;
use super::search::search_chip;

impl Music {
    pub(in crate::app) fn library_filters(
        &mut self,
        mut content: Div,
        layout: super::PageLayout,
        below_heading: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(filters) = self.page.library.clone() else {
            return content;
        };
        let chips = chip_row("library-chips")
            .flex_1()
            .min_w_0()
            .when_some(filters.clear, |chips, landing| {
                chips.clear(
                    search_chip("library-clear", None, false, self.theme)
                        .page_link(Route::of_link(landing.clone()), cx)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.navigate(Route::of_link(landing.clone()), cx)
                        })),
                )
            })
            .labeled(
                filters
                    .chips
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let target = choice.target;
                        let label = SharedString::from(choice.label);
                        let chip = search_chip(
                            ("library-chip", index),
                            Some(label.clone()),
                            choice.selected,
                            self.theme,
                        )
                        .page_link(Route::of_link(target.clone()), cx)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.navigate(Route::of_link(target.clone()), cx)
                        }));
                        (label, chip)
                    }),
            )
            .labeled(
                filters
                    .reload_chips
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let reload = choice.reload;
                        let label = SharedString::from(choice.label);
                        let chip = search_chip(
                            ("library-reload-chip", index),
                            Some(label.clone()),
                            choice.selected,
                            self.theme,
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(reload) = &reload {
                                view.request(Query::Reload(reload.clone()), cx);
                            }
                        }));
                        (label, chip)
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
        // Measured on the web: on Library (no heading), chips sit 32px under
        // the header with 42px before the grid; under a browse heading (such as
        // an artist's discography), the 38px sort menu starts 16px below the
        // title (browse_heading's py(16)) and the 32px chips align to its bottom
        // (+6px, 22px below the title) with 22px before the grid. Windows up to 700px
        // wide leave 20px more before the grid.
        let (top, bottom) = if below_heading { (0., 22.) } else { (29., 39.) };
        let bottom = if layout.window <= 700. {
            bottom + 20.
        } else {
            bottom
        };
        content = content.child(
            div()
                .mx(px(layout.inset))
                .mt(px(top))
                .mb(px(bottom))
                .h(px(38.))
                .flex_shrink_0()
                .flex()
                .when(below_heading, |row| row.items_end())
                .when(!below_heading, |row| row.items_center())
                .gap(px(24.))
                .child(chips)
                .children(sort),
        );
        content
    }

    /// The web's centered empty library message.
    pub(in crate::app) fn library_empty(&self) -> Option<AnyElement> {
        let (title, detail) = self.page.library.as_ref()?.empty.clone()?;
        let muted = self.theme.muted;
        Some(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .pb(px(96.))
                .child(icon("music", 100., muted))
                .child(
                    div()
                        .mt(px(32.))
                        .text_size(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .when(!detail.is_empty(), |empty| {
                    empty.child(div().text_size(px(14.)).text_color(muted).child(detail))
                })
                .into_any_element(),
        )
    }

    pub(in crate::app) fn guest_empty_prompt(&self) -> bool {
        self.account.is_none()
            && self.rows.is_empty()
            && matches!(
                self.route,
                Route::Recent | Route::Library(Section::History | Section::Artists)
            )
    }

    pub(in crate::app) fn guest_empty_state(
        &self,
        layout: super::PageLayout,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.guest_empty_prompt() {
            return None;
        }
        let history = self.history_groups();
        let (title, detail) = if history {
            (
                "No history on this device",
                "Sign in to see your YouTube Music history.",
            )
        } else {
            ("Sign in to see artists you follow", "")
        };
        let sign_in = div()
            .id("guest-empty-sign-in")
            .flex_shrink_0()
            .role(Role::Button)
            .aria_label("Sign in")
            .keyboard_control(self.theme)
            .mt(px(24.))
            .h(px(36.))
            .min_w(px(88.))
            .px(px(15.))
            .rounded_full()
            .border_1()
            .border_color(gpui::white().opacity(0.2))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(0xf1f1f1))
            .cursor_pointer()
            .hover(|button| button.bg(gpui::white().opacity(0.1)))
            .child("Sign in")
            .on_click(cx.listener(|view, _, window, cx| view.connect_account(window, cx)));
        Some(
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .justify_center()
                .px(px(layout.inset))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .when(history, |empty| {
                    empty.child(
                        div()
                            .mb(px(20.))
                            .child(icon("history", 72., rgb(0xaaaaaa).into())),
                    )
                })
                .child(
                    div()
                        .text_size(px(20.))
                        .line_height(px(24.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(self.theme.text)
                        .child(title),
                )
                .when(!detail.is_empty(), |empty| {
                    empty.child(
                        div()
                            .mt(px(8.))
                            .text_size(px(layout.text_size()))
                            .line_height(relative(1.2))
                            .text_color(self.theme.muted)
                            .child(detail),
                    )
                })
                .child(sign_in)
                .into_any_element(),
        )
    }
}
