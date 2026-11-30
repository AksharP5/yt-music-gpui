//! Play through EOF with no Music renders between queue insertion and the next song.
use crate::{
    app::{CatalogRequests, Music, Playback, Startup},
    player::{Player, PlayerOptions, tests::local_song_extractor},
    queue_source::tests::watch,
};
use anyhow::Result;
use gpui::{AppContext, AsyncApp, WindowOptions};
use std::{
    fs,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires an isolated native desktop and libmpv; local streams and null audio"]
fn prepares_and_plays_the_next_song_without_rendering() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb"];
    let extractor = local_song_extractor(directory.path(), &[(ids[0], 30), (ids[1], 9)]);
    let calls = directory.path().join("calls");
    let start_player = move |mut options: PlayerOptions| {
        options.volume = 0.;
        options.audio_output = Some("null".into());
        Player::with_extractor(options, extractor)
    };
    let resolutions = move || fs::read_to_string(&calls).unwrap();
    super::run_window_test(
        "Background playback",
        Some(Duration::from_secs(25)),
        move |cx| {
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        let mut view = Music::new_with_workers(
                            Startup::Guest,
                            window,
                            cx,
                            start_player,
                            crate::account::start,
                            |_, _| CatalogRequests::new(),
                        );
                        super::isolate_playback(&mut view);
                        view.library.autoplay = false;
                        view.library.video = false;
                        view
                    })
                })
                .unwrap();
            cx.spawn(async move |cx| {
                let mut songs = watch(&ids, None, None).queue;
                let next = songs.pop().unwrap();
                let music = window.entity(cx).unwrap();
                music.update(cx, |view, cx| {
                    view.library.queue.replace(songs, 0);
                    view.play_current(cx);
                });
                let playing = |cx: &AsyncApp, id: &str, duration: f64| {
                    music.read_with(cx, |view, _| {
                        view.library
                            .queue
                            .current()
                            .is_some_and(|song| song.id == id)
                            && matches!(view.playback, Playback::Loaded { paused: false, .. })
                            && view.transport().duration == duration
                            && view.position > 0.25
                    })
                };
                until(cx, "A playing", |cx| playing(cx, ids[0], 30.)).await;
                assert_eq!(resolutions(), format!("{}\n", ids[0]));

                #[cfg(target_os = "macos")]
                window
                    .update(cx, |_, win, _| win.minimize_window())
                    .unwrap();
                #[cfg(target_os = "linux")]
                window.update(cx, |_, win, _| unmap_x11(win)).unwrap();
                let hidden = |cx: &mut AsyncApp| {
                    window
                        .update(cx, |_, win, _| !win.visibility().is_visible())
                        .unwrap()
                };
                until(cx, "window hidden", hidden).await;
                let renders = music.read_with(cx, |view, _| view.renders);
                music.update(cx, |view, cx| view.play_next(vec![next], cx));
                until(cx, "B resolving before A ends", |_| {
                    resolutions().lines().any(|id| id == ids[1])
                })
                .await;
                music.update(cx, |view, cx| {
                    assert_eq!(view.library.queue.index, Some(0));
                    view.seek_current(29., cx);
                });
                until(cx, "B playing after EOF", |cx| playing(cx, ids[1], 9.)).await;
                assert!(hidden(cx));
                assert_eq!(music.read_with(cx, |view, _| view.renders), renders);
                assert_eq!(resolutions(), format!("{}\n{}\n", ids[0], ids[1]));
            })
        },
    )
}

// Xvfb has no window manager to handle minimize requests. Unmapping the
// live window delivers UnmapNotify to GPUI and stops its frame timer.
#[cfg(target_os = "linux")]
fn unmap_x11(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    unsafe extern "C" {
        fn XOpenDisplay(name: *const libc::c_char) -> *mut libc::c_void;
        fn XUnmapWindow(display: *mut libc::c_void, window: libc::c_ulong) -> libc::c_int;
        fn XCloseDisplay(display: *mut libc::c_void) -> libc::c_int;
    }

    let RawWindowHandle::Xcb(handle) = HasWindowHandle::window_handle(window).unwrap().as_raw()
    else {
        panic!("Run the background playback test on X11");
    };
    assert!(
        window.is_visible(),
        "Player must be visible before unmapping"
    );
    // SAFETY: DISPLAY identifies the test server and GPUI owns this live XID.
    // Closing our separate connection flushes the request before returning.
    unsafe {
        let display = XOpenDisplay(std::ptr::null());
        assert!(!display.is_null(), "Connect to X11 to unmap the player");
        XUnmapWindow(display, handle.window.get().into());
        XCloseDisplay(display);
    }
}

async fn until(cx: &mut AsyncApp, stage: &str, mut reached: impl FnMut(&mut AsyncApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !reached(cx) {
        assert!(Instant::now() < deadline, "Timed out waiting for {stage}");
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}
