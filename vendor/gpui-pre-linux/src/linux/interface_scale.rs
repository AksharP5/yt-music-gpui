//! How much larger than the desktop's pixels the interface is drawn.
//!
//! Both backends keep their own sizes and positions in desktop pixels. They convert them
//! where GPUI reads or sets them, so GPUI lays the window out in a smaller area and draws
//! it at a higher scale. Window bounds given to `open_window`, and those read back from
//! `window_bounds`, stay in desktop pixels.

use std::{
    cell::RefCell,
    sync::atomic::{AtomicU32, Ordering},
};

use gpui::{Pixels, PlatformInput, Point, ScrollDelta, Size, size};

static TEXT_SCALE: AtomicU32 = AtomicU32::new(1f32.to_bits());
static ZOOM: AtomicU32 = AtomicU32::new(1f32.to_bits());

thread_local! {
    static RELAYOUT: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

pub fn interface_scale() -> f32 {
    let [text, zoom] =
        [&TEXT_SCALE, &ZOOM].map(|scale| f32::from_bits(scale.load(Ordering::Relaxed)));
    text * zoom
}

/// The app's own zoom, on top of the desktop's text size. Windows lay themselves out again
/// at once, so call this on the main thread and outside an app update.
pub fn set_interface_zoom(zoom: f32) {
    change(&ZOOM, zoom);
}

/// The desktop's text size on Wayland. X11 desktops already fold theirs into the DPI that
/// the window scale comes from.
pub(crate) fn set_text_scale(scale: f32) {
    change(&TEXT_SCALE, scale);
}

/// Sets how the client lays its windows out again after the scale changes.
pub(crate) fn on_interface_scale_changed(relayout: impl Fn() + 'static) {
    RELAYOUT.with(|slot| *slot.borrow_mut() = Some(Box::new(relayout)));
}

fn change(part: &AtomicU32, scale: f32) {
    if part.swap(scale.to_bits(), Ordering::Relaxed) != scale.to_bits() {
        RELAYOUT.with(|slot| {
            if let Some(relayout) = &*slot.borrow() {
                relayout();
            }
        });
    }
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
        PlatformInput::Touch(event) => {
            if let Some(predicted) = &mut event.predicted_position {
                *predicted = scale_point(*predicted, scale);
            }
            &mut event.position
        }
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
