//! Keeps the screen on, without a screensaver or lock, until dropped.

use gpui::{App, Window};

/// Desktops listen in one of two places, and many in both.
#[cfg(target_os = "linux")]
pub struct ScreenAwake {
    _desktop: gpui::Task<()>,
    _compositor: Option<IdleInhibitor>,
}

#[cfg(target_os = "linux")]
impl ScreenAwake {
    pub fn new(window: &Window, cx: &App) -> Self {
        Self {
            _desktop: cx.background_executor().spawn(async {
                if let Err(error) = hold().await {
                    eprintln!("The desktop can't keep the screen on: {error}");
                }
            }),
            _compositor: IdleInhibitor::new(window),
        }
    }
}

/// Desktops end the request when the connection that made it closes.
#[cfg(target_os = "linux")]
async fn hold() -> zbus::Result<()> {
    const NAME: &str = "org.freedesktop.ScreenSaver";
    let connection = zbus::Connection::session().await?;
    connection
        .call_method(
            Some(NAME),
            "/org/freedesktop/ScreenSaver",
            Some(NAME),
            "Inhibit",
            &("YouTube Music", "Playing a video"),
        )
        .await?;
    std::future::pending().await
}

#[cfg(target_os = "linux")]
use wayland::IdleInhibitor;

/// The Wayland request, which reaches idle programs like swayidle.
#[cfg(target_os = "linux")]
mod wayland {
    use gpui::Window;
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::{Backend, ObjectId},
        delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
    };
    use wayland_protocols::wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    };

    struct State;

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    delegate_noop!(State: ZwpIdleInhibitManagerV1);
    delegate_noop!(State: ZwpIdleInhibitorV1);

    pub struct IdleInhibitor {
        connection: Connection,
        inhibitor: ZwpIdleInhibitorV1,
    }

    impl IdleInhibitor {
        /// `None` on X11 and where the compositor doesn't offer this, as on GNOME.
        pub fn new(window: &Window) -> Option<Self> {
            let RawDisplayHandle::Wayland(display) =
                HasDisplayHandle::display_handle(window).ok()?.as_raw()
            else {
                return None;
            };
            let RawWindowHandle::Wayland(surface) =
                HasWindowHandle::window_handle(window).ok()?.as_raw()
            else {
                return None;
            };
            // SAFETY: the app lets go of the screen before its window and display close.
            let connection = Connection::from_backend(unsafe {
                Backend::from_foreign_display(display.display.as_ptr().cast())
            });
            // SAFETY: as above, and the pointer is the window's own surface.
            let surface = unsafe {
                ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast())
            };
            let surface = WlSurface::from_id(&connection, surface.ok()?).ok()?;
            let (globals, queue) = registry_queue_init::<State>(&connection).ok()?;
            let queue = queue.handle();
            let manager: ZwpIdleInhibitManagerV1 = globals.bind(&queue, 1..=1, ()).ok()?;
            let inhibitor = manager.create_inhibitor(&surface, &queue, ());
            manager.destroy();
            let _ = connection.flush();
            Some(Self {
                connection,
                inhibitor,
            })
        }
    }

    impl Drop for IdleInhibitor {
        fn drop(&mut self) {
            self.inhibitor.destroy();
            let _ = self.connection.flush();
        }
    }
}

#[cfg(target_os = "macos")]
pub struct ScreenAwake(
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
);

#[cfg(target_os = "macos")]
impl ScreenAwake {
    pub fn new(_: &Window, _: &App) -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, ns_string};

        Self(
            NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::IdleDisplaySleepDisabled,
                ns_string!("Playing a video"),
            ),
        )
    }
}

#[cfg(target_os = "macos")]
impl Drop for ScreenAwake {
    fn drop(&mut self) {
        // SAFETY: `beginActivityWithOptions:reason:` returned it.
        unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

/// Windows keeps one request per thread, so only the main thread holds one.
#[cfg(windows)]
pub struct ScreenAwake;

#[cfg(windows)]
impl ScreenAwake {
    pub fn new(_: &Window, _: &App) -> Self {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState,
        };

        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED) };
        Self
    }
}

#[cfg(windows)]
impl Drop for ScreenAwake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};

        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}
