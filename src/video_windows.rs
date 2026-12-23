//! Draws mpv's video over the app. A worker thread renders each frame with libmpv's
//! Direct3D 11 API into a swap chain that DirectComposition shows above what GPUI draws
//! in the same window. The picture is not a window of its own, so the pointer and the
//! keyboard keep reaching the app, and it moves, minimizes and closes with the app's window.

use super::{Geometry, Placement};
use crate::os::{AsWaitable, Waker, wait_readable};
use anyhow::{Context, Result, bail, ensure};
use gpui::Window;
use libloading::os::windows::Library;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::{c_char, c_int, c_void},
    os::windows::io::AsRawHandle,
    ptr::{null_mut, without_provenance_mut},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicI32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext1,
                ID3D11RenderTargetView, ID3D11Texture2D,
            },
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionEffectGroup,
                IDCompositionTarget, IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
                },
                DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice2, IDXGIFactory2, IDXGISwapChain1,
            },
        },
    },
    core::Interface,
};

const LOADING: i32 = 1;
const SHOWN: i32 = 2;
const STOPPED: i32 = 3;
const START_FAILED: i32 = -1;
const RENDER_FAILED: i32 = -2;
const SURFACE_FAILED: i32 = -3;

/// What music.youtube.com's 30% black dialog backdrop leaves of the picture.
const DIMMED: f32 = 0.7;

pub fn initialize() -> Result<()> {
    Ok(())
}

/// The app's window, which outlives the renderer: closing it waits for the video to detach.
#[derive(Clone, Copy)]
struct AppWindow(isize);

impl AppWindow {
    fn handle(self) -> HWND {
        HWND(without_provenance_mut(self.0.cast_unsigned()))
    }
}

pub(super) struct Renderer {
    window: AppWindow,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    status: AtomicI32,
    view: Mutex<View>,
    changed: Condvar,
}

#[derive(Clone, Default)]
struct View {
    stop: bool,
    /// mpv may have a new frame.
    updated: bool,
    /// The fields below changed since the last frame.
    dirty: bool,
    hidden: bool,
    /// In window pixels, as are the cutouts.
    bounds: RECT,
    cutouts: Vec<RECT>,
    dimmed: bool,
}

impl Shared {
    fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut View)) {
        change(&mut self.view());
        self.changed.notify_one();
    }

    /// The view to draw next, once something in it changed.
    fn next(&self) -> View {
        let mut view = self
            .changed
            .wait_while(self.view(), |view| {
                !view.updated && !view.dirty && !view.stop
            })
            .unwrap_or_else(PoisonError::into_inner);
        let next = view.clone();
        view.updated = false;
        view.dirty = false;
        next
    }

    /// Wakes the player only when the status changes, never once per frame.
    fn set_status(&self, status: i32, wake: &Waker) {
        if self.status.swap(status, Ordering::AcqRel) != status {
            wake.wake();
        }
    }
}

fn rect(geometry: &Geometry) -> RECT {
    RECT {
        left: geometry.x,
        top: geometry.y,
        right: geometry.x + geometry.width,
        bottom: geometry.y + geometry.height,
    }
}

impl Renderer {
    pub(super) fn new(window: &Window) -> Result<(Self, Placement)> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)?.as_raw()
        else {
            bail!("Native video requires a Win32 window");
        };
        let renderer = Self {
            window: AppWindow(handle.hwnd.get()),
            shared: Arc::new(Shared {
                status: AtomicI32::new(0),
                view: Mutex::default(),
                changed: Condvar::new(),
            }),
            worker: None,
        };
        Ok((renderer, Placement::Composition))
    }

    /// Creating the renderer can take hundreds of milliseconds, so the worker does it and
    /// the player observes the status.
    pub(super) fn start(&mut self, core: *mut c_void, wake: &Waker) -> Result<()> {
        ensure!(self.worker.is_none(), "The video thread is already running");
        let wake = wake
            .try_clone()
            .context("Could not share the player's event")?;
        let shared = self.shared.clone();
        let window = self.window;
        shared.status.store(0, Ordering::Release);
        shared.change(|view| {
            view.stop = false;
            view.dirty = true;
        });
        // The player stops this renderer, which joins the worker, before it frees the core.
        let core = core.expose_provenance();
        let worker = thread::Builder::new().name("video".into()).spawn(move || {
            let core = std::ptr::with_exposed_provenance_mut(core);
            let status = match show(core, window, &shared, &wake) {
                Ok(()) => STOPPED,
                Err((status, error)) => {
                    eprintln!("Could not show the video: {error:#}");
                    status
                }
            };
            shared.set_status(status, &wake);
        })?;
        self.worker = Some(worker);
        Ok(())
    }

    /// Zero before start, one before the first frame shows, two after it, three after stop
    /// and negative after a failure.
    pub(super) fn status(&self) -> i32 {
        self.shared.status.load(Ordering::Acquire)
    }

    pub(super) fn resize(&mut self, geometry: &Geometry) -> Result<()> {
        let bounds = rect(geometry);
        self.shared.change(|view| {
            view.dirty |= view.bounds != bounds;
            view.bounds = bounds;
        });
        Ok(())
    }

    pub(super) fn set_hidden(&mut self, hidden: bool) {
        self.shared.change(|view| {
            // Redraw even a paused frame when the window is shown again.
            view.dirty |= view.hidden && !hidden;
            view.hidden = hidden;
        });
    }

    pub(super) fn set_cutouts(&mut self, cutouts: &[Geometry], dimmed: bool) {
        let cutouts: Vec<_> = cutouts.iter().map(rect).collect();
        self.shared.change(|view| {
            view.dirty |= view.cutouts != cutouts || view.dimmed != dimmed;
            view.cutouts = cutouts;
            view.dimmed = dimmed;
        });
    }

    pub(super) fn stop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        self.shared.change(|view| view.stop = true);
        if worker.join().is_err() {
            self.shared.status.store(RENDER_FAILED, Ordering::Release);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs on the worker until the renderer stops. A failure carries the status to report.
fn show(
    core: *mut c_void,
    window: AppWindow,
    shared: &Shared,
    wake: &Waker,
) -> Result<(), (i32, anyhow::Error)> {
    let started = Surface::new(window).and_then(|surface| {
        let video = VideoOutput::new(core, &surface.device, shared)?;
        Ok((surface, video))
    });
    // Declared after the surface, so mpv lets go of the device first.
    let (mut surface, video) = started.map_err(|error| (START_FAILED, error))?;
    shared.set_status(LOADING, wake);
    loop {
        let view = shared.next();
        if view.stop {
            return Ok(());
        }
        let updated = video.update();
        if view.bounds == RECT::default() || !(view.dirty || updated) {
            continue;
        }
        let frame = if view.hidden {
            None
        } else {
            let frame = surface.next_frame(&view.bounds);
            Some(frame.map_err(|error| (SURFACE_FAILED, error))?)
        };
        video
            .render(frame.as_ref())
            .map_err(|error| (RENDER_FAILED, error))?;
        let shown = frame.is_some();
        if shown {
            surface
                .present(&view)
                .map_err(|error| (SURFACE_FAILED, error))?;
        }
        // mpv expects the timing report even for skipped frames.
        video.report_swap();
        if shown {
            shared.set_status(SHOWN, wake);
        }
    }
}

/// The picture above GPUI's own.
struct Surface {
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    dxgi: IDXGIDevice2,
    factory: IDXGIFactory2,
    frames: Option<Frames>,
    drawn: Waker,
    composition: IDCompositionDevice,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
    effect: IDCompositionEffectGroup,
    /// Where the picture was last placed, and whether it was dimmed.
    placed: Option<(RECT, bool)>,
}

/// The frames of a picture of one size.
struct Frames {
    size: (u32, u32),
    swap_chain: IDXGISwapChain1,
    /// The frame to draw next: Direct3D 11 keeps that in buffer 0.
    next: ID3D11Texture2D,
}

impl Surface {
    fn new(window: AppWindow) -> Result<Self> {
        let device = device()?;
        let dxgi: IDXGIDevice2 = device.cast()?;
        let context: ID3D11DeviceContext1 = unsafe { device.GetImmediateContext()? }.cast()?;
        let factory: IDXGIFactory2 = unsafe { dxgi.GetAdapter()?.GetParent()? };
        let composition: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi) }?;
        // Topmost puts it above the target GPUI draws the app into.
        let target = unsafe { composition.CreateTargetForHwnd(window.handle(), true) }
            .context("Could not place the video in the window")?;
        let visual = unsafe { composition.CreateVisual() }?;
        let effect = unsafe { composition.CreateEffectGroup() }?;
        unsafe { visual.SetEffect(&effect) }?;
        Ok(Self {
            device,
            context,
            dxgi,
            factory,
            frames: None,
            drawn: Waker::new()?,
            composition,
            target,
            visual,
            effect,
            placed: None,
        })
    }

    /// Where to draw the next frame. Resizing a swap chain blanks the picture until its next
    /// frame, so each size gets its own, and the last one stays on screen until `present`
    /// replaces it.
    fn next_frame(&mut self, bounds: &RECT) -> Result<ID3D11Texture2D> {
        let size = (
            (bounds.right - bounds.left).cast_unsigned(),
            (bounds.bottom - bounds.top).cast_unsigned(),
        );
        if let Some(frames) = &self.frames
            && frames.size == size
        {
            return Ok(frames.next.clone());
        }
        let description = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            // With two, mpv would draw into the frame still on screen, which flickers black.
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swap_chain = unsafe {
            self.factory
                .CreateSwapChainForComposition(&self.device, &description, None)
        }
        .context("Could not create the video's swap chain")?;
        let next: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0) }?;
        self.frames = Some(Frames {
            size,
            swap_chain,
            next: next.clone(),
        });
        Ok(next)
    }

    fn present(&mut self, view: &View) -> Result<()> {
        let frames = self.frames.as_ref().context("The video has no frames")?;
        if !view.cutouts.is_empty() {
            self.cut_out(&frames.next, view)?;
        }
        unsafe { frames.swap_chain.Present(1, DXGI_PRESENT(0)) }
            .ok()
            .context("Could not present the video")?;
        let placed = Some((view.bounds, view.dimmed));
        if self.placed != placed {
            self.finish_drawing()?;
            unsafe {
                self.visual.SetContent(&frames.swap_chain)?;
                self.visual.SetOffsetX2(view.bounds.left as f32)?;
                self.visual.SetOffsetY2(view.bounds.top as f32)?;
                // The app paints black below the video, so fading it darkens it.
                self.effect
                    .SetOpacity2(if view.dimmed { DIMMED } else { 1. })?;
                if self.placed.is_none() {
                    self.target.SetRoot(&self.visual)?;
                }
                self.composition.Commit()?;
            }
            self.placed = placed;
        }
        Ok(())
    }

    /// Waits for the GPU, as a new swap chain shows nothing until its first frame is done.
    fn finish_drawing(&self) -> Result<()> {
        self.drawn.drain()?;
        let event = self.drawn.as_waitable();
        unsafe { self.dxgi.EnqueueSetEvent(HANDLE(event.as_raw_handle())) }?;
        wait_readable([Some(event)], Some(Instant::now() + Duration::from_secs(1)))?;
        Ok(())
    }

    /// Clears the frame where the app's own dialogs and menus must show through it.
    fn cut_out(&self, frame: &ID3D11Texture2D, view: &View) -> Result<()> {
        let mut target: Option<ID3D11RenderTargetView> = None;
        unsafe {
            self.device
                .CreateRenderTargetView(frame, None, Some(&mut target))?
        };
        let target = target.context("The video's buffer cannot be cleared")?;
        let rects: Vec<_> = view
            .cutouts
            .iter()
            .map(|cutout| RECT {
                left: cutout.left - view.bounds.left,
                top: cutout.top - view.bounds.top,
                right: cutout.right - view.bounds.left,
                bottom: cutout.bottom - view.bounds.top,
            })
            .collect();
        unsafe { self.context.ClearView(&target, &[0.; 4], Some(&rects)) };
        Ok(())
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // Without a commit the last frame could stay on screen until the device goes.
        let removed = unsafe {
            self.target
                .SetRoot(None)
                .and_then(|()| self.composition.Commit())
        };
        if let Err(error) = removed {
            eprintln!("Could not remove the video from the window: {error}");
        }
    }
}

/// The GPU, with hardware video decoding if it has that, or Windows' software renderer.
fn device() -> Result<ID3D11Device> {
    let bgra = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let mut failure = None;
    for (driver, flags) in [
        (
            D3D_DRIVER_TYPE_HARDWARE,
            bgra | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        ),
        (D3D_DRIVER_TYPE_HARDWARE, bgra),
        (D3D_DRIVER_TYPE_WARP, bgra),
    ] {
        let mut device = None;
        let created = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        match (created, device) {
            (Ok(()), Some(device)) => return Ok(device),
            (Err(error), _) => failure = Some(error),
            (Ok(()), None) => {}
        }
    }
    let failure = failure.map_or_else(|| "no device".into(), |error| error.to_string());
    bail!("Could not create a Direct3D 11 device: {failure}")
}

/// `mpv_render_param` and the values this renderer passes in it, from mpv's render.h.
#[repr(C)]
struct Param {
    kind: c_int,
    data: *mut c_void,
}

const PARAM_END: c_int = 0;
const PARAM_API_TYPE: c_int = 1;
const PARAM_ADVANCED_CONTROL: c_int = 10;
const PARAM_SKIP_RENDERING: c_int = 13;
const PARAM_D3D11_INIT_PARAMS: c_int = 21;
const PARAM_D3D11_FBO: c_int = 22;
const UPDATE_FRAME: u64 = 1;

type UpdateCallback = Option<unsafe extern "C" fn(*mut c_void)>;

/// libmpv's render API, from the copy the player already loaded.
struct Api {
    create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut Param) -> c_int,
    set_update_callback: unsafe extern "C" fn(*mut c_void, UpdateCallback, *mut c_void),
    update: unsafe extern "C" fn(*mut c_void) -> u64,
    render: unsafe extern "C" fn(*mut c_void, *mut Param) -> c_int,
    report_swap: unsafe extern "C" fn(*mut c_void),
    free: unsafe extern "C" fn(*mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    _library: Library,
}

impl Api {
    fn load() -> Result<Self> {
        let library = Library::open_already_loaded("libmpv-2.dll")?;
        // These are libmpv's public C declarations, and `_library` keeps them loaded.
        unsafe {
            Ok(Self {
                create: *library.get(b"mpv_render_context_create\0")?,
                set_update_callback: *library.get(b"mpv_render_context_set_update_callback\0")?,
                update: *library.get(b"mpv_render_context_update\0")?,
                render: *library.get(b"mpv_render_context_render\0")?,
                report_swap: *library.get(b"mpv_render_context_report_swap\0")?,
                free: *library.get(b"mpv_render_context_free\0")?,
                error_string: *library.get(b"mpv_error_string\0")?,
                _library: library,
            })
        }
    }

    fn check(&self, result: c_int) -> Result<()> {
        if result >= 0 {
            return Ok(());
        }
        let message = unsafe { std::ffi::CStr::from_ptr((self.error_string)(result)) };
        bail!("mpv: {}", message.to_string_lossy())
    }
}

/// mpv's renderer for one core. While it exists, mpv shows its video through it.
struct VideoOutput<'a> {
    api: Api,
    context: *mut c_void,
    /// mpv's callback points at this.
    _shared: &'a Shared,
}

unsafe extern "C" fn frame_updated(shared: *mut c_void) {
    // The output clears the callback before it lets go of `Shared`.
    unsafe { &*shared.cast::<Shared>() }.change(|view| view.updated = true);
}

impl<'a> VideoOutput<'a> {
    fn new(core: *mut c_void, device: &ID3D11Device, shared: &'a Shared) -> Result<Self> {
        let api = Api::load().context("Could not find libmpv's renderer")?;
        // `mpv_d3d11_init_params` holds only the device.
        let mut init = device.as_raw();
        let mut advanced: c_int = 1;
        let mut params = [
            Param {
                kind: PARAM_API_TYPE,
                data: c"d3d11".as_ptr().cast_mut().cast(),
            },
            Param {
                kind: PARAM_D3D11_INIT_PARAMS,
                data: (&raw mut init).cast(),
            },
            Param {
                kind: PARAM_ADVANCED_CONTROL,
                data: (&raw mut advanced).cast(),
            },
            Param {
                kind: PARAM_END,
                data: null_mut(),
            },
        ];
        let mut context = null_mut();
        let created = unsafe { (api.create)(&mut context, core, params.as_mut_ptr()) };
        api.check(created).context(
            "Could not create mpv's Direct3D 11 renderer, which needs mpv 0.42 or newer",
        )?;
        let data = std::ptr::from_ref(shared).cast_mut().cast();
        unsafe { (api.set_update_callback)(context, Some(frame_updated), data) };
        Ok(Self {
            api,
            context,
            _shared: shared,
        })
    }

    /// Whether mpv has a new frame. mpv needs this call after every update callback.
    fn update(&self) -> bool {
        unsafe { (self.api.update)(self.context) & UPDATE_FRAME != 0 }
    }

    /// Draws the current frame into `target`, or without one only lets mpv advance past it.
    fn render(&self, target: Option<&ID3D11Texture2D>) -> Result<()> {
        let mut skip = c_int::from(target.is_none());
        // `mpv_d3d11_fbo` holds only the texture.
        let mut target = target.map_or(null_mut(), Interface::as_raw);
        let mut params = [
            Param {
                kind: PARAM_D3D11_FBO,
                data: (&raw mut target).cast(),
            },
            Param {
                kind: PARAM_SKIP_RENDERING,
                data: (&raw mut skip).cast(),
            },
            Param {
                kind: PARAM_END,
                data: null_mut(),
            },
        ];
        let rendered = unsafe { (self.api.render)(self.context, params.as_mut_ptr()) };
        self.api.check(rendered).context("Could not draw the video")
    }

    fn report_swap(&self) {
        unsafe { (self.api.report_swap)(self.context) };
    }
}

impl Drop for VideoOutput<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.api.set_update_callback)(self.context, None, null_mut());
            (self.api.free)(self.context);
        }
    }
}

/// Draws the first frame of what `load` loads into `core`, off screen, and returns the color
/// of its middle as blue, green, red and alpha.
#[cfg(test)]
pub fn draw_first_frame(core: *mut c_void, load: impl FnOnce() -> Result<()>) -> Result<[u8; 4]> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    };

    const SIZE: u32 = 64;
    let device = device()?;
    let texture = |description: D3D11_TEXTURE2D_DESC| -> Result<ID3D11Texture2D> {
        let mut texture = None;
        unsafe { device.CreateTexture2D(&description, None, Some(&mut texture)) }?;
        texture.context("Direct3D created no texture")
    };
    let drawn = D3D11_TEXTURE2D_DESC {
        Width: SIZE,
        Height: SIZE,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let target = texture(drawn)?;
    let readable = texture(D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..drawn
    })?;

    let shared = Shared {
        status: AtomicI32::new(0),
        view: Mutex::default(),
        changed: Condvar::new(),
    };
    let video = VideoOutput::new(core, &device, &shared)?;
    load()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !video.update() {
        ensure!(Instant::now() < deadline, "mpv never had a frame to draw");
        thread::sleep(Duration::from_millis(5));
    }
    video.render(Some(&target))?;
    unsafe {
        let context = device.GetImmediateContext()?;
        context.CopyResource(&readable, &target);
        let mut pixels = std::mem::zeroed();
        context.Map(&readable, 0, D3D11_MAP_READ, 0, Some(&mut pixels))?;
        let middle = (SIZE / 2 * pixels.RowPitch + SIZE / 2 * 4) as usize;
        Ok(pixels
            .pData
            .cast::<u8>()
            .add(middle)
            .cast::<[u8; 4]>()
            .read())
    }
}
