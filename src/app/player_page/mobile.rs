//! music.youtube.com's player page below 616px. It covers the whole window with the art,
//! the song's title, a seek bar and the controls, and pins the tabs to its bottom. A tab
//! slides them up as a sheet under a small player bar, and the art shrinks into that bar.

use super::*;
use crate::app::player_bar::hover_fill;

/// The web's mobile page measures everything from the window's edges.
const TOP_BAR: f32 = 64.;
/// The tabs' 48px row plus the 20px the sheet keeps below them while lowered.
const LOWERED_SHEET: f32 = 68.;
/// The art sits between 72px from the top and the 336px the controls and tabs take.
const MEDIA_TOP: f32 = 72.;
const AROUND_MEDIA: f32 = 408.;
/// The title, seek bar and buttons start 312px above the bottom, 32px in from each side.
const CONTROLS_FROM_BOTTOM: f32 = 312.;
const CONTROLS_INSET: f32 = 32.;

impl Music {
    /// How far the tabs sheet is up, eased like the web's `transform 0.3s`.
    fn sheet_openness(&self) -> f32 {
        match self.player_page.sheet_slide {
            Some(slide) if slide.progress() < 1. => slide.openness(),
            _ => f32::from(u8::from(self.player_page.sheet_open)),
        }
    }

    /// Raises or lowers the tabs sheet below 616px.
    pub(in crate::app) fn set_sheet(&mut self, open: bool, cx: &mut Context<Self>) {
        let page = &mut self.player_page;
        if page.sheet_open != open {
            page.sheet_open = open;
            page.sheet_slide = Some(Slide::new(open));
            cx.notify();
        }
    }

    /// Whether the page shows the song's progress, which then has to redraw each second.
    pub(in crate::app) fn mobile_page_shows_progress(&self) -> bool {
        self.mobile_layout && self.player_open && !self.player_page.sheet_open
    }

    /// Whether the art or video is in, or sliding into, the bar above the raised sheet.
    pub(in crate::app) fn media_in_sheet_bar(&self) -> bool {
        self.mobile_layout && self.player_open && self.sheet_openness() > 0.
    }

    pub(super) fn mobile_player_page(
        &mut self,
        width: f32,
        height: f32,
        media: PageMedia,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.sheet_openness();
        if self
            .player_page
            .sheet_slide
            .is_some_and(|slide| slide.progress() < 1.)
        {
            window.request_animation_frame();
        } else {
            self.player_page.sheet_slide = None;
        }
        // Once the sheet is up, the controls under it are hidden.
        let controls_shown = open < 1.;
        let shift = TOP_BAR * open;
        let theme = self.theme;

        // The art is a square as tall as the room allows; the video spans the width at
        // that height. With the sheet up, either shrinks into the bar's 48px thumbnail slot,
        // where the video keeps its shape as it does in the player bar.
        let room = (height - AROUND_MEDIA).max(0.);
        let edge = (width - 2. * CONTROLS_INSET).min(room);
        let top = MEDIA_TOP + (room - edge) / 2.;
        let full = if media.video {
            (0., top, width, edge)
        } else {
            ((width - edge) / 2., top, edge, edge)
        };
        let thumb = (16. + self.window_buttons, 8., 48., 48.);
        let lerp = |from: f32, to: f32| from + (to - from) * open;
        let (x, y, w, h) = (
            lerp(full.0, thumb.0),
            lerp(full.1, thumb.1),
            lerp(full.2, thumb.2),
            lerp(full.3, thumb.3),
        );
        let media_element = if media.age_check {
            self.age_check(w, cx)
        } else if media.video {
            let video_width = w.min(h * 16. / 9.);
            self.video_viewport(window, cx)
                .w(px(video_width))
                .h(px(video_width * 9. / 16.))
                .into_any_element()
        } else {
            // Keep the full-size image as it shrinks: a video's small thumbnails are letterboxed.
            self.mobile_artwork(edge)
        };
        let media_box = div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .flex()
            .items_center()
            .justify_center()
            .child(media_element);

        let mut page = div()
            .id("player-page")
            .size_full()
            .relative()
            .overflow_hidden();
        page = if media.video {
            // Native video shows through a transparent window, so paint the page around it.
            let hole = self.player_page.video_bounds.clone();
            let background = theme.bg;
            page.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        paint_around(bounds, hole.get(), background, window)
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        } else {
            page.bg(theme.bg).children(self.mobile_wash(height))
        };
        if open > 0. {
            page = page.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .opacity(open)
                    // Over a video the page already paints around the thumbnail's hole.
                    .when(!media.video, |bar| bar.bg(theme.bg))
                    .child(self.mobile_player_bar(true, cx)),
            );
        }
        page = page.child(media_box);
        if controls_shown {
            page = page
                .child(self.mobile_top_buttons(width, shift, media.toggle, cx))
                .child(
                    self.mobile_controls(width, window, cx)
                        .absolute()
                        .left(px(CONTROLS_INSET))
                        .top(px(height - CONTROLS_FROM_BOTTOM + shift)),
                );
        }
        let mut error = self.player_error(cx);
        if controls_shown {
            page = page.children(error.take().map(|error| {
                div()
                    .absolute()
                    .left(px(16.))
                    .right(px(16.))
                    .top(px(MEDIA_TOP + shift))
                    .px(px(16.))
                    .pt(px(12.))
                    .rounded(px(10.))
                    .bg(theme.panel)
                    .occlude()
                    .child(error)
            }));
        }
        let sheet_open = self.player_page.sheet_open;
        let tabs = self.player_tabs(width, Some(sheet_open), window, cx);
        let body = (open > 0.).then(|| {
            div()
                .flex_1()
                .min_h_0()
                .px(px(16.))
                .opacity(open)
                .flex()
                .flex_col()
                .children(error)
                .child(self.tab_body(width, width - 32., window, cx))
        });
        let travel = height - LOWERED_SHEET - TOP_BAR;
        page.child(
            div()
                .id("player-sheet")
                .absolute()
                .left_0()
                .w(px(width))
                .top(px(TOP_BAR + travel * (1. - open)))
                .h(px(height - LOWERED_SHEET))
                .rounded_tl(px(10.))
                .rounded_tr(px(10.))
                .overflow_hidden()
                // The web switches these as the sheet starts to move, without a transition.
                .bg(if sheet_open { theme.panel } else { theme.bg })
                .when(sheet_open, |sheet| sheet.pt(px(20.)))
                .flex()
                .flex_col()
                .child(tabs)
                .children(body),
        )
        .into_any_element()
    }

    fn mobile_artwork(&mut self, edge: f32) -> AnyElement {
        self.player_page.video_bounds.set(None);
        let image = self.player_cover(edge);
        div()
            .size_full()
            .rounded(px(4.))
            .overflow_hidden()
            .bg(self.theme.raised)
            .flex()
            .items_center()
            .justify_center()
            .map(|art| match image {
                Some(image) => art.child(
                    img(image)
                        .size_full()
                        .rounded(px(4.))
                        .object_fit(ObjectFit::Cover),
                ),
                None => art.child(icon("music", (edge / 4.).min(64.), self.theme.muted)),
            })
            .children(self.stats_picture())
            .into_any_element()
    }

    /// The art, blurred by 80px across a square 49% of the window tall in the top left
    /// corner, under a black gradient from 60% to the page color down the window.
    fn mobile_wash(&mut self, height: f32) -> Vec<Div> {
        let bg = self.theme.bg;
        let shade = div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(rgba(0x00000099), 0.),
            linear_color_stop(bg, 1.),
        ));
        let Some(image) = self
            .current_thumbnail()
            .and_then(|url| self.artwork.get_wash(&url))
        else {
            return vec![shade];
        };
        if let Some(next) = self.next_thumbnail() {
            self.artwork.get_wash(&next);
        }
        let art = height * 0.49;
        // A blur fades its box's edges across about two blur radii.
        let fade = 160.;
        let reach = art + fade;
        let fade_out = |angle: f32| {
            div().absolute().bg(linear_gradient(
                angle,
                linear_color_stop(bg.opacity(0.), 0.),
                linear_color_stop(bg, 1.),
            ))
        };
        let wash = div()
            .absolute()
            .top_0()
            .left_0()
            .size(px(reach))
            .overflow_hidden()
            .child(
                img(image)
                    .absolute()
                    .top(px(-fade))
                    .left(px(-fade))
                    .size(px(art + 2. * fade))
                    .object_fit(ObjectFit::Cover),
            )
            .child(fade_out(90.).top_0().bottom_0().right_0().w(px(2. * fade)))
            .child(
                fade_out(180.)
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2. * fade)),
            );
        vec![wash, shade]
    }

    /// The collapse chevron, the Song/Video switch and the song's menu along the top.
    fn mobile_top_buttons(
        &mut self,
        width: f32,
        shift: f32,
        toggle: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let collapse = icon_button(
            "collapse-player-page",
            icon("expand-more", 24., theme.text),
            hover_fill(),
            theme,
        )
        .absolute()
        .left(px(20. + self.window_buttons))
        .top(px(8.))
        .size(px(48.))
        .hint("Close player page", theme)
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus, cx);
            view.toggle_player_page(cx);
        }));
        let menu = self
            .menu_trigger("player-page-menu", hover_fill(), cx, |view, window, cx| {
                view.open_player_menu(window, cx)
            })
            .absolute()
            .top(px(8.))
            .left(px(width - 44.))
            .size(px(36.));
        div()
            .absolute()
            .top(px(shift))
            .left_0()
            .w(px(width))
            .h(px(TOP_BAR))
            .map(|row| header::window_drag_area(row, cx))
            // The switch's 36px pill centers on the buttons, 32px down.
            .when(toggle, |row| {
                let (left, right) = mobile_toggle_insets(self.window_buttons);
                row.child(
                    div()
                        .absolute()
                        .top(px(14.))
                        .left(px(left))
                        .right(px(right))
                        .flex()
                        .justify_center()
                        .child(self.media_toggle(cx)),
                )
            })
            .child(collapse)
            .child(menu)
    }

    /// The title, artists, seek bar, times and the five transport buttons.
    fn mobile_controls(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let inner = width - 2. * CONTROLS_INSET;
        // The web's 24px title grows to 28px from 600px.
        let (title_size, title_line) = if width < 600. { (24., 32.) } else { (28., 38.) };
        let transport = self.transport();
        let playing = transport.status == media_controls::PlaybackStatus::Playing;
        let position = self
            .seek_drag_position()
            .unwrap_or_else(|| self.playback_position());
        let fraction = |seconds: f64| {
            if transport.duration > 0. {
                (seconds / transport.duration).clamp(0., 1.) as f32
            } else {
                0.
            }
        };
        let progress = fraction(position);
        let buffered = fraction(
            self.buffered
                .filter(|(id, _)| Some(*id) == self.active_id)
                .map_or(0., |(_, seconds)| seconds),
        );
        let title = self
            .library
            .queue
            .current()
            .map(|track| track.title.clone())
            .unwrap_or_default();
        let bounds = self.seek_bounds.clone();
        let line = |fill: Hsla, share: f32| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(share))
                .bg(fill)
        };
        // A 2px line with a 12px knob, inside a 32px strip that takes the press.
        let seek = self
            .seek_slider(
                div().id("mobile-seek"),
                position,
                transport.duration,
                window,
                cx,
            )
            .absolute()
            .top(px(68.))
            .left_0()
            .w(px(inner))
            .h(px(32.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    view.start_seek_drag(event.position, cx);
                    cx.notify();
                }),
            )
            .child(
                canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(15.))
                    .left_0()
                    .right_0()
                    .h(px(2.))
                    .bg(gpui::white().opacity(0.2))
                    .child(line(gpui::white().opacity(0.5), buffered))
                    .child(line(gpui::white(), progress)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(10.))
                    .left(relative(progress))
                    .ml(px(-6.))
                    .size(px(12.))
                    .rounded_full()
                    .bg(gpui::white()),
            );
        let repeat = self.library.repeat;
        let shuffle_active = self.shuffle_state().unwrap_or(false);
        let repeat_active = repeat != Repeat::Off;
        // The web sets the buttons in a row spread edge to edge. Below 340px it runs out
        // of room and narrows Previous, Play and Next in proportion to their widths.
        let buttons = div()
            .absolute()
            .top(px(134.))
            .left_0()
            .w(px(inner))
            .h(px(72.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                mobile_toggle_button(
                    "mobile-shuffle",
                    "shuffle",
                    "Shuffle",
                    shuffle_active,
                    theme,
                    cx,
                    Music::shuffle_queue,
                )
                .flex_shrink_0(),
            )
            .child(
                mobile_button(
                    "mobile-previous",
                    "previous",
                    36.,
                    "Previous",
                    transport.can_go_previous,
                    theme,
                    cx,
                    Music::previous,
                )
                .m(px(2.)),
            )
            .child(
                div()
                    .id("mobile-play-pause")
                    .role(Role::Button)
                    .icon_keyboard_control()
                    .w(px(72.))
                    .h(px(72.))
                    .min_w_0()
                    .rounded_full()
                    .bg(gpui::white())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hint(if playing { "Pause" } else { "Play" }, theme)
                    .child(icon(
                        if playing { "pause" } else { "play" },
                        40.,
                        rgb(0x212121).into(),
                    ))
                    .child(PressFeedback::default())
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_play(cx))),
            )
            .child(
                mobile_button(
                    "mobile-next",
                    "next",
                    36.,
                    "Next",
                    transport.can_go_next,
                    theme,
                    cx,
                    Music::skip_next,
                )
                .m(px(2.)),
            )
            .child(
                mobile_toggle_button(
                    "mobile-repeat",
                    if repeat == Repeat::One {
                        "repeat-one"
                    } else {
                        "repeat"
                    },
                    match repeat {
                        Repeat::Off => "Repeat off",
                        Repeat::All => "Repeat all",
                        Repeat::One => "Repeat one",
                    },
                    repeat_active,
                    theme,
                    cx,
                    Music::cycle_repeat,
                )
                .flex_shrink_0()
                .m(px(2.)),
            );
        div()
            .w(px(inner))
            .h(px(206.))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(inner))
                    .h(px(title_line))
                    .text_size(px(title_size))
                    .line_height(px(title_line))
                    .font_weight(FontWeight::BOLD)
                    .truncate()
                    .child(title),
            )
            .child(
                div()
                    .absolute()
                    .top(px(title_line + 8.))
                    .left_0()
                    .w(px(inner))
                    .h(px(22.))
                    .text_size(px(16.))
                    .line_height(px(22.))
                    .text_color(gpui::white().opacity(0.7))
                    .truncate()
                    .child(self.current_artists()),
            )
            .child(seek)
            .child(
                div()
                    .absolute()
                    .top(px(92.))
                    .left_0()
                    .w(px(inner))
                    .h(px(18.))
                    .flex()
                    .justify_between()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(gpui::white().opacity(0.7))
                    .child(clock(position.floor()))
                    .child(clock(transport.duration)),
            )
            .child(buttons)
    }
}

/// Keep the Song/Video switch clear of the macOS collapse button and menu trigger on
/// narrow windows, while keeping exact full-width centering when no window buttons sit on
/// the left.
fn mobile_toggle_insets(window_buttons: f32) -> (f32, f32) {
    if window_buttons > 0. {
        (20. + window_buttons + 48., 44.)
    } else {
        (0., 0.)
    }
}

/// A Shuffle or Repeat toggle: muted when off, full ink with a subtle active circle when on.
fn mobile_toggle_button(
    id: &'static str,
    name: &'static str,
    label: &'static str,
    active: bool,
    theme: Theme,
    cx: &Context<Music>,
    action: fn(&mut Music, &mut Context<Music>),
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_toggled(active.into())
        .w(px(48.))
        .h(px(48.))
        .min_w_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .when(active, |button| button.bg(gpui::white().opacity(0.16)))
        .child(icon(
            name,
            24.,
            if active {
                theme.text
            } else {
                gpui::white().opacity(0.55)
            },
        ))
        .icon_keyboard_control()
        .cursor_pointer()
        .hover(|button| button.bg(hover_fill()))
        .hint(label, theme)
        .child(PressFeedback::default())
        .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
}

/// A transport button: a 48px circle around a `glyph`-sized icon, greyed out when the
/// action isn't available.
#[expect(
    clippy::too_many_arguments,
    reason = "each player-page button differs in id, icon, glyph size, label and state"
)]
fn mobile_button(
    id: &'static str,
    name: &'static str,
    glyph: f32,
    label: &'static str,
    enabled: bool,
    theme: Theme,
    cx: &Context<Music>,
    action: fn(&mut Music, &mut Context<Music>),
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(48.))
        .h(px(48.))
        .min_w_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(
            name,
            glyph,
            if enabled {
                theme.text
            } else {
                gpui::white().opacity(0.2)
            },
        ))
        .when(enabled, |button| {
            button
                .role(Role::Button)
                .icon_keyboard_control()
                .cursor_pointer()
                .hover(|button| button.bg(hover_fill()))
                .hint(label, theme)
                .child(PressFeedback::default())
                .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
        })
}

#[cfg(test)]
mod tests {
    use super::mobile_toggle_insets;

    #[test]
    fn macos_window_buttons_keep_the_mobile_media_toggle_clear_of_the_collapse_button() {
        assert_eq!(mobile_toggle_insets(0.), (0., 0.));
        let window_buttons = 72.;
        let collapse_right = 20. + window_buttons + 48.;
        let (left, right) = mobile_toggle_insets(window_buttons);
        assert!(left >= collapse_right);
        assert_eq!(right, 44.);
        // At the macOS minimum width (432px) and even 360px, enough room remains for the pill.
        assert!(432. - left - right >= 200.);
        assert!(360. - left - right >= 160.);
    }
}
