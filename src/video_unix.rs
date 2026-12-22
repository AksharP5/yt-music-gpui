//! The C renderers: native/video.c on Linux, native/video_macos.m on macOS.

use super::{Geometry, Placement};
use crate::os::Waker;
use anyhow::{Context, Result, ensure};
use gpui::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
#[cfg(target_os = "linux")]
use std::ffi::c_ulong;
use std::{ffi::c_void, os::fd::AsRawFd, ptr::NonNull};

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

/// `VIDEO_CUTOUTS` in native/video.c.
#[cfg(target_os = "linux")]
const CUTOUTS: usize = 8;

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

pub(super) struct Renderer(NonNull<c_void>);

// `NativeVideo` serializes every call. Only start and stop cross to the actor; creation
// and geometry use the live window; close and quit fence background cleanup.
unsafe impl Send for Renderer {}

impl Renderer {
    pub(super) fn new(window: &Window) -> Result<(Self, Placement)> {
        let display = HasDisplayHandle::display_handle(window)?.as_raw();
        let handle = HasWindowHandle::window_handle(window)?.as_raw();
        let (video, placement) = match (display, handle) {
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
        let video = NonNull::new(video).context("Could not create the native video surface")?;
        Ok((Self(video), placement))
    }

    pub(super) fn start(&mut self, core: *mut c_void, wake: &Waker) -> Result<()> {
        let started = unsafe { video_start(self.0.as_ptr(), core, wake.notify_fd().as_raw_fd()) };
        ensure!(started != 0, "Could not start the video thread");
        Ok(())
    }

    pub(super) fn status(&self) -> i32 {
        unsafe { video_status(self.0.as_ptr()) }
    }

    pub(super) fn resize(&mut self, geometry: &Geometry) -> Result<()> {
        ensure!(
            unsafe {
                video_resize(
                    self.0.as_ptr(),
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
        Ok(())
    }

    pub(super) fn set_hidden(&mut self, hidden: bool) {
        unsafe { video_set_hidden(self.0.as_ptr(), i32::from(hidden)) };
    }

    #[cfg(target_os = "macos")]
    pub(super) fn set_source_size(&mut self, width: i32, height: i32) {
        unsafe { video_set_source_size(self.0.as_ptr(), width, height) };
    }

    #[cfg(target_os = "linux")]
    pub(super) fn set_cutouts(&mut self, cutouts: &[Geometry], dimmed: bool) {
        let rects: Vec<i32> = cutouts
            .iter()
            .take(CUTOUTS)
            .flat_map(|cutout| [cutout.x, cutout.y, cutout.width, cutout.height])
            .collect();
        unsafe {
            video_set_cutouts(
                self.0.as_ptr(),
                rects.as_ptr(),
                (rects.len() / 4) as i32,
                i32::from(dimmed),
            )
        };
    }

    /// AppKit shows the video below the app, which draws over it.
    #[cfg(target_os = "macos")]
    pub(super) fn set_cutouts(&mut self, _: &[Geometry], _: bool) {}

    pub(super) fn stop(&mut self) {
        unsafe { video_stop(self.0.as_ptr()) };
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe { video_destroy(self.0.as_ptr()) };
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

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
}
