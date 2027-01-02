//! Native video viewport for the player page and fullscreen presentation.

use super::*;

pub(super) enum VideoError {
    Surface(String),
    Stream(u64),
}

impl VideoError {
    fn message(&self) -> &str {
        match self {
            Self::Surface(message) => message,
            Self::Stream(_) => "Couldn't load the video.",
        }
    }
}

#[derive(Default)]
pub(super) struct FullscreenControls {
    hide_at: Option<Instant>,
    wake: Option<Task<()>>,
}

const HIDE_AFTER: Duration = Duration::from_secs(2);
const DOUBLE_CLICK_LIMIT: Duration = Duration::from_secs(1);

impl FullscreenControls {
    fn reveal(&mut self, now: Instant) -> bool {
        let fading_or_hidden = self.hide_at.is_none_or(|at| now >= at);
        self.hide_at = Some(now + HIDE_AFTER);
        fading_or_hidden
    }

    fn opacity(&mut self, now: Instant, in_use: bool, overlay: bool) -> f32 {
        if in_use && self.hide_at.is_none_or(|at| now >= at) {
            // Sleep until the hold ends, then allow a fresh idle interval.
            self.hide_at = None;
            return 1.;
        }
        let hide_at = *self.hide_at.get_or_insert(now + HIDE_AFTER);
        if now < hide_at {
            return 1.;
        }
        if !overlay {
            return 0.;
        }
        let progress = now.duration_since(hide_at).as_secs_f32() / 0.3;
        if progress >= 1. {
            return 0.;
        }
        1. - cubic_bezier(0.2, 0., 0.6, 1., progress)
    }
}

impl Music {
    pub(super) fn reveal_fullscreen_controls(&mut self, cx: &mut Context<Self>) {
        if let Some(controls) = &mut self.fullscreen_controls
            && controls.reveal(Instant::now())
        {
            cx.notify();
        }
    }

    /// Let the picture fill the screen during playback. A move extends the deadline
    /// without starting a timer or redrawing the window on every pointer event.
    pub(super) fn fullscreen_controls_opacity(
        &mut self,
        fullscreen: bool,
        overlay: bool,
        bar_top: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> f32 {
        if !fullscreen
            || !matches!(self.playback, Playback::Loaded { paused: false, .. })
            || self.overlay.is_some()
            || window.is_a11y_active()
        {
            self.fullscreen_controls = None;
            return 1.;
        }
        let now = Instant::now();
        let controls = self.fullscreen_controls.get_or_insert_default();
        let in_use = (!self.player_page.pointer_out
            && window.is_window_hovered()
            && window.mouse_position().y >= px(bar_top - player_bar::SEEK_OVERHANG))
            || self.drag.is_some()
            || self
                .player_bar
                .read(cx)
                .holds_fullscreen_open(window, &self.focus);
        let opacity = controls.opacity(now, in_use, overlay);
        if let Some(hide_at) = controls.hide_at
            && now < hide_at
            && controls.wake.is_none()
        {
            let timer = cx.background_executor().timer(hide_at - now);
            controls.wake = Some(cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |view, cx| {
                    if let Some(controls) = &mut view.fullscreen_controls {
                        controls.wake = None;
                        cx.notify();
                    }
                });
            }));
        }
        if controls.hide_at.is_some_and(|at| now >= at) && opacity > 0. {
            window.request_animation_frame();
        }
        opacity
    }

    /// The bar can be translucent over artwork and over videos drawn below the app.
    /// X11 and Windows draw video on top and need an opaque cutout instead.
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
        {
            cfg!(target_os = "macos") || !self.library.video
        }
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

    /// Updates one cached view's video cutout slot and refreshes native cutouts if it changed.
    pub(in crate::app) fn set_video_cover_slot(
        &self,
        slot: VideoCoverSlot,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
    ) {
        let cell = &self.player_page.video_cover_slots[slot as usize];
        if cell.get() != bounds {
            cell.set(bounds);
            self.set_video_cutouts(window);
            if self
                .video
                .as_ref()
                .is_some_and(VideoAttachment::take_deferred_update)
            {
                window.request_animation_frame();
            }
        }
    }

    pub(in crate::app) fn clear_video_cover_slot(&self, slot: VideoCoverSlot, window: &Window) {
        let cell = &self.player_page.video_cover_slots[slot as usize];
        if cell.take().is_some() {
            self.set_video_cutouts(window);
        }
    }

    /// Measures its parent's bounds on prepaint and updates one cached-view cutout slot.
    pub(in crate::app) fn video_cover_slot_canvas(
        slot: VideoCoverSlot,
        music: WeakEntity<Self>,
    ) -> AnyElement {
        canvas(
            move |bounds, window, cx| {
                let _ = music.update(cx, |view, _| {
                    view.set_video_cover_slot(slot, Some(bounds), window);
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// Every region currently painted over the video, and whether a backdrop dims it.
    pub(in crate::app) fn active_video_cutouts(
        &self,
        window: &Window,
    ) -> (Vec<Bounds<Pixels>>, bool) {
        let page = &self.player_page;
        let (mut cutouts, dimmed) = page.video_covered.clone();
        // Cached parts of the window stay where their last frame drew them.
        cutouts.extend(page.video_clip.borrow().iter().copied());
        if page.media_buttons_shown {
            cutouts.extend(page.video_bounds.get().map(media_buttons));
        }
        let slots = &page.video_cover_slots;
        if self.player_bar_shown {
            cutouts.extend(slots[VideoCoverSlot::SeekPreview as usize].get());
        }
        if !self.is_player_fullscreen(window) && !(self.player_open && self.mobile_layout) {
            cutouts.extend(slots[VideoCoverSlot::SearchSuggestions as usize].get());
        }
        if self.toast.is_some()
            && !matches!(self.overlay_kind(), Some(Overlay::PlaylistPicker { .. }))
        {
            cutouts.extend(slots[VideoCoverSlot::Toast as usize].get());
        }
        if self.drag == Some(Drag::Queue) && self.player_page.press.is_none() {
            cutouts.extend(slots[VideoCoverSlot::DraggedRow as usize].get());
        }
        if matches!(self.overlay_kind(), Some(Overlay::CommentSort)) {
            cutouts.extend(slots[VideoCoverSlot::CommentSort as usize].get());
        }
        if self.player_open && self.mobile_layout {
            cutouts.extend(slots[VideoCoverSlot::MobileError as usize].get());
        }
        (cutouts, dimmed)
    }

    fn set_video_cutouts(&self, window: &Window) {
        let Some(video) = &self.video else { return };
        let (cutouts, dimmed) = self.active_video_cutouts(window);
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
        let thumb = self.media_in_sheet_bar(window);
        let media = media.group("player-media").relative().on_click(cx.listener(
            move |view, event: &ClickEvent, window, cx| {
                window.focus(&view.focus, cx);
                let clicked = view
                    .media_clicked
                    .take()
                    .is_some_and(|at| at.elapsed() < DOUBLE_CLICK_LIMIT);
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
                view.media_clicked = Some(Instant::now());
                let glyph = if view.playback.is_paused() {
                    "pause"
                } else {
                    "play"
                };
                view.player_page.pulse = Some((Instant::now(), glyph));
            },
        ));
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

    fn video_enabled(&self) -> bool {
        self.library.video
            && self.active_id.is_some()
            && self.playback != Playback::Stopped
            && self.video_error.is_none()
    }

    fn keep_video(&self, cx: &App) -> bool {
        // Wayland video sits below the opaque page. Keep it until the slide
        // settles so reversing the animation avoids a teardown and restart.
        let on_screen = if self.player_slide.is_some() {
            cx.compositor_name() == "Wayland"
        } else {
            self.player_open
        };
        on_screen && self.video_enabled()
    }

    pub(super) fn sync_video(&mut self, cx: &mut Context<Self>) -> bool {
        let on_screen = self.keep_video(cx);
        let Some(video) = &self.video else {
            return on_screen;
        };
        if on_screen {
            if self.video_release.take().is_some() {
                video.set_hidden(!self.window_visible);
            }
            return true;
        }
        if !self.video_enabled()
            || cx.compositor_name() != "Wayland"
            || video.status() != VideoStatus::Ready
        {
            self.video_release = None;
            video.detach();
            return false;
        }
        // Enabling the track again can make mpv discard its buffer and
        // stall even the audio. Skip drawing while a quick reopen is likely.
        if self.video_release.is_none() {
            video.set_hidden(true);
            let delay = cx.background_executor().timer(Duration::from_secs(1));
            self.video_release = Some(cx.spawn(async move |this, cx| {
                delay.await;
                let _ = this.update(cx, |view, cx| {
                    view.video_release = None;
                    if let Some(video) = &view.video {
                        video.detach();
                        cx.notify();
                    }
                });
            }));
        }
        false
    }

    /// A screen nobody touches stays on while it shows a playing video, as in browsers.
    pub(super) fn sync_screen_awake(&mut self, window: &Window, cx: &App) {
        let watching = self.window_visible
            && self.player_open
            && self.video_enabled()
            && !self.playback.is_paused();
        if watching != self.screen_awake.is_some() {
            self.screen_awake = watching.then(|| ScreenAwake::new(window, cx));
        }
    }

    /// The video surface. libmpv draws into its bounds, through the transparent window or
    /// over it.
    pub(in crate::app) fn video_viewport(
        &mut self,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let current = self.library.queue.current();
        let sliding = self.player_slide.is_some();
        // Above the raised mobile sheet the video is the bar's thumbnail, without controls.
        let thumb = self.media_in_sheet_bar(window);
        let native = self.player_open && self.keep_video(cx) && self.video.is_some();
        #[cfg(target_os = "linux")]
        let native = native && window.is_visible();
        let ready = native
            && !sliding
            && self
                .video
                .as_ref()
                .is_some_and(|video| video.status() == VideoStatus::Ready);
        let view = cx.entity().downgrade();
        let paint_view = view.clone();
        let hole = self.player_page.video_bounds.clone();
        let has_buttons = !thumb && !self.is_player_fullscreen(window);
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
                        // the player bar.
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
                                if !native || view.opening_mini.is_some() {
                                    return (false, false);
                                }
                                let Some(video) = &view.video else {
                                    return (false, false);
                                };
                                // Start once the video fits behind the window. Its
                                // final position commits with the transparent page.
                                if sliding
                                    && (video.status() != VideoStatus::Detached
                                        || bounds.bottom() > window.viewport_size().height)
                                {
                                    return (false, false);
                                }
                                if let Err(error) = video.attach(bounds, window) {
                                    view.video_error = Some(VideoError::Surface(error.to_string()));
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
                        (ready, window.insert_hitbox(bounds, HitboxBehavior::Normal))
                    },
                    move |bounds, (ready, hitbox), window, cx| {
                        // Cut the buttons out too, by the same test that shows them.
                        let shown = has_buttons && hitbox.is_hovered(window);
                        let _ = paint_view.update(cx, |view, _| {
                            if view.player_page.media_buttons_shown != shown {
                                view.player_page.media_buttons_shown = shown;
                                view.set_video_cutouts(window);
                            }
                        });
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
            // Leave the top right free for the mini player and fullscreen buttons.
            let compact = height < 160.;
            let error = self
                .video_error
                .as_ref()
                .map(|error| error.message().to_owned());
            let message = match &error {
                Some(_) if compact => None,
                Some(error) => Some(error.clone()),
                None if current.is_some() => Some("Press play to watch".into()),
                None => Some("Choose something to play".into()),
            };
            viewport = viewport.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .when(compact, |body| {
                        body.pt(px(MEDIA_BUTTON_INSET + MEDIA_BUTTON))
                            .px(px(6.))
                            .text_center()
                    })
                    .when(!compact, |body| body.gap(px(18.)).px(px(40.)))
                    .text_color(self.theme.muted)
                    .children(message)
                    .when_some(error, |body, error| {
                        body.child(
                            div()
                                .id("retry-video")
                                .role(Role::Button)
                                .when(compact, |button| button.hint(error.clone(), self.theme))
                                .aria_label("Retry video")
                                .aria_description(error.clone())
                                .keyboard_control(self.theme)
                                .px(px(16.))
                                .py(px(if compact { 6. } else { 10. }))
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

#[cfg(test)]
mod tests {
    use super::{FullscreenControls, HIDE_AFTER};
    use std::time::{Duration, Instant};

    #[test]
    fn moving_during_the_fullscreen_fade_restores_a_full_idle_interval() {
        let start = Instant::now();
        let mut controls = FullscreenControls {
            hide_at: Some(start + HIDE_AFTER),
            ..Default::default()
        };
        let moving = start + Duration::from_millis(2150);
        assert_eq!(controls.opacity(start + HIDE_AFTER, false, false), 0.);
        let faded = controls.opacity(moving, false, true);
        assert!(faded > 0. && faded < 1.);
        assert!(controls.reveal(moving));
        assert_eq!(
            controls.opacity(start + Duration::from_secs(4), false, true),
            1.
        );
        let idle = start + Duration::from_secs(5);
        assert_eq!(controls.opacity(idle, false, true), 0.);
        assert_eq!(
            controls.opacity(idle, true, true),
            1.,
            "Never hide controls in use"
        );
        assert_eq!(
            controls.opacity(idle + Duration::from_secs(5), false, true),
            1.,
            "Leaving a held control starts a fresh delay"
        );
        assert_eq!(
            controls.opacity(idle + Duration::from_secs(8), false, true),
            0.
        );
    }
}
