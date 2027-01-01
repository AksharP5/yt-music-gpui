//! The title bar and resize edges of a window whose compositor leaves them to the app, as
//! GNOME's does. They are separate surfaces around the window, so its content is laid out
//! exactly as it is where the compositor draws the frame.

use std::{fs::File, io::Write, ops::Range, os::fd::AsFd as _, os::fd::FromRawFd as _};

use gpui::{CursorStyle, Pixels, Size, Tiling, WindowButton, WindowButtonLayout, WindowControls};
use wayland_backend::client::ObjectId;
use wayland_client::{
    Proxy as _,
    protocol::{wl_buffer, wl_shm, wl_subcompositor::WlSubcompositor, wl_subsurface, wl_surface},
};
use wayland_protocols::{
    wp::viewporter::client::wp_viewport, xdg::shell::client::xdg_toplevel::ResizeEdge,
};

use super::client::Globals;

pub(super) const HEIGHT: i32 = 36;
const EDGE: i32 = 8;
const CORNER: f64 = 16.;

const BUTTON_RADIUS: f32 = 12.;
const BUTTON_PITCH: f32 = 36.;
const BUTTON_MARGIN: f32 = 22.;
const BACKGROUND: f32 = 3.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Bar,
    Top,
    Bottom,
    Left,
    Right,
}

/// Attached to each of the frame's surfaces to tell where the pointer is.
pub(super) struct PartOf {
    pub(super) window: ObjectId,
    pub(super) part: Part,
}

struct Piece {
    surface: wl_surface::WlSurface,
    subsurface: wl_subsurface::WlSubsurface,
    viewport: Option<wp_viewport::WpViewport>,
    buffer: Option<wl_buffer::WlBuffer>,
}

impl Piece {
    fn new(
        globals: &Globals,
        subcompositor: &WlSubcompositor,
        parent: &wl_surface::WlSurface,
        part: Part,
    ) -> Self {
        let window = parent.id();
        let surface = globals
            .compositor
            .create_surface(&globals.qh, PartOf { window, part });
        let subsurface = subcompositor.get_subsurface(&surface, parent, &globals.qh, ());
        let viewport = globals
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, &globals.qh, ()));
        Self {
            surface,
            subsurface,
            viewport,
            buffer: None,
        }
    }

    fn show(
        &mut self,
        globals: &Globals,
        origin: (i32, i32),
        size: (i32, i32),
        scale: f32,
        paint: impl FnOnce(i32, i32) -> Vec<u8>,
    ) -> anyhow::Result<()> {
        let device = |length: i32| (length as f32 * scale).round().max(1.) as i32;
        let (width, height) = (device(size.0), device(size.1));
        let buffer = shared_buffer(globals, width, height, &paint(width, height))?;
        self.subsurface.set_position(origin.0, origin.1);
        match &self.viewport {
            Some(viewport) => viewport.set_destination(size.0, size.1),
            None => self.surface.set_buffer_scale(scale as i32),
        }
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage(0, 0, size.0, size.1);
        self.surface.commit();
        if let Some(previous) = self.buffer.replace(buffer) {
            previous.destroy();
        }
        Ok(())
    }

    fn hide(&mut self) {
        let Some(buffer) = self.buffer.take() else {
            return;
        };
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        buffer.destroy();
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
        if let Some(buffer) = &self.buffer {
            buffer.destroy();
        }
    }
}

fn shared_buffer(
    globals: &Globals,
    width: i32,
    height: i32,
    pixels: &[u8],
) -> anyhow::Result<wl_buffer::WlBuffer> {
    // SAFETY: The name is a valid C string, and a successful call returns a descriptor that
    // nothing else owns.
    let mut file = unsafe {
        let fd = libc::memfd_create(c"gpui-title-bar".as_ptr(), libc::MFD_CLOEXEC);
        anyhow::ensure!(fd >= 0, std::io::Error::last_os_error());
        File::from_raw_fd(fd)
    };
    file.write_all(pixels)?;
    let pool = globals
        .shm
        .create_pool(file.as_fd(), pixels.len() as i32, &globals.qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        &globals.qh,
        (),
    );
    pool.destroy();
    Ok(buffer)
}

/// The window the frame goes around, in the compositor's units.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Framed {
    pub(super) size: Size<Pixels>,
    pub(super) scale: f32,
    pub(super) active: bool,
    pub(super) maximized: bool,
    pub(super) fullscreen: bool,
    pub(super) tiling: Tiling,
    pub(super) controls: WindowControls,
}

impl Framed {
    fn width(&self) -> i32 {
        f32::from(self.size.width) as i32
    }

    fn height(&self) -> i32 {
        f32::from(self.size.height) as i32
    }
}

pub(super) struct TitleBar {
    bar: Piece,
    edges: [(Part, Piece); 4],
    layout: WindowButtonLayout,
    hovered: Option<WindowButton>,
    pressed: Option<WindowButton>,
    shown: Option<Framed>,
}

impl TitleBar {
    pub(super) fn new(
        globals: &Globals,
        parent: &wl_surface::WlSurface,
        layout: WindowButtonLayout,
    ) -> Option<Self> {
        let subcompositor = globals.subcompositor.as_ref()?;
        let piece = |part| Piece::new(globals, subcompositor, parent, part);
        Some(Self {
            bar: piece(Part::Bar),
            edges: [Part::Top, Part::Bottom, Part::Left, Part::Right]
                .map(|part| (part, piece(part))),
            layout,
            hovered: None,
            pressed: None,
            shown: None,
        })
    }

    pub(super) fn set_layout(&mut self, layout: WindowButtonLayout) {
        self.layout = layout;
        self.shown = None;
    }

    /// Returns whether the bar has to be drawn again.
    pub(super) fn set_pointer(
        &mut self,
        hovered: Option<WindowButton>,
        pressed: Option<WindowButton>,
    ) -> bool {
        if (self.hovered, self.pressed) == (hovered, pressed) {
            return false;
        }
        (self.hovered, self.pressed) = (hovered, pressed);
        self.shown = None;
        true
    }

    /// Draws what changed. The compositor shows it with the window's next frame.
    pub(super) fn update(&mut self, globals: &Globals, framed: Framed) -> anyhow::Result<()> {
        if self.shown == Some(framed) {
            return Ok(());
        }
        self.shown = Some(framed);
        if framed.fullscreen {
            self.bar.hide();
            for (_, edge) in &mut self.edges {
                edge.hide();
            }
            return Ok(());
        }

        let (width, height) = (framed.width(), framed.height());
        let buttons = slots(&self.layout, &framed);
        let (hovered, pressed) = (self.hovered, self.pressed);
        self.bar.show(
            globals,
            (0, -HEIGHT),
            (width, HEIGHT),
            framed.scale,
            |device_width, device_height| {
                paint(
                    device_width,
                    device_height,
                    &framed,
                    &buttons,
                    hovered,
                    pressed,
                )
            },
        )?;

        let outer_height = height + HEIGHT;
        for (part, edge) in &mut self.edges {
            let (tiled, origin, size) = match part {
                Part::Top => (
                    framed.tiling.top,
                    (-EDGE, -HEIGHT - EDGE),
                    (width + 2 * EDGE, EDGE),
                ),
                Part::Bottom => (
                    framed.tiling.bottom,
                    (-EDGE, height),
                    (width + 2 * EDGE, EDGE),
                ),
                Part::Left => (framed.tiling.left, (-EDGE, -HEIGHT), (EDGE, outer_height)),
                Part::Right | Part::Bar => {
                    (framed.tiling.right, (width, -HEIGHT), (EDGE, outer_height))
                }
            };
            if tiled {
                edge.hide();
            } else {
                edge.show(globals, origin, size, 1., |width, height| {
                    vec![0; (width * height * 4) as usize]
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn button_at(&self, x: f64) -> Option<WindowButton> {
        let framed = self.shown?;
        slots(&self.layout, &framed)
            .into_iter()
            .find(|slot| slot.hit.contains(&(x as f32)))
            .map(|slot| slot.button)
    }

    pub(super) fn resize_edge(&self, part: Part, position: (f64, f64)) -> Option<ResizeEdge> {
        resize_edge(&self.shown?, part, position)
    }
}

struct Slot {
    button: WindowButton,
    center: f32,
    /// As tall as the bar. The outermost button's reaches the window's edge.
    hit: Range<f32>,
}

fn slots(layout: &WindowButtonLayout, framed: &Framed) -> Vec<Slot> {
    let width = framed.width() as f32;
    let offered = |button: &WindowButton| match button {
        WindowButton::Minimize => framed.controls.minimize,
        WindowButton::Maximize => framed.controls.maximize,
        WindowButton::Close => true,
    };
    let half = BUTTON_PITCH / 2.;
    let left = layout.left.into_iter().flatten().filter(offered);
    let right = layout.right.into_iter().rev().flatten().filter(offered);
    let left = left.enumerate().map(|(index, button)| {
        let center = BUTTON_MARGIN + BUTTON_PITCH * index as f32;
        let start = if index == 0 { 0. } else { center - half };
        Slot {
            button,
            center,
            hit: start..center + half,
        }
    });
    let right = right.enumerate().map(|(index, button)| {
        let center = width - BUTTON_MARGIN - BUTTON_PITCH * index as f32;
        let end = if index == 0 { width } else { center + half };
        Slot {
            button,
            center,
            hit: center - half..end,
        }
    });
    left.chain(right).collect()
}

fn resize_edge(framed: &Framed, part: Part, (x, y): (f64, f64)) -> Option<ResizeEdge> {
    let tiling = framed.tiling;
    let reach = f64::from(EDGE) + CORNER;
    let outer_width = f64::from(framed.width() + 2 * EDGE);
    let outer_height = f64::from(framed.height() + HEIGHT);
    let side = |near_start: bool, near_end: bool, start, middle, end| {
        if near_start {
            start
        } else if near_end {
            end
        } else {
            middle
        }
    };
    let left = x < reach && !tiling.left;
    let right = x >= outer_width - reach && !tiling.right;
    let top = y < CORNER && !tiling.top;
    let bottom = y >= outer_height - CORNER && !tiling.bottom;
    use ResizeEdge as E;
    Some(match part {
        Part::Bar => return None,
        Part::Top => side(left, right, E::TopLeft, E::Top, E::TopRight),
        Part::Bottom => side(left, right, E::BottomLeft, E::Bottom, E::BottomRight),
        Part::Left => side(top, bottom, E::TopLeft, E::Left, E::BottomLeft),
        Part::Right => side(top, bottom, E::TopRight, E::Right, E::BottomRight),
    })
}

pub(super) fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top => CursorStyle::ResizeUp,
        ResizeEdge::Bottom => CursorStyle::ResizeDown,
        ResizeEdge::Left => CursorStyle::ResizeLeft,
        ResizeEdge::Right => CursorStyle::ResizeRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        _ => CursorStyle::Arrow,
    }
}

fn paint(
    width: i32,
    height: i32,
    framed: &Framed,
    buttons: &[Slot],
    hovered: Option<WindowButton>,
    pressed: Option<WindowButton>,
) -> Vec<u8> {
    let scale = framed.scale;
    let mut pixels = vec![0; (width * height * 4) as usize];
    let mut put = |x: i32, y: i32, white: f32| {
        let level = (BACKGROUND + (255. - BACKGROUND) * white).round() as u8;
        let start = ((y * width + x) * 4) as usize;
        pixels[start..start + 4].copy_from_slice(&[level, level, level, 255]);
    };
    let line = scale.round().max(1.) as i32;
    for y in 0..height {
        let white = if y < height - line { 0. } else { 0.1 };
        for x in 0..width {
            put(x, y, white);
        }
    }

    let glyph = if framed.active { 1. } else { 0.5 };
    let center_y = HEIGHT as f32 / 2.;
    for slot in buttons {
        let fill = if pressed == Some(slot.button) && hovered == pressed {
            0.3
        } else if hovered == Some(slot.button) && pressed.is_none() {
            0.15
        } else {
            0.1
        };
        let device = |length: f32| (length * scale) as i32;
        let columns =
            device(slot.center - BUTTON_RADIUS) - 1..device(slot.center + BUTTON_RADIUS) + 2;
        let rows = device(center_y - BUTTON_RADIUS) - 1..device(center_y + BUTTON_RADIUS) + 2;
        for y in rows.start.max(0)..rows.end.min(height - line) {
            for x in columns.start.max(0)..columns.end.min(width) {
                const SAMPLES: i32 = 4;
                let mut white = 0.;
                for sample in 0..SAMPLES * SAMPLES {
                    let offset = |index: i32| (index as f32 + 0.5) / SAMPLES as f32;
                    let dx = (x as f32 + offset(sample % SAMPLES)) / scale - slot.center;
                    let dy = (y as f32 + offset(sample / SAMPLES)) / scale - center_y;
                    white += if in_glyph(slot.button, framed.maximized, dx, dy) {
                        glyph
                    } else if dx.hypot(dy) < BUTTON_RADIUS {
                        fill
                    } else {
                        0.
                    };
                }
                put(x, y, white / (SAMPLES * SAMPLES) as f32);
            }
        }
    }
    pixels
}

/// Adwaita's window icons, measured from their centers.
fn in_glyph(button: WindowButton, maximized: bool, x: f32, y: f32) -> bool {
    let reach = x.abs().max(y.abs());
    match button {
        WindowButton::Close => reach < 4. && (x.abs() - y.abs()).abs() < 2_f32.sqrt(),
        WindowButton::Minimize => x.abs() < 4. && (2. ..4.).contains(&y),
        WindowButton::Maximize if maximized => (1. ..3.).contains(&reach),
        WindowButton::Maximize => (2. ..4.).contains(&reach),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{px, size};

    fn framed(tiling: Tiling) -> Framed {
        Framed {
            size: size(px(1000.), px(700.)),
            scale: 1.,
            active: true,
            maximized: false,
            fullscreen: false,
            tiling,
            controls: WindowControls::default(),
        }
    }

    fn button_at(layout: &str, framed: &Framed, x: f32) -> Option<WindowButton> {
        slots(&WindowButtonLayout::parse(layout).unwrap(), framed)
            .into_iter()
            .find(|slot| slot.hit.contains(&x))
            .map(|slot| slot.button)
    }

    #[test]
    fn buttons_follow_the_desktops_layout_and_reach_the_window_edge() {
        let framed = framed(Tiling::default());
        let gnome = "appmenu:close";
        assert_eq!(button_at(gnome, &framed, 999.), Some(WindowButton::Close));
        assert_eq!(button_at(gnome, &framed, 940.), None);

        let ubuntu = ":minimize,maximize,close";
        for (x, button) in [
            (999., WindowButton::Close),
            (942., WindowButton::Maximize),
            (906., WindowButton::Minimize),
        ] {
            assert_eq!(button_at(ubuntu, &framed, x), Some(button));
        }

        let left = "close,minimize,maximize:";
        assert_eq!(button_at(left, &framed, 0.), Some(WindowButton::Close));
        assert_eq!(button_at(left, &framed, 94.), Some(WindowButton::Maximize));
        assert_eq!(button_at(left, &framed, 999.), None);
    }

    #[test]
    fn buttons_the_compositor_cannot_honor_leave_no_gap() {
        let framed = Framed {
            controls: WindowControls {
                minimize: false,
                maximize: false,
                ..Default::default()
            },
            ..framed(Tiling::default())
        };
        let layout = "close,minimize,maximize:";
        assert_eq!(button_at(layout, &framed, 22.), Some(WindowButton::Close));
        assert_eq!(button_at(layout, &framed, 58.), None);
    }

    #[test]
    fn corners_resize_both_ways_unless_one_side_is_tiled() {
        let free = framed(Tiling::default());
        for (part, position, edge) in [
            (Part::Top, (0., 4.), ResizeEdge::TopLeft),
            (Part::Top, (500., 4.), ResizeEdge::Top),
            (Part::Top, (1015., 4.), ResizeEdge::TopRight),
            (Part::Left, (4., 735.), ResizeEdge::BottomLeft),
            (Part::Right, (4., 300.), ResizeEdge::Right),
            (Part::Bottom, (1015., 4.), ResizeEdge::BottomRight),
        ] {
            assert_eq!(resize_edge(&free, part, position), Some(edge));
        }
        let left_half = framed(Tiling {
            top: true,
            left: true,
            bottom: true,
            right: false,
        });
        assert_eq!(
            resize_edge(&left_half, Part::Right, (4., 0.)),
            Some(ResizeEdge::Right)
        );
    }
}
