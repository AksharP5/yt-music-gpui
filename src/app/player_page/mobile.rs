//! music.youtube.com's player page below 616px. It covers the whole window with the art,
//! the song's title, a seek bar and the controls, and pins the tabs to its bottom. A tab
//! slides them up as a sheet under a small player bar, and the art shrinks into that bar.

use super::*;
use crate::app::player_bar::{MobileBar, hover_fill, repeat_control, shuffle_glyph};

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
const PLAY_SIZE: f32 = 72.;
const BUTTONS_TOP: f32 = 134.;
const CONTROLS_HEIGHT: f32 = BUTTONS_TOP + PLAY_SIZE;
const MIN_MEDIA: f32 = 100.;
const TABS: f32 = 48.;

/// A tiling compositor can give us less than the requested 360 × 480 minimum.
/// In a short tile the media sits beside the title, artist and seek bar.
#[derive(Clone, Copy)]
struct ShortPlayer {
    header: f32,
    tabs: f32,
    gap: f32,
    row: f32,
    play: f32,
    /// The age prompt replaces both lines of text instead of using a thumbnail.
    thumbnail: Option<f32>,
}

impl ShortPlayer {
    fn new(height: f32, media: PageMedia) -> Self {
        let (row, play) = if height < TOP_BAR + MIN_MEDIA + PLAY_SIZE + TABS {
            (84., 48.)
        } else {
            (MIN_MEDIA, PLAY_SIZE)
        };
        // The video needs room for Retry below its hover controls. When the
        // offline banner appears, take space from the header and tabs instead.
        let room = height - row - play;
        let header = (room - TABS).clamp(48., TOP_BAR);
        let tabs = (room - header).clamp(24., TABS);
        let width = if media.video { row * 16. / 9. } else { row };
        Self {
            header,
            tabs,
            gap: ((room - header - tabs) / 3.).max(0.),
            row,
            play,
            thumbnail: (!media.age_check).then_some(width),
        }
    }
}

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
        if self.player_page.sheet_open != open {
            let from = self.sheet_openness();
            self.player_page.sheet_open = open;
            self.player_page.sheet_slide = (!cx.reduce_motion()).then(|| Slide::new(open, from));
            cx.notify();
        }
    }

    /// Whether the page shows the song's progress, which then has to redraw each second.
    pub(in crate::app) fn mobile_page_shows_progress(&self) -> bool {
        self.mobile_layout && self.player_open && !self.player_page.sheet_open
    }

    /// Whether the art or video is in, or sliding into, the bar above the raised sheet.
    pub(in crate::app) fn media_in_sheet_bar(&self, window: &Window) -> bool {
        self.mobile_layout
            && self.player_open
            && self.sheet_openness() > 0.
            && !self.is_player_fullscreen(window)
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
        let inner = width - 2. * CONTROLS_INSET;
        // Keep the full-width title while the artwork, controls and tabs still fit.
        let room = (height - AROUND_MEDIA).max(if media.age_check { 36. } else { MIN_MEDIA });
        let stacked_top = (height - CONTROLS_FROM_BOTTOM).max(MEDIA_TOP + room + 8.);
        let tab_room = height - stacked_top - CONTROLS_HEIGHT - 10.;
        let short = (tab_room < TABS).then(|| ShortPlayer::new(height, media));
        let header = short.map_or(TOP_BAR, |tile| tile.header);
        let controls_top = short.map_or(stacked_top, |tile| header + tile.gap);
        let edge = short.map_or(inner.min(room), |tile| tile.row);
        let top = MEDIA_TOP + (room - edge) / 2.;
        let full = if let Some(tile) = short {
            let (w, h) = tile.thumbnail.map_or((inner, 48.), |w| (w, edge));
            (CONTROLS_INSET, controls_top, w, h)
        } else if media.age_check {
            (CONTROLS_INSET, top, inner, edge)
        } else if media.video {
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
            if open > 0. {
                self.player_page.video_bounds.set(None);
                icon("error", 32., theme.muted).into_any_element()
            } else {
                self.age_check(w, h, cx)
            }
        } else if media.video {
            let video_width = w.min(h * 16. / 9.);
            let video_height = video_width * 9. / 16.;
            self.video_viewport(video_height, window, cx)
                .w(px(video_width))
                .h(px(video_height))
                .into_any_element()
        } else {
            // Keep the full-size image as it shrinks: a video's small thumbnails are letterboxed.
            self.player_artwork(edge, 4., window, cx)
                .size_full()
                .into_any_element()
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
                    .child(self.mobile_player_bar(MobileBar::Sheet, cx)),
            );
        }
        page = page.child(media_box);
        if controls_shown {
            page = page
                .child(self.mobile_top_buttons(width, header, shift, media.toggle, cx))
                .child(
                    self.mobile_controls(width, short, window, cx)
                        .absolute()
                        .left(px(CONTROLS_INSET))
                        .top(px(controls_top + shift)),
                );
        }
        let mut error = self.player_error(cx);
        if controls_shown && let Some(error) = error.take() {
            page = page.child(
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
                    .child(Self::video_cover_slot_canvas(
                        VideoCoverSlot::MobileError,
                        cx.weak_entity(),
                    ))
                    .child(error),
            );
        } else {
            self.clear_video_cover_slot(VideoCoverSlot::MobileError, window);
        }
        let header = if window.viewport_size().height < px(400.) {
            QueueHeader::Compact
        } else {
            self.queue_header_above(height - LOWERED_SHEET - 20. - TABS_HEIGHT)
        };
        let compact = header == QueueHeader::Compact;
        let sheet_open = self.player_page.sheet_open;
        let lowered = short.map_or(tab_room.min(LOWERED_SHEET), |tile| tile.tabs);
        let tabs = self
            .player_tabs(width, Some(sheet_open), window, cx)
            .when(!sheet_open, |tabs| tabs.h(px(lowered.min(TABS))));
        let body = (open > 0.).then(|| {
            div()
                .flex_1()
                .min_h_0()
                .px(px(16.))
                .opacity(open)
                .flex()
                .flex_col()
                .children(error)
                .child(self.tab_body(width, width - 32., header, window, cx))
        });
        let travel = height - lowered - TOP_BAR;
        page.child(
            div()
                .id("player-sheet")
                .absolute()
                .left_0()
                .w(px(width))
                .top(px(TOP_BAR + travel * (1. - open)))
                .h(px(height - if compact { TOP_BAR } else { LOWERED_SHEET }))
                .rounded_tl(px(10.))
                .rounded_tr(px(10.))
                .overflow_hidden()
                // The web switches these as the sheet starts to move, without a transition.
                .bg(if sheet_open { theme.panel } else { theme.bg })
                .when(sheet_open && !compact, |sheet| sheet.pt(px(20.)))
                .flex()
                .flex_col()
                .child(tabs)
                .children(body),
        )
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
        height: f32,
        shift: f32,
        toggle: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let inset = (height - 48.) / 2.;
        let collapse = icon_button(
            "collapse-player-page",
            icon("expand-more", 24., theme.text),
            hover_fill(),
            theme,
        )
        .absolute()
        .left(px(20. + self.window_buttons))
        .top(px(inset))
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
            .size(px(36.));
        div()
            .absolute()
            .top(px(shift))
            .left_0()
            .w(px(width))
            .h(px(height))
            .map(|row| header::window_drag_area(row, cx))
            .when(toggle, |row| {
                let (left, right) = mobile_toggle_insets(self.window_buttons);
                row.child(
                    div()
                        .absolute()
                        .top(px(inset + 6.))
                        .left(px(left))
                        .right(px(right))
                        .flex()
                        .justify_center()
                        .child(self.media_toggle(cx)),
                )
            })
            .child(collapse)
            .child(
                div()
                    .absolute()
                    .right(px(8.))
                    .top(px(inset + 6.))
                    .flex()
                    .when(self.has_captions(), |row| {
                        row.child(self.caption_control(cx))
                    })
                    .child(menu),
            )
    }

    /// The title, artists, seek bar, times and the five transport buttons.
    fn mobile_controls(
        &mut self,
        width: f32,
        short: Option<ShortPlayer>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let inner = width - 2. * CONTROLS_INSET;
        let prompt = short.is_some_and(|tile| tile.thumbnail.is_none());
        let left = short
            .and_then(|tile| tile.thumbnail)
            .map_or(0., |w| w + 16.);
        let column = (inner - left).max(0.);
        let (title_size, title_line, artist_top, seek_top) = if let Some(tile) = short {
            if tile.row < MIN_MEDIA {
                (18., 20., 20., 42.)
            } else {
                (20., 26., 28., 58.)
            }
        } else if width < 600. {
            (24., 32., 40., 68.)
        } else {
            (28., 38., 46., 68.)
        };
        let (buttons_top, play) = short.map_or((BUTTONS_TOP, PLAY_SIZE), |tile| {
            (tile.row + tile.gap, tile.play)
        });
        let transport = self.transport();
        let playing = transport.status == media_controls::PlaybackStatus::Playing;
        let position = self
            .seek_drag_position()
            .unwrap_or_else(|| self.seek_position());
        let progress = transport.fraction(position);
        let buffered = transport.fraction(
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
        let stop = self.player_bar.update(cx, |bar, _| bar.seek_stop(window));
        let seek = self
            .seek_slider(
                "mobile-seek",
                &stop,
                position,
                transport.duration,
                window,
                cx,
            )
            .absolute()
            .top(px(seek_top))
            .left(px(left))
            .w(px(column))
            .h(px(32.))
            .cursor_pointer()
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
            .when(stop.focus == SliderFocus::Keyboard, |slider| {
                slider.child(slider_ring(20., progress))
            })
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
        let shuffled = self.shuffle_state().unwrap_or(false);
        let (repeat_glyph, repeat_label) = repeat_control(repeat);
        // The web sets the buttons in a row spread edge to edge. Below 340px it runs out
        // of room and narrows Previous, Play and Next in proportion to their widths.
        let buttons = div()
            .absolute()
            .top(px(buttons_top))
            .left_0()
            .w(px(inner))
            .h(px(play))
            .flex()
            .items_center()
            .justify_between()
            .child(
                mobile_toggle_button(
                    "mobile-shuffle",
                    shuffle_glyph(shuffled),
                    "Shuffle",
                    shuffled,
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
                    .keyboard_control(theme)
                    .size(px(play))
                    .min_w_0()
                    .rounded_full()
                    .bg(gpui::white())
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hint(if playing { "Pause" } else { "Play" }, theme)
                    .child(
                        icon(
                            if playing { "pause" } else { "play" },
                            if play < PLAY_SIZE { 32. } else { 40. },
                            rgb(0x212121).into(),
                        )
                        .when(!playing, |play| play.ml(px(6.))),
                    )
                    .child(PressFeedback::default())
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_play(cx))),
            )
            .child(
                mobile_button(
                    "mobile-next",
                    "next",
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
                    repeat_glyph,
                    repeat_label,
                    repeat != Repeat::Off,
                    theme,
                    cx,
                    Music::cycle_repeat,
                )
                .flex_shrink_0()
                .m(px(2.)),
            );
        let artists = self.current_artists();
        div()
            .w(px(inner))
            .h(px(buttons_top + play))
            .when(!prompt, |controls| {
                controls
                    .child(
                        full_text(div().id("stacked-title"), title.clone(), self.theme)
                            .absolute()
                            .top_0()
                            .left(px(left))
                            .w(px(column))
                            .h(px(title_line))
                            .text_size(px(title_size))
                            .line_height(px(title_line))
                            .font_weight(FontWeight::BOLD)
                            .one_line()
                            .child(ClampedText::single_line(title)),
                    )
                    .child(
                        full_text(div().id("stacked-artists"), artists.clone(), self.theme)
                            .absolute()
                            .top(px(artist_top))
                            .left(px(left))
                            .w(px(column))
                            .h(px(22.))
                            .text_size(px(16.))
                            .line_height(px(22.))
                            .text_color(gpui::white().opacity(0.7))
                            .one_line()
                            .child(ClampedText::single_line(artists)),
                    )
            })
            .child(seek)
            .child(
                div()
                    .absolute()
                    .top(px(seek_top + 24.))
                    .left(px(left))
                    .w(px(column))
                    .h(px(18.))
                    .flex()
                    .justify_between()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(gpui::white().opacity(0.7))
                    .map(|times| {
                        if transport.live {
                            times.child("Live")
                        } else {
                            times
                                .child(clock(elapsed_seconds(position)))
                                .child(clock(transport.duration))
                        }
                    }),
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

/// A Shuffle or Repeat toggle, whose glyph alone shows that it is on.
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
        .child(icon(name, 24., theme.text))
        .icon_keyboard_control()
        .cursor_pointer()
        .hover(|button| button.bg(hover_fill()))
        .hint(label, theme)
        .child(PressFeedback::default())
        .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
}

/// A transport button: a 48px circle around a 36px icon, greyed out when the
/// action isn't available.
fn mobile_button(
    id: &'static str,
    name: &'static str,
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
            36.,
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
