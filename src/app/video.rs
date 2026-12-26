//! Native video viewport for the player page and fullscreen presentation.

use super::*;

impl Music {
    /// Whether the player bar lies over what fills the screen: always over a cover, but over a
    /// video only on Wayland, where it plays below the window.
    pub(super) fn fullscreen_video_overlay(&self, window: &Window) -> bool {
        if !self.is_player_fullscreen(window)
            || self.player_slide.is_some()
            || f32::from(window.viewport_size().width) < MOBILE_BELOW
        {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};

            !self.library.video
                || HasWindowHandle::window_handle(window)
                    .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)))
        }
        #[cfg(not(target_os = "linux"))]
        !self.library.video
    }

    /// Collects the bounds of the children of the element it is attached to: a dialog or
    /// menu that can sit over the video, for `cut_covers_from_video`.
    pub(in crate::app) fn covers_video(
        &self,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let covers = self.player_page.video_covers.clone();
        move |bounds, _, _| covers.borrow_mut().extend(bounds)
    }

    /// X11 and Windows draw the video above the app, so once this frame has drawn, what it
    /// drew over the video is cut out of it.
    pub(in crate::app) fn cut_covers_from_video(&self, window: &Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |view, window, cx| {
            let page = &mut view.player_page;
            page.video_covered = (page.video_covers.take(), page.video_dimmed.take());
            view.set_video_cutouts(window);
            if let Some(video) = &view.video
                && video.take_deferred_update()
            {
                cx.notify();
            }
        });
    }

    fn set_video_cutouts(&self, window: &Window) {
        let Some(video) = &self.video else { return };
        let page = &self.player_page;
        let (mut cutouts, dimmed) = page.video_covered.clone();
        // Cached parts of the window stay where their last frame drew them.
        cutouts.extend(page.video_clip.borrow().iter().copied());
        cutouts.extend(page.seek_preview.get());
        video.set_cutouts(&cutouts, dimmed, window);
    }

    /// Whether the player's video or cover fills the screen. A window the listener made full
    /// screen in another way keeps the player page around a cover.
    pub(in crate::app) fn is_player_fullscreen(&self, window: &Window) -> bool {
        self.player_open
            && window.is_fullscreen()
            && (self.library.video || self.video_fullscreen.is_active())
    }

    /// Lets the player's video or cover pause and resume when clicked and fill the screen when
    /// double-clicked, and shows its buttons while the pointer is over it.
    pub(in crate::app) fn media_controls(
        &self,
        media: Stateful<Div>,
        radius: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        // Above the raised mobile sheet the media is the bar's thumbnail, without controls.
        let thumb = self.media_in_sheet_bar();
        let media = media
            .group("player-media")
            .relative()
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                view.player_page.media_hovered = *hovered;
                cx.notify();
            }))
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                window.focus(&view.focus, cx);
                let clicked = std::mem::take(&mut view.media_clicked);
                if thumb {
                    cx.stop_propagation();
                    view.set_sheet(false, cx);
                    return;
                }
                let count = event.click_count();
                // The first click may have been on the page that this player covered.
                if count != 1 && !(count == 2 && clicked) {
                    return;
                }
                view.toggle_play(cx);
                if count == 2 {
                    view.toggle_video_fullscreen(window, cx);
                    return;
                }
                view.media_clicked = true;
                let glyph = if view.playback.is_paused() {
                    "pause"
                } else {
                    "play"
                };
                view.player_page.pulse = Some((Instant::now(), glyph));
            }));
        if thumb {
            return media;
        }
        let media_button = |id: &'static str, glyph, label| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .size(px(MEDIA_BUTTON))
                .cursor_pointer()
                .child(icon(glyph, 24., gpui::white()))
                .hint(label, self.theme)
        };
        // On hover the web darkens the top quarter and shows bare 24 px icons in the corner.
        // Hidden otherwise, they are not Tab stops: the player bar and `f` do the same.
        let buttons = (!self.is_player_fullscreen(window)).then(|| {
            div()
                .absolute()
                .inset_0()
                .invisible()
                .group_hover("player-media", |overlay| overlay.visible())
                .rounded(px(radius))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(gpui::black().opacity(0.6), 0.),
                    linear_color_stop(gpui::black().opacity(0.), 0.25),
                ))
                .child(
                    div()
                        .absolute()
                        .top(px(MEDIA_BUTTON_INSET))
                        .right(px(MEDIA_BUTTON_INSET))
                        .flex()
                        .gap(px(MEDIA_BUTTON_GAP))
                        .child(
                            media_button("media-mini-player", "mini-player", "Open mini player")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.stop_propagation();
                                    mini_player::toggle(cx.entity(), cx);
                                })),
                        )
                        .child(
                            media_button("media-fullscreen", "fullscreen", "Enter full screen")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.toggle_video_fullscreen(window, cx);
                                })),
                        ),
                )
        });
        media.children(buttons).children(self.media_pulse())
    }

    /// What a click just did, as an icon that grows and fades out in the middle.
    fn media_pulse(&self) -> Option<AnyElement> {
        const LENGTH: Duration = Duration::from_millis(500);
        let (_, glyph) = self
            .player_page
            .pulse
            .filter(|(clicked, _)| clicked.elapsed() < LENGTH)?;
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .with_animation(
                    ("media-pulse", (glyph == "play") as usize),
                    Animation::new(LENGTH),
                    move |layer, delta| {
                        let scale = 1. + delta;
                        layer.opacity(1. - delta).child(
                            div()
                                .size(px(52. * scale))
                                .rounded_full()
                                .bg(gpui::black().opacity(0.3))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(glyph, 36. * scale, gpui::white())),
                        )
                    },
                )
                .into_any_element(),
        )
    }

    /// The video surface. libmpv draws into its bounds, through the transparent window or
    /// over it.
    pub(in crate::app) fn video_viewport(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let current = self.library.queue.current();
        let sliding = self.player_slide.is_some();
        // Above the raised mobile sheet the video is the bar's thumbnail, without controls.
        let thumb = self.media_in_sheet_bar();
        let native = !sliding
            && self.active_id.is_some()
            && self.playback != Playback::Stopped
            && self.video_error.is_none()
            && self.video.is_some();
        #[cfg(target_os = "linux")]
        let native = native && window.is_visible();
        let ready = native
            && self
                .video
                .as_ref()
                .is_some_and(|video| video.status() == VideoStatus::Ready);
        let view = cx.entity().downgrade();
        let paint_view = view.clone();
        let hole = self.player_page.video_bounds.clone();
        let hovered = self.player_page.media_hovered && !thumb;
        let mut viewport = div()
            .id("video-viewport")
            .relative()
            .when(!ready || !crate::video::SHOWS_THROUGH_WINDOW, |viewport| {
                viewport.bg(gpui::black())
            })
            .child(
                canvas(
                    move |bounds, window, cx| {
                        hole.set(Some(bounds));
                        // X11 and Windows draw the video above the window, so they cut these
                        // out of it: what the stacked page has scrolled under the header or
                        // the player bar, and the buttons on it while they show.
                        let shown = window.content_mask().bounds;
                        let clip = [
                            Bounds::from_corners(
                                bounds.origin,
                                point(bounds.right(), shown.top().min(bounds.bottom())),
                            ),
                            Bounds::from_corners(
                                point(bounds.left(), shown.bottom().max(bounds.top())),
                                bounds.bottom_right(),
                            ),
                        ]
                        .into_iter()
                        .chain(hovered.then(|| media_buttons(bounds)))
                        .filter(|part| part.size.height > px(0.))
                        .collect();
                        let (ready, deferred) = view
                            .update(cx, |view, cx| {
                                *view.player_page.video_clip.borrow_mut() = clip;
                                if !native {
                                    return (false, false);
                                }
                                let Some(video) = &view.video else {
                                    return (false, false);
                                };
                                if let Err(error) = video.attach(bounds, window) {
                                    view.video_error = Some(error.to_string());
                                    cx.notify();
                                    return (false, false);
                                }
                                // Keeps what covered the video out of it as it moves.
                                view.set_video_cutouts(window);
                                (
                                    video.status() == VideoStatus::Ready,
                                    video.take_deferred_update(),
                                )
                            })
                            .unwrap_or((false, false));
                        if deferred {
                            window.request_animation_frame();
                        }
                        ready
                    },
                    move |bounds, ready, window, cx| {
                        if let Some(view) = paint_view.upgrade()
                            && view
                                .read(cx)
                                .video
                                .as_ref()
                                .is_some_and(VideoAttachment::take_deferred_update)
                        {
                            window.request_animation_frame();
                        }
                        if !ready {
                            window.paint_quad(fill(bounds, gpui::black()));
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(self.stats_picture());
        viewport = self.media_controls(viewport, 0., window, cx);
        if !native && !sliding && !thumb {
            let message = self.video_error.clone().unwrap_or_else(|| {
                if current.is_some() {
                    "Press play to watch".into()
                } else {
                    "Choose something to play".into()
                }
            });
            viewport = viewport.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(18.))
                    .px(px(40.))
                    .text_color(self.theme.muted)
                    .child(message)
                    .when(self.video_error.is_some(), |body| {
                        body.child(
                            div()
                                .id("retry-video")
                                .role(Role::Button)
                                .aria_label("Retry video")
                                .keyboard_control(self.theme)
                                .px(px(16.))
                                .py(px(10.))
                                .text_color(self.theme.text)
                                .cursor_pointer()
                                .child("Retry video")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(video) = &view.video {
                                        video.detach();
                                    }
                                    view.video_error = None;
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        viewport
    }
}

const MEDIA_BUTTON_INSET: f32 = 24.;
const MEDIA_BUTTON: f32 = 24.;
const MEDIA_BUTTON_GAP: f32 = 16.;

/// The buttons in the corner of the video, with some room around their icons.
fn media_buttons(video: Bounds<Pixels>) -> Bounds<Pixels> {
    let extent = size(px(2. * MEDIA_BUTTON + MEDIA_BUTTON_GAP), px(MEDIA_BUTTON));
    let origin = point(
        video.right() - px(MEDIA_BUTTON_INSET) - extent.width,
        video.top() + px(MEDIA_BUTTON_INSET),
    );
    Bounds::new(origin, extent).dilate(px(8.))
}
