//! Search header, account avatar, and top-level controls.

use super::*;

fn header_focus_ring(focus: &FocusHandle, radius: f32, outset: f32) -> impl IntoElement {
    let focus = focus.clone();
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            if !window.last_input_was_keyboard() || !focus.is_focused(window) {
                return;
            }
            for (outset, width, color) in [(outset + 1., 1., 0xffffff), (outset, 2., 0x3ea6ff)] {
                window.paint_quad(quad(
                    bounds.dilate(px(outset)),
                    if radius == 0. { 0. } else { radius + outset },
                    gpui::transparent_black(),
                    width,
                    rgb(color),
                    BorderStyle::default(),
                ));
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Where the header's search field starts, wherever the web places it rather than centering
/// it between the logo and the account controls.
pub(in crate::app) fn search_left(width: f32, compact: bool, search: bool) -> f32 {
    let guide = if compact { 72. } else { 240. };
    let layout = pages::PageLayout::new(width, width - guide);
    // The web's header stops at the scrollbar, so its search field sits half a scrollbar
    // width left of the centered page column.
    let half_scrollbar = pages::SCROLLBAR_WIDTH / 2.;
    if search && compact && width < 1150. {
        // Here the web's collapsed-guide rule outranks its search page rule: the field
        // centers across the whole header, shifted right by half the rail.
        return guide / 2. + (width - pages::SCROLLBAR_WIDTH - crate::search_box::WIDTH) / 2.;
    }
    if search {
        return guide + layout.search_inset() - half_scrollbar;
    }
    guide + layout.inset - half_scrollbar
}

pub(in crate::app) fn search_field_left(
    width: f32,
    compact: bool,
    search: bool,
    buttons: f32,
) -> f32 {
    let closest_to_logo = search_left(1150., true, false);
    search_left(width, compact, search).max(buttons + closest_to_logo)
}

pub(in crate::app) fn window_drag_area<E: InteractiveElement>(
    element: E,
    cx: &Context<Music>,
) -> E {
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
    #[cfg(target_os = "macos")]
    let element = element
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, event: &MouseDownEvent, window, _| {
                let free = !window.default_prevented() && !window.is_fullscreen();
                if free && event.click_count == 2 {
                    window.titlebar_double_click();
                }
                view.window_drag = free && event.click_count != 2;
            }),
        )
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, _| {
            if std::mem::take(&mut view.window_drag) && event.dragging() {
                window.start_window_move();
            }
        }));
    element
}

impl Music {
    pub(in crate::app) fn account_avatar(&mut self, edge: f32) -> AnyElement {
        let thumbnail = self
            .account
            .as_ref()
            .and_then(|connection| connection.account.thumbnail.as_deref());
        let image = self.artwork.get_pinned(
            crate::artwork::PinnedCover::Avatar,
            thumbnail,
            size(px(edge), px(edge)),
        );
        let initial = self
            .account
            .as_ref()
            .and_then(|connection| connection.account.name.chars().next())
            .map(|initial| initial.to_uppercase().to_string())
            .unwrap_or_default();
        div()
            .size(px(edge))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(edge * 0.5))
            .when(image.is_none(), |avatar| avatar.child(initial))
            .picture(image, edge / 2., rgb(0x3f3f3f).into())
            .into_any_element()
    }

    pub(in crate::app) fn account_inset(&self, width: f32) -> Pixels {
        px(pages::SCROLLBAR_WIDTH
            + if width < MINI_GUIDE_FROM {
                20.
            } else if width < 936. {
                50.
            } else if matches!(self.route, Route::Search(_)) {
                68.
            } else {
                100.
            })
    }

    pub(in crate::app) fn header(
        &mut self,
        compact: bool,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let avatar = self.account.is_some().then(|| self.account_avatar(26.));
        // On search results the field stays open. Without a sidebar the guide
        // button is the only way to get back to Home with a mouse.
        let search = matches!(self.route, Route::Search(_));
        let narrow = width < crate::search_box::NARROW_BELOW;
        let expanded = narrow && (search || self.search_open);
        let mobile_search = expanded && width < MINI_GUIDE_FROM;
        let keep_guide = mobile_search && search;
        let field_left = 17.;
        let solid = self.header_solid();
        let transparent = !solid && self.immersive_header();
        // Any focus, a press included, clears the web's pill inside a 2px #f1f1f1 border
        // that grows it to 36px with its 16px corners. An inset shadow draws the border
        // under the keyboard ring.
        let sign_in_focus_style = |style: StyleRefinement| {
            style
                .h(px(36.))
                .rounded(px(16.))
                .bg(gpui::transparent_black())
                .text_color(rgb(0xf1f1f1))
                .shadow(vec![
                    BoxShadow::new(px(0.), px(0.), rgb(0xf1f1f1).into())
                        .spread_radius(px(2.))
                        .inset(),
                ])
        };
        let buttons = self.window_buttons;
        let guest_history = matches!(self.route, Route::Saved | Route::Library(_));
        // At minimum width, History needs both gaps to keep Sign in clear of the scrollbar.
        let guest_gap = if guest_history {
            ((width - f32::from(lifecycle::WINDOW_MIN_SIZE.width)) / 2.).clamp(0., 8.)
        } else {
            8.
        };
        let brand_width = match (compact, width < 1150.) {
            (true, true) => 148. + buttons,
            (true, false) => 72. + buttons,
            (false, _) => 240.,
        };
        // Below the wide breakpoint, a collapsed guide's search field centers in the
        // room between the logo and the account controls.
        let centered = !narrow && !search && compact && width < 1150.;
        // Only an expanded guide under a clear header has its own header background.
        div()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .relative()
            .flex()
            .items_center()
            .map(|header| window_drag_area(header, cx))
            .when(!compact && !solid, |header| {
                header.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(px(240.))
                        .bg(self.theme.bg)
                        .border_r_1()
                        .border_color(self.theme.border),
                )
            })
            .when(!transparent, |d| d.bg(self.theme.bg))
            .child(
                div()
                    .w(px(brand_width))
                    .flex_shrink_0()
                    .pl(px(16. + buttons))
                    .pr(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .when(keep_guide, |brand| brand.w_auto().pr_0())
                    .when(expanded && !keep_guide, |brand| brand.hidden())
                    .child(
                        icon_button(
                            "guide-toggle",
                            icon("menu", 24., self.theme.text),
                            gpui::white().opacity(0.1),
                            self.theme,
                        )
                        .aria_label("Guide")
                        .track_focus(&self.guide_toggle)
                        .size(px(40.))
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                if f32::from(window.viewport_size().width) < GUIDE_DRAWER_BELOW {
                                    view.guide_drawer = true;
                                    window.focus(&view.guide_focus, cx);
                                } else {
                                    view.sidebar_collapsed = !compact;
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        self.brand_home("brand-home", cx)
                            .track_focus(&self.header_logo_focus)
                            .when(keep_guide, |logo| logo.hidden())
                            .when(transparent && compact, |logo| {
                                logo.relative().child(header_focus_ring(
                                    &self.header_logo_focus,
                                    0.,
                                    2.,
                                ))
                            })
                            .when(!transparent || !compact, |logo| {
                                logo.keyboard_control(self.theme)
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(if keep_guide {
                        12.
                    } else if expanded {
                        field_left + buttons
                    } else if narrow || centered {
                        0.
                    } else {
                        (search_field_left(width, compact, search, buttons) - brand_width).max(0.)
                    }))
                    .pr(if mobile_search {
                        px(crate::search_box::WINDOW_MARGIN - field_left)
                    } else {
                        self.account_inset(width)
                    })
                    .flex()
                    .items_center()
                    .when(!narrow || expanded, |header| {
                        header.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .when(centered, |search| search.justify_center())
                                .when(expanded && !mobile_search, |field| field.pr(px(12.)))
                                .child(self.search.clone()),
                        )
                    })
                    .when(narrow && !expanded, |header| {
                        header.child(div().flex_1()).child(
                            div()
                                .id("search-open")
                                .role(Role::Button)
                                .icon_keyboard_control()
                                .rounded_full()
                                .w(px(52.))
                                .min_w(px(40.))
                                .h(px(40.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .aria_label("Initiate search")
                                .child(
                                    div()
                                        .size(px(32.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon("search", 18., self.theme.text))
                                        .child(PressFeedback::default()),
                                )
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.open_search(window, cx)),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(24.))
                            .when(mobile_search, |controls| controls.hidden())
                            // Signed in, the web keeps History here rather than in the library.
                            .when(avatar.is_some() && !search, |header| {
                                header.child(
                                    button("history-nav", "history", "History", self.theme)
                                        .on_hover(cx.listener(|view, &hovered, _, _| {
                                            if hovered {
                                                view.prefetch_history();
                                            }
                                        }))
                                        .page_link(Route::Recent, cx)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            window.focus(&view.focus, cx);
                                            view.navigate(Route::Recent, cx);
                                        })),
                                )
                            })
                            .when_some(avatar, |header, avatar| {
                                header.child(
                                    div()
                                        .id("account-menu")
                                        .role(Role::Button)
                                        .aria_label("Account")
                                        .track_focus(&self.header_account_focus)
                                        .when(transparent, |button| {
                                            button.relative().child(header_focus_ring(
                                                &self.header_account_focus,
                                                0.,
                                                1.,
                                            ))
                                        })
                                        .when(!transparent, |button| {
                                            button.keyboard_control(self.theme)
                                        })
                                        .size(px(40.))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .child(avatar)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.open_overlay(Overlay::Account, window, cx);
                                        })),
                                )
                            })
                            .when(self.account.is_none(), |header| {
                                header.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(guest_gap))
                                        // On library pages the web offers guests History here.
                                        // Hovered, its icon only brightens to white.
                                        .when(guest_history, |header| {
                                            header.child(
                                                div()
                                                    .id("guest-history")
                                                    .role(Role::Button)
                                                    .group("guest-history")
                                                    .icon_keyboard_control()
                                                    .w(px(40.))
                                                    .h(px(40.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .aria_label("History")
                                                    .child(
                                                        icon("history", 24., rgb(0xf1f1f1).into())
                                                            .group_hover("guest-history", |icon| {
                                                                icon.text_color(gpui::white())
                                                            }),
                                                    )
                                                    .page_link(Route::Recent, cx)
                                                    .on_click(cx.listener(
                                                        |view, _, window, cx| {
                                                            window.focus(&view.focus, cx);
                                                            view.navigate(Route::Recent, cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        .child(
                                            // Like the web's, this button and Sign in don't
                                            // change on hover.
                                            icon_button(
                                                "guest-account-menu",
                                                icon("more", 24., self.theme.text),
                                                None,
                                                self.theme,
                                            )
                                            .aria_label("Settings")
                                            // The web's button is only as big as its 24px icon,
                                            // so its focus fill is too. The margin keeps its place.
                                            .size(px(24.))
                                            .m(px(8.))
                                            .on_click(
                                                cx.listener(|view, _, window, cx| {
                                                    view.open_overlay(Overlay::Account, window, cx);
                                                }),
                                            ),
                                        )
                                        .child(
                                            div()
                                                .id("sign-in")
                                                .role(Role::Button)
                                                .aria_label("Sign in")
                                                .track_focus(&self.header_account_focus)
                                                .focus(sign_in_focus_style)
                                                .relative()
                                                .child(header_focus_ring(
                                                    &self.header_account_focus,
                                                    16.,
                                                    1.,
                                                ))
                                                .h(px(32.))
                                                .px(px(16.))
                                                .flex_shrink_0()
                                                .rounded_full()
                                                .bg(rgb(0xf1f1f1))
                                                .text_color(rgb(0x0f0f0f))
                                                .text_size(px(14.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .child("Sign in")
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.connect_account(window, cx)
                                                })),
                                        ),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// On phones the player page covers the header, including the search field.
    pub(super) fn search_covered(&self, window: &Window) -> bool {
        self.player_open
            && self.library.queue.current().is_some()
            && f32::from(window.viewport_size().width) < MOBILE_BELOW
    }

    /// Focus the search field, first opening it from its button in a narrow window.
    pub(in crate::app) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guide_drawer = false;
        self.fit_search(window, cx);
        self.search
            .update(cx, |search, cx| search.activate(window, cx));
        cx.notify();
    }

    /// Keep the focused field in the header when tiling changes its width.
    pub(in crate::app) fn fit_search(&mut self, window: &Window, cx: &mut Context<Self>) {
        let expanded = window.viewport_size().width < px(crate::search_box::NARROW_BELOW)
            && !matches!(self.route, Route::Search(_));
        if self.search_open != expanded {
            self.search_open = expanded;
            self.search
                .update(cx, |search, cx| search.set_back(expanded, cx));
        }
    }

    /// Fold the narrow window's open search field back into its button.
    pub(in crate::app) fn close_narrow_search(&mut self, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        self.search_open = false;
        self.search
            .update(cx, |search, cx| search.set_back(false, cx));
        cx.notify();
    }

    /// The YouTube Music logo, which opens Home.
    pub(in crate::app) fn brand_home(&self, id: &'static str, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id(id)
            .role(Role::Link)
            .aria_label("Home")
            // The focus shadow supplies the ring without a 1px layout inset.
            .border_0()
            .flex_shrink_0()
            .cursor_pointer()
            .child(picture("logo", 71., 24.))
            .page_link(Route::Home, cx)
            .on_click(cx.listener(|view, _, _, cx| view.navigate(Route::Home, cx)))
    }

    /// Whether the web turns the header solid and draws a divider under it:
    /// over the player page, and once a page scrolls away from its top.
    pub(in crate::app) fn header_solid(&self) -> bool {
        if self.player_open {
            return true;
        }
        let top = self.detail_list.state.logical_scroll_top();
        top.item_ix > 0 || top.offset_in_item > px(0.)
    }

    /// The 1px rule under a solid header, drawn over the page below it.
    pub(in crate::app) fn header_divider(&self) -> Option<Div> {
        self.header_solid().then(|| {
            div()
                .absolute()
                .top(px(64.))
                .left_0()
                .right_0()
                .h(px(1.))
                .bg(self.theme.border)
        })
    }

    /// The fainter rule just outside the guide under a solid header, drawn over
    /// the page beside it, which would otherwise paint over it.
    pub(in crate::app) fn guide_rule(&self, guide: f32) -> Option<Div> {
        (guide > 0. && self.header_solid()).then(|| {
            div()
                .absolute()
                .top(px(HEADER_HEIGHT))
                .bottom_0()
                .left(px(guide))
                .w(px(1.))
                .bg(self.theme.bg.blend(gpui::white().opacity(0.1)))
        })
    }
}
