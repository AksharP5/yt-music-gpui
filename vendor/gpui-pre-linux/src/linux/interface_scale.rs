//! How much larger than the desktop's pixels the interface is drawn.
//!
//! The Wayland backend keeps its own sizes and positions in desktop pixels, as the
//! protocol does. It converts them where GPUI reads or sets them, so GPUI lays the
//! window out in a smaller area and draws it at a higher scale. Window bounds given to
//! `open_window`, and those read back from `window_bounds`, stay in desktop pixels.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{Pixels, PlatformInput, Point, ScrollDelta, Size, size};

static INTERFACE_SCALE: AtomicU32 = AtomicU32::new(1f32.to_bits());

/// Follows the desktop's text size on Wayland. X11 desktops already fold theirs into the DPI
/// that the window scale comes from, so there it stays 1.
pub fn interface_scale() -> f32 {
    f32::from_bits(INTERFACE_SCALE.load(Ordering::Relaxed))
}

pub(crate) fn set_interface_scale(scale: f32) {
    INTERFACE_SCALE.store(scale.to_bits(), Ordering::Relaxed);
}

pub(crate) fn scale_size(value: Size<Pixels>, scale: f32) -> Size<Pixels> {
    size(value.width * scale, value.height * scale)
}

pub(crate) fn scale_point(value: Point<Pixels>, scale: f32) -> Point<Pixels> {
    value.map(|edge| edge * scale)
}

pub(crate) fn scale_input(input: &mut PlatformInput, scale: f32) {
    use gpui::FileDropEvent::{Entered, Pending, Submit};
    let position = match input {
        PlatformInput::MouseDown(event) => &mut event.position,
        PlatformInput::MouseUp(event) => &mut event.position,
        PlatformInput::MousePressure(event) => &mut event.position,
        PlatformInput::MouseMove(event) => &mut event.position,
        PlatformInput::MouseExited(event) => &mut event.position,
        PlatformInput::Pinch(event) => &mut event.position,
        PlatformInput::Scroll(event) => {
            if let ScrollDelta::Pixels(delta) = &mut event.delta {
                *delta = scale_point(*delta, scale);
            }
            &mut event.position
        }
        PlatformInput::FileDrop(
            Entered { position, .. } | Pending { position } | Submit { position },
        ) => position,
        _ => return,
    };
    *position = scale_point(*position, scale);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MouseMoveEvent, point, px};

    #[test]
    fn pointer_input_lands_on_what_is_drawn_under_it() {
        let mut input = PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(125.), px(250.)),
            ..Default::default()
        });
        scale_input(&mut input, 1. / 1.25);
        let PlatformInput::MouseMove(event) = input else {
            unreachable!()
        };
        assert_eq!(event.position, point(px(100.), px(200.)));
    }
}
