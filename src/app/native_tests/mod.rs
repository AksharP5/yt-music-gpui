//! Native window checks, run individually in a fresh private guest environment.

mod account;
#[cfg(target_os = "linux")]
mod background;
pub(in crate::app) mod keyboard;
pub(super) mod layout;
mod navigation;
mod performance;
mod playback;
mod preparation;
pub(in crate::app) mod render;
mod restart;
mod resume;
mod search;
mod suggestions;
mod sync;

use super::{Music, PlaybackQuery};
use crate::catalog::PlaylistTarget;
use anyhow::{Context as _, Result, ensure};
use gpui::{
    AppContext, AsyncApp, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, PlatformInput, Point, Window, WindowHandle, px,
};
use std::{fs, io::Write, os::unix::fs::MetadataExt, path::PathBuf, process::Command};

/// Exercise the artwork worker and decoder without making a network request.
fn cache_artwork(url: &str, image: image::RgbaImage) {
    use sha1::{Digest, Sha1};

    let cache = crate::dirs::cache().unwrap().join("artwork");
    fs::create_dir_all(&cache).unwrap();
    image
        .save_with_format(
            cache.join(format!("{:x}", Sha1::digest(url.as_bytes()))),
            image::ImageFormat::Png,
        )
        .unwrap();
}

fn restart_phase(test: &str, variable: &str, phases: &[&str]) -> Result<Option<String>> {
    isolate()?;
    if let Ok(phase) = std::env::var(variable) {
        ensure!(
            phases.contains(&phase.as_str()),
            "Unknown restart phase {phase}"
        );
        return Ok(Some(phase));
    }
    let executable = std::env::current_exe()?;
    for phase in phases {
        let output = Command::new(&executable)
            .args(["--ignored", "--exact", test, "--nocapture"])
            .env(variable, phase)
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        println!("{stdout}");
        let completed = format!("RESTART_PHASE_PASSED {phase}");
        ensure!(
            output.status.success() && stdout.lines().any(|line| line == completed),
            "{test} phase {phase} ({}) failed: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(None)
}

fn report_restart_phase(phase: &str) -> Result<()> {
    // AppKit can terminate the process before the Rust result reaches the caller.
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "RESTART_PHASE_PASSED {phase}")?;
    stdout
        .flush()
        .context("Could not flush restart phase completion")
}

// At fractional scale a requested logical size can fall between physical pixels.
fn assert_viewport(window: &Window, requested: gpui::Size<Pixels>) {
    let scale = window.scale_factor();
    assert_eq!(
        window.viewport_size().to_device_pixels(scale),
        requested.to_device_pixels(scale)
    );
}

/// Snap each layout length before adding it to the previous one, just as GPUI does.
fn device_pixel(window: &Window, length: f32) -> u32 {
    (f32::from(window.pixel_snap(px(length))) * window.scale_factor()).round() as u32
}

/// Input dispatch must run outside an update of Music so its listeners can borrow the view.
struct NativeWindow<'a> {
    window: WindowHandle<Music>,
    cx: &'a mut AsyncApp,
}
impl NativeWindow<'_> {
    fn update<R>(
        &mut self,
        f: impl FnOnce(&mut Music, &mut Window, &mut Context<Music>) -> R,
    ) -> R {
        self.window.update(self.cx, f).unwrap()
    }
    fn dispatch(&mut self, events: impl IntoIterator<Item = PlatformInput>) {
        self.cx
            .update_window(self.window.into(), |_, win, cx| {
                for event in events {
                    win.dispatch_event(event, cx);
                }
            })
            .unwrap();
    }

    fn click(&mut self, position: Point<Pixels>, button: MouseButton) {
        self.dispatch(mouse_click(position, button));
    }

    /// The click that makes the previous one, wherever it was, a double-click.
    fn second_click(&mut self, position: Point<Pixels>) {
        self.dispatch(left_click(position).map(|event| match event {
            PlatformInput::MouseDown(down) => PlatformInput::MouseDown(MouseDownEvent {
                click_count: 2,
                ..down
            }),
            PlatformInput::MouseUp(up) => PlatformInput::MouseUp(MouseUpEvent {
                click_count: 2,
                ..up
            }),
            event => event,
        }));
    }

    async fn hover(&mut self, position: Point<Pixels>) {
        self.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        })]);
        self.frame().await;
    }

    async fn press(&mut self, position: Point<Pixels>) {
        let [down, _] = mouse_click(position, MouseButton::Left);
        self.dispatch([down]);
        self.frame().await;
    }

    async fn second_press(&mut self, position: Point<Pixels>) {
        self.dispatch([PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count: 2,
            first_mouse: false,
            modifiers: Default::default(),
        })]);
        self.frame().await;
    }

    async fn drag_to(&mut self, position: Point<Pixels>) {
        self.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        })]);
        self.frame().await;
    }

    fn release(&mut self, position: Point<Pixels>) {
        let [_, up] = mouse_click(position, MouseButton::Left);
        self.dispatch([up]);
    }

    async fn key(&mut self, key: &'static str) {
        render::key(self.window, self.cx, key).await;
    }

    async fn frame(&mut self) {
        render::wait_for_presented_frame(self.window, self.cx).await;
    }
}

/// The check owns the window and returns its foreground task. A timeout or
/// early app exit must fail even if GPUI returned normally.
fn run_window_test(
    name: &'static str,
    timeout: Option<std::time::Duration>,
    start: impl FnOnce(&mut gpui::App) -> gpui::Task<()> + 'static,
) -> Result<()> {
    use std::{cell::Cell, rc::Rc};
    isolate()?;
    let passed = Rc::new(Cell::new(false));
    let completed = passed.clone();
    gpui_platform::application()
        .with_assets(crate::assets::Assets)
        .run(move |cx| {
            crate::assets::load_fonts(cx).unwrap();
            crate::input::init(cx);
            let check = start(cx);
            cx.spawn(async move |cx| {
                check.await;
                completed.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
            if let Some(timeout) = timeout {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(timeout).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
    ensure!(
        passed.get(),
        "{name} exited before completing its assertions"
    );
    Ok(())
}

fn popup(
    origin: gpui::Point<Pixels>,
    size: gpui::Size<Pixels>,
    focus: bool,
    title: Option<&'static str>,
) -> gpui::WindowOptions {
    use gpui::{Bounds, TitlebarOptions, WindowBounds, WindowKind, WindowOptions};
    let mut options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        kind: WindowKind::PopUp,
        focus,
        // A virtual display never activates a window, and GPUI holds inactive ones to 30 fps.
        inactive_frame_interval: None,
        ..Default::default()
    };
    if let Some(title) = title {
        options.titlebar = Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        });
    }
    options
}

/// Intercept requests after guest startup. In-flight worker replies carry the old generations.
fn playlist(id: &str) -> PlaybackQuery {
    let target = PlaylistTarget::from_navigation(&serde_json::json!({
        "watchPlaylistEndpoint": {"playlistId": id}
    }));
    PlaybackQuery::Playlist(target.unwrap().into())
}

fn playlist_id(query: &PlaybackQuery) -> String {
    let PlaybackQuery::Playlist(target) = query else {
        panic!("Expected a playlist's queue");
    };
    target.request()["playlistId"].as_str().unwrap().to_owned()
}

fn intercept_guest_requests(
    view: &mut Music,
    sender: async_channel::Sender<crate::account::Command>,
) {
    view.account_commands.close();
    view.account_worker.take().unwrap().finish().unwrap();
    view.account_commands = sender;
    for target in super::CatalogTarget::ALL {
        view.catalog_requests.cancel(target);
    }
    view.catalog_requests = super::CatalogRequests::new();
    for generation in view.catalog_requests.generations.iter() {
        generation.store(1000, std::sync::atomic::Ordering::Relaxed);
    }
}

fn isolate_playback(view: &mut Music) {
    let (jobs, pending) = async_channel::bounded(1);
    view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
    view.track_state = crate::track_state::Worker::new();
    view.store = None;
    view.media_controls = None;
    view.video = None;
    view.library.volume = 0.;
}

/// The page list's first visible item and how far into it the page has scrolled.
fn page_top(view: &Music) -> (usize, Pixels) {
    let top = view.detail_list.state.logical_scroll_top();
    (top.item_ix, top.offset_in_item)
}

fn session_cursor(view: &Music, value: &str) -> crate::catalog::Continuation {
    crate::catalog::Continuation::from_response(
        value,
        &serde_json::json!({}),
        Some(view.account.as_ref().unwrap().session.clone()),
    )
    .unwrap()
}

pub(in crate::app) fn left_click(position: Point<Pixels>) -> [PlatformInput; 2] {
    mouse_click(position, MouseButton::Left)
}

fn mouse_click(position: Point<Pixels>, button: MouseButton) -> [PlatformInput; 2] {
    [
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            click_count: 1,
            first_mouse: false,
            modifiers: Default::default(),
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            click_count: 1,
            modifiers: Default::default(),
        }),
    ]
}

/// How far a collection row's content sits inside its list item: the page inset
/// when the header scrolls with the rows, past the header column when the
/// header stands beside them.
pub(in crate::app) fn row_left(view: &Music, window: &Window) -> Pixels {
    let layout = view.page_layout(window);
    px(if view.detail_list.inline_header {
        layout.inset
    } else {
        layout.stacked_columns().1
    })
}

pub(in crate::app) fn isolate() -> Result<()> {
    ensure!(
        std::env::var("YT_MUSIC_NATIVE_TESTS").as_deref() == Ok("1"),
        "Set YT_MUSIC_NATIVE_TESTS=1 in a fresh isolated environment"
    );
    let runtime =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("Set private runtime")?);
    let resolved = runtime.canonicalize()?;
    let metadata = fs::metadata(&runtime)?;
    ensure!(
        runtime == resolved
            && runtime.parent() == Some(std::path::Path::new("/tmp"))
            && metadata.is_dir()
            && metadata.mode() & 0o777 == 0o700
            && metadata.uid() == unsafe { libc::geteuid() },
        "Use a fresh owned 0700 runtime directory directly under /tmp"
    );
    let mut homes = Vec::new();
    for key in ["XDG_DATA_HOME", "XDG_CACHE_HOME"] {
        let home = PathBuf::from(std::env::var_os(key).with_context(|| format!("Set {key}"))?);
        ensure!(
            home.starts_with(&runtime) && home != runtime,
            "{key} must be inside the private runtime"
        );
        fs::create_dir_all(&home)?;
        let home = home.canonicalize()?;
        ensure!(
            home.starts_with(&runtime) && home != runtime,
            "{key} must be inside the private runtime"
        );
        homes.push(home);
    }
    ensure!(
        homes[0] != homes[1],
        "Use separate data and cache directories"
    );
    ensure!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS")?.contains("/tmp/"),
        "Run under dbus-run-session"
    );
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    ensure!(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } == 0);
    crate::video::initialize()
}
