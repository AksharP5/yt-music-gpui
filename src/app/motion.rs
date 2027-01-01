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
    cx.set_reduce_motion(
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
    );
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
