//! The mini player: a small window kept above the others. It takes the main window's place,
//! which closes as the mini player opens and opens again as it expands.

#[cfg(windows)]
use super::lifecycle::keep_size;
use super::lifecycle::{
    SavedWindow, close_window, desktop_size, read_saved_window, saved_screen, screens,
};
use super::player_bar::transport_control;
use super::*;
#[cfg(target_os = "linux")]
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};

const HEIGHT: f32 = 72.;
const SIZE: Size<Pixels> = size(px(340.), px(HEIGHT));
/// Between the mini player and the screen's corner, until it is moved.
const MARGIN: f32 = 16.;
const PLACE_FILE: &str = "mini-player.json";

pub(super) struct OpenMiniPlayer {
    pub(super) window: AnyWindowHandle,
    pub(super) return_to_search: bool,
    /// Where it was moved to. Linux keeps windows where the compositor puts them.
    place: Option<SavedWindow>,
    #[cfg(target_os = "linux")]
    layer_output: Rc<Cell<Option<DisplayId>>>,
}

impl OpenMiniPlayer {
    #[cfg(target_os = "linux")]
    pub(super) fn lost_output(&self, cx: &App) -> bool {
        let Some(output) = self.layer_output.get() else {
            return false;
        };
        let displays = cx.displays();
        !displays.is_empty() && displays.iter().all(|display| display.id() != output)
    }

    pub(super) fn save(&self) {
        if let Some(place) = &self.place {
            place.save(PLACE_FILE);
        }
    }
}

pub(in crate::app) struct MiniPlayer {
    music: WeakEntity<Music>,
    focus: FocusHandle,
    _subscriptions: [Subscription; 3],
}

pub(super) fn is_shortcut(event: &KeyDownEvent, cx: &App) -> bool {
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::secondary_key(cx)
    };
    event.keystroke.key == "m" && event.keystroke.modifiers == modifiers
}

/// Swaps the main window for the mini player, or back.
pub(super) fn toggle(music: Entity<Music>, cx: &mut App) {
    // GPUI is inside an update of the window this closes.
    cx.defer(|cx| {
        let view = music.read(cx);
        if view.mini_player.is_some() || view.opening_mini.is_some() {
            show_window(music, cx);
            return;
        }
        if view.library.queue.current().is_none()
            || view.video.as_ref().is_some_and(VideoAttachment::is_closing)
        {
            return;
        }
        // Wait for video cleanup before opening the mini player so the closing main window
        // does not overlap with it or race against a quick expand.
        if let Some(ready) = view
            .video
            .as_ref()
            .and_then(VideoAttachment::detach_for_close)
        {
            let weak = music.downgrade();
            let switch = cx.spawn(async move |cx| {
                ready.await;
                if let Some(music) = weak.upgrade() {
                    cx.update(|cx| switch_to_mini(&music, cx));
                }
            });
            music.update(cx, |music, _| music.opening_mini = Some(switch));
            return;
        }
        switch_to_mini(&music, cx);
    });
}

fn switch_to_mini(music: &Entity<Music>, cx: &mut App) {
    if let Err(error) = open(music, cx) {
        eprintln!("Could not open the mini player: {error:#}");
        music.update(cx, |music, cx| {
            music.opening_mini = None;
            cx.notify();
        });
        return;
    }
    let view = music.read(cx);
    let Some(main) = view.window_handle else {
        return;
    };
    let close = move |cx: &mut App| {
        let _ = main.update(cx, |_, window, cx| close_window(window, cx));
    };
    if cx.compositor_name() == "Wayland"
        && view.opening_mini.is_some()
        && let Some(mini) = &view.mini_player
    {
        // Process keys queued during layer creation before the frame that
        // replaces the main window. Closing it sooner loses those keys.
        let layer = mini.window;
        let _ = layer.update(cx, |_, window, _| {
            window.on_next_frame(move |_, cx| close(cx))
        });
    } else {
        close(cx);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn open(music: &Entity<Music>, cx: &mut App) -> anyhow::Result<()> {
    if cx.compositor_name() == "Wayland" {
        // An ordinary Wayland window can't stay above the others. GNOME has no layer shell.
        let margin = px(MARGIN);
        let layer = WindowKind::LayerShell(LayerShellOptions {
            namespace: "yt-music-gpui".into(),
            layer: Layer::Top,
            anchor: Anchor::BOTTOM | Anchor::RIGHT,
            margin: Some((margin, margin, margin, margin)),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
            ..Default::default()
        });
        if open_as(layer, music, cx).is_ok() {
            return Ok(());
        }
    }
    open_as(WindowKind::Normal, music, cx)
}

#[cfg(not(target_os = "linux"))]
fn open(music: &Entity<Music>, cx: &mut App) -> anyhow::Result<()> {
    open_as(WindowKind::Floating, music, cx)
}

fn open_as(kind: WindowKind, music: &Entity<Music>, cx: &mut App) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    let layer = matches!(kind, WindowKind::LayerShell(_));
    #[cfg(target_os = "linux")]
    let layer_output = Rc::new(Cell::new(None));
    let size = desktop_size(SIZE);
    let (display_id, origin) = placement(size, cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        display_id,
        window_min_size: Some(SIZE),
        // macOS draws its window buttons over a title bar.
        titlebar: (!cfg!(target_os = "macos")).then(|| TitlebarOptions {
            title: Some("YouTube Music".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        app_id: Some("yt-music-gpui".into()),
        kind,
        is_resizable: false,
        is_minimizable: false,
        app_owns_titlebar_drag: true,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    let window = cx.open_window(options, |window, cx| {
        #[cfg(windows)]
        {
            crate::os::keep_on_top(window);
            keep_size(window, SIZE, false, cx);
        }
        #[cfg(target_os = "macos")]
        keep_on_top(window);
        #[cfg(target_os = "linux")]
        if layer {
            // Wayland can name the output after mapping the layer. Keep its last
            // known display even if a leave event arrives before the close.
            let output = layer_output.clone();
            let record = move |window: &mut Window, cx: &mut App| {
                if let Some(display) = window.display(cx) {
                    output.set(Some(display.id()));
                }
            };
            record(window, cx);
            window.observe_window_display(record).detach();
        }
        cx.new(|cx| MiniPlayer::new(music, window, cx))
    })?;
    music.update(cx, |music, _| {
        music.mini_player = Some(OpenMiniPlayer {
            window: window.into(),
            // A layer moved off a disconnected display replaces the previous one.
            return_to_search: music
                .mini_player
                .as_ref()
                .is_some_and(|mini| mini.return_to_search),
            place: None,
            #[cfg(target_os = "linux")]
            layer_output,
        });
    });
    Ok(())
}

/// Where it was last moved to, or the bottom right corner. Bounds are relative to their
/// display on macOS.
fn placement(size: Size<Pixels>, cx: &App) -> (Option<DisplayId>, Point<Pixels>) {
    let screens = screens(cx);
    let saved = crate::dirs::data()
        .and_then(|directory| read_saved_window(&directory, PLACE_FILE))
        .and_then(|saved| {
            let screen = saved_screen(&saved, &screens)?;
            let center = Bounds::new(saved.bounds.origin, size).center();
            screen
                .bounds
                .contains(&center)
                .then_some((Some(screen.id), saved.bounds.origin))
        });
    saved.unwrap_or_else(|| {
        let corner = cx.primary_display().map(|display| {
            display.visible_bounds().bottom_right()
                - point(size.width, size.height)
                - point(px(MARGIN), px(MARGIN))
        });
        (None, corner.unwrap_or_default())
    })
}

/// Shows the panel over other apps, their full screen spaces included.
#[cfg(target_os = "macos")]
fn keep_on_top(window: &Window) {
    use objc2_app_kit::{NSView, NSWindowCollectionBehavior, NSWindowStyleMask};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: GPUI's live view, on the main thread that opened its window.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    if let Some(panel) = view.window() {
        // AppKit hides a panel while its app is in the background.
        panel.setHidesOnDeactivate(false);
        // Only a panel that leaves the other app active can join its full screen space.
        panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::NonactivatingPanel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
    }
}

impl MiniPlayer {
    fn new(music: &Entity<Music>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        music.update(cx, |music, _| {
            music.artwork.set_scale(window.scale_factor())
        });
        // The player bar hears every change it shows, each second's position included.
        let player_bar = music.read(cx).player_bar.clone();
        let changes = cx.observe(&player_bar, |_, _, cx| cx.notify());
        #[cfg(target_os = "linux")]
        let mut scale = window.scale_factor();
        let moves = cx.observe_window_bounds(window, move |view, window, cx| {
            // A new text size or zoom makes the window fit its contents again.
            #[cfg(target_os = "linux")]
            if std::mem::replace(&mut scale, window.scale_factor()) != window.scale_factor()
                && window.viewport_size() != SIZE
            {
                window.resize(SIZE);
            }
            let place = (!cfg!(target_os = "linux"))
                .then(|| SavedWindow::new(window, window.window_bounds(), cx));
            let _ = view.music.update(cx, |music, _| {
                music.artwork.set_scale(window.scale_factor());
                if let Some(mini_player) = &mut music.mini_player {
                    mini_player.place = place;
                }
            });
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Keep shortcuts working when a focused Previous or Next button becomes unavailable.
        let focus_lost = cx.on_focus_lost(window, |view, window, cx| window.focus(&view.focus, cx));
        Self {
            music: music.downgrade(),
            focus,
            _subscriptions: [changes, moves, focus_lost],
        }
    }
}

impl Render for MiniPlayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        self.music
            .update(cx, |music, cx| music.mini_player(focus, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl Music {
    fn mini_player(&mut self, focus: FocusHandle, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let transport = self.transport();
        let playing = transport.status == media_controls::PlaybackStatus::Playing;
        let progress = transport.fraction(self.seek_position());
        let art = self.square_art(HEIGHT);
        let has_art = art.is_some();
        let title = self
            .library
            .queue
            .current()
            .map(|track| track.title.clone())
            .unwrap_or_default();
        let text = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(12.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .line_height(px(17.))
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
                    .spoken(self.status_or_artists())
                    .one_line()
                    .text_size(px(12.))
                    .text_color(gpui::white().opacity(0.7))
                    .child(ClampedText::single_line(self.status_or_artists())),
            );
        // The text moves the window.
        #[cfg(windows)]
        let text = text.window_control_area(WindowControlArea::Drag);
        #[cfg(not(windows))]
        let text = text.on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move());
        #[cfg(target_os = "linux")]
        let text = text
            .touch_drag()
            .on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position)
            });
        div()
            .size_full()
            .relative()
            .flex()
            .items_center()
            .bg(theme.panel)
            .text_color(theme.text)
            .text_size(px(14.))
            .font(roboto())
            .key_context("Music")
            .track_focus(&focus)
            .capture_key_down(cx.listener(Self::mini_player_key))
            .child(touch::listener())
            .child(
                div()
                    .relative()
                    .size(px(HEIGHT))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .bg(gpui::black())
                    .children(art)
                    .child(
                        div()
                            .id("mini-player-expand")
                            .role(Role::Button)
                            .aria_label("Exit mini player")
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .tab_index(0)
                            .map(|button| {
                                if has_art {
                                    button
                                        .bg(gpui::black().opacity(0.6))
                                        .opacity(0.)
                                        .hover(|style| style.opacity(1.))
                                } else {
                                    button
                                        .bg(theme.raised)
                                        .hover(|style| style.bg(gpui::white().opacity(0.24)))
                                }
                            })
                            .focus_visible(|button| {
                                button.opacity(1.).border_2().border_color(theme.text)
                            })
                            .child(icon("exit-mini-player", 26., theme.text))
                            .on_click(cx.listener(|_, _, _, cx| toggle(cx.entity(), cx))),
                    ),
            )
            .child(text)
            // The window has no room for tooltips.
            .child(
                transport_control(
                    "previous",
                    "",
                    transport.can_go_previous,
                    theme,
                    cx,
                    Music::previous,
                )
                .aria_label("Previous"),
            )
            .child(
                player_bar::control(
                    "play-pause",
                    if playing { "pause" } else { "play" },
                    "",
                    theme,
                    cx,
                    |view, _, cx| view.toggle_play(cx),
                )
                .aria_label(if playing { "Pause" } else { "Play" }),
            )
            .child(
                transport_control(
                    "next",
                    "",
                    transport.can_go_next,
                    theme,
                    cx,
                    Music::skip_next,
                )
                .aria_label("Next"),
            )
            .child(
                icon_button(
                    "mini-player-close",
                    icon("close", 18., theme.muted),
                    player_bar::hover_fill(),
                    theme,
                )
                .aria_label("Close")
                .size(px(32.))
                .mr(px(4.))
                .on_click(|_, window, _| window.remove_window()),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(2.))
                    .bg(gpui::white().opacity(0.2))
                    .child(div().h_full().w(relative(progress)).bg(gpui::white())),
            )
            // An edge against dark windows under it.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(gpui::white().opacity(0.1)),
            )
            .into_any_element()
    }

    fn mini_player_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let secondary = modifiers == Modifiers::secondary_key(cx);
        match event.keystroke.key.as_str() {
            // As in the main window, Space never clicks the focused control.
            "space" if !modifiers.modified() => {
                window.prevent_default();
                if !event.is_held {
                    self.toggle_play(cx);
                }
            }
            "tab" if modifiers == Modifiers::shift() => window.focus_prev(cx),
            "tab" if !modifiers.modified() => window.focus_next(cx),
            _ if event.is_held && !interaction::key_repeats(event, cx) => return,
            "escape" if !modifiers.modified() => toggle(cx.entity(), cx),
            "q" if secondary => cx.quit(),
            _ if is_shortcut(event, cx) => toggle(cx.entity(), cx),
            #[cfg(target_os = "linux")]
            _ if self.zoom_key(event, cx) => {}
            _ if self.playback_key(event, cx) => {}
            _ => return,
        }
        cx.stop_propagation();
    }
}
