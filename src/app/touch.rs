//! Touch screens. GPUI turns taps into clicks and swipes into scrolling. Here a finger also
//! drags sliders, and holding it still opens what a right click would.

use super::*;

pub(in crate::app) trait TouchDrag: ParentElement + Sized {
    /// Lets a finger drag this like a held mouse button, instead of scrolling what is around it.
    fn touch_drag(self) -> Self {
        self.child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                |_, hitbox, window, _| {
                    window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.phase == TouchPhase::Started
                            && hitbox.is_hovered(window)
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                            press(MouseButton::Left, event.start_position, window, cx);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}

impl<E: ParentElement> TouchDrag for E {}

/// Carries on the drags `touch_drag` starts, and opens menus under a held finger. Goes first
/// in a window.
pub(in crate::app) fn listener() -> impl IntoElement {
    canvas(|_, _, _| (), |_, (), window, _| listen(window)).absolute()
}

fn listen(window: &mut Window) {
    window.on_mouse_event(|event: &TouchDragEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        match event.phase {
            TouchPhase::Started => {}
            TouchPhase::Moved => send(
                MouseMoveEvent {
                    position: event.position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                },
                window,
                cx,
            ),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                release(MouseButton::Left, event.position, window, cx);
            }
        }
    });
    window.on_mouse_event(|event: &LongPressEvent, phase, window, cx| {
        // As in a browser, the menu comes before any hover text, which would claim the finger.
        if phase == DispatchPhase::Capture && event.phase == TouchPhase::Started {
            window.prevent_default();
            cx.stop_propagation();
            press(MouseButton::Right, event.start_position, window, cx);
            release(MouseButton::Right, event.start_position, window, cx);
        }
    });
}

/// A scroll area on screen, and how far it has scrolled of how far it can.
pub(in crate::app) struct Extent {
    pub(in crate::app) bounds: Bounds<Pixels>,
    pub(in crate::app) offset: Pixels,
    pub(in crate::app) max: Pixels,
}

/// Ends a fling once the area under it has nothing left to scroll. GPUI would coast on unseen
/// and take the next tap as one that stops the fling.
pub(in crate::app) fn end_flings(
    axis: Axis,
    extent: impl Fn(&Window, &App) -> Option<Extent> + 'static,
) -> impl IntoElement {
    let coasting = move |event: &ScrollEvent, window: &Window, cx: &App| {
        extent(window, cx).is_none_or(|area| {
            let moved = event.delta.pixel_delta(px(0.)).along(axis);
            let edge = px(0.5);
            !area.bounds.contains(&event.position)
                || moved == px(0.)
                || (moved > px(0.) && area.offset > edge)
                || (moved < px(0.) && area.offset < area.max - edge)
        })
    };
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture
                    || event.source != ScrollSource::Touch
                    || event.touch_phase != TouchPhase::Moved
                    || coasting(event, window, cx)
                {
                    return;
                }
                // Any finger stops a fling. While the real one is down this one is ignored.
                for phase in [TouchPhase::Started, TouchPhase::Cancelled] {
                    let touch = TouchEvent {
                        id: TouchId(u64::MAX),
                        phase,
                        position: event.position,
                        predicted_position: None,
                        force: None,
                    };
                    send(touch, window, cx);
                }
            });
        },
    )
    .absolute()
}

/// Ends flings along a row at its first and last card.
pub(in crate::app) fn end_row_flings(row: &ScrollHandle) -> impl IntoElement {
    let row = row.clone();
    end_flings(Axis::Horizontal, move |_, _| {
        Some(Extent {
            bounds: row.bounds(),
            offset: -row.offset().x,
            max: row.max_offset().x,
        })
    })
}

fn press(button: MouseButton, position: Point<Pixels>, window: &Window, cx: &mut App) {
    let event = MouseDownEvent {
        button,
        position,
        click_count: 1,
        ..Default::default()
    };
    send(event, window, cx);
}

fn release(button: MouseButton, position: Point<Pixels>, window: &Window, cx: &mut App) {
    let event = MouseUpEvent {
        button,
        position,
        click_count: 1,
        ..Default::default()
    };
    send(event, window, cx);
}

/// Waits for the touch event to finish, since GPUI can't dispatch one event inside another.
fn send(event: impl InputEvent, window: &Window, cx: &mut App) {
    let event = event.to_platform_input();
    window.defer(cx, |window, cx| {
        window.dispatch_event(event, cx);
    });
}
