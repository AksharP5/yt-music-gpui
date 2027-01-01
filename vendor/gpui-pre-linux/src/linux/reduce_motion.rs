use std::cell::RefCell;

thread_local! {
    static LISTENER: RefCell<Option<Box<dyn Fn(bool)>>> = const { RefCell::new(None) };
}

/// Hears whether the desktop's animations are off, once it is known and on each change.
pub fn on_reduce_motion_changed(listener: impl Fn(bool) + 'static) {
    LISTENER.with(|slot| *slot.borrow_mut() = Some(Box::new(listener)));
}

pub(crate) fn reduce_motion_changed(reduce: bool) {
    LISTENER.with(|slot| {
        if let Some(listener) = &*slot.borrow() {
            listener(reduce);
        }
    });
}
