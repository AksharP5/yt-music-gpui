//! The app's window and process lifetime. Music lives on the app, not its window. On macOS
//! closing the window never quits, and the Dock opens it again. On Linux music keeps playing
//! if a second launch can reopen the window through MPRIS Raise. Windows has
//! no tray or media controls to reach a windowless app, so closing there quits.

use super::*;

/// How long a windowless Linux app waits without playing before it quits.
#[cfg(not(test))]
const IDLE_QUIT: Duration = Duration::from_secs(30 * 60);
#[cfg(test)]
pub(in crate::app) const IDLE_QUIT: Duration = Duration::from_secs(2);

/// Holds Music while it has no window. Released on quit so its destructor saves the position.
struct Running(Entity<Music>);

impl Global for Running {}

pub fn launch(startup: Startup, home: Option<HomePrefetch>, cx: &mut App) -> anyhow::Result<()> {
    open(cx, move |window, cx| Music::new(startup, home, window, cx)).map(drop)
}

/// The Dock icon was clicked with no window open.
#[cfg(target_os = "macos")]
pub fn reopen(cx: &mut App) {
    if let Some(Running(music)) = cx.try_global::<Running>() {
        show_window(music.clone(), cx);
    }
}

pub(in crate::app) fn open(
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<Music>) -> Music,
) -> anyhow::Result<WindowHandle<Music>> {
    // The close rules below decide when to quit, on every platform.
    cx.set_quit_mode(QuitMode::Explicit);
    let window = cx.open_window(window_options(centered(cx)), |window, cx| {
        cx.new(|cx| build(window, cx))
    })?;
    cx.set_global(Running(window.entity(cx)?));
    cx.on_app_quit(|cx| {
        if cx.has_global::<Running>() {
            cx.remove_global::<Running>();
        }
        async {}
    })
    .detach();
    cx.on_window_closed(|cx, id| {
        let Some(Running(music)) = cx.try_global::<Running>() else {
            return;
        };
        music.clone().update(cx, |music, cx| {
            if music
                .window_handle
                .is_some_and(|window| window.window_id() == id)
            {
                music.window_closed(cx);
            }
        });
    })
    .detach();
    cx.activate(true);
    Ok(window)
}

fn centered(cx: &App) -> WindowBounds {
    WindowBounds::Windowed(Bounds::centered(None, size(px(1320.), px(860.)), cx))
}

fn window_options(bounds: WindowBounds) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(bounds),
        // The phone layout below 616 px is checked against the web down to 360 px.
        window_min_size: Some(size(px(360.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("YouTube Music".into()),
            ..Default::default()
        }),
        app_id: Some("yt-music-gpui".into()),
        ..Default::default()
    }
}

/// Raises the window, or opens a new one where the last one closed.
pub(in crate::app) fn show_window(music: Entity<Music>, cx: &mut App) {
    if let Some(window) = music.read(cx).window_handle {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let bounds = music.read(cx).window_bounds.unwrap_or_else(|| centered(cx));
    let opened = cx.open_window(window_options(bounds), |window, cx| {
        music.update(cx, |music, cx| music.attach_window(window, cx));
        music.clone()
    });
    match opened {
        Ok(_) => {
            #[cfg(target_os = "macos")]
            menu_bar::hide(cx);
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
    music.update(cx, |music, cx| {
        // A window closed from fullscreen opens again beside the others. macOS reports
        // the frame with its title bar but opens windows by their content size.
        music.window_bounds = Some(match window.window_bounds() {
            WindowBounds::Windowed(bounds) => {
                WindowBounds::Windowed(Bounds::new(bounds.origin, window.viewport_size()))
            }
            WindowBounds::Fullscreen(bounds) => WindowBounds::Windowed(bounds),
            bounds => bounds,
        });
        music
            .video
            .as_ref()
            .is_none_or(|video| video.close(window, cx))
    })
}

/// Cmd+W, which skips the window's close handler.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(crate) fn close_window(window: &mut Window, cx: &mut App) {
    if window_should_close(window, cx) {
        window.remove_window();
    }
}

impl Music {
    fn window_closed(&mut self, cx: &mut Context<Self>) {
        self.window_handle = None;
        self.video = None;
        self._subscriptions.clear();
        // What belonged to the closed window: its dialogs, drags and fullscreen.
        self.drop_overlay(cx);
        self.overlay_subscription = None;
        self.drag = None;
        self.video_click = None;
        self.video_fullscreen = false;
        if cfg!(windows) || (cfg!(target_os = "linux") && !self.is_playing()) {
            cx.quit();
            return;
        }
        #[cfg(target_os = "macos")]
        menu_bar::show(cx);
        if self.playlist_find.take().is_some() {
            self.rebuild_rows();
        }
        self.update_background_lifetime(cx);
    }

    fn is_playing(&self) -> bool {
        self.transport().status == media_controls::PlaybackStatus::Playing
    }

    /// A windowless Linux player needs MPRIS to reopen. With controls available, each
    /// playback change restarts the idle wait.
    pub(in crate::app) fn update_background_lifetime(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "linux") || self.window_handle.is_some() {
            return;
        }
        if self.media_controls.is_none() {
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
