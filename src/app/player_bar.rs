//! Player entity and its progress, transport, track, and volume controls.

use super::dialogs::ToastAction;
use super::window::player_bar_height;
use super::*;
use crate::artwork::PinnedCover;
use crate::library::RadioShuffle;
use gpui::SharedString;

/// The seek slider's hit area extends this far above the player bar.
pub(super) const SEEK_OVERHANG: f32 = 15.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MobileBar {
    Collapsed,
    Sheet,
    Fullscreen,
}

/// Quantized seek-bar hover target: updates only when the preview label's pixel
/// anchor or displayed whole second changes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SeekHover {
    at: f32,
    pixel: i32,
    second: u64,
}

impl SeekHover {
    fn at(x: f32, left: f32, width: f32, duration: f64) -> Option<Self> {
        if !width.is_finite() || width <= 0. {
            return None;
        }
        let clamped_x = (x - left).clamp(0., width);
        let at = (clamped_x / width).clamp(0., 1.);
        // Matches seek_bar()'s clamped preview anchor so moves within the edge
        // margin only repaint when the displayed second changes.
        let pixel = clamped_x.clamp(30., (width - 30.).max(30.)).round() as i32;
        let second = if duration.is_finite() && duration > 0. {
            elapsed_seconds(f64::from(at) * duration) as u64
        } else {
            0
        };
        Some(Self { at, pixel, second })
    }

    fn bucket(self) -> (i32, u64) {
        (self.pixel, self.second)
    }
}

pub(super) struct PlayerBar {
    music: WeakEntity<Music>,
    _subscription: Subscription,
    pub(super) controls_expanded: bool,
    controls_focus: FocusHandle,
    /// Where the pointer rests on the seek bar, quantized to visual changes.
    seek_hover: Option<SeekHover>,
    pub(super) seek: SliderStop,
    pub(super) volume: SliderStop,
    pub(super) volume_hovered: bool,
    pub(super) volume_level_visible: bool,
    volume_fade: VolumeFade,
    #[cfg(test)]
    pub(super) renders: usize,
}

/// The volume slider fading in or out as the pointer enters or leaves the volume control,
/// with the web's `transition: opacity 0.2s`.
struct VolumeFade {
    start: Instant,
    from: f32,
    to: f32,
}

impl VolumeFade {
    const DURATION: Duration = Duration::from_millis(200);

    fn progress(&self) -> f32 {
        if self.from == self.to {
            return 1.;
        }
        (self.start.elapsed().as_secs_f32() / Self::DURATION.as_secs_f32()).min(1.)
    }

    fn opacity(&self) -> f32 {
        // CSS's default `ease`.
        self.from + (self.to - self.from) * cubic_bezier(0.25, 0.1, 0.25, 1., self.progress())
    }

    /// Head for `to` from wherever the fade is now, as a CSS transition does.
    fn retarget(&mut self, to: f32) {
        *self = Self {
            start: Instant::now(),
            from: self.opacity(),
            to,
        };
    }
}

/// A player bar slider's Tab stop, which the web puts before Previous for the seek bar
/// and before Mute for the volume slider.
#[derive(Clone)]
pub(super) struct SliderStop {
    pub(super) handle: FocusHandle,
    pub(super) focus: SliderFocus,
}

impl SliderStop {
    fn new(cx: &Context<PlayerBar>) -> Self {
        Self {
            handle: cx.focus_handle().tab_index(0).tab_stop(true),
            focus: SliderFocus::None,
        }
    }

    /// Notes how focus arrived, since a key pressed after a click must not show the ring.
    fn refresh(&mut self, window: &Window) {
        self.focus = match (self.handle.is_focused(window), self.focus) {
            (false, _) => SliderFocus::None,
            (true, SliderFocus::None) if window.last_input_was_keyboard() => SliderFocus::Keyboard,
            (true, SliderFocus::None) => SliderFocus::Pointer,
            (true, held) => held,
        };
    }
}

impl PlayerBar {
    pub(super) fn seek_stop(&mut self, window: &Window) -> SliderStop {
        self.seek.refresh(window);
        self.seek.clone()
    }

    pub(super) fn holds_fullscreen_open(&self, window: &Window, root: &FocusHandle) -> bool {
        if self.controls_expanded && window.viewport_size().width < px(COMPACT_BELOW) {
            return true;
        }
        // Space after a mouse seek changes the input mode, but the slider still has
        // pointer focus. Only keyboard navigation should pin the bar to the screen.
        window.last_input_was_keyboard()
            && !root.is_focused(window)
            && ![&self.seek, &self.volume].into_iter().any(|slider| {
                slider.focus == SliderFocus::Pointer && slider.handle.is_focused(window)
            })
    }

    #[cfg(all(test, unix))]
    pub(super) fn has_seek_hover(&self) -> bool {
        self.seek_hover.is_some()
    }

    pub(super) fn reset_transient_state(&mut self) {
        self.controls_expanded = false;
        self.seek_hover = None;
        self.volume_hovered = false;
        self.volume_fade = VolumeFade {
            start: Instant::now(),
            from: 0.,
            to: 0.,
        };
    }

    pub(super) fn new(music: Entity<Music>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&music, |_, _, cx| cx.notify());
        Self {
            music: music.downgrade(),
            _subscription: subscription,
            controls_expanded: false,
            controls_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            seek_hover: None,
            seek: SliderStop::new(cx),
            volume: SliderStop::new(cx),
            volume_hovered: false,
            volume_level_visible: false,
            volume_fade: VolumeFade {
                start: Instant::now(),
                from: 0.,
                to: 0.,
            },
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for PlayerBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let width = f32::from(window.viewport_size().width);
        if width < MOBILE_BELOW {
            self.seek_hover = None;
        }
        if width >= COMPACT_BELOW {
            self.controls_expanded = false;
        }
        let expanded = self.controls_expanded && width < COMPACT_BELOW;
        if width < COMPACT_BELOW && !expanded {
            self.volume_hovered = false;
        }
        let focus = self.controls_focus.clone();
        let hover = self.seek_hover.map(|hover| hover.at);
        self.volume.refresh(window);
        // Like the web's, the volume slider stays shown while it has focus.
        let shown = if self.volume_hovered || self.volume.focus != SliderFocus::None {
            1.
        } else {
            0.
        };
        if self.volume_fade.to != shown {
            self.volume_fade.retarget(shown);
        }
        if self.volume_fade.progress() < 1. {
            window.request_animation_frame();
        }
        let sliders = Sliders {
            seek: self.seek_stop(window),
            volume: self.volume.clone(),
            volume_opacity: self.volume_fade.opacity(),
        };
        self.volume_level_visible =
            expanded || shown > 0. || sliders.volume_opacity > 0. || window.is_a11y_active();
        self.music
            .update(cx, |music, cx| {
                music.player_bar(window, expanded, focus, hover, sliders, cx)
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct Sliders {
    seek: SliderStop,
    volume: SliderStop,
    /// How far the volume slider has faded in.
    volume_opacity: f32,
}

/// The web's slider keys: the arrows and Page Up and Page Down step by one, Home and
/// End jump to either end. A key with a modifier is left to the page's shortcuts.
enum SliderKey {
    Step(f64),
    Start,
    End,
}

impl SliderKey {
    fn parse(event: &KeyDownEvent) -> Option<Self> {
        if event.keystroke.modifiers.modified() {
            return None;
        }
        Some(match event.keystroke.key.as_str() {
            "right" | "up" | "pageup" => Self::Step(1.),
            "left" | "down" | "pagedown" => Self::Step(-1.),
            "home" => Self::Start,
            "end" => Self::End,
            _ => return None,
        })
    }
}

/// A bar button that keeps its click from also toggling the player page.
pub(super) fn control(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    theme: Theme,
    cx: &mut Context<Music>,
    action: impl Fn(&mut Music, &mut Window, &mut Context<Music>) + 'static,
) -> Stateful<Div> {
    tinted_control(id, name, label, theme.text, theme, cx, action)
}

/// A thumb in the bar, which the web draws as a button shape without a tooltip.
fn thumb_control(
    id: &'static str,
    name: &'static str,
    theme: Theme,
    cx: &mut Context<Music>,
    action: impl Fn(&mut Music, &mut Window, &mut Context<Music>) + 'static,
) -> Stateful<Div> {
    shape_button(id, icon(name, 24., theme.text), hover_fill(), theme)
        .size(px(36.))
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            action(view, window, cx);
        }))
}

pub(super) fn transport_control(
    name: &'static str,
    label: &'static str,
    available: bool,
    theme: Theme,
    cx: &mut Context<Music>,
    action: fn(&mut Music, &mut Context<Music>),
) -> Stateful<Div> {
    if available {
        return control(name, name, label, theme, cx, move |view, _, cx| {
            action(view, cx)
        });
    }
    div()
        .id(name)
        .size(px(36.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::Arrow)
        .child(icon(name, 24., theme.muted))
        .on_click(|_, _, cx| cx.stop_propagation())
}

/// The web draws the volume, repeat and shuffle buttons grey until they are active.
const INACTIVE: u32 = 0x909090;
/// Every player bar button, the play button included, hovers with this white circle on the web.
pub(super) fn hover_fill() -> Hsla {
    gpui::white().opacity(0.2)
}
/// Below this window width the web folds volume, repeat and shuffle behind one button.
const COMPACT_BELOW: f32 = 1150.;
/// Below this window width the web hides time, art and thumbs and shrinks both bar sides.
const NARROW_BELOW: f32 = 936.;

fn side_width(width: f32, captions_width: f32) -> f32 {
    if width < NARROW_BELOW {
        148.
    } else if width < COMPACT_BELOW {
        241.
    } else {
        // The web's 280, and room for the mini player's button.
        328. + captions_width
    }
}

fn tinted_control(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    color: impl Into<Hsla>,
    theme: Theme,
    cx: &mut Context<Music>,
    action: impl Fn(&mut Music, &mut Window, &mut Context<Music>) + 'static,
) -> Stateful<Div> {
    tinted_button_with_hover(id, name, label, color, hover_fill(), theme)
        .size(px(36.))
        .on_click(cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            action(view, window, cx);
        }))
}

/// The bar's second line and the artist and album links in it. Once the
/// watch response for the current song loads, its byline shows as the web
/// shows it: "Artist • Album • Year" for a song, "Artist • 1.1B views •
/// 8.8M likes" for a video. Until then, and for a queue restored at launch,
/// the line is built from the queued track, whose search or chart row can
/// omit the album.
fn track_byline(track: &Track, issued: Option<&Track>) -> Vec<crate::catalog::CreditRun> {
    if let Some(watch) = issued.filter(|t| t.details.byline.is_some()) {
        return watch.visible_runs();
    }
    let album = track.album.as_deref().or_else(|| issued?.album.as_deref());
    let year = issued.and_then(|t| t.details.year.as_deref());
    let source = issued.unwrap_or(track);
    crate::catalog::CreditRun::join(
        track.artist_runs(),
        [
            album.map(|title| source.album_run(title)),
            year.map(|y| crate::catalog::CreditRun::Plain(y.into())),
        ],
    )
}

impl Music {
    fn player_bar_song(&self) -> Option<&Track> {
        if self.library.video {
            return None;
        }
        let current = self.library.queue.current()?;
        self.media_pair.as_ref()?.target(&current.id, false)
    }

    /// The cover to show and whether it is a 16:9 video frame.
    fn player_bar_thumbnail(&self) -> (Option<&str>, bool) {
        if let Some(song) = self.player_bar_song() {
            return (song.thumbnail.as_deref(), false);
        }
        let Some(current) = self.library.queue.current() else {
            return (None, false);
        };
        let issued = self
            .current_watch()
            .and_then(|watch| watch.current.as_ref());
        let queued = current.thumbnail.as_deref();
        if let Some(video) = issued.filter(|track| track.details.wide_thumbnail) {
            return (video.thumbnail.as_deref().or(queued), true);
        }
        (
            queued.or_else(|| issued?.thumbnail.as_deref()),
            current.details.wide_thumbnail,
        )
    }

    pub(in crate::app) fn matches_player_bar_artwork(&self, url: &str) -> bool {
        self.player_bar_thumbnail().0 == Some(url)
    }

    /// The playing song's artists: the mobile bar and page keep only that part of the
    /// byline, dropping the album and year, as the web does.
    pub(in crate::app) fn current_artists(&self) -> String {
        let Some(track) = self.library.queue.current() else {
            return String::new();
        };
        let issued = self
            .current_watch()
            .and_then(|watch| watch.current.as_ref());
        let byline: String = track_byline(track, issued)
            .iter()
            .map(crate::catalog::CreditRun::label)
            .collect();
        byline.split(" • ").next().unwrap_or_default().to_owned()
    }

    pub(in crate::app) fn collection_playback(&self) -> Option<&queue_source::CollectionPlayback> {
        match self.pending_playback_query() {
            Some(PlaybackQuery::Collection(collection)) => Some(collection),
            None
            | Some(PlaybackQuery::Watch {
                mode: WatchMode::Details,
                ..
            }) => self.library.queue.collection.as_ref(),
            Some(_) => None,
        }
    }

    pub(in crate::app) fn shuffle_state(&self) -> Option<bool> {
        if let Some(collection) = self.collection_playback() {
            return Some(collection.order == PlaybackOrder::Shuffled);
        }
        match &self.library.queue.radio_shuffle {
            Some(RadioShuffle::Autoplay(shuffled)) => Some(*shuffled),
            Some(RadioShuffle::Issued(shuffle)) => {
                if let Some(PlaybackQuery::Playlist(target)) = self.pending_playback_query() {
                    if Arc::ptr_eq(target, &shuffle.actions.shuffle) {
                        return Some(true);
                    }
                    if Arc::ptr_eq(target, &shuffle.actions.play) {
                        return Some(false);
                    }
                }
                Some(shuffle.shuffled)
            }
            None => None,
        }
    }

    pub(in crate::app) fn shuffle_queue(&mut self, cx: &mut Context<Self>) {
        self.cancel_queue_drag();
        if let Some(collection) = self.collection_playback() {
            // The web reloads the queue in the new order but stays on the current page.
            self.start_queue_with_pause(PlaybackQuery::Collection(collection.toggled()), false, cx);
            return;
        }
        if let Some(RadioShuffle::Issued(shuffle)) = &self.library.queue.radio_shuffle {
            let target = if self.shuffle_state().unwrap_or(false) {
                &shuffle.actions.play
            } else {
                &shuffle.actions.shuffle
            };
            self.start_queue_with_pause(PlaybackQuery::Playlist(target.clone()), false, cx);
            return;
        }
        if self.replacing_queue() {
            return;
        }
        let queue = &mut self.library.queue;
        let upcoming = queue.incomplete
            || queue
                .index
                .is_some_and(|index| index + 1 < queue.tracks.len());
        if !upcoming {
            if let Some(RadioShuffle::Autoplay(shuffled)) = &mut queue.radio_shuffle {
                *shuffled = !*shuffled;
                self.notify_playback(cx);
            }
            return;
        }
        let undo = (!queue.incomplete).then(|| ToastAction::RestoreOrder {
            earlier: queue.tracks.clone(),
            radio_shuffle: queue.radio_shuffle.clone(),
        });
        queue.radio_shuffle = None;
        let session = self.account.as_ref().map(|account| &account.session);
        match self.queue_source.shuffle(&mut self.library.queue, session) {
            Ok(()) => match undo {
                Some(undo) => self.show_action_toast("Upcoming songs shuffled", undo, cx),
                None => self.show_toast("Upcoming songs shuffled", cx),
            },
            Err(error) => self.error = Some(error),
        }
        self.save_shuffle_after(crate::library::INPUT_SAVE_DELAY, cx);
        self.notify_playback(cx);
    }

    pub(in crate::app) fn toggle_captions(&mut self, cx: &mut Context<Self>) {
        self.library.captions = !self.library.captions;
        let captions = self.library.captions;
        self.player_command(|player| player.set_captions(captions));
        self.save_preferences();
        self.notify_playback(cx);
    }

    /// The web shows its CC button only for a video with caption tracks.
    pub(in crate::app) fn has_captions(&self) -> bool {
        self.library.video && self.captions_track.is_some() && self.captions_track == self.active_id
    }

    pub(in crate::app) fn has_caption_choices(&self) -> bool {
        self.has_captions() && self.caption_tracks.len() > 1
    }

    pub(in crate::app) fn set_caption_language(
        &mut self,
        language: Option<crate::player::CaptionPreference>,
        label: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.library.caption_language = language.clone();
        // Set the language before enabling captions so mpv never starts loading
        // the default track first and racing against the chosen track.
        self.player_command(|player| player.set_caption_language(language));
        if !self.library.captions {
            self.library.captions = true;
            self.player_command(|player| player.set_captions(true));
        }
        self.save_preferences();
        if let Some(label) = label {
            self.show_toast(format!("Captions: {label}"), cx);
        } else {
            self.show_toast("Captions: Automatic", cx);
        }
        self.notify_playback(cx);
    }

    pub(in crate::app) fn wants_captions(&self, track_id: u64) -> bool {
        self.active_id == Some(track_id) && self.library.captions && self.has_captions()
    }

    pub(in crate::app) fn seek_slider(
        &self,
        id: &'static str,
        stop: &SliderStop,
        position: f64,
        duration: f64,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let seek_focus = stop.handle.clone();
        div()
            .id(id)
            .track_focus(&stop.handle)
            .touch_drag()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    // A click focuses the slider on the web too, so the arrows then step it.
                    window.focus(&seek_focus, cx);
                    view.start_seek_drag(event.position, cx);
                }),
            )
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let Some(key) = SliderKey::parse(event) else {
                    return;
                };
                cx.stop_propagation();
                view.seek_key(key, cx);
            }))
            .role(Role::Slider)
            .aria_label("Seek")
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(duration)
            .aria_numeric_value(position)
            .when(window.is_a11y_active(), |slider| {
                slider.aria_value(if self.plays_live() {
                    "Live".to_owned()
                } else {
                    format!(
                        "{} of {}",
                        clock(elapsed_seconds(position)),
                        clock(duration)
                    )
                })
            })
            .on_a11y_action(
                AccessibleAction::Increment,
                assistive_press(cx, |view, _, cx| view.seek_key(SliderKey::Step(1.), cx)),
            )
            .on_a11y_action(
                AccessibleAction::Decrement,
                assistive_press(cx, |view, _, cx| view.seek_key(SliderKey::Step(-1.), cx)),
            )
    }

    fn seek_key(&mut self, key: SliderKey, cx: &mut Context<Self>) {
        let duration = self.seek_duration();
        match key {
            SliderKey::Step(seconds) => self.seek_by(seconds, cx),
            SliderKey::Start => self.seek_current(0., cx),
            // Like a drag or a step, End needs the song's length, or it would restart the song.
            SliderKey::End if duration > 0. => self.seek_current(duration, cx),
            SliderKey::End => {}
        }
    }

    fn volume_key(&mut self, key: SliderKey, cx: &mut Context<Self>) {
        // A muted slider sits at zero, and the keys step from there.
        let volume = match key {
            SliderKey::Step(step) => self.library.effective_volume() + step,
            SliderKey::Start => 0.,
            SliderKey::End => 100.,
        };
        self.set_volume(volume, cx);
    }

    pub(in crate::app) fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let previous = self.library.effective_volume();
        if previous == 0. {
            self.library.muted = false;
            if self.library.volume == 0. {
                // YouTube Music unmutes to 20% when the slider was at zero.
                self.library.volume = 20.;
            }
        } else {
            self.library.muted = true;
        }
        self.apply_volume_change(previous, cx);
        self.save_preferences();
    }

    pub(in crate::app) fn player_bar(
        &mut self,
        window: &Window,
        expanded: bool,
        controls_focus: FocusHandle,
        seek_hover: Option<f32>,
        sliders: Sliders,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = f32::from(window.viewport_size().width);
        self.volume_bounds.set(Bounds::default());
        let fullscreen = self.is_player_fullscreen(window);
        if width < MOBILE_BELOW {
            self.clear_video_cover_slot(VideoCoverSlot::SeekPreview, window);
            let bar = if fullscreen {
                MobileBar::Fullscreen
            } else {
                MobileBar::Collapsed
            };
            return self.mobile_player_bar(bar, cx);
        }
        let fullscreen_overlay = self.fullscreen_video_overlay(window);
        let height = player_bar_height(width, fullscreen_overlay);
        let folded = width < COMPACT_BELOW && !expanded;
        let narrow = width < NARROW_BELOW;
        let theme = self.theme;
        self.rating_bounds.set(Bounds::default());
        let captions = self.has_captions();
        let side = side_width(width, if captions { 48. } else { 0. });
        let seek_position = self.seek_drag_position();
        // A drag previews its time above the bar; the time beside the
        // controls keeps showing where playback is, as on the web.
        let position = self.seek_position();
        let transport = self.transport();
        let progress = transport.fraction(seek_position.unwrap_or(position));
        let buffered = transport.fraction(
            self.buffered
                .filter(|(id, _)| Some(*id) == self.active_id)
                .map_or(0., |(_, seconds)| seconds),
        );
        let chapters = self
            .library
            .queue
            .current()
            .and_then(|track| track.details.episode.as_deref())
            .map(|episode| episode.chapters.as_slice())
            .unwrap_or(&[]);
        let chapter_marks = chapter_marks(chapters, transport.duration);
        // As on the web, the time shows only while the pointer is on the bar, even mid-drag.
        let preview = seek_hover.filter(|_| transport.duration > 0.).map(|at| {
            let seconds = elapsed_seconds(f64::from(at) * transport.duration);
            SeekPreview {
                at,
                label: seek_label(at, transport.duration),
                chapter: chapter_at(chapters, seconds).map(str::to_owned),
                music: cx.weak_entity(),
            }
        });
        if preview.is_none() {
            self.clear_video_cover_slot(VideoCoverSlot::SeekPreview, window);
        }
        let playing = transport.status == media_controls::PlaybackStatus::Playing;
        let previous = transport_control(
            "previous",
            "Previous",
            transport.can_go_previous,
            theme,
            cx,
            Music::previous,
        );
        let next = transport_control(
            "next",
            "Next",
            transport.can_go_next,
            theme,
            cx,
            Music::skip_next,
        );
        // Sized to its content and centered, so the rating buttons follow the title as on the web.
        let mut details = div().min_w_0().max_w_full().flex().items_center();
        if !narrow {
            let (url, wide) = self.player_bar_thumbnail();
            let url = url.map(str::to_owned);
            // A video's frame keeps its 16:9 shape, 71 × 40 on the web.
            let width = if wide { 40. * 16. / 9. } else { 40. };
            let bounds = size(px(width), px(40.));
            let image = self
                .artwork
                .get_pinned(PinnedCover::Player, url.as_deref(), bounds);
            details = details.child(self.cover_art(image, bounds, 2.));
        }
        if let Some(track) = self.library.queue.current_shared() {
            let mut explicit = false;
            let runs = match self.playback {
                Playback::Loading { .. } => {
                    vec![crate::catalog::CreditRun::Plain("Loading track…".into())]
                }
                Playback::Loaded {
                    paused: false,
                    buffering: true,
                } => vec![crate::catalog::CreditRun::Plain("Buffering…".into())],
                _ => {
                    let issued = self
                        .current_watch()
                        .and_then(|watch| watch.current.as_ref());
                    explicit = track.details.explicit || issued.is_some_and(|t| t.details.explicit);
                    self.player_bar_song().map_or_else(
                        || track_byline(track, issued),
                        |song| track_byline(song, Some(song)),
                    )
                }
            };
            let byline: String = runs.iter().map(crate::catalog::CreditRun::label).collect();
            let subtitle = self.linked_text(runs, cx);
            // music.youtube.com switches the bar text to 16 px at its large breakpoint.
            let text_size = if width >= 1364. { 16. } else { 14. };
            details = details
                .child(
                    div()
                        .ml(px(16.))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_size(px(text_size))
                        .line_height(px(text_size * 1.2))
                        .child(full_text(
                            div()
                                .id("title")
                                .one_line()
                                .font_weight(FontWeight::MEDIUM)
                                .child(ClampedText::single_line(left_to_right(
                                    track.title.clone(),
                                ))),
                            track.title.clone(),
                            self.theme,
                        ))
                        .child(full_text(
                            div()
                                .id("byline")
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_color(gpui::white().opacity(0.7))
                                .when(explicit, |line| {
                                    line.child(
                                        icon("explicit", 16., rgb(INACTIVE).into()).flex_shrink_0(),
                                    )
                                })
                                .child(div().min_w_0().one_line().child(subtitle)),
                            byline,
                            self.theme,
                        )),
                )
                .child(
                    div()
                        .ml(px(8.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        // The web gives the rating and menu buttons here an empty title: no tooltip.
                        .when(!narrow, |d| {
                            let like_track = track.clone();
                            let liked = self.is_liked(track);
                            let disliked = is_disliked(&self.ratings, track);
                            let ratings = self.rating_bounds.clone();
                            d.child(
                                div()
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .child(
                                        canvas(
                                            move |rect, _, _| ratings.set(rect),
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .child(
                                        thumb_control(
                                            "like-current",
                                            if liked { "thumb-up-filled" } else { "thumb-up" },
                                            theme,
                                            cx,
                                            move |view, _, cx| view.toggle_like(&like_track, cx),
                                        )
                                        .aria_label("Like")
                                        .aria_toggled(liked.into()),
                                    )
                                    .child(
                                        thumb_control(
                                            "dislike-current",
                                            if disliked {
                                                "thumb-down-filled"
                                            } else {
                                                "thumb-down"
                                            },
                                            theme,
                                            cx,
                                            |view, window, cx| view.dislike_playing(window, cx),
                                        )
                                        .aria_label("Dislike")
                                        .aria_toggled(disliked.into()),
                                    ),
                            )
                        })
                        .child(
                            self.menu_trigger(
                                "current-song-menu",
                                hover_fill(),
                                cx,
                                // As on the web, the playing song can be removed from the queue.
                                |view, window, cx| view.open_player_menu(window, cx),
                            )
                            .size(px(36.))
                            .ml(px(13.))
                            .mr(px(16.)),
                        ),
                );
        }
        let seek_bounds = self.seek_bounds.clone();
        div()
            .id("player-bar")
            .group("player-bar")
            .h(px(height))
            .flex_shrink_0()
            .relative()
            .when(fullscreen, |bar| bar.occlude())
            .when(!fullscreen_overlay, |bar| bar.bg(theme.panel))
            .cursor_pointer()
            .on_click(cx.listener(|view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.toggle_player_page(cx);
            }))
            .child(
                self.seek_slider(
                    "seek-track",
                    &sliders.seek,
                    position,
                    transport.duration,
                    window,
                    cx,
                )
                .absolute()
                .top(px(-SEEK_OVERHANG))
                .left_0()
                .right_0()
                .h(px(32.))
                // Like the web's slider, the strip above the bar takes hover from the page under it.
                .occlude()
                .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                    let bounds = view.seek_bounds.get();
                    let next = SeekHover::at(
                        f32::from(event.position.x),
                        f32::from(bounds.left()),
                        f32::from(bounds.size.width),
                        view.seek_duration(),
                    );
                    view.player_bar.update(cx, |bar, cx| {
                        if bar.seek_hover.map(SeekHover::bucket) != next.map(SeekHover::bucket) {
                            bar.seek_hover = next;
                            cx.notify();
                        }
                    });
                }))
                .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                    if !hovered {
                        view.player_bar.update(cx, |bar, cx| {
                            if bar.seek_hover.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                }))
                .child(seek_bar(
                    SeekTrack {
                        ratio: progress,
                        buffered,
                        chapter_marks: &chapter_marks,
                    },
                    preview,
                    seek_bounds,
                    seek_position.is_some(),
                    sliders.seek.focus,
                    theme,
                )),
            )
            .child(
                div()
                    .size_full()
                    .pr(px(16.))
                    .flex()
                    .items_center()
                    .child({
                        // An hour-long track's time needs more than the web's
                        // width, so it widens the controls instead of covering the artwork.
                        let controls = div()
                            .min_w(px(side))
                            .pl(px(if narrow { 4. } else { 8. }))
                            .pr(px(if narrow { 8. } else { 16. }))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(if narrow { 8. } else { 12. }));
                        #[cfg(all(test, unix))]
                        let controls = native_tests::layout::observe_bar_time(controls);
                        controls
                            .child(previous)
                            .child(
                                div()
                                    .id("play-pause")
                                    .role(Role::Button)
                                    .icon_keyboard_control()
                                    .size(px(52.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .hover(|d| d.bg(hover_fill()))
                                    .hint(if playing { "Pause" } else { "Play" }, theme)
                                    .child(icon(
                                        if playing { "pause" } else { "play" },
                                        40.,
                                        theme.text,
                                    ))
                                    .child(PressFeedback::default())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.toggle_play(cx);
                                    })),
                            )
                            .child(next)
                            .when(!narrow, |d| {
                                let speed = self.playback_speed();
                                let custom_speed =
                                    !transport.live && speed != PlaybackSpeed::default();
                                d.child(if transport.live {
                                    div().ml(px(8.)).text_size(px(14.)).child("Live")
                                } else {
                                    div().text_size(px(12.)).text_color(rgb(0xaaaaaa)).child(
                                        format!(
                                            "{} / {}",
                                            clock(elapsed_seconds(position)),
                                            clock(transport.duration)
                                        ),
                                    )
                                })
                                .when(custom_speed, |d| {
                                    let speed_label = format!("{}×", f64::from(speed));
                                    d.child(
                                        div()
                                            .id("playback-speed-indicator")
                                            .role(Role::Button)
                                            .aria_label(format!(
                                                "Playback speed {speed_label}, reset to 1×"
                                            ))
                                            .icon_keyboard_control()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .cursor_pointer()
                                            .hover(|d| d.bg(hover_fill()))
                                            .hint("Reset speed to 1×", theme)
                                            .child(speed_label)
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                cx.stop_propagation();
                                                view.reset_playback_speed(cx);
                                            })),
                                    )
                                })
                                .when(
                                    self.sleep_choice()
                                        != crate::app::playback::sleep::SleepChoice::Off,
                                    |d| {
                                        let label = self.sleep_label();
                                        d.child(
                                            div()
                                                .id("sleep-timer-indicator")
                                                .role(Role::Button)
                                                .aria_label(format!("Sleep timer: {label}"))
                                                .icon_keyboard_control()
                                                .px(px(6.))
                                                .py(px(2.))
                                                .rounded(px(4.))
                                                .flex()
                                                .items_center()
                                                .gap(px(4.))
                                                .text_size(px(12.))
                                                .text_color(rgb(0xaaaaaa))
                                                .cursor_pointer()
                                                .hover(|d| {
                                                    d.bg(hover_fill()).text_color(theme.text)
                                                })
                                                .hint("Sleep timer", theme)
                                                .child(icon(
                                                    "menu-sleep",
                                                    14.,
                                                    rgb(0xaaaaaa).into(),
                                                ))
                                                .child(label)
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    cx.stop_propagation();
                                                    view.open_overlay(
                                                        Overlay::Settings,
                                                        window,
                                                        cx,
                                                    );
                                                    view.settings_section =
                                                        SettingsSection::Playback;
                                                    view.settings_listed = false;
                                                })),
                                        )
                                    },
                                )
                            })
                    })
                    .child(div().flex_1().min_w_0().flex().justify_center().child({
                        #[cfg(all(test, unix))]
                        let details = native_tests::layout::observe_bar_art(details);
                        details
                    }))
                    .child(
                        div()
                            .min_w(px(side))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(12.))
                            .on_key_down(cx.listener(
                                move |view, event: &KeyDownEvent, window, cx| {
                                    if expanded
                                        && event.keystroke.key == "escape"
                                        && view.drag != Some(Drag::Volume)
                                    {
                                        view.player_bar.update(cx, |bar, cx| {
                                            bar.controls_expanded = false;
                                            bar.volume_hovered = false;
                                            window.focus(&bar.controls_focus, cx);
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .when(width >= COMPACT_BELOW, |group| {
                                group.child(self.player_controls(false, &sliders, cx))
                            })
                            .when(folded && captions, |group| {
                                group.child(
                                    self.caption_control(cx)
                                        .when(!narrow, |button| button.mr(px(4.))),
                                )
                            })
                            .when(folded, |group| {
                                group.child(
                                    tinted_control(
                                        "more-player-controls",
                                        "player-controls",
                                        "More player controls",
                                        rgb(INACTIVE),
                                        theme,
                                        cx,
                                        |view, window, cx| {
                                            view.player_bar.update(cx, |bar, cx| {
                                                bar.controls_expanded = true;
                                                window.focus(&bar.volume.handle, cx);
                                                cx.notify();
                                            });
                                        },
                                    )
                                    .track_focus(&controls_focus),
                                )
                            })
                            .when(expanded, |group| {
                                group.child(
                                    self.player_controls(true, &sliders, cx)
                                        .id("expanded-player-controls")
                                        .on_click(|_, _, cx| cx.stop_propagation()),
                                )
                            })
                            .when(!narrow, |group| {
                                group.child(control(
                                    "mini-player",
                                    "mini-player",
                                    "Mini player",
                                    theme,
                                    cx,
                                    |_, _, cx| mini_player::toggle(cx.entity(), cx),
                                ))
                            })
                            .child(
                                icon_button(
                                    "player-page-toggle",
                                    if fullscreen {
                                        icon("exit-fullscreen", 24., theme.text)
                                    } else {
                                        icon("collapse", 24., theme.text).with_transformation(
                                            Transformation::rotate(radians(
                                                std::f32::consts::PI * self.toggle_turn(window),
                                            )),
                                        )
                                    },
                                    hover_fill(),
                                    theme,
                                )
                                .size(px(36.))
                                .hint(
                                    if fullscreen {
                                        "Exit full screen"
                                    } else if self.player_open {
                                        "Close player page"
                                    } else {
                                        "Open player page"
                                    },
                                    theme,
                                )
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    window.focus(&view.focus, cx);
                                    if fullscreen {
                                        view.toggle_video_fullscreen(window, cx);
                                    } else {
                                        view.toggle_player_page(cx);
                                    }
                                }))
                                .ml(px(-4.)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The current song's art, filling a square.
    pub(super) fn square_art(&mut self, edge: f32) -> Option<Img> {
        let (url, wide) = self.player_bar_thumbnail();
        let url = url.map(str::to_owned);
        let image = self.artwork.get_pinned(
            PinnedCover::Player,
            url.as_deref(),
            size(px(edge), px(edge)),
        )?;
        // A video's frame keeps its shape inside the square, as the web's video does.
        Some(img(image).size_full().object_fit(if wide {
            ObjectFit::Contain
        } else {
            ObjectFit::Cover
        }))
    }

    /// The second line where there is no room for a full byline.
    pub(super) fn status_or_artists(&self) -> String {
        match self.playback {
            Playback::Loading { .. } => "Loading track…".to_owned(),
            Playback::Loaded {
                paused: false,
                buffering: true,
            } => "Buffering…".to_owned(),
            _ => self
                .player_bar_song()
                .map_or_else(|| self.current_artists(), |song| song.artist.clone()),
        }
    }

    /// The web's bar below 616px: the art, title and artist, CC when available, Play, Next and a
    /// 1px progress line along the top. The whole bar opens the player page.
    ///
    /// Over the tabs sheet the art shrinks into the bar. In full screen its slot exits
    /// full screen and leaves the player page as the listener had it.
    pub(in crate::app) fn mobile_player_bar(
        &mut self,
        mode: MobileBar,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sheet = mode == MobileBar::Sheet;
        let fullscreen = mode == MobileBar::Fullscreen;
        let theme = self.theme;
        let transport = self.transport();
        let playing = transport.status == media_controls::PlaybackStatus::Playing;
        let progress = transport.fraction(self.seek_position());
        let buffered = transport.fraction(
            self.buffered
                .filter(|(id, _)| Some(*id) == self.active_id)
                .map_or(0., |(_, seconds)| seconds),
        );
        let byline = self.status_or_artists();
        let title = self
            .library
            .queue
            .current()
            .map(|track| track.title.clone())
            .unwrap_or_default();
        let line = |fill: Hsla, width: f32| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(width))
                .bg(fill)
        };
        let activate = cx.listener(move |view, _, window, cx| {
            cx.stop_propagation();
            window.focus(&view.focus, cx);
            match mode {
                MobileBar::Sheet => view.set_sheet(false, cx),
                MobileBar::Collapsed => view.toggle_player_page(cx),
                MobileBar::Fullscreen => view.toggle_video_fullscreen(window, cx),
            }
        });
        let open_label = match mode {
            MobileBar::Sheet => "Close queue",
            MobileBar::Collapsed => "Open player page",
            MobileBar::Fullscreen => "Exit full screen",
        };
        div()
            .id("player-bar")
            .when(!sheet, |bar| bar.bg(theme.panel))
            .when(fullscreen, |bar| bar.occlude())
            .h(px(64.))
            .flex_shrink_0()
            .relative()
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                match mode {
                    MobileBar::Sheet => view.set_sheet(false, cx),
                    MobileBar::Collapsed => view.toggle_player_page(cx),
                    MobileBar::Fullscreen => view.toggle_video_fullscreen(window, cx),
                }
            }))
            .when(!sheet, |bar| {
                bar.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(gpui::white().opacity(0.2))
                        .child(line(gpui::white().opacity(0.5), buffered))
                        .child(line(gpui::white(), progress)),
                )
            })
            .child(
                div()
                    .size_full()
                    .pl(px(16. + if sheet { self.window_buttons } else { 0. }))
                    .pr(px(4.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id("mobile-player-open")
                            .role(Role::Button)
                            .aria_label(open_label)
                            .inset_keyboard_control(theme)
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .on_click(activate)
                            .child(
                                div()
                                    .size(px(48.))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .when(fullscreen, |slot| {
                                        slot.flex().items_center().justify_center().child(icon(
                                            "exit-fullscreen",
                                            24.,
                                            theme.text,
                                        ))
                                    })
                                    .when(mode == MobileBar::Collapsed, |slot| {
                                        match self.square_art(48.) {
                                            Some(art) => slot.bg(gpui::black()).child(art),
                                            None => slot.child(self.art(
                                                None,
                                                48.,
                                                ArtworkShape::Rounded(0.),
                                            )),
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .ml(px(16.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .text_size(px(14.))
                                    .line_height(px(16.8))
                                    .child(
                                        div()
                                            .id("title")
                                            .spoken(title.clone())
                                            .one_line()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(ClampedText::single_line(title)),
                                    )
                                    .child(
                                        div()
                                            .id("byline")
                                            .spoken(byline.clone())
                                            .one_line()
                                            .text_color(gpui::white().opacity(0.7))
                                            .child(ClampedText::single_line(byline)),
                                    ),
                            ),
                    )
                    .when(self.has_captions(), |bar| {
                        bar.child(self.caption_control(cx))
                    })
                    .child(
                        div()
                            .id("play-pause")
                            .role(Role::Button)
                            .icon_keyboard_control()
                            .size(px(56.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .hint(if playing { "Pause" } else { "Play" }, theme)
                            .child(icon(
                                if playing { "pause" } else { "play" },
                                24.,
                                theme.text,
                            ))
                            .child(PressFeedback::default())
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.toggle_play(cx);
                            })),
                    )
                    .child(
                        transport_control(
                            "next",
                            "Next",
                            transport.can_go_next,
                            theme,
                            cx,
                            Music::skip_next,
                        )
                        .size(px(48.)),
                    ),
            )
            .into_any_element()
    }

    pub(in crate::app) fn caption_control(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        tinted_control(
            "captions",
            if self.library.captions {
                "captions-on"
            } else {
                "captions"
            },
            if self.library.captions {
                "Hide captions"
            } else {
                "Show captions"
            },
            rgb(INACTIVE),
            self.theme,
            cx,
            |view, _, cx| view.toggle_captions(cx),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|view, _, window, cx| {
                if view.has_caption_choices() {
                    cx.stop_propagation();
                    view.open_overlay(Overlay::CaptionTracks, window, cx);
                }
            }),
        )
    }

    fn player_controls(&self, expanded: bool, sliders: &Sliders, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let volume_focus = sliders.volume.handle.clone();
        let volume_bounds = self.volume_bounds.clone();
        let adjusting_volume = self.drag == Some(Drag::Volume);
        let repeat = self.library.repeat;
        let shuffled = self.shuffle_state().unwrap_or(false);
        let (repeat_glyph, repeat_label) = repeat_control(repeat);
        let captions = !expanded && self.has_captions();
        div()
            // Closing on press would move the song menu before its click lands.
            .when(expanded && !adjusting_volume, |controls| {
                controls.on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.player_bar.update(cx, |bar, cx| {
                            bar.controls_expanded = false;
                            bar.volume_hovered = false;
                            cx.notify();
                        });
                    }),
                )
            })
            .w(px(if captions { 284. } else { 236. }))
            .h(px(36.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .id("volume")
                    .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                        view.player_bar.update(cx, |bar, cx| {
                            if bar.volume_hovered != *hovered {
                                bar.volume_hovered = *hovered;
                                cx.notify();
                            }
                        });
                    }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("volume-track")
                            .role(Role::Slider)
                            .aria_min_numeric_value(0.)
                            .aria_max_numeric_value(100.)
                            .aria_numeric_value(self.library.effective_volume())
                            .on_a11y_action(
                                AccessibleAction::Increment,
                                assistive_press(cx, |view, _, cx| {
                                    view.volume_key(SliderKey::Step(1.), cx)
                                }),
                            )
                            .on_a11y_action(
                                AccessibleAction::Decrement,
                                assistive_press(cx, |view, _, cx| {
                                    view.volume_key(SliderKey::Step(-1.), cx)
                                }),
                            )
                            .track_focus(&sliders.volume.handle)
                            .touch_drag()
                            .hint("Volume", theme)
                            .w(px(100.))
                            .h(px(32.))
                            // Transparent rather than invisible, so it stays a Tab stop while hidden.
                            .when(!expanded && !adjusting_volume, |d| {
                                d.opacity(sliders.volume_opacity)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    window.focus(&volume_focus, cx);
                                    view.drag = Some(Drag::Volume);
                                    view.drag_to(event.position, cx);
                                    view.player_bar.update(cx, |_, cx| cx.notify());
                                }),
                            )
                            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                                let Some(key) = SliderKey::parse(event) else {
                                    return;
                                };
                                cx.stop_propagation();
                                view.volume_key(key, cx);
                            }))
                            .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
                                // Like the web, each wheel event steps the volume by 10, whatever its size.
                                let delta = event.delta.pixel_delta(px(1.));
                                let step = if delta.y != px(0.) { delta.y } else { delta.x };
                                if step != px(0.) {
                                    cx.stop_propagation();
                                    // A muted slider steps from the volume it will unmute to.
                                    view.step_volume(10. * f64::from(step.signum()), cx);
                                }
                            }))
                            // A muted slider sits at zero, as on the web.
                            .child(slider(
                                (self.library.effective_volume() / 100.) as f32,
                                adjusting_volume,
                                sliders.volume.focus,
                                volume_bounds,
                            )),
                    )
                    .child(tinted_control(
                        "mute-toggle",
                        if self.library.effective_volume() == 0. {
                            "mute"
                        } else {
                            "volume"
                        },
                        if self.library.effective_volume() == 0. {
                            "Unmute"
                        } else {
                            "Mute"
                        },
                        rgb(INACTIVE),
                        theme,
                        cx,
                        |view, _, cx| view.toggle_mute(cx),
                    )),
            )
            .when(captions, |controls| {
                controls.child(self.caption_control(cx))
            })
            .child(tinted_control(
                "repeat",
                repeat_glyph,
                repeat_label,
                if repeat == Repeat::Off {
                    rgb(INACTIVE).into()
                } else {
                    theme.text
                },
                theme,
                cx,
                |view, _, cx| view.cycle_repeat(cx),
            ))
            .child(
                tinted_control(
                    "shuffle",
                    shuffle_glyph(shuffled),
                    "Shuffle",
                    if shuffled {
                        theme.text
                    } else {
                        rgb(INACTIVE).into()
                    },
                    theme,
                    cx,
                    |view, _, cx| view.shuffle_queue(cx),
                )
                .aria_toggled(shuffled.into()),
            )
    }
}

/// Shuffle's glyph, which gains a dot while it is on.
pub(in crate::app) fn shuffle_glyph(shuffled: bool) -> &'static str {
    if shuffled { "shuffle-on" } else { "shuffle" }
}

/// Repeat's glyph and name.
pub(in crate::app) fn repeat_control(repeat: Repeat) -> (&'static str, &'static str) {
    match repeat {
        Repeat::Off => ("repeat", "Repeat off"),
        Repeat::All => ("repeat-on", "Repeat all"),
        Repeat::One => ("repeat-one", "Repeat one"),
    }
}

impl Music {
    /// Half turns of the player page toggle's chevron, which points down while the page is
    /// open and up while it is closed. It turns with the web's `transform 0.3s ease-in-out`.
    fn toggle_turn(&self, window: &Window) -> f32 {
        let Some(slide) = self.player_slide else {
            return if self.player_page_shown { 0. } else { 1. };
        };
        window.request_animation_frame();
        let eased = cubic_bezier(0.42, 0., 0.58, 1., slide.progress());
        1. - slide.openness_at(eased)
    }
}

fn chapter_marks(chapters: &[crate::catalog::Chapter], duration: f64) -> Vec<f32> {
    if !duration.is_finite() || duration <= 0. || chapters.is_empty() {
        return Vec::new();
    }
    let mut starts: Vec<u32> = chapters
        .iter()
        .map(|chapter| chapter.start_seconds)
        .filter(|&start| start > 0 && f64::from(start) < duration)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    starts
        .into_iter()
        .map(|start| (f64::from(start) / duration) as f32)
        .collect()
}

fn chapter_at(chapters: &[crate::catalog::Chapter], seconds: f64) -> Option<&str> {
    if !seconds.is_finite() || seconds < 0. {
        return None;
    }
    chapters
        .iter()
        .filter(|chapter| f64::from(chapter.start_seconds) <= seconds && !chapter.title.is_empty())
        .max_by_key(|chapter| chapter.start_seconds)
        .map(|chapter| chapter.title.as_str())
}

#[cfg(test)]
mod tests {
    use super::track_byline;
    use crate::catalog::{BrowseLink, Track};

    #[test]
    fn current_track_links_each_artist_and_the_album_once_details_load() {
        let artists = [
            BrowseLink::new("UCshawn", "Shawn Mendes"),
            BrowseLink::new("UCcamila", "Camila Cabello"),
        ];
        // A search row names both artists but not the album.
        let mut searched = Track {
            id: "abcdefghijk".into(),
            title: "Señorita".into(),
            artist: "Shawn Mendes & Camila Cabello".into(),
            album: None,
            duration: None,
            thumbnail: None,
            details: Default::default(),
        };
        searched.details.links = Box::new(artists.clone());
        let mut issued = searched.clone();
        issued.album = Some("Señorita".into());
        issued.details.year = Some("2019".into());
        let [shawn, camila] = artists;
        issued.details.links =
            Box::new([shawn, camila, BrowseLink::new("MPREsenorita", "Señorita")]);

        let targets = |track: &Track, issued: Option<&Track>| {
            track_byline(track, issued)
                .iter()
                .map(|r| (r.label().to_owned(), r.link().map(|l| l.id.clone())))
                .collect::<Vec<_>>()
        };
        let link = |text: &str, id: Option<&str>| (text.to_owned(), id.map(str::to_owned));
        assert_eq!(
            targets(&searched, Some(&issued)),
            [
                link("Shawn Mendes", Some("UCshawn")),
                link(" & ", None),
                link("Camila Cabello", Some("UCcamila")),
                link(" • ", None),
                link("Señorita", Some("MPREsenorita")),
                link(" • ", None),
                link("2019", None),
            ]
        );

        // A video's watch byline carries its views and likes instead of an album.
        let mut video = issued.clone();
        let column = serde_json::json!({"runs":[{"text":"Shawn Mendes","navigationEndpoint":{"browseEndpoint":{"browseId":"UCshawn"}}},{"text":" & "},{"text":"Camila Cabello","navigationEndpoint":{"browseEndpoint":{"browseId":"UCcamila"}}},{"text":" • 2B views • 22M likes"}]});
        video.details.credits = Some(crate::catalog::Credits::parse(&[&column], true));
        video.details.byline = Some(crate::catalog::text(&column));
        assert_eq!(
            targets(&searched, Some(&video)),
            [
                link("Shawn Mendes", Some("UCshawn")),
                link(" & ", None),
                link("Camila Cabello", Some("UCcamila")),
                link(" • ", None),
                link("2B views", None),
                link(" • ", None),
                link("22M likes", None),
            ]
        );

        // A queue restored at launch has no watch details until it plays.
        let restored: Track =
            serde_json::from_str(&serde_json::to_string(&searched).unwrap()).unwrap();
        assert_eq!(
            targets(&restored, None),
            [
                link("Shawn Mendes", Some("UCshawn")),
                link(" & ", None),
                link("Camila Cabello", Some("UCcamila")),
            ]
        );
    }
    #[test]
    fn a_single_saved_link_cannot_choose_between_identical_credits() {
        let track: Track = serde_json::from_value(serde_json::json!({
            "id":"abcdefghijk","title":"Fixture","artist":"Alex & Alex","album":"Album",
            "details":{"links":[{"id":"UCb","title":"Alex"},{"id":"MPREdisc","title":"Album"}]}
        }))
        .unwrap();
        let spans = track_byline(&track, None);
        assert_eq!(
            spans
                .iter()
                .filter_map(|run| run.link().map(|l| l.id.as_str()))
                .collect::<Vec<_>>(),
            ["MPREdisc"]
        );
    }
    #[test]
    fn restored_links_belong_to_the_artist_or_album_field() {
        use serde_json::json;
        for (artist, album, links, expected) in [
            (
                "Beyoncé",
                Some("Bey"),
                json!([{"id":"UCbey","title":"Bey"},{"id":"MPREdisc","title":"Bey"}]),
                vec![("Bey", "MPREdisc")],
            ),
            (
                "Other",
                Some("Alex"),
                json!([{"id":"UCalex","title":"Alex"},{"id":"MPREdisc","title":"Alex"}]),
                vec![("Alex", "MPREdisc")],
            ),
            (
                "Björk feat. Arca",
                None,
                json!([{"id":"UCone","title":"Björk"},{"id":"UCtwo","title":"Arca"}]),
                vec![("Björk", "UCone"), ("Arca", "UCtwo")],
            ),
        ] {
            let saved: Track = serde_json::from_value(json!({"id":"abcdefghijk","title":"Song","artist":artist,"album":album,"details":{"links":links}})).unwrap();
            let runs = track_byline(&saved, None);
            let text: String = runs.iter().map(|r| r.label()).collect();
            assert_eq!(
                text,
                [Some(artist), album]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" • ")
            );
            let targets: Vec<_> = runs
                .iter()
                .filter_map(|r| r.link())
                .map(|l| (l.title.as_str(), l.id.as_str()))
                .collect();
            assert_eq!(targets, expected);
        }
    }

    #[test]
    fn side_width_matches_youtube_music_breakpoints() {
        assert_eq!(super::side_width(850., 0.), 148.);
        assert_eq!(super::side_width(935., 48.), 148.);
        assert_eq!(super::side_width(936., 0.), 241.);
        assert_eq!(super::side_width(1149., 48.), 241.);
        assert_eq!(super::side_width(1150., 0.), 328.);
        assert_eq!(super::side_width(1150., 48.), 376.);
    }

    #[test]
    fn seek_hover_quantizes_subpixel_and_edge_moves() {
        use super::SeekHover;

        assert_eq!(SeekHover::at(50., 0., 0., 200.), None);

        // 100 sub-pixel moves within one pixel collapse to a single update.
        let mut last = None;
        let mut updates = 0usize;
        for step in 0..100 {
            let x = 400.0 + (step as f32) * 0.004;
            let next = SeekHover::at(x, 0., 1000., 200.);
            if last.map(SeekHover::bucket) != next.map(SeekHover::bucket) {
                last = next;
                updates += 1;
            }
        }
        assert_eq!(updates, 1);

        // Moves inside the 30px clamped left margin within the same displayed second stay quiet.
        let mut last = None;
        let mut edge_updates = 0usize;
        for step in 0..20 {
            let x = 1.0 + (step as f32) * 0.1;
            let next = SeekHover::at(x, 0., 1000., 200.);
            if last.map(SeekHover::bucket) != next.map(SeekHover::bucket) {
                last = next;
                edge_updates += 1;
            }
        }
        assert_eq!(edge_updates, 1);

        // Crossing a full pixel or displayed second updates immediately.
        let a = SeekHover::at(400.2, 0., 1000., 200.).unwrap();
        let b = SeekHover::at(401.2, 0., 1000., 200.).unwrap();
        assert_ne!(a.bucket(), b.bucket());

        let c = SeekHover::at(10.0, 0., 1000., 1000.).unwrap();
        let d = SeekHover::at(11.1, 0., 1000., 1000.).unwrap();
        assert_eq!(c.pixel, d.pixel);
        assert_ne!(c.second, d.second);
        assert_ne!(c.bucket(), d.bucket());
    }

    #[test]
    fn chapter_marks_and_hover_lookup_handle_boundaries_and_unsorted_chapters() {
        use crate::catalog::Chapter;

        let chapters = vec![
            Chapter {
                title: "Deep dive".into(),
                start_seconds: 600,
            },
            Chapter {
                title: "Intro".into(),
                start_seconds: 0,
            },
            Chapter {
                title: "".into(),
                start_seconds: 900,
            },
            Chapter {
                title: "Outro".into(),
                start_seconds: 1200,
            },
            Chapter {
                title: "Duplicate".into(),
                start_seconds: 600,
            },
            Chapter {
                title: "Past end".into(),
                start_seconds: 1800,
            },
        ];

        assert!(super::chapter_marks(&chapters, 0.).is_empty());
        assert!(super::chapter_marks(&chapters, f64::NAN).is_empty());
        let marks = super::chapter_marks(&chapters, 1800.);
        assert_eq!(marks.len(), 3);
        assert!((marks[0] - (600. / 1800.) as f32).abs() < 1e-6);
        assert!((marks[1] - (900. / 1800.) as f32).abs() < 1e-6);
        assert!((marks[2] - (1200. / 1800.) as f32).abs() < 1e-6);

        assert_eq!(super::chapter_at(&chapters, 0.), Some("Intro"));
        assert_eq!(super::chapter_at(&chapters, 599.), Some("Intro"));
        assert_eq!(super::chapter_at(&chapters, 600.), Some("Duplicate"));
        assert_eq!(super::chapter_at(&chapters, 950.), Some("Duplicate"));
        assert_eq!(super::chapter_at(&chapters, 1200.), Some("Outro"));
        assert_eq!(super::chapter_at(&chapters, -1.), None);
        assert_eq!(super::chapter_at(&[], 30.), None);
    }
}
