//! The library's filter chips, sort menu and empty state, shaped like the web's.

use super::super::*;
use super::search::search_chip;

impl Music {
    pub(in crate::app) fn library_filters(
        &mut self,
        mut content: Div,
        inset: f32,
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
        // (+6px, 22px below the title) with 22px before the grid.
        let (top, bottom) = if below_heading { (0., 22.) } else { (29., 39.) };
        content = content.child(
            div()
                .mx(px(inset))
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

    /// Whether this empty page should show the web's signed-out sign-in prompt
    /// instead of a local heading or plain empty message. Guests save albums,
    /// playlists and podcasts locally, so only those filters promise a local save;
    /// following an artist needs an account.
    pub(in crate::app) fn guest_empty_prompt(&self) -> bool {
        if self.account.is_some() || !self.rows.is_empty() {
            return false;
        }
        match self.route {
            Route::Recent | Route::Library(Section::History | Section::Artists) => true,
            Route::Saved => guest_collections(&self.library.saved).next().is_none(),
            _ => false,
        }
    }

    /// The web's signed-out Library and History prompts.
    pub(in crate::app) fn guest_empty_state(
        &self,
        layout: super::PageLayout,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.guest_empty_prompt() {
            return None;
        }
        let history = matches!(self.route, Route::Recent | Route::Library(Section::History));
        let (glyph, title, detail) = if history {
            (
                Some("history"),
                "Sign in to view your history",
                "Revisit old favorites and discover new songs",
            )
        } else {
            (
                None,
                "Explore your favorites",
                "Sign in to access tracks that you liked or saved",
            )
        };
        let sign_in = div()
            .id("guest-empty-sign-in")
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
                .pt(px(140.))
                .px(px(layout.inset))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .when_some(glyph, |empty, glyph| {
                    empty.child(
                        div()
                            .mb(px(40.))
                            .child(icon(glyph, 120., rgb(0xaaaaaa).into())),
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
                .child(
                    div()
                        .mt(px(8.))
                        .text_size(px(layout.text_size()))
                        .line_height(relative(1.2))
                        .text_color(self.theme.muted)
                        .child(detail),
                )
                .child(sign_in)
                .into_any_element(),
        )
    }
}
