//! The app's window and process lifetime. Music lives on the app, not its window. On macOS
//! closing the window never quits, and the Dock opens it again. On Linux music keeps playing
//! if a second launch can reopen the window through MPRIS Raise. On Windows it keeps playing
//! behind the icon in the notification area, which opens the window again. That icon, the
//! macOS menu bar icon and the Linux tray icon show from launch until the app quits.

use super::*;
use crate::player::release_freed_memory;
use crate::shutdown;
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

/// How long a windowless app waits without playing before it quits.
#[cfg(not(test))]
const IDLE_QUIT: Duration = Duration::from_secs(30 * 60);
#[cfg(test)]
pub(in crate::app) const IDLE_QUIT: Duration = Duration::from_secs(2);

/// How long quitting waits for the player to stop. The library saves in the meantime.
const QUIT_LIMIT: Duration = Duration::from_secs(5);

/// Holds Music while it has no window. Released on quit so its destructor saves the position.
struct Running(Entity<Music>);

impl Global for Running {}

/// Leaves a tooltip, which GPUI draws outside the window's own elements, out of the video.
pub(in crate::app) fn cover_video(tooltip: Bounds<Pixels>, cx: &App) {
    if let Some(Running(music)) = cx.try_global::<Running>() {
        let covers = &music.read(cx).player_page.video_covers;
        covers.borrow_mut().push(tooltip);
    }
}

pub fn launch(
    startup: Startup,
    link: Option<String>,
    data: thread::JoinHandle<StartupData>,
    cx: &mut App,
) -> anyhow::Result<()> {
    open(cx, move |window, cx| {
        let data = data
            .join()
            .unwrap_or_else(|error| std::panic::resume_unwind(error));
        let mut music = Music::new(startup, Some(data), window, cx);
        if let Some(link) = link {
            music.follow_link(link, cx);
        }
        music
    })
    .map(drop)
}

#[cfg(target_os = "macos")]
impl From<media_controls::TrayControls> for menu_bar::Controls {
    fn from(controls: media_controls::TrayControls) -> Self {
        Self {
            playing: controls.playing,
            can_play_pause: controls.can_play_pause,
            can_go_next: controls.can_go_next,
            can_go_previous: controls.can_go_previous,
        }
    }
}

/// The Dock icon was clicked with no window open.
#[cfg(target_os = "macos")]
pub fn reopen(cx: &mut App) {
    if let Some(Running(music)) = cx.try_global::<Running>() {
        show_window(music.clone(), cx);
    }
}

/// What the menu bar and the Dock menu ask of the app, with or without its window.
#[cfg(target_os = "macos")]
pub enum MenuCommand {
    About,
    CheckForUpdates,
    Settings,
    MiniPlayer,
    PlayPause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
    Mute,
    Faster,
    Slower,
    NormalSpeed,
    Shuffle,
    Repeat,
    DismissQueue,
    KeyboardShortcuts,
}

#[cfg(target_os = "macos")]
pub fn menu_command(command: MenuCommand, cx: &mut App) {
    let Some(Running(music)) = cx.try_global::<Running>() else {
        return;
    };
    let music = music.clone();
    match command {
        MenuCommand::About => open_settings(music, SettingsSection::About, false, cx),
        MenuCommand::CheckForUpdates => open_settings(music, SettingsSection::About, true, cx),
        MenuCommand::Settings => open_settings(music, SettingsSection::General, false, cx),
        MenuCommand::MiniPlayer => mini_player::toggle(music, cx),
        MenuCommand::PlayPause => music.update(cx, |music, cx| music.toggle_play(cx)),
        MenuCommand::Next => music.update(cx, |music, cx| music.skip_next(cx)),
        MenuCommand::Previous => music.update(cx, |music, cx| music.previous(cx)),
        MenuCommand::VolumeUp => music.update(cx, |music, cx| music.step_volume(10., cx)),
        MenuCommand::VolumeDown => music.update(cx, |music, cx| music.step_volume(-10., cx)),
        MenuCommand::Mute => music.update(cx, Music::toggle_mute),
        MenuCommand::Faster => music.update(cx, |music, cx| music.step_playback_speed(true, cx)),
        MenuCommand::Slower => music.update(cx, |music, cx| music.step_playback_speed(false, cx)),
        MenuCommand::NormalSpeed => music.update(cx, |music, cx| {
            music.set_current_speed(PlaybackSpeed::default(), cx)
        }),
        MenuCommand::Shuffle => music.update(cx, |music, cx| music.shuffle_queue(cx)),
        MenuCommand::Repeat => music.update(cx, |music, cx| music.cycle_repeat(cx)),
        MenuCommand::DismissQueue => {
            with_music_window(music, cx, |music, _, cx| music.dismiss_queue_with_undo(cx))
        }
        MenuCommand::KeyboardShortcuts => with_music_window(music, cx, |music, window, cx| {
            music.open_overlay(Overlay::Help, window, cx)
        }),
    }
}

#[cfg(target_os = "macos")]
fn open_settings(music: Entity<Music>, section: SettingsSection, check: bool, cx: &mut App) {
    with_music_window(music, cx, move |music, window, cx| {
        music.open_overlay(Overlay::Settings, window, cx);
        music.settings_section = section;
        music.settings_listed = section == SettingsSection::General;
        let checkable = matches!(
            music.update_status,
            UpdateStatus::Idle | UpdateStatus::UpToDate { .. } | UpdateStatus::Failed(_)
        );
        if check && checkable {
            music.check_for_updates(true, cx);
        }
    });
}

#[cfg(target_os = "macos")]
fn with_music_window(
    music: Entity<Music>,
    cx: &mut App,
    action: impl FnOnce(&mut Music, &mut Window, &mut Context<Music>) + 'static,
) {
    cx.defer(move |cx| {
        show_window(music.clone(), cx);
        let Some(window) = music.read(cx).window_handle else {
            return;
        };
        let opened = window.update(cx, |_, window, cx| {
            music.update(cx, |music, cx| action(music, window, cx));
        });
        if let Err(error) = opened {
            eprintln!("Could not reach the player window: {error:#}");
        }
    });
}

pub(in crate::app) fn open(
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<Music>) -> Music,
) -> anyhow::Result<WindowHandle<Music>> {
    // The close rules below decide when to quit, on every platform.
    cx.set_quit_mode(QuitMode::Explicit);
    // Registered before the player's own quit handler, which waits for the video to stop.
    cx.on_app_quit(|cx| {
        if let Some(Running(music)) = cx.try_global::<Running>() {
            let music = music.clone();
            music.update(cx, |music, _| {
                // Read the moving clock before we stop accepting Raise and save the library.
                let position = music.transport_position();
                #[cfg(target_os = "linux")]
                music.media_controls.take();
                music.finish_listening_at(false, position);
                // Windows keeps showing the icon of a process that left without removing it.
                #[cfg(windows)]
                music.notification_icon.take();
            });
            if let Some(mini_player) = &music.read(cx).mini_player {
                mini_player.save();
            }
            if let Some(window) = music.read(cx).window_handle {
                let bounds = music.read(cx).window_bounds;
                let _ = window.update(cx, |_, window, cx| {
                    SavedWindow::new(window, restorable_bounds(window, bounds), cx)
                        .save(WINDOW_FILE)
                });
            }
            cx.remove_global::<Running>();
        }
        // Wait while a new version is being copied or swapped, before the quit timer starts.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        updates::finish_staged_update();
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        std::mem::forget(updates::finish_staged_update());
        shutdown::limit_quitting(QUIT_LIMIT);
        async {}
    })
    .detach();
    #[cfg(target_os = "linux")]
    zoom::restore(cx);
    motion::follow_system(cx);
    let (display_id, bounds) = placement(cx);
    let window = cx.open_window(window_options(display_id, bounds), |window, cx| {
        #[cfg(windows)]
        keep_size(window, bounds.get_bounds().size, true, cx);
        cx.new(|cx| {
            let mut music = build(window, cx);
            music.window_bounds = Some(bounds);
            music
        })
    })?;
    cx.set_global(Running(window.entity(cx)?));
    #[cfg(any(target_os = "macos", windows))]
    window.update(cx, |_, window, cx| {
        cx.on_next_frame(window, |_, window, cx| {
            // Next-frame callbacks run before drawing, so the icon waits for the first frame.
            cx.on_next_frame(window, |music, _, cx| {
                music.show_icon(cx);
            });
        });
    })?;
    cx.on_window_closed(|cx, id| {
        let Some(Running(music)) = cx.try_global::<Running>() else {
            return;
        };
        let music = music.clone();
        let view = music.read(cx);
        if view
            .window_handle
            .is_some_and(|window| window.window_id() == id)
        {
            music.update(cx, Music::window_closed);
        } else if let Some(mini) = &view.mini_player
            && mini.window.window_id() == id
        {
            // The compositor closes a layer when its monitor disappears.
            #[cfg(target_os = "linux")]
            if mini.lost_output(cx) {
                match mini_player::open(&music, cx) {
                    Ok(()) => return,
                    Err(error) => eprintln!("Could not move the mini player: {error:#}"),
                }
            }
            music.update(cx, Music::mini_player_closed);
        }
    })
    .detach();
    cx.activate(true);
    Ok(window)
}

pub(in crate::app) const WINDOW_FILE: &str = "window.json";

/// The phone layout below 616 px is checked against the web down to 360 px. On macOS the
/// window buttons in the header need room beside it.
#[cfg(not(target_os = "macos"))]
pub(in crate::app) const WINDOW_MIN_SIZE: Size<Pixels> = size(px(360.), px(480.));
#[cfg(target_os = "macos")]
pub(in crate::app) const WINDOW_MIN_SIZE: Size<Pixels> =
    size(px(360. + WINDOW_BUTTONS_WIDTH), px(480.));

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(in crate::app) struct SavedWindow {
    pub display: Option<String>,
    pub bounds: Bounds<Pixels>,
    pub maximized: bool,
}

impl SavedWindow {
    pub(in crate::app) fn new(window: &Window, bounds: WindowBounds, cx: &App) -> Self {
        Self {
            display: window
                .display(cx)
                .and_then(|display| display.uuid().ok())
                .map(|uuid| uuid.to_string()),
            bounds: bounds.get_bounds(),
            maximized: matches!(bounds, WindowBounds::Maximized(_)),
        }
    }

    pub(in crate::app) fn save(&self, file: &str) {
        let written = crate::dirs::data()
            .context("Could not find your user data directory")
            .and_then(|directory| write_saved(&directory, file, self));
        if let Err(error) = written {
            eprintln!("Could not remember where the window was: {error:#}");
        }
    }

    fn window_bounds(&self, bounds: Bounds<Pixels>) -> WindowBounds {
        if self.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }
}

pub(in crate::app) struct Screen {
    pub id: DisplayId,
    pub uuid: String,
    pub bounds: Bounds<Pixels>,
    pub visible_bounds: Bounds<Pixels>,
}

/// The display a saved window was on. Windows can number a monitor anew when it is plugged in
/// again, so there the window's place tells when no display has its name.
pub(in crate::app) fn saved_screen<'a>(
    saved: &SavedWindow,
    screens: &'a [Screen],
) -> Option<&'a Screen> {
    let named = screens
        .iter()
        .find(|screen| saved.display.as_ref() == Some(&screen.uuid));
    if cfg!(windows) {
        let center = saved.bounds.center();
        named.or_else(|| {
            screens
                .iter()
                .find(|screen| screen.bounds.contains(&center))
        })
    } else {
        named
    }
}

/// The saved window on its display, or `None` when that display is gone or the window's center
/// is off it. Where the window is larger than the display now is, it fills the display.
pub(in crate::app) fn reopened_window(
    saved: &SavedWindow,
    screens: &[Screen],
) -> Option<(DisplayId, WindowBounds)> {
    let screen = saved_screen(saved, screens)?;
    let visible = screen.visible_bounds;
    let Bounds { mut origin, size } = saved.bounds;
    if size.width > visible.size.width {
        origin.x = visible.left();
    }
    if size.height > visible.size.height {
        origin.y = visible.top();
    }
    let bounds = Bounds::new(origin, size.min(&visible.size).max(&WINDOW_MIN_SIZE));
    screen
        .bounds
        .contains(&bounds.center())
        .then(|| (screen.id, saved.window_bounds(bounds)))
}

/// Where the window opens, at launch and after it closed: where it was last saved, or
/// centered when that display is gone. Bounds are relative to their display on macOS.
fn placement(cx: &App) -> (Option<DisplayId>, WindowBounds) {
    saved_window(cx).unwrap_or_else(|| (None, centered(cx)))
}

fn saved_window(cx: &App) -> Option<(Option<DisplayId>, WindowBounds)> {
    let saved = read_saved_window(&crate::dirs::data()?, WINDOW_FILE)?;
    // Wayland ignores a window's position, and X11 reports it inconsistently.
    if cfg!(target_os = "linux") {
        let bounds = centered_bounds(saved.bounds.size.max(&WINDOW_MIN_SIZE), cx);
        return Some((None, saved.window_bounds(bounds)));
    }
    reopened_window(&saved, &screens(cx)).map(|(id, bounds)| (Some(id), bounds))
}

pub(in crate::app) fn screens(cx: &App) -> Vec<Screen> {
    cx.displays()
        .iter()
        .filter_map(|display| {
            Some(Screen {
                id: display.id(),
                uuid: display.uuid().ok()?.to_string(),
                bounds: display.bounds(),
                visible_bounds: room_for_window(display.visible_bounds()),
            })
        })
        .collect()
}

/// The part of a display that a window's bounds can fill. Windows adds its frame around them,
/// half above and half below, which could leave the title bar above the top of the display.
fn room_for_window(visible: Bounds<Pixels>) -> Bounds<Pixels> {
    #[cfg(windows)]
    let visible = {
        let frame = px(crate::os::frame_height());
        Bounds::new(
            visible.origin + point(px(0.), frame / 2.),
            size(visible.size.width, visible.size.height - frame),
        )
    };
    visible
}

pub(in crate::app) fn read_saved_window(directory: &Path, file: &str) -> Option<SavedWindow> {
    let bytes = fs::read(directory.join(file)).ok()?;
    serde_json::from_slice(&bytes)
        .inspect_err(|error| eprintln!("Could not read where the window was: {error}"))
        .ok()
}

pub(in crate::app) fn write_saved(
    directory: &Path,
    file: &str,
    saved: &impl Serialize,
) -> anyhow::Result<()> {
    fs::create_dir_all(directory)?;
    // tempfile passes the paths directly to Win32 when it persists
    // the file, so use the extended-length paths on Windows.
    #[cfg(windows)]
    let directory = &directory.canonicalize()?;
    let mut written = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut written, saved)?;
    written.persist(directory.join(file))?;
    Ok(())
}

/// Where the window goes back to, given where it last went back to. Full screen goes back to
/// what it covered, maximized or not, and so does a window minimized on Windows, which no longer
/// says it was maximized. A maximized window keeps the content size it last had as an ordinary
/// window: X11 reports the frame it fills.
pub(in crate::app) fn restorable_bounds(
    window: &Window,
    last: Option<WindowBounds>,
) -> WindowBounds {
    #[cfg(windows)]
    let minimized = crate::os::is_minimized(window);
    #[cfg(not(windows))]
    let minimized = false;
    if (window.is_fullscreen() || minimized)
        && let Some(last) = last
    {
        return last;
    }
    let maximized = !window.is_fullscreen() && window.is_maximized();
    let bounds = match last {
        Some(last) if maximized => last.get_bounds(),
        _ => Bounds::new(
            window.window_bounds().get_bounds().origin,
            desktop_size(window.viewport_size()),
        ),
    };
    if maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// Windows are saved and opened in the desktop's own pixels. On Wayland the interface
/// follows the desktop's text size, so one of its pixels can cover more or less than that.
pub(super) fn desktop_size(size: Size<Pixels>) -> Size<Pixels> {
    #[cfg(target_os = "linux")]
    if gpui_linux::interface_scale() != 1. {
        return size.map(|edge| (edge * gpui_linux::interface_scale()).round());
    }
    size
}

fn centered(cx: &App) -> WindowBounds {
    let preferred = size(px(1320.), px(860.));
    #[cfg(windows)]
    let preferred = cx.primary_display().map_or(preferred, |display| {
        preferred.min(&room_for_window(display.visible_bounds()).size)
    });
    WindowBounds::Windowed(centered_bounds(preferred, cx))
}

fn centered_bounds(size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    // Wayland has no primary display. With one output we can still fit the
    // first frame to it before the compositor sends the actual window size.
    #[cfg(target_os = "linux")]
    if let [display] = cx.displays().as_slice() {
        return Bounds::centered(Some(display.id()), size, cx);
    }
    Bounds::centered(None, size, cx)
}

fn window_options(display_id: Option<DisplayId>, bounds: WindowBounds) -> WindowOptions {
    let options = WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(WINDOW_MIN_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some("YouTube Music".into()),
            ..Default::default()
        }),
        app_id: Some("yt-music-gpui".into()),
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            appears_transparent: true,
            traffic_light_position: Some(WINDOW_BUTTONS_ORIGIN),
            ..options.titlebar.unwrap_or_default()
        }),
        app_owns_titlebar_drag: true,
        ..options
    };
    options
}

/// GPUI creates every window on the main display, then moves it to its own, already sized for
/// that one. If the two scale differently, Windows scales the size again on the way, so the
/// window grew or shrank each time it opened.
#[cfg(windows)]
pub(super) fn keep_size(window: &Window, size: Size<Pixels>, title_bar: bool, cx: &App) {
    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else {
        return;
    };
    let handle = handle.as_raw();
    // Windows reports the new size to GPUI at once, which can't take it while it opens a window.
    cx.spawn(async move |_| {
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        if let Err(error) = crate::os::set_content_size(handle, width, height, title_bar) {
            eprintln!("Could not keep the window's size: {error}");
        }
    })
    .detach();
}

fn close_mini(music: &Entity<Music>, cx: &mut App) {
    let mini = music.update(cx, |music, _| {
        music.opening_mini = None;
        music.mini_player.take()
    });
    if let Some(mini) = mini {
        mini.save();
        let _ = mini
            .window
            .update(cx, |_, window, _| window.remove_window());
    }
}

/// Raises the window, or opens a new one where the last one closed. It replaces the mini
/// player.
pub(in crate::app) fn show_window(music: Entity<Music>, cx: &mut App) {
    if let Some(window) = music.read(cx).window_handle {
        if music
            .read(cx)
            .video
            .as_ref()
            .is_some_and(VideoAttachment::is_closing)
        {
            music.update(cx, |music, _| music.reopen_after_close = true);
            return;
        }
        if music.read(cx).opening_mini.is_some() {
            close_mini(&music, cx);
            music.update(cx, |_, cx| cx.notify());
        }
        let _ = window.update(cx, |_, window, _| window.activate_window());
        // macOS leaves the app behind the others when its menu bar icon is used.
        cx.activate(true);
        return;
    }
    // Closing saved the window, so it reopens on the display it closed on.
    let (display_id, bounds) = placement(cx);
    let opened = cx.open_window(window_options(display_id, bounds), |window, cx| {
        #[cfg(windows)]
        keep_size(window, bounds.get_bounds().size, true, cx);
        music.update(cx, |music, cx| {
            music.window_bounds = Some(bounds);
            music.attach_window(window, cx);
        });
        music.clone()
    });
    match opened {
        Ok(_) => {
            close_mini(&music, cx);
            cx.activate(true);
        }
        Err(error) => eprintln!("Could not open the window: {error:#}"),
    }
}

/// Every close, from the title bar, the compositor or Cmd+W, detaches video first.
pub(in crate::app) fn window_should_close(window: &mut Window, cx: &mut App) -> bool {
    let Some(Some(music)) = window.root::<Music>() else {
        return true;
    };
    let close = music.update(cx, |music, cx| {
        music.opening_mini = None;
        if let Some(mini) = &mut music.mini_player {
            mini.return_to_search = music.search.focus_handle(cx).is_focused(window);
        }
        let bounds = restorable_bounds(window, music.window_bounds);
        music.window_bounds = Some(bounds);
        SavedWindow::new(window, bounds, cx).save(WINDOW_FILE);
        music
            .video
            .as_ref()
            .is_none_or(|video| video.close(window, cx))
    });
    #[cfg(windows)]
    crate::os::unmark_app_window(window);
    close
}

/// A close from the app itself, as Cmd+W is, which skips the window's close handler.
pub(crate) fn close_window(window: &mut Window, cx: &mut App) {
    if window_should_close(window, cx) {
        window.remove_window();
    }
}

impl Music {
    pub(in crate::app) fn set_window_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        if !visible {
            self.screen_awake = None;
            self.buffered_redraw = None;
        } else if self.active_id.is_some() || self.library.queue.current().is_some() {
            self.redraw_position(true, cx);
        }
        self.sync_lyric_range();
        if self.stats_open {
            self.sync_stats(cx);
        }
    }

    fn window_closed(&mut self, cx: &mut Context<Self>) {
        self.window_handle = None;
        self.player_page.lyrics_shown = false;
        self.set_window_visible(false, cx);
        self.video_release = None;
        self.video = None;
        self._subscriptions.clear();
        // What belonged to the closed window: its dialogs, drags and fullscreen.
        if matches!(self.overlay_kind(), Some(Overlay::SignIn { .. }))
            && matches!(
                self.account_operation,
                Some(AccountOperation::Connecting(..))
            )
        {
            self.cancel_connection(cx);
        }
        if matches!(self.overlay_kind(), Some(Overlay::PlaylistPicker { .. })) {
            self.catalog_requests.cancel(CatalogTarget::PlaylistChoices);
        }
        self.drop_overlay(cx);
        self.cancel_player_drag();
        self.player_bar
            .update(cx, |bar, _| bar.reset_transient_state());
        self.player_page.drag_pointer = Point::default();
        self.player_page.grab = Point::default();
        self.player_page.autoscrolling = false;
        self.player_page.media_buttons_shown = false;
        for slot in &self.player_page.video_cover_slots {
            slot.set(None);
        }
        self.media_clicked = None;
        self.video_fullscreen = VideoFullscreen::Off;
        self.fullscreen_controls = None;
        if self.playlist_find.take().is_some() {
            self.rebuild_rows();
        }
        if std::mem::take(&mut self.reopen_after_close) {
            let music = cx.entity();
            cx.defer(move |cx| show_window(music, cx));
            return;
        }
        if self.mini_player.is_none() {
            self.enter_background(cx);
        } else {
            // A second launch opens the window through the icon.
            #[cfg(windows)]
            self.show_icon(cx);
        }
    }

    fn mini_player_closed(&mut self, cx: &mut Context<Self>) {
        if self.opening_mini.take().is_some() {
            cx.notify();
        }
        if let Some(mini_player) = self.mini_player.take() {
            mini_player.save();
        }
        if self.window_handle.is_none() {
            self.enter_background(cx);
        }
    }

    /// The last window closed: quits, or keeps playing without one.
    fn enter_background(&mut self, cx: &mut Context<Self>) {
        if cfg!(target_os = "linux") && !self.is_playing() {
            cx.quit();
            return;
        }
        #[cfg(windows)]
        if !self.is_playing() || !self.show_icon(cx) {
            cx.quit();
            return;
        }
        #[cfg(target_os = "macos")]
        self.show_icon(cx);
        self.artwork.clear();
        // By then the window's own memory is free too.
        let closed = cx.background_executor().timer(Duration::from_secs(1));
        cx.background_executor()
            .spawn(async {
                closed.await;
                release_freed_memory();
            })
            .detach();
        self.update_background_lifetime(cx);
    }

    fn is_playing(&self) -> bool {
        self.transport().status == media_controls::PlaybackStatus::Playing
    }

    /// A windowless Linux player needs MPRIS to reopen; a windowless Windows player has
    /// its notification area icon. Each playback change restarts the idle wait.
    pub(in crate::app) fn update_background_lifetime(&mut self, cx: &mut Context<Self>) {
        if !cfg!(any(target_os = "linux", windows))
            || self.window_handle.is_some()
            || self.mini_player.is_some()
        {
            return;
        }
        if cfg!(target_os = "linux") && self.media_controls.is_none() {
            cx.quit();
            return;
        }
        if self.is_playing() {
            self.idle_quit = None;
            return;
        }
        self.idle_quit = Some(cx.spawn(async |_, cx| {
            cx.background_executor().timer(IDLE_QUIT).await;
            cx.update(|cx| cx.quit());
        }));
    }
}

#[cfg(target_os = "macos")]
impl Music {
    fn show_icon(&mut self, cx: &mut Context<Self>) {
        self.menu_bar = menu_bar::show(self.tray_controls().into(), cx);
    }
}

#[cfg(windows)]
impl Music {
    /// Adds the icon, which keeps a windowless player reachable. False when it can't be
    /// shown, as without a taskbar, so closing quits instead of hiding the player.
    fn show_icon(&mut self, cx: &mut Context<Self>) -> bool {
        use crate::notification_area::{self, NotificationIcon, Request};

        if self.notification_icon.is_some() {
            return true;
        }
        let side = notification_area::size();
        let renderer = cx.svg_renderer();
        let image = renderer
            .parse_svg(include_bytes!("../../packaging/tray-icon.svg"))
            .and_then(|svg| {
                let pixels = DevicePixels(side as i32);
                renderer.render_parsed(&svg, SvgSize::ExactSize(size(pixels, pixels)))
            });
        let (requests, received) = async_channel::unbounded();
        let controls = self.tray_controls();
        let icon = image.map_err(anyhow::Error::from).and_then(|image| {
            let pixels = image.as_bytes(0).unwrap_or_default();
            Ok(NotificationIcon::add(side, pixels, controls, requests)?)
        });
        match icon {
            Ok(icon) => self.notification_icon = Some(icon),
            Err(error) => {
                eprintln!("Could not add the notification area icon: {error:#}");
                return false;
            }
        }
        // Ends when the icon goes, which drops its sender.
        cx.spawn(async move |music, cx| {
            while let Ok(request) = received.recv().await {
                match request {
                    Request::PlayPause => {
                        if music.update(cx, |music, cx| music.toggle_play(cx)).is_err() {
                            break;
                        }
                    }
                    Request::Next => {
                        if music.update(cx, |music, cx| music.skip_next(cx)).is_err() {
                            break;
                        }
                    }
                    Request::Previous => {
                        if music.update(cx, |music, cx| music.previous(cx)).is_err() {
                            break;
                        }
                    }
                    Request::Show => {
                        let Some(music) = music.upgrade() else { break };
                        cx.update(|cx| show_window(music, cx));
                    }
                    Request::Quit => cx.update(|cx| cx.quit()),
                    Request::Replace => {
                        let _ = music.update(cx, |music, cx| {
                            music.notification_icon = None;
                            let windowless =
                                music.window_handle.is_none() && music.mini_player.is_none();
                            if !music.show_icon(cx) && windowless {
                                cx.quit();
                            }
                        });
                    }
                }
            }
        })
        .detach();
        true
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{restorable_bounds, window_options};
    use gpui::{AppContext as _, Bounds, Empty, WindowBounds, point, px, size};
    use std::{cell::Cell, rc::Rc, time::Duration};

    #[test]
    fn a_maximized_window_stays_one_while_minimized() {
        let ordinary = Bounds::new(point(px(60.), px(60.)), size(px(700.), px(500.)));
        let seen = Rc::new(Cell::new(None));
        let found = seen.clone();
        gpui_platform::application().run(move |cx| {
            cx.spawn(async move |cx| {
                let executor = cx.background_executor().clone();
                let settle = || executor.timer(Duration::from_millis(500));
                let options = window_options(None, WindowBounds::Windowed(ordinary));
                let window = cx.open_window(options, |_, cx| cx.new(|_| Empty)).unwrap();
                settle().await;
                window
                    .update(cx, |_, window, _| window.zoom_window())
                    .unwrap();
                settle().await;
                let maximized = window
                    .update(cx, |_, window, _| {
                        let last = Some(WindowBounds::Windowed(ordinary));
                        let bounds = restorable_bounds(window, last);
                        window.minimize_window();
                        bounds
                    })
                    .unwrap();
                settle().await;
                let minimized = window
                    .update(cx, |_, window, _| {
                        restorable_bounds(window, Some(maximized))
                    })
                    .unwrap();
                found.set(Some((maximized, minimized)));
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        let expected = WindowBounds::Maximized(ordinary);
        assert_eq!(seen.get(), Some((expected, expected)));
    }
}
