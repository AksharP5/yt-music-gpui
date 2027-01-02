//! Primary navigation and sidebar playlists.

use super::*;

const GUIDE_ENTRY_HEIGHT: f32 = 56.;

impl Music {
    pub(in crate::app) fn nav(
        &self,
        id: &'static str,
        glyphs: (&'static str, &'static str),
        label: &'static str,
        route: Route,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let active = self.route.same_page(&route)
            || (route == Route::Home && self.route.is_home())
            || (route == Route::Saved
                && matches!(
                    self.route,
                    Route::Library(section)
                        if !matches!(section, Section::Liked | Section::Episodes)
                ));
        div()
            .id(id)
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(active)
            .guide_keyboard_control(self.theme)
            .h(px(if compact { 65. } else { 48. }))
            .min_h(px(if compact { 65. } else { 32. }))
            .px(px(if compact { 4. } else { 16. }))
            .flex()
            .items_center()
            .when(compact, |d| d.flex_col().justify_center())
            .gap(px(if compact { 4. } else { 20. }))
            .rounded(px(8.))
            .text_size(px(if compact { 10. } else { 16. }))
            .when(compact, |d| d.line_height(px(12.)))
            .text_color(self.theme.text)
            .when(active, |d| d.bg(self.theme.selection))
            // The web's guide entries light up on hover, except the selected one, and dim
            // back to 10% white while held.
            .when(!active, |d| {
                d.hover(|d| d.bg(gpui::white().opacity(0.2)))
                    .active(|d| d.bg(gpui::white().opacity(0.1)))
            })
            .cursor_pointer()
            .when(active, |d| d.font_weight(FontWeight::MEDIUM))
            .child(icon(
                if active { glyphs.1 } else { glyphs.0 },
                24.,
                self.theme.text,
            ))
            .child(label)
            .page_link(route.clone(), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.navigate(route.clone(), cx);
            }))
    }

    pub(super) fn close_guide_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guide_drawer = false;
        if self.guide_focus.contains_focused(window, cx) {
            window.focus(&self.guide_toggle, cx);
        }
        cx.notify();
    }

    /// The full guide drawn over the dimmed window, as the web opens it below 936px.
    pub(in crate::app) fn guide_drawer(&self, height: f32, cx: &Context<Self>) -> AnyElement {
        let covers = self.covers_video();
        let dimmed = self.player_page.video_dimmed.clone();
        div()
            .on_children_prepainted(move |bounds, window, cx| {
                dimmed.set(true);
                covers(bounds, window, cx);
            })
            .id("guide-drawer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::black().opacity(0.5))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    view.close_guide_drawer(window, cx);
                }),
            )
            .child(
                div()
                    .id("guide-drawer-panel")
                    .track_focus(&self.guide_focus)
                    .tab_group()
                    .tab_stop(false)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(240.))
                    .flex()
                    .flex_col()
                    .bg(self.theme.bg)
                    .border_r_1()
                    .border_color(self.theme.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape"
                            && event.keystroke.modifiers == Modifiers::default()
                        {
                            view.close_guide_drawer(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .h(px(HEADER_HEIGHT))
                            .flex_shrink_0()
                            .pl(px(16. + self.window_buttons))
                            .pr(px(16.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .map(|row| header::window_drag_area(row, cx))
                            .child(
                                icon_button(
                                    "guide-close",
                                    icon("close", 24., self.theme.text),
                                    None,
                                    self.theme,
                                )
                                .aria_label("Close")
                                .on_click(cx.listener(
                                    |view, _, window, cx| {
                                        view.close_guide_drawer(window, cx);
                                    },
                                )),
                            )
                            .child(
                                self.brand_home("drawer-brand-home", cx)
                                    .keyboard_control(self.theme),
                            ),
                    )
                    .child(self.sidebar(false, true, height - HEADER_HEIGHT, cx)),
            )
            .into_any_element()
    }

    pub(in crate::app) fn sidebar_playlist_count(&self) -> usize {
        if self.account.is_some() {
            self.sidebar_playlists.len()
        } else {
            guest_collections(&self.library.saved).count()
        }
    }

    fn guide_entry(
        &self,
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        subtitle: impl Into<SharedString>,
        pinned: bool,
        route: Route,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let title = title.into();
        let active = match &route {
            Route::Browse(link) => {
                self.route.collection_browse_id(self.account.is_some()) == Some(link.id.as_str())
            }
            route => self.route.same_page(route),
        };
        div()
            .id(id)
            .group("guide-entry")
            .role(Role::Link)
            .aria_label(title.clone())
            .guide_keyboard_control(self.theme)
            .h(px(GUIDE_ENTRY_HEIGHT))
            .px(px(16.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .cursor_pointer()
            .when(active, |d| d.bg(self.theme.selection))
            .when(!active, |d| {
                d.hover(|d| d.bg(gpui::white().opacity(0.2)))
                    .active(|d| d.bg(gpui::white().opacity(0.1)))
            })
            .child(entry_lines(title, subtitle, pinned, self.theme))
            .page_link(route.clone(), cx)
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.navigate(route.clone(), cx);
            }))
    }

    /// `None` when the player doesn't hold this playlist, else whether it plays.
    fn guide_playing(&self, id: &str, playlist: Option<&str>) -> Option<bool> {
        (self.active_id.is_some() && self.queue_plays(id, playlist))
            .then(|| self.transport().status == media_controls::PlaybackStatus::Playing)
    }

    /// A guide playlist's play button, which takes its room at the entry's end while the
    /// entry is hovered or the playlist plays.
    fn guide_play_button(
        &self,
        id: impl Into<ElementId>,
        title: &str,
        play: PlaybackQuery,
        playing: Option<bool>,
        cx: &Context<Self>,
    ) -> Div {
        let sounding = playing == Some(true);
        let button = div()
            .id(id)
            .group("guide-play")
            .role(Role::Button)
            .aria_label(format!(
                "{} {title}",
                if sounding { "Pause" } else { "Play" }
            ))
            .size(px(24.))
            .flex_shrink_0()
            .rounded_full()
            .when(!sounding, |button| button.bg(gpui::white()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer();
        let button = if playing.is_some() {
            let ink = if sounding {
                self.theme.text
            } else {
                self.theme.bg
            };
            self.toggle_play_target(
                button.children(self.active_glyphs("guide-play", 16., ink)),
                cx,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        } else {
            button
                .child(icon("play", 16., self.theme.bg))
                .queue_press(play.clone(), cx)
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    window.focus(&view.focus, cx);
                    view.start_queue(play.clone(), cx);
                }))
        };
        div()
            .flex()
            .flex_shrink_0()
            .justify_end()
            .w(px(if sounding { 34. } else { 0. }))
            .when(!sounding, |slot| slot.invisible())
            .group_hover("guide-entry", |slot| slot.w(px(34.)).visible())
            .child(button)
    }

    pub(in crate::app) fn sidebar(
        &self,
        compact: bool,
        drawer: bool,
        height: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let width = if compact { 72. } else { 240. };
        // The drawer draws its own background and edge.
        let solid = !drawer && self.header_solid();
        let mut sidebar = div()
            .id("sidebar")
            .relative()
            .w(px(width))
            .when(drawer, |sidebar| sidebar.flex_1().min_h_0())
            .when(!drawer, |sidebar| sidebar.h_full())
            .flex_shrink_0()
            .flex()
            .flex_col()
            .px(px(8.))
            .when(!drawer, |sidebar| sidebar.pt(px(8.)))
            .when(!compact && !drawer, |sidebar| {
                sidebar.border_r_1().border_color(self.theme.border)
            })
            // The rail shows the page under it, except beside the player page, whose
            // video draws through a transparent window.
            .when(!compact || solid, |sidebar| sidebar.bg(self.theme.bg))
            .child(self.nav(
                "home-nav",
                ("home-outlined", "home-filled"),
                "Home",
                Route::Home,
                compact,
                cx,
            ))
            .child(self.nav(
                "explore-nav",
                ("explore-outlined", "explore-filled"),
                "Explore",
                Route::Explore,
                compact,
                cx,
            ))
            .child(self.nav(
                "saved-nav",
                ("bookmark", "bookmark-filled"),
                "Library",
                Route::Saved,
                compact,
                cx,
            ));
        let guest = self.account.is_none();
        if compact {
            // The web's rail offers Sign in below a divider.
            return sidebar
                .when(guest, |sidebar| {
                    sidebar
                        .child(
                            div()
                                .h(px(1.))
                                .flex_shrink_0()
                                .mx(px(-8.))
                                .bg(gpui::white().opacity(0.15)),
                        )
                        .child(
                            div()
                                .id("guide-sign-in")
                                .role(Role::Button)
                                .aria_label("Sign in")
                                .keyboard_control(self.theme)
                                .py(px(12.))
                                .rounded(px(8.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(10.))
                                .line_height(px(16.))
                                .text_color(self.theme.text)
                                .cursor_pointer()
                                .hover(|d| d.bg(gpui::white().opacity(0.2)))
                                .active(|d| d.bg(gpui::white().opacity(0.1)))
                                .child(icon("sign-in", 24., self.theme.text))
                                .child("Sign in")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.connect_account(window, cx)
                                })),
                        )
                })
                .into_any_element();
        }
        let playlists = self.sidebar_playlist_count();
        // Leave room for the pinned links and at least one saved playlist.
        let short = height < 484.;
        if !drawer && self.player_bar_shown && (short || self.sidebar_error.is_some()) {
            sidebar = sidebar.pb(px(player_bar::SEEK_OVERHANG));
        }
        if !short || self.sidebar_error.is_none() {
            sidebar = sidebar.child(
                div()
                    .h(px(1.))
                    .mx(px(16.))
                    .my(px(if short { 6. } else { 24. }))
                    .bg(self.theme.border),
            );
        }
        // Guests get the web's Sign in prompt where the account's New playlist
        // button sits; their local likes, history and saved collections follow.
        sidebar = if guest {
            let background = self.theme.bg;
            sidebar.child(
                div()
                    .ml(px(16.))
                    .w(px(192.))
                    .mb(px(if short { 8. } else { 16. }))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("guide-sign-in")
                            .role(Role::Button)
                            .aria_label("Sign in")
                            .tab_index(0)
                            .focus_visible(move |button| {
                                button.bg(background).shadow(vec![
                                    BoxShadow::new(px(0.), px(0.), gpui::white())
                                        .spread_radius(px(1.)),
                                    BoxShadow::new(px(0.), px(0.), rgb(0x3ea6ff).into())
                                        .spread_radius(px(2.))
                                        .inset(),
                                ])
                            })
                            .h(px(36.))
                            .rounded_full()
                            .bg(gpui::white().opacity(0.1))
                            .hover(|d| d.bg(gpui::white().opacity(0.2)))
                            // The web adds another 10% white over the hover while held.
                            .active(|d| d.bg(gpui::white().opacity(0.28)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            // Centered in whole pixels, the label would sit half a pixel left.
                            .pl(px(1.))
                            .child("Sign in")
                            .on_click(
                                cx.listener(|view, _, window, cx| view.connect_account(window, cx)),
                            ),
                    )
                    .when(!short, |prompt| {
                        prompt.child(
                            div()
                                .whitespace_normal()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgb(0x909090))
                                .child(
                                    "Sign in to create & share playlists,\n\
                                     get personalized recommendations,\n\
                                     and more.",
                                ),
                        )
                    }),
            )
        } else {
            sidebar.child(
                div()
                    .id("sidebar-new-playlist")
                    .role(Role::Button)
                    .aria_label("New playlist")
                    .keyboard_control(self.theme)
                    .mx(px(12.))
                    .h(px(36.))
                    .mb(px(if short { 4. } else { 16. }))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(self.theme.selection)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .hover(|d| d.bg(gpui::white().opacity(0.2)))
                    .active(|d| d.bg(gpui::white().opacity(0.28)))
                    .child(icon("plus", 20., self.theme.text))
                    .child("New playlist")
                    .on_click(cx.listener(|view, _, window, cx| {
                        if view.account.is_some() {
                            view.playlist_form(false, Vec::new(), window, cx);
                        } else {
                            view.connect_account(window, cx);
                        }
                    })),
            )
        };
        let liked = self.guide_entry(
            "liked-nav",
            "Liked Music",
            "Auto playlist",
            true,
            Route::Liked,
            cx,
        );
        let play = (!guest)
            .then(|| queue_source::CollectionPlayback::from_page(LIKED_MUSIC_ID))
            .flatten()
            .map(PlaybackQuery::Collection);
        sidebar = sidebar.child(match play {
            Some(play) => liked.child(self.guide_play_button(
                "liked-play",
                "Liked Music",
                play,
                self.guide_playing(LIKED_MUSIC_ID, Some("LM")),
                cx,
            )),
            None => liked,
        });
        if guest {
            sidebar = sidebar.child(self.guide_entry(
                "recent-nav",
                "History",
                "Recently played",
                false,
                Route::Recent,
                cx,
            ));
        }
        if !guest && self.sync.has_saved_episodes {
            sidebar = sidebar.child(self.guide_entry(
                "saved-episodes-nav",
                "Episodes for Later",
                "Auto playlist",
                false,
                Route::Library(Section::Episodes),
                cx,
            ));
        }
        sidebar = sidebar.child(
            uniform_list(
                "sidebar-playlists",
                playlists,
                cx.processor(|view, range: std::ops::Range<usize>, window, cx| {
                    if view.account.is_some()
                        && range.end.saturating_add(5) >= view.sidebar_playlists.len()
                        && !view.catalog_requests.is_loading(CatalogTarget::Sidebar)
                        && view.sidebar_error.is_none()
                        && let Some(token) = view.sync.sidebar_continuation.clone()
                    {
                        view.request(Query::SidebarMore(token), cx);
                    }
                    view.sidebar_focus
                        .retain(range.clone(), window, |index| index);
                    let focus: Vec<_> = range
                        .clone()
                        .map(|index| view.sidebar_focus.handle(index, cx))
                        .collect();
                    let view = &*view;
                    let mut local = guest_collections(&view.library.saved).skip(range.start);
                    range
                        .zip(focus)
                        .filter_map(|(index, focus)| {
                            let playlist = if view.account.is_some() {
                                view.sidebar_playlists.get(index)?
                            } else {
                                local.next()?
                            };
                            Some((focus, playlist))
                        })
                        .map(|(focus, playlist)| {
                            let route = Route::Browse(BrowseLink::new(
                                playlist.id.clone(),
                                playlist.title.clone(),
                            ));
                            let focused = focus.is_focused(window).then(|| route.clone());
                            let entry = view
                                .guide_entry(
                                    // A save can move a playlist between press and release.
                                    playlist.id.clone(),
                                    playlist.title.clone(),
                                    sidebar_subtitle(&playlist.subtitle).to_owned(),
                                    playlist.details.pinned,
                                    route,
                                    cx,
                                )
                                .playlist_enter(focused, cx)
                                .track_focus(&focus)
                                .w_full();
                            let play = PlaybackQuery::collection(playlist, PlaybackOrder::Original)
                                .or_else(|| {
                                    queue_source::CollectionPlayback::from_page(&playlist.id)
                                        .map(PlaybackQuery::Collection)
                                });
                            let Some(play) = play else {
                                return entry.into_any_element();
                            };
                            let playlist_id = playlist.details.playlist_id.as_deref();
                            entry
                                .child(view.guide_play_button(
                                    "sidebar-play",
                                    &playlist.title,
                                    play,
                                    view.guide_playing(&playlist.id, playlist_id),
                                    cx,
                                ))
                                .into_any_element()
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.sidebar_scroll)
            .flex_1()
            .min_h(px(if playlists == 0 {
                0.
            } else {
                GUIDE_ENTRY_HEIGHT
            })),
        );
        if let Some(error) = &self.sidebar_error {
            sidebar = sidebar.child(
                div()
                    .px(px(16.))
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(self.theme.muted)
                    .when(!short, |footer| {
                        footer
                            .py(px(12.))
                            .child(div().line_clamp(2).text_ellipsis().child(error.clone()))
                    })
                    .child(
                        div()
                            .id("retry-sidebar")
                            .role(Role::Button)
                            .aria_label("Retry playlists")
                            .keyboard_control(self.theme)
                            .aria_description(error.clone())
                            .hint(error.clone(), self.theme)
                            .when(!short, |button| button.mt(px(8.)))
                            .when(short, |button| button.line_height(px(28.)))
                            .text_color(self.theme.text)
                            .cursor_pointer()
                            .child("Retry playlists")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.request(Query::SidebarPlaylists, cx)
                            })),
                    ),
            );
        }
        sidebar.into_any_element()
    }
}

/// The left guide shows only the playlist owner/label (`nymadeap`, `Auto playlist`,
/// `YouTube Music`), omitting trailing track/song counts kept for Library grids.
pub(in crate::app) fn sidebar_subtitle(subtitle: &str) -> &str {
    let Some((prefix, tail)) = subtitle.rsplit_once(" • ") else {
        return subtitle;
    };
    let is_count = [" track", " tracks", " song", " songs"]
        .iter()
        .find_map(|suffix| tail.strip_suffix(suffix))
        .is_some_and(|count| {
            count.eq_ignore_ascii_case("no")
                || (!count.is_empty()
                    && count
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '.' | '+' | 'K' | 'M')))
        });
    if is_count && !prefix.is_empty() {
        prefix
    } else {
        subtitle
    }
}

/// A guide entry's title and subtitle, 20px apart like the web's.
fn entry_lines(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    pinned: bool,
    theme: Theme,
) -> Div {
    let title = title.into();
    let subtitle = subtitle.into();
    let subtitle_text = full_text(
        div()
            .id("byline")
            .one_line()
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(theme.muted)
            .child(ClampedText::single_line(subtitle.clone())),
        subtitle,
        theme,
    );
    let subtitle_row = if pinned {
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w_0()
            .child(
                div()
                    .flex_shrink_0()
                    .child(icon("playlist-pin", 12., theme.muted)),
            )
            .child(div().flex_1().min_w_0().child(subtitle_text))
            .into_any_element()
    } else {
        subtitle_text.into_any_element()
    };
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(full_text(
            div()
                .id("title")
                .one_line()
                .text_size(px(14.))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .child(ClampedText::single_line(title.clone())),
            title,
            theme,
        ))
        .child(subtitle_row)
}
