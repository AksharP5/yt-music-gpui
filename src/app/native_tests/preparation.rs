//! Exercise next-song preparation through the app and libmpv.
use crate::{
    app::{CatalogRequests, Music, Playback, Startup},
    library::{QueuePlace, Repeat},
    os::write_executable,
    player::{Player, PlayerEvent, PlayerOptions, tests::local_song_extractor},
    queue_source::tests::watch,
};
use anyhow::Result;
use gpui::{AppContext, AsyncApp, WindowOptions};
use std::{
    cell::Cell,
    fs,
    rc::Rc,
    time::{Duration, Instant, SystemTime},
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
                            |_| CatalogRequests::new(),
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
                window
                    .update(cx, |_, win, _| set_x11_mapped(win, false))
                    .unwrap();
                let hidden = |cx: &mut AsyncApp| {
                    window
                        .update(cx, |_, win, _| !win.visibility().is_visible())
                        .unwrap()
                };
                until(cx, "window hidden", hidden).await;
                let renders = music.read_with(cx, |view, _| view.renders);
                music.update(cx, |view, cx| {
                    view.add_to_queue(QueuePlace::Next, vec![next], cx)
                });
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

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn a_failed_retry_stops_the_player_before_preparing_the_current_song_again() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (player, stopped) = crate::player::tests::record_stops();
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let songs = watch(&["aaaaaaaaaaa", "bbbbbbbbbbb"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.play_current(cx);
            let failure = |track_id| PlayerEvent::Error {
                track_id: Some(track_id),
                message: "Could not open the stream".into(),
                lookup_failed: false,
            };
            let first = view.active_id.unwrap();
            view.player_event(failure(first), cx);
            let retry = view.active_id.unwrap();
            assert_ne!(first, retry);
            view.player_event(failure(first), cx);
            assert!(!stopped(), "A late error must not stop the retry");

            view.player_event(failure(retry), cx);
            assert_eq!(view.playback, Playback::Stopped);
            assert!(stopped(), "mpv may already be playing the next song");
            assert_eq!(
                view.player.as_ref().unwrap().next_preparation().as_deref(),
                Some("https://music.youtube.com/watch?v=aaaaaaaaaaa")
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native desktop and libmpv; local streams and null audio"]
fn a_failed_prepared_song_retries_before_preparing_the_following_song() -> Result<()> {
    run_prepared_retry_case("Prepared stream retry with Repeat Off", Repeat::Off)
}

#[test]
#[ignore = "requires an isolated native desktop and libmpv; local streams and null audio"]
fn a_failed_prepared_song_retries_before_preparing_it_again_on_repeat_one() -> Result<()> {
    run_prepared_retry_case("Prepared stream retry with Repeat One", Repeat::One)
}

fn run_prepared_retry_case(name: &'static str, repeat: Repeat) -> Result<()> {
    super::run_window_test(name, Some(Duration::from_secs(30)), move |cx| {
        cx.spawn(async move |cx| check_prepared_retry(cx, repeat).await)
    })
}

async fn check_prepared_retry(cx: &mut AsyncApp, repeat: Repeat) {
    let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"];
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let extractor = local_song_extractor(root, &[(ids[0], 30), (ids[1], 9), (ids[2], 13)]);
    fs::rename(&extractor, root.join("local-extractor")).unwrap();
    write_executable(
        &extractor,
        r#"#!/bin/sh
for url do :; done
id=${url##*=}
dir=${0%/*}
echo "$id" >> "$dir/requests"
if [ "$id" = bbbbbbbbbbb ]; then
    if [ -f "$dir/prepared-b" ]; then
        while [ ! -f "$dir/release" ]; do
            kill -0 "$PPID" || exit 1
            sleep 0.02
        done
        printf 'file://%s/%s.test-stream.wav\n' "$dir" "$id"
    else
        touch "$dir/prepared-b"
        printf 'file://%s/missing.test-stream.wav\n' "$dir"
    fi
else
    exec "$dir/local-extractor" "$@"
fi
"#,
    );
    let requests = || fs::read_to_string(root.join("requests")).unwrap_or_default();
    let a_and_prepared_b = format!("{}\n{}\n", ids[0], ids[1]);
    let through_retry = format!("{a_and_prepared_b}{}\n", ids[1]);
    let player = Player::with_extractor(
        PlayerOptions {
            volume: 0.,
            audio_output: Some("null".into()),
            ..Default::default()
        },
        extractor,
    )
    .unwrap();
    let events = player.events();
    let mut songs = watch(&ids, None, None).queue;
    let c = songs.pop().unwrap();
    let window = cx
        .open_window(WindowOptions::default(), |window, cx| {
            cx.new(|cx| {
                let mut view = Music::new_with_workers(
                    Startup::Guest,
                    window,
                    cx,
                    |_| anyhow::bail!("The test supplies the player and subscribes to its events"),
                    crate::account::start,
                    |_| CatalogRequests::new(),
                );
                super::isolate_playback(&mut view);
                view.player = Some(player);
                view.library.autoplay = false;
                view.library.video = false;
                view.library.repeat = Repeat::Off;
                view.library.queue.replace(songs, 0);
                view.play_current(cx);
                view
            })
        })
        .unwrap();
    let music = window.entity(cx).unwrap();
    let prepared = Rc::new(Cell::new(false));
    let failed = Rc::new(Cell::new(None));
    let forward_events = cx.spawn({
        let (music, prepared, failed) = (music.clone(), prepared.clone(), failed.clone());
        async move |cx| {
            while let Ok(event) = events.recv().await {
                music.update(cx, |view, cx| {
                    match &event {
                        PlayerEvent::Prepared { video_id } if video_id == ids[1] => {
                            prepared.set(true);
                        }
                        PlayerEvent::Error { track_id, .. }
                            if track_id.is_some() && *track_id == view.active_id =>
                        {
                            assert_eq!(view.library.queue.index, Some(1), "{event:?}");
                            assert!(failed.replace(*track_id).is_none(), "{event:?}");
                            // A has advanced to B. Choose Repeat One for B's retry only.
                            view.library.repeat = repeat;
                            eprintln!("{repeat:?} prepared B failed: {event:?}");
                        }
                        _ => {}
                    }
                    view.player_event(event, cx);
                });
            }
        }
    });
    until(cx, "A playing and B appended", |cx| {
        prepared.get()
            && music.read_with(cx, |view, _| {
                view.library.queue.index == Some(0) && view.position > 0.25
            })
    })
    .await;
    assert_eq!(requests(), a_and_prepared_b);
    assert!(failed.get().is_none());
    eprintln!("{repeat:?} A playing, B's unavailable stream appended");
    music.update(cx, |view, cx| view.seek_current(29., cx));
    until(cx, "B's full retry request", |_| {
        failed.get().is_some() && requests() != a_and_prepared_b
    })
    .await;
    let retry_id = music.update(cx, |view, cx| {
        assert_eq!(view.library.queue.index, Some(1));
        assert_eq!(view.library.queue.current().unwrap().id, ids[1]);
        assert_eq!(
            view.playback,
            Playback::Loading {
                paused: false,
                retried: true,
                full_lookup: true
            }
        );
        let id = view.active_id.unwrap();
        assert_ne!(Some(id), failed.get());
        view.add_to_queue(QueuePlace::Next, vec![c], cx);
        id
    });
    // The extractor's reply is gated while the actor processes the successor.
    cx.background_executor()
        .timer(Duration::from_millis(300))
        .await;
    assert_eq!(
        requests(),
        through_retry,
        "{repeat:?}: preparation ran during the retry"
    );
    eprintln!(
        "{repeat:?} retry id={retry_id} held, requests={:?}",
        requests().lines().collect::<Vec<_>>()
    );
    fs::write(root.join("release"), "").unwrap();
    let successor = if repeat == Repeat::One {
        ids[1]
    } else {
        ids[2]
    };
    let recovered = format!("{through_retry}{successor}\n");
    until(
        cx,
        "B playing after the retry and the next preparation",
        |cx| {
            music.read_with(cx, |view, _| {
                assert_eq!(view.library.queue.index, Some(1));
                assert_eq!(view.active_id, Some(retry_id), "{:?}", view.error);
                matches!(view.playback, Playback::Loaded { paused: false, .. })
                    && view.transport().duration == 9.
                    && view.position > 0.5
                    && requests() == recovered
            })
        },
    )
    .await;
    let position = music.read_with(cx, |view, _| view.position);
    eprintln!(
        "{repeat:?} B playing under id={retry_id} at {position:.3}s, requests={:?}",
        requests().lines().collect::<Vec<_>>()
    );
    drop(forward_events);
}

#[cfg(unix)]
#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic playback only"]
fn a_repeated_song_keeps_its_details_on_screen_while_they_refresh() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let (player, _commands) = crate::player::record_mpv_commands();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            assert!(view.account.is_some());
            view.player = Some(player);
            let songs = watch(&["aaaaaaaaaaa", "bbbbbbbbbbb"], None, None);
            view.library.queue.replace(songs.queue.clone(), 0);
            view.now_playing = Some(songs);
            view.play_current(cx);
            assert!(view.current_watch().is_some());
            assert!(view.watch_pending.is_some());

            view.library.queue.select(1);
            view.play_current(cx);
            assert!(view.now_playing.is_none());
        });
    })
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 window and private D-Bus; synthetic playback only"]
fn hiding_the_window_discards_an_unreleased_seek() -> Result<()> {
    use gpui::{MouseButton, point, px};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, _commands) = crate::player::record_mpv_commands();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            view.library
                .queue
                .replace(watch(&["aaaaaaaaaaa"], None, None).queue, 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some(("aaaaaaaaaaa".into(), 100.));
            view.position = 25.;
            cx.notify();
        });
        ui.frame().await;
        let bar = ui.update(|view, _, _| view.seek_bounds.get());
        let at = |fraction| point(bar.left() + bar.size.width * fraction, bar.center().y);
        ui.hover(at(0.25)).await;
        ui.press(at(0.25)).await;
        ui.drag_to(at(0.75)).await;
        ui.update(|view, _, _| assert_eq!(view.seek_drag_position(), Some(75.)));

        map_window(&mut ui, false).await;
        map_window(&mut ui, true).await;
        ui.frame().await;
        let preview = ui.update(|view, _, _| view.seek_drag_position());
        ui.click(point(px(950.), px(30.)), MouseButton::Left);
        ui.update(|view, _, _| {
            assert_eq!(view.playback_position(), 25.);
            assert!(view.pending_seek.is_none());
            assert_eq!(preview, None);
        });
    })
}

#[cfg(target_os = "linux")]
pub(super) async fn map_window(ui: &mut super::NativeWindow<'_>, mapped: bool) {
    let window = ui.window;
    ui.update(|_, win, _| set_x11_mapped(win, mapped));
    until(ui.cx, "window visibility change", |cx| {
        window
            .update(cx, |_, win, _| win.is_visible() == mapped)
            .unwrap()
    })
    .await;
}

// Xvfb has no window manager to handle minimize requests. Unmapping the
// live window delivers UnmapNotify to GPUI and stops its frame timer.
#[cfg(target_os = "linux")]
fn set_x11_mapped(window: &gpui::Window, mapped: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    unsafe extern "C" {
        fn XOpenDisplay(name: *const libc::c_char) -> *mut libc::c_void;
        fn XUnmapWindow(display: *mut libc::c_void, window: libc::c_ulong) -> libc::c_int;
        fn XMapWindow(display: *mut libc::c_void, window: libc::c_ulong) -> libc::c_int;
        fn XCloseDisplay(display: *mut libc::c_void) -> libc::c_int;
    }

    let RawWindowHandle::Xcb(handle) = HasWindowHandle::window_handle(window).unwrap().as_raw()
    else {
        panic!("Run the background playback test on X11");
    };
    assert_ne!(window.is_visible(), mapped);
    // SAFETY: DISPLAY identifies the test server and GPUI owns this live XID.
    // Closing our separate connection flushes the request before returning.
    unsafe {
        let display = XOpenDisplay(std::ptr::null());
        assert!(
            !display.is_null(),
            "Connect to X11 to change player visibility"
        );
        if mapped {
            XMapWindow(display, handle.window.get().into());
        } else {
            XUnmapWindow(display, handle.window.get().into());
        }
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

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn the_sleep_timer_stops_at_the_end_of_the_track_and_pauses_when_time_is_up() -> Result<()> {
    use crate::app::playback::sleep::SleepChoice;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (player, stopped) = crate::player::tests::record_stops();
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let songs = watch(&["aaaaaaaaaaa", "bbbbbbbbbbb"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.play_current(cx);
            view.watch_pending = None;
            let track_id = view.active_id.unwrap();
            view.player_event(
                PlayerEvent::Started {
                    track_id,
                    paused: false,
                    captions: false,
                    live: false,
                },
                cx,
            );
            let upcoming = |view: &crate::app::Music| {
                view.player.as_ref().unwrap().next_preparation().is_some()
            };
            assert!(upcoming(view));

            view.set_sleep_timer(SleepChoice::EndOfTrack, cx);
            assert!(!upcoming(view), "mpv would play on into the next song");
            view.set_sleep_timer(SleepChoice::Off, cx);
            assert!(upcoming(view));

            view.set_sleep_timer(SleepChoice::Minutes(5), cx);
            view.sleep_minute(1, cx);
            assert!(!view.playback.is_paused());
            assert_eq!(view.sleep_label(), "1 min left");
            view.sleep_minute(0, cx);
            assert!(view.playback.is_paused());
            assert_eq!(view.sleep_choice(), SleepChoice::Off);
            assert!(view.toast.take().is_some());

            view.set_sleep_timer(SleepChoice::Minutes(5), cx);
            view.sleep_minute(0, cx);
            assert!(view.toast.is_none(), "the listener had already paused");

            let (active, playback) = (view.active_id.take(), view.playback);
            view.playback = Playback::Stopped;
            view.pending_advance = Some(crate::app::PendingAdvance::Queue {
                intent: crate::app::QueueAdvance {
                    natural: true,
                    playback: Playback::loading(false),
                },
                failed_at: Some(SystemTime::now()),
            });
            view.set_sleep_timer(SleepChoice::Minutes(5), cx);
            view.sleep_minute(0, cx);
            let waiting = view.pending_advance.take().unwrap().intent();
            assert!(
                waiting.playback.is_paused(),
                "music must stay off when the connection returns"
            );
            (view.active_id, view.playback) = (active, playback);

            view.toggle_play(cx);
            view.set_sleep_timer(SleepChoice::EndOfTrack, cx);
            view.player_event(PlayerEvent::Ended { track_id }, cx);
            assert!(stopped());
            assert_eq!(view.playback, Playback::Stopped);
            assert_eq!(view.library.queue.index, Some(0));
            assert_eq!(view.sleep_choice(), SleepChoice::Off);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn the_sleep_timer_counts_time_the_computer_was_asleep() -> Result<()> {
    use crate::app::playback::sleep::SleepChoice;

    super::navigation::check_cache_window(async |mut ui| {
        let _requests = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let songs = watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.active_id = Some(42);
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            let started = SystemTime::now() - Duration::from_secs(8 * 60 * 60);
            view.sleep_timer_from(SleepChoice::Minutes(30), started, cx);
            requests
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.sleep_choice(), SleepChoice::Off);
            assert!(view.playback.is_paused());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn a_chosen_output_is_used_only_while_it_is_connected() -> Result<()> {
    use crate::library::{LibraryWriter, Store};
    use crate::player::AudioDevice;
    use serde_json::json;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (player, commands) = crate::player::tests::record_mpv_commands();
            super::isolate_playback(view);
            view.player = Some(player);
            let device = |name: &str| AudioDevice {
                name: format!("pipewire/{name}"),
                description: name.into(),
            };
            let output = |name: &str| json!(["set_property", "audio-device", name]);
            let both = || PlayerEvent::AudioDevices(vec![device("speakers"), device("headset")]);
            let speakers = || PlayerEvent::AudioDevices(vec![device("speakers")]);
            view.player_event(both(), cx);
            assert!(commands().is_empty());

            view.set_audio_device(Some(device("headset")), cx);
            assert_eq!(commands(), [output("pipewire/headset")]);

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("library.json");
            let (store, _) = Store::open(path.clone()).unwrap();
            view.store = Some(LibraryWriter::with_initial(store, view.library.clone()).0);
            view.set_audio_device(Some(device("headset")), cx);
            drop(view.store.take());
            assert!(
                !path.exists(),
                "Reselecting the same output saved the library"
            );

            view.player_event(both(), cx);
            assert!(
                commands().is_empty(),
                "setting it again would interrupt the sound"
            );

            view.library
                .queue
                .replace(watch(&["aaaaaaaaaaa"], None, None).queue, 0);
            view.active_id = Some(1);
            view.seekable = true;
            view.position = 12.25;
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            let refill = json!(["seek", 0, "relative+exact"]);
            view.player_event(speakers(), cx);
            assert_eq!(commands(), [refill.clone(), output("auto")]);
            assert_eq!(view.library.audio_device, Some(device("headset")));

            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.player_event(both(), cx);
            assert_eq!(commands(), [refill, output("pipewire/headset")]);
            assert_eq!(view.playback_position(), 12.25);
            view.seek_current(25., cx);
            view.player_event(speakers(), cx);
            assert_eq!(commands(), [output("auto")]);
            view.player_event(both(), cx);
            assert_eq!(commands(), [output("pipewire/headset")]);
            assert_eq!(view.playback_position(), 25., "reconnecting undid a seek");

            let renamed = AudioDevice {
                description: "Renamed headset".into(),
                ..device("headset")
            };
            view.player_event(
                PlayerEvent::AudioDevices(vec![device("speakers"), renamed.clone()]),
                cx,
            );
            assert!(commands().is_empty());
            assert_eq!(
                view.library.audio_device,
                Some(renamed),
                "Settings selects the output by its listed label"
            );

            view.set_audio_device(None, cx);
            assert_eq!(commands(), [output("auto")]);
        });
    })
}
