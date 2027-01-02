use super::*;

/// Keeps the app still while the system's animations are off.
#[cfg(target_os = "linux")]
pub(super) fn follow_system(cx: &mut App) {
    let app = cx.to_async();
    gpui_linux::on_reduce_motion_changed(move |reduce| {
        app.update(|cx| cx.set_reduce_motion(reduce));
    });
}

#[cfg(target_os = "macos")]
pub(super) fn follow_system(cx: &mut App) {
    use block2::RcBlock;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
    use objc2_foundation::{NSNotification, NSOperationQueue};
    use std::ptr::NonNull;

    let reduce = || NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
    cx.set_reduce_motion(reduce());
    let app = cx.to_async();
    let changed = RcBlock::new(move |_: NonNull<NSNotification>| {
        app.update(|cx| cx.set_reduce_motion(reduce()));
    });
    // SAFETY: The main queue runs the block on this thread, which owns the app. The center
    // keeps the block for the life of the process.
    unsafe {
        NSWorkspace::sharedWorkspace()
            .notificationCenter()
            .addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &changed,
            );
    }
}

#[cfg(windows)]
pub(super) fn follow_system(cx: &mut App) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut animations = 1i32;
    // SAFETY: This query writes one BOOL through the pointer.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&raw mut animations).cast(),
            0,
        )
    };
    cx.set_reduce_motion(read != 0 && animations == 0);
}
