use crate::os::Waker;
use anyhow::{Context, Result, ensure};
use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
#[cfg(target_os = "linux")]
use std::ffi::c_ulong;
use std::{
    ffi::c_void,
    os::fd::AsRawFd,
    ptr::NonNull,
    sync::{
        Mutex, PoisonError, TryLockError,
        atomic::{AtomicI32, Ordering},
    },
};

// native/video.c on Linux, native/video_macos.m on macOS.
#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn video_initialize() -> i32;
    fn video_create(display: *mut c_void, parent: *mut c_void) -> *mut c_void;
    fn video_create_x11(parent: c_ulong) -> *mut c_void;
    fn video_set_cutouts(video: *mut c_void, rects: *const i32, count: i32, dimmed: i32) -> i32;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn video_create(app_view: *mut c_void) -> *mut c_void;
    fn video_set_source_size(video: *mut c_void, width: i32, height: i32);
    #[cfg(test)]
    fn video_backing_size(
        pixel_w: i32,
        pixel_h: i32,
        logical_w: i32,
        logical_h: i32,
        source_w: i32,
        source_h: i32,
        out_w: *mut i32,
        out_h: *mut i32,
    );
}

unsafe extern "C" {
    fn video_set_hidden(video: *mut c_void, hidden: i32);
    fn video_start(video: *mut c_void, core: *mut c_void, wake: i32) -> i32;
    fn video_resize(
        video: *mut c_void,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        pixel_width: i32,
        pixel_height: i32,
    ) -> i32;
    fn video_status(video: *mut c_void) -> i32;
    fn video_stop(video: *mut c_void);
    fn video_destroy(video: *mut c_void);
}

const STATUS_DETACHED: i32 = -5;

pub const SUPPORTED: bool = true;

/// `VIDEO_CUTOUTS` in native/video.c.
#[cfg(target_os = "linux")]
const CUTOUTS: usize = 4;

/// Call before GPUI or libmpv starts: hardware decoders can also use Xlib.
#[cfg(target_os = "linux")]
pub fn initialize() -> Result<()> {
    ensure!(
        unsafe { video_initialize() } != 0,
        "Could not initialize native video threading"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn initialize() -> Result<()> {
    Ok(())
}

/// Where the platform puts the video, which decides how it is positioned.
#[derive(Clone, Copy)]
enum Placement {
    /// A subsurface below the window, positioned in logical pixels.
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
            Placement::Wayland => (1., scale),
            #[cfg(target_os = "linux")]
            Placement::X11 => (scale, 1.),
            #[cfg(target_os = "macos")]
            Placement::AppKit => (scale, 1.),
        };
        let [left, top, right, bottom] =
            [x, y, x + width, y + height].map(|edge| edge * coordinates);
        let edges = match placement {
            #[cfg(target_os = "linux")]
            Placement::Wayland | Placement::X11 => [left, top, right, bottom].map(f32::round),
            #[cfg(target_os = "macos")]
            Placement::AppKit => [left.floor(), top.floor(), right.ceil(), bottom.ceil()],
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
            pixels
                .iter()
                .all(|value| value.is_finite() && *value < i32::MAX as f32),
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
    handle: Mutex<Option<NonNull<c_void>>>,
    /// Last renderer status observed by the actor (which wakes on every C status transition),
    /// so UI renders read status lock-free without touching the handle mutex.
    status: AtomicI32,
    placement: Placement,
}

// All calls into this handle are serialized. Only start/stop cross to the actor;
// creation and geometry use the live window; close/quit fence background cleanup.
unsafe impl Send for NativeVideo {}
unsafe impl Sync for NativeVideo {}

impl NativeVideo {
    pub(crate) fn new(bounds: Bounds<Pixels>, window: &Window) -> Result<Self> {
        let display = HasDisplayHandle::display_handle(window)?.as_raw();
        let handle = HasWindowHandle::window_handle(window)?.as_raw();
        let (handle, placement) = match (display, handle) {
            #[cfg(target_os = "linux")]
            (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) => (
                unsafe { video_create(display.display.as_ptr(), handle.surface.as_ptr()) },
                Placement::Wayland,
            ),
            #[cfg(target_os = "linux")]
            (RawDisplayHandle::Xcb(_), RawWindowHandle::Xcb(handle)) => (
                unsafe { video_create_x11(handle.window.get().into()) },
                Placement::X11,
            ),
            #[cfg(target_os = "macos")]
            (RawDisplayHandle::AppKit(_), RawWindowHandle::AppKit(handle)) => (
                unsafe { video_create(handle.ns_view.as_ptr()) },
                Placement::AppKit,
            ),
            _ => anyhow::bail!("Native video requires Wayland, X11 or macOS"),
        };
        let handle = NonNull::new(handle).context("Could not create the native video surface")?;
        let video = Self {
            handle: Mutex::new(Some(handle)),
            status: AtomicI32::new(0),
            placement,
        };
        video.set_bounds(bounds, window.scale_factor())?;
        video.set_hidden(!window.is_visible());
        Ok(video)
    }

    pub(crate) fn start(&self, core: *mut c_void, wake: &Waker) -> Result<()> {
        let handle = self.handle.lock().unwrap_or_else(PoisonError::into_inner);
        let handle = handle.context("The video surface was detached")?;
        self.status.store(0, Ordering::Release);
        let started = unsafe { video_start(handle.as_ptr(), core, wake.notify_fd().as_raw_fd()) };
        if started == 0 {
            self.status.store(-1, Ordering::Release);
            anyhow::bail!("Could not attach the video renderer");
        }
        Ok(())
    }

    pub(crate) fn ready(&self) -> Result<bool> {
        Self::decode_status(self.status.load(Ordering::Acquire))
    }

    pub(crate) fn ready_for_player(&self) -> Result<bool> {
        // The actor must observe the last status notification even during a resize.
        let handle = self
            .handle
            .lock()
            .map_err(|_| anyhow::anyhow!("The video renderer stopped"))?;
        let Some(handle) = *handle else {
            self.status.store(STATUS_DETACHED, Ordering::Release);
            return Self::decode_status(STATUS_DETACHED);
        };
        let status = unsafe { video_status(handle.as_ptr()) };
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
        let handle = match self.handle.try_lock() {
            Ok(handle) => handle,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => {
                self.status.store(-2, Ordering::Release);
                anyhow::bail!("The video renderer stopped");
            }
        };
        let Some(handle) = *handle else {
            return Ok(false);
        };
        ensure!(
            unsafe {
                video_resize(
                    handle.as_ptr(),
                    geometry.x,
                    geometry.y,
                    geometry.width,
                    geometry.height,
                    geometry.pixel_width,
                    geometry.pixel_height,
                )
            } != 0,
            "Could not resize the video surface"
        );
        Ok(true)
    }

    pub(crate) fn set_hidden(&self, hidden: bool) {
        if let Some(handle) = *self.handle.lock().unwrap_or_else(PoisonError::into_inner) {
            // SAFETY: the handle remains live under the lock and the renderer serializes visibility changes.
            unsafe { video_set_hidden(handle.as_ptr(), i32::from(hidden)) };
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_source_size(&self, width: i32, height: i32) {
        if let Some(handle) = *self.handle.lock().unwrap_or_else(PoisonError::into_inner) {
            // SAFETY: the handle remains live under the lock and the renderer serializes size updates.
            unsafe { video_set_source_size(handle.as_ptr(), width, height) };
        }
    }

    pub(crate) fn uses_cutouts(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(self.placement, Placement::X11)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// X11 draws the video window above the app, so it leaves out the given window
    /// rectangles, where dialogs and menus cover the video, and darkens the rest while
    /// a dialog's backdrop dims the window. Wayland and macOS place the video below the
    /// window, where they already draw over it.
    #[cfg(target_os = "macos")]
    pub(crate) fn set_cutouts(&self, _: &[Bounds<Pixels>], _: bool, _: f32) -> bool {
        true
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_cutouts(&self, cutouts: &[Bounds<Pixels>], dimmed: bool, scale: f32) -> bool {
        if !matches!(self.placement, Placement::X11) {
            return true;
        }
        let mut rects = [0i32; CUTOUTS * 4];
        let mut count = 0usize;
        for cutout in cutouts
            .iter()
            .filter_map(|bounds| Geometry::new(*bounds, scale, Placement::X11).ok())
            .take(CUTOUTS)
        {
            let offset = count * 4;
            rects[offset] = cutout.x;
            rects[offset + 1] = cutout.y;
            rects[offset + 2] = cutout.width;
            rects[offset + 3] = cutout.height;
            count += 1;
        }
        let handle = match self.handle.try_lock() {
            Ok(handle) => handle,
            Err(TryLockError::WouldBlock) => return false,
            Err(TryLockError::Poisoned(_)) => {
                self.status.store(-2, Ordering::Release);
                return false;
            }
        };
        if let Some(handle) = *handle {
            unsafe {
                video_set_cutouts(
                    handle.as_ptr(),
                    rects.as_ptr(),
                    count as i32,
                    i32::from(dimmed),
                )
            };
            true
        } else {
            false
        }
    }

    pub(crate) fn stop(&self) {
        if let Some(handle) = *self.handle.lock().unwrap_or_else(PoisonError::into_inner) {
            unsafe { video_stop(handle.as_ptr()) };
            self.status
                .store(unsafe { video_status(handle.as_ptr()) }, Ordering::Release);
        }
    }

    pub(crate) fn destroy(&self) {
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            unsafe { video_destroy(handle.as_ptr()) };
        }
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

    #[cfg(target_os = "macos")]
    #[test]
    fn backing_size_caps_oversized_retina_surfaces_without_downscaling_video() {
        let size = |pw, ph, lw, lh, sw, sh| {
            let (mut w, mut h) = (0, 0);
            unsafe { video_backing_size(pw, ph, lw, lh, sw, sh, &mut w, &mut h) };
            (w, h)
        };
        // 720p in 2x Retina fullscreen (2880x1656, logical 1440x828) stays at 1x logical.
        assert_eq!(size(2880, 1656, 1440, 828, 1280, 720), (1440, 828));
        // 1080p in 2x Retina fullscreen keeps all 1080p pixels at the view's aspect ratio.
        assert_eq!(size(2880, 1656, 1440, 828, 1920, 1080), (1920, 1104));
        // 4K in 2x Retina fullscreen uses the full panel backing resolution.
        assert_eq!(size(2880, 1656, 1440, 828, 3840, 2160), (2880, 1656));
        // 720p in a small windowed viewport (973x548) keeps full Retina resolution.
        assert_eq!(size(973, 548, 487, 274, 1280, 720), (973, 548));
        // 360p in fullscreen never shrinks below 1x logical so captions stay sharp.
        assert_eq!(size(2880, 1656, 1440, 828, 640, 360), (1440, 828));
        // Portrait 720x1280 in fullscreen preserves all 1280 vertical pixels.
        assert_eq!(size(2880, 1656, 1440, 828, 720, 1280), (2226, 1280));
        // Unknown source size starts at 1x logical until video-params arrives.
        assert_eq!(size(2880, 1656, 1440, 828, 0, 0), (1440, 828));
        // 1x non-Retina displays always match physical pixels.
        assert_eq!(size(1920, 1080, 1920, 1080, 1280, 720), (1920, 1080));
    }

    #[test]
    fn busy_handle_defers_bounds_and_cutouts_without_failing_status() {
        #[cfg(target_os = "linux")]
        let placement = Placement::X11;
        #[cfg(target_os = "macos")]
        let placement = Placement::AppKit;
        let video = NativeVideo {
            handle: Mutex::new(None),
            status: AtomicI32::new(2),
            placement,
        };
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(320.), px(180.)));
        let _guard = video.handle.lock().unwrap();
        assert!(!video.set_bounds(bounds, 1.).unwrap());
        #[cfg(target_os = "linux")]
        assert!(!video.set_cutouts(&[bounds], true, 1.));
        assert!(video.ready().unwrap());
    }
}
