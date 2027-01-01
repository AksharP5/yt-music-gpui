use crate::os::Waker;
use anyhow::{Context, Result, ensure};
use gpui::{Bounds, Pixels, Window};
use std::{
    ffi::c_void,
    sync::{
        Mutex, PoisonError, TryLockError,
        atomic::{AtomicI32, Ordering},
    },
};

#[cfg_attr(unix, path = "video_unix.rs")]
#[cfg_attr(windows, path = "video_windows.rs")]
mod renderer;

use renderer::Renderer;
#[cfg(all(test, windows))]
pub use renderer::draw_first_frame;
pub use renderer::initialize;

const STATUS_DETACHED: i32 = -5;

/// Whether the video can show through a hole in a transparent window. On Windows it
/// always covers an opaque one, which stays black below the video.
pub const SHOWS_THROUGH_WINDOW: bool = cfg!(unix);

/// Where the platform puts the video, which decides how it is positioned.
#[derive(Clone, Copy)]
enum Placement {
    /// A subsurface below the window, positioned in the desktop's logical pixels.
    #[cfg(target_os = "linux")]
    Wayland,
    /// A child window above the app, positioned in physical pixels.
    #[cfg(target_os = "linux")]
    X11,
    /// A view below the app's view, positioned in physical pixels rounded
    /// outward, so it covers every pixel of the hole the transparent window
    /// leaves. The app draws over any overlap.
    #[cfg(target_os = "macos")]
    AppKit,
    /// A picture DirectComposition shows above the app, positioned in physical
    /// pixels.
    #[cfg(windows)]
    Composition,
}

#[derive(Debug, PartialEq)]
struct Geometry {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    pixel_width: i32,
    pixel_height: i32,
}

impl Geometry {
    fn new(bounds: Bounds<Pixels>, scale: f32, placement: Placement) -> Result<Self> {
        let x = f32::from(bounds.origin.x);
        let y = f32::from(bounds.origin.y);
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        ensure!(
            [x, y, width, height, scale]
                .iter()
                .all(|value| value.is_finite())
                && width > 0.
                && height > 0.
                && scale > 0.,
            "Invalid video bounds"
        );
        let (coordinates, buffer_scale) = match placement {
            #[cfg(target_os = "linux")]
            Placement::Wayland => {
                let interface = gpui_linux::interface_scale();
                (interface, scale / interface)
            }
            #[cfg(target_os = "linux")]
            Placement::X11 => (scale, 1.),
            #[cfg(target_os = "macos")]
            Placement::AppKit => (scale, 1.),
            #[cfg(windows)]
            Placement::Composition => (scale, 1.),
        };
        let [left, top, right, bottom] =
            [x, y, x + width, y + height].map(|edge| edge * coordinates);
        let edges = match placement {
            #[cfg(target_os = "linux")]
            Placement::Wayland | Placement::X11 => [left, top, right, bottom].map(f32::round),
            #[cfg(target_os = "macos")]
            Placement::AppKit => [left.floor(), top.floor(), right.ceil(), bottom.ceil()],
            #[cfg(windows)]
            Placement::Composition => [left, top, right, bottom].map(f32::round),
        };
        ensure!(
            edges.iter().all(|edge| edge.is_finite()
                && *edge >= i32::MIN as f32
                && *edge < i32::MAX as f32),
            "Video bounds are too large"
        );
        let [left, top, right, bottom] = edges.map(|edge| edge as i32);
        ensure!(right > left && bottom > top, "Video bounds are empty");
        let width = right
            .checked_sub(left)
            .context("Video bounds are too large")?;
        let height = bottom
            .checked_sub(top)
            .context("Video bounds are too large")?;
        let pixels = [width, height].map(|value| (value as f32 * buffer_scale).round().max(1.));
        ensure!(
            pixels.iter().all(|value| *value < i32::MAX as f32),
            "Video framebuffer is too large"
        );
        Ok(Self {
            x: left,
            y: top,
            width,
            height,
            pixel_width: pixels[0] as i32,
            pixel_height: pixels[1] as i32,
        })
    }
}

pub(crate) struct NativeVideo {
    renderer: Mutex<Option<Renderer>>,
    /// Last renderer status observed by the actor (which wakes on every renderer status
    /// transition), so UI renders read status lock-free without touching the renderer mutex.
    status: AtomicI32,
    placement: Placement,
}

impl NativeVideo {
    pub(crate) fn new(bounds: Bounds<Pixels>, window: &Window) -> Result<Self> {
        let (renderer, placement) = Renderer::new(window)?;
        let video = Self {
            renderer: Mutex::new(Some(renderer)),
            status: AtomicI32::new(0),
            placement,
        };
        video.set_bounds(bounds, window.scale_factor())?;
        video.set_hidden(!window.is_visible());
        Ok(video)
    }

    pub(crate) fn start(&self, core: *mut c_void, wake: &Waker) -> Result<()> {
        let mut renderer = self.renderer.lock().unwrap_or_else(PoisonError::into_inner);
        let renderer = renderer
            .as_mut()
            .context("The video surface was detached")?;
        self.status.store(0, Ordering::Release);
        renderer
            .start(core, wake)
            .inspect_err(|_| self.status.store(-1, Ordering::Release))
            .context("Could not attach the video renderer")
    }

    pub(crate) fn ready(&self) -> Result<bool> {
        Self::decode_status(self.status.load(Ordering::Acquire))
    }

    pub(crate) fn ready_for_player(&self) -> Result<bool> {
        // The actor must observe the last status notification even during a resize.
        let renderer = self
            .renderer
            .lock()
            .map_err(|_| anyhow::anyhow!("The video renderer stopped"))?;
        let status = renderer.as_ref().map_or(STATUS_DETACHED, Renderer::status);
        self.status.store(status, Ordering::Release);
        Self::decode_status(status)
    }

    fn decode_status(status: i32) -> Result<bool> {
        match status {
            0 | 1 => Ok(false),
            2 => Ok(true),
            -1 => anyhow::bail!("Could not initialize the video renderer"),
            -2 => anyhow::bail!("The video renderer stopped. Switch to Audio and try Video again."),
            -3 => anyhow::bail!("The video surface stopped. Switch to Audio and try Video again."),
            -4 => anyhow::bail!("The video display connection stopped"),
            STATUS_DETACHED => anyhow::bail!("The video surface was detached"),
            _ => anyhow::bail!("The video renderer is no longer attached"),
        }
    }

    pub(crate) fn set_bounds(&self, bounds: Bounds<Pixels>, scale: f32) -> Result<bool> {
        let geometry = Geometry::new(bounds, scale, self.placement)?;
        let mut renderer = match self.renderer.try_lock() {
            Ok(renderer) => renderer,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => {
                self.status.store(-2, Ordering::Release);
                anyhow::bail!("The video renderer stopped");
            }
        };
        let Some(renderer) = renderer.as_mut() else {
            return Ok(false);
        };
        renderer.resize(&geometry)?;
        Ok(true)
    }

    pub(crate) fn set_hidden(&self, hidden: bool) {
        let mut renderer = self.renderer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(renderer) = renderer.as_mut() {
            renderer.set_hidden(hidden);
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_source_size(&self, width: i32, height: i32) {
        let mut renderer = self.renderer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(renderer) = renderer.as_mut() {
            renderer.set_source_size(width, height);
        }
    }

    pub(crate) fn uses_cutouts(&self) -> bool {
        match self.placement {
            #[cfg(target_os = "linux")]
            Placement::Wayland => false,
            #[cfg(target_os = "linux")]
            Placement::X11 => true,
            #[cfg(target_os = "macos")]
            Placement::AppKit => false,
            #[cfg(windows)]
            Placement::Composition => true,
        }
    }

    /// X11 and Windows draw the video above the app, so it leaves out the given window
    /// rectangles, where dialogs and menus cover the video, and darkens the rest while
    /// a dialog's backdrop dims the window. Wayland and macOS place the video below the
    /// window, where they already draw over it.
    pub(crate) fn set_cutouts(&self, cutouts: &[Bounds<Pixels>], dimmed: bool, scale: f32) -> bool {
        if !self.uses_cutouts() {
            return true;
        }
        let cutouts: Vec<_> = cutouts
            .iter()
            .filter_map(|bounds| Geometry::new(*bounds, scale, self.placement).ok())
            .collect();
        let mut renderer = match self.renderer.try_lock() {
            Ok(renderer) => renderer,
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Poisoned(_)) => {
                self.status.store(-2, Ordering::Release);
                return false;
            }
        };
        let Some(renderer) = renderer.as_mut() else {
            return false;
        };
        renderer.set_cutouts(&cutouts, dimmed);
        true
    }

    pub(crate) fn stop(&self) {
        let mut renderer = self.renderer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(renderer) = renderer.as_mut() {
            renderer.stop();
            self.status.store(renderer.status(), Ordering::Release);
        }
    }

    pub(crate) fn destroy(&self) {
        // Dropping the renderer waits for its worker and frees its surface.
        self.renderer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.status.store(STATUS_DETACHED, Ordering::Release);
    }
}

impl Drop for NativeVideo {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[cfg(target_os = "linux")]
    #[test]
    fn framebuffer_uses_current_fractional_scale() {
        let bounds = Bounds::new(point(px(190.), px(64.)), size(px(853.), px(499.)));
        let geometry = Geometry::new(bounds, 1.25, Placement::Wayland).unwrap();
        assert_eq!((geometry.width, geometry.height), (853, 499));
        assert_eq!((geometry.pixel_width, geometry.pixel_height), (1066, 624));
        let changed = Geometry::new(bounds, 1.5, Placement::Wayland).unwrap();
        assert_eq!((changed.pixel_width, changed.pixel_height), (1280, 749));
        let x11 = Geometry::new(bounds, 1.25, Placement::X11).unwrap();
        assert_eq!((x11.x, x11.y), (238, 80));
        assert_eq!((x11.pixel_width, x11.pixel_height), (1066, 624));
        let fractional = Bounds::new(point(px(0.3), px(0.3)), size(px(10.2), px(10.2)));
        let x11 = Geometry::new(fractional, 1.5, Placement::X11).unwrap();
        assert_eq!((x11.x, x11.pixel_width), (0, 16));
        assert!(Geometry::new(bounds, f32::NAN, Placement::Wayland).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn view_covers_every_pixel_of_a_fractional_hole() {
        let bounds = Bounds::new(point(px(100.25), px(40.75)), size(px(200.5), px(100.3)));
        let geometry = Geometry::new(bounds, 2., Placement::AppKit).unwrap();
        // The hole spans pixels 200.5 to 601.5 and 81.5 to 282.1.
        assert_eq!((geometry.x, geometry.y), (200, 81));
        assert_eq!((geometry.width, geometry.height), (402, 202));
        assert_eq!((geometry.pixel_width, geometry.pixel_height), (402, 202));
        assert!(Geometry::new(bounds, f32::NAN, Placement::AppKit).is_err());
    }

    #[test]
    fn busy_renderer_defers_bounds_and_cutouts_without_failing_status() {
        #[cfg(target_os = "linux")]
        let placement = Placement::X11;
        #[cfg(target_os = "macos")]
        let placement = Placement::AppKit;
        #[cfg(windows)]
        let placement = Placement::Composition;
        let video = NativeVideo {
            renderer: Mutex::new(None),
            status: AtomicI32::new(2),
            placement,
        };
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(320.), px(180.)));
        let _guard = video.renderer.lock().unwrap();
        assert!(!video.set_bounds(bounds, 1.).unwrap());
        #[cfg(not(target_os = "macos"))]
        assert!(!video.set_cutouts(&[bounds], true, 1.));
        assert!(video.ready().unwrap());
    }
}
