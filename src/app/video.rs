//! Native video viewport for the player page and fullscreen presentation.

use super::*;

impl Music {
    pub(super) fn fullscreen_video_overlay(&self, window: &Window) -> bool {
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};

            self.player_open
                && self.player_slide.is_none()
                && self.library.video
                && f32::from(window.viewport_size().width) >= MOBILE_BELOW
                && window.is_fullscreen()
                && HasWindowHandle::window_handle(window)
                    .is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = window;
            false
        }
    }

    /// Collects the bounds of the children of the element it is attached to: a dialog or
    /// menu that can sit over the video. X11 draws the video above the app, so the window
    /// cuts these out of it.
    pub(in crate::app) fn covers_video(
        &self,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let covers = self.player_page.video_covers.clone();
        move |bounds, _, _| covers.borrow_mut().extend(bounds)
    }

    /// The video surface. libmpv draws into its bounds through the transparent window.
    pub(in crate::app) fn video_viewport(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fullscreen = window.is_fullscreen();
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
        let mut viewport = div()
            .id("video-viewport")
            .group("video-viewport")
            .relative()
            .when(!ready, |viewport| viewport.bg(gpui::black()))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        hole.set(Some(bounds));
                        // The parts the stacked page has scrolled under the header or the
                        // player bar, which X11, drawing the video above the window, cuts out.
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
                                if view.overlay.is_none() {
                                    video.set_cutouts(
                                        &view.player_page.video_clip.borrow(),
                                        false,
                                        window,
                                    );
                                }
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
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                window.focus(&view.focus, cx);
                view.video_click = None;
                if thumb {
                    cx.stop_propagation();
                    view.set_sheet(false, cx);
                    return;
                }
                if event.click_count() == 2 {
                    view.toggle_video_fullscreen(window, cx);
                    return;
                }
                if event.click_count() != 1 {
                    return;
                }
                let active = view.active_id;
                let playback = view.playback;
                view.video_click = Some(cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(double_click_interval())
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        if view.player_open
                            && view.overlay.is_none()
                            && view.active_id == active
                            && view.playback == playback
                        {
                            view.toggle_play(cx);
                        }
                    });
                }));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, _| {
                    if event.click_count >= 2 {
                        view.video_click = None;
                    }
                }),
            );
        // On hover the web darkens the video's top quarter and shows its
        // controls as bare 24 px icons, 24 px in from the corner.
        if !thumb {
            viewport = viewport.child(
                div()
                    .absolute()
                    .inset_0()
                    .invisible()
                    .group_hover("video-viewport", |overlay| overlay.visible())
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(gpui::black().opacity(0.6), 0.),
                        linear_color_stop(gpui::black().opacity(0.), 0.25),
                    ))
                    .child(
                        div()
                            .id("video-fullscreen")
                            .keyboard_control(self.theme)
                            .absolute()
                            .top(px(24.))
                            .right(px(24.))
                            .size(px(24.))
                            .cursor_pointer()
                            .child(icon(
                                if fullscreen {
                                    "exit-fullscreen"
                                } else {
                                    "fullscreen"
                                },
                                24.,
                                gpui::white(),
                            ))
                            .hint(
                                if fullscreen {
                                    "Exit full screen"
                                } else {
                                    "Enter full screen"
                                },
                                self.theme,
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                cx.stop_propagation();
                                view.toggle_video_fullscreen(window, cx)
                            })),
                    ),
            );
        }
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

/// How long a click on the video waits to see whether it starts a double-click.
fn double_click_interval() -> Duration {
    // The user's setting, which AppKit counts double-clicks with.
    #[cfg(target_os = "macos")]
    {
        if let Ok(interval) =
            Duration::try_from_secs_f64(objc2_app_kit::NSEvent::doubleClickInterval())
        {
            return interval;
        }
    }
    // GPUI's Linux backends recognize double-clicks within 400 ms.
    Duration::from_millis(400)
}
