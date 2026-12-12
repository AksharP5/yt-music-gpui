//! Closing the window keeps playing on Linux, and MPRIS Raise opens it again.
use crate::{
    app::{CatalogRequests, Music, Playback, Route, Startup, lifecycle},
    library::Repeat,
    player::{Player, PlayerOptions, tests::local_song_extractor},
    queue_source::tests::watch,
    search::{Search, SearchFilter, SearchScope},
};
use anyhow::{Result, ensure};
use gpui::{App, AppContext, AsyncApp, Entity, Task, WindowHandle};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

const NAME: &str = "org.mpris.MediaPlayer2.yt_music_gpui";
const SONGS: [&str; 3] = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"];

/// Opens the app through its real lifecycle with local songs, null audio and live MPRIS.
fn open(cx: &mut App, directory: &std::path::Path) -> WindowHandle<Music> {
    let extractor =
        local_song_extractor(directory, &[(SONGS[0], 30), (SONGS[1], 30), (SONGS[2], 30)]);
    let start_player = move |mut options: PlayerOptions| {
        options.volume = 0.;
        options.audio_output = Some("null".into());
        Player::with_extractor(options, extractor)
    };
    lifecycle::open(cx, |window, cx| {
        let mut view = Music::new_with_workers(
            Startup::Guest,
            window,
            cx,
            start_player,
            crate::account::start,
            |_| CatalogRequests::new(),
        );
        let (jobs, pending) = async_channel::bounded(1);
        view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
        view.track_state = crate::track_state::Worker::idle();
        view.store = None;
        view.library.volume = 0.;
        view.library.autoplay = false;
        view.library.video = false;
        view.library.repeat = Repeat::Off;
        view.library
            .queue
            .replace(watch(&SONGS, None, None).queue, 0);
        view.play_current(cx);
        view
    })
    .unwrap()
}

fn mpris(interface: &'static str) -> zbus::blocking::Proxy<'static> {
    let connection = zbus::blocking::Connection::session().unwrap();
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'static>>::new(&connection)
        .destination(NAME)
        .unwrap()
        .path("/org/mpris/MediaPlayer2")
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .unwrap()
}

fn mpris_title() -> String {
    let metadata: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
        mpris("org.mpris.MediaPlayer2.Player")
            .get_property("Metadata")
            .unwrap();
    <&str>::try_from(&metadata["xesam:title"])
        .unwrap()
        .to_owned()
}

async fn until(cx: &mut AsyncApp, stage: &str, mut reached: impl FnMut(&mut AsyncApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !reached(cx) {
        assert!(Instant::now() < deadline, "Timed out waiting for {stage}");
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

fn playing(music: &Entity<Music>, cx: &AsyncApp, id: &str) -> bool {
    music.read_with(cx, |view, _| {
        view.library
            .queue
            .current()
            .is_some_and(|song| song.id == id)
            && matches!(view.playback, Playback::Loaded { paused: false, .. })
            && view.position > 0.25
    })
}

async fn close_while_playing(window: WindowHandle<Music>, cx: &mut AsyncApp) -> Entity<Music> {
    let music = window.entity(cx).unwrap();
    until(cx, "the first song playing", |cx| {
        playing(&music, cx, SONGS[0])
    })
    .await;
    cx.update_window(window.into(), |_, window, cx| {
        crate::app::close_window(window, cx)
    })
    .unwrap();
    until(cx, "the window closed", |cx| {
        cx.update(|cx| cx.windows().is_empty())
    })
    .await;
    music.read_with(cx, |view, _| {
        assert!(view.window_handle.is_none());
        assert!(view.video.is_none());
    });
    music
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn closing_the_window_keeps_playing_and_raise_opens_it_again() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    super::run_window_test(
        "Playing without a window",
        Some(Duration::from_secs(60)),
        move |cx| {
            let window = open(cx, &path);
            cx.spawn(async move |cx| {
                let route = Route::Search(Search {
                    filter: SearchFilter::Songs,
                    ..Search::new("Daft Punk", SearchScope::Catalog)
                });
                window
                    .update(cx, |view, _, cx| {
                        let page = crate::app::sync::tests::page(2, false);
                        view.navigate_with_page(route.clone(), Some(page), cx);
                    })
                    .unwrap();
                let music = close_while_playing(window, cx).await;

                // The song ends with no window: the queue moves on and the desktop hears it.
                music.update(cx, |view, cx| view.seek_current(29., cx));
                until(cx, "the second song after the first ended", |cx| {
                    playing(&music, cx, SONGS[1])
                })
                .await;
                assert_eq!(mpris_title(), SONGS[1]);

                let _: () = mpris("org.mpris.MediaPlayer2.Player")
                    .call("Next", &())
                    .unwrap();
                until(cx, "MPRIS Next", |cx| playing(&music, cx, SONGS[2])).await;
                assert_eq!(mpris_title(), SONGS[2]);

                // A second launch asks for the window through Raise.
                let _: () = mpris("org.mpris.MediaPlayer2").call("Raise", &()).unwrap();
                until(cx, "the window reopened", |cx| {
                    cx.update(|cx| cx.windows().len() == 1)
                })
                .await;
                let reopened = cx.update(|cx| cx.windows()[0].downcast::<Music>()).unwrap();
                assert_eq!(reopened.entity(cx).unwrap(), music);
                super::render::wait_for_presented_frame(reopened, cx).await;
                let position = reopened
                    .update(cx, |view, _, cx| {
                        assert!(view.route == route, "The window reopens on the same page");
                        assert_eq!(view.search.read(cx).value(cx), "Daft Punk");
                        assert_eq!(view.page.tracks().len(), 2);
                        assert_eq!(view.library.queue.current().unwrap().id, SONGS[2]);
                        assert_eq!(view.window_handle, Some(reopened.into()));
                        assert!(view.video.is_some());
                        view.position
                    })
                    .unwrap();
                until(cx, "playback updates after reopening", |cx| {
                    music.read_with(cx, |view, _| view.position > position + 0.5)
                })
                .await;
            })
        },
    )
}

#[test]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn reopening_a_playlist_after_find_shows_all_songs() -> Result<()> {
    use super::NativeWindow;
    use crate::{app::ListRow, catalog::BrowseLink};

    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    super::run_window_test(
        "Reopening a filtered playlist",
        Some(Duration::from_secs(60)),
        move |cx| {
            let window = open(cx, &path);
            cx.spawn(async move |cx| {
                let route = Route::Browse(BrowseLink::new("VLtest", "Playlist"));
                let mut ui = NativeWindow { window, cx };
                ui.update(|view, _, cx| {
                    let page = super::sync::playlist(2, false, "2 songs");
                    view.navigate_with_page(route.clone(), Some(page), cx);
                });
                ui.frame().await;
                ui.update(|view, window, cx| view.open_playlist_find(window, cx));
                ui.frame().await;
                ui.key("9").await;
                ui.update(|view, _, _| {
                    assert!(matches!(
                        view.list_rows.as_slice(),
                        [ListRow::EmptyPlaylist]
                    ));
                });
                let music = close_while_playing(window, cx).await;

                let _: () = mpris("org.mpris.MediaPlayer2").call("Raise", &()).unwrap();
                until(cx, "the window reopened", |cx| {
                    cx.update(|cx| cx.windows().len() == 1)
                })
                .await;
                let reopened = cx.update(|cx| cx.windows()[0].downcast::<Music>()).unwrap();
                assert_eq!(reopened.entity(cx).unwrap(), music);
                super::render::wait_for_presented_frame(reopened, cx).await;
                music.read_with(cx, |view, _| {
                    assert!(view.route == route);
                    assert!(view.playlist_find.is_none());
                    let titles = view.list_rows.iter().filter_map(|row| match row {
                        ListRow::Item(i) => Some(view.rows[*i].title()),
                        _ => None,
                    });
                    assert_eq!(titles.collect::<Vec<_>>(), ["Song 1", "Song 2"]);
                });
            })
        },
    )
}

/// Runs the app until it quits by itself, which must happen after `check` arms it and
/// before the timeout.
fn expect_quit(
    name: &str,
    start: impl FnOnce(&mut App, Rc<Cell<Option<Instant>>>) -> Task<()> + 'static,
) -> Result<Instant> {
    super::isolate()?;
    let armed = Rc::new(Cell::new(None));
    let timed_out = Rc::new(Cell::new(false));
    let (check_armed, timer) = (armed.clone(), timed_out.clone());
    gpui_platform::application()
        .with_assets(crate::assets::Assets)
        .run(move |cx| {
            crate::assets::load_fonts(cx).unwrap();
            crate::input::init(cx);
            start(cx, check_armed).detach();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(40))
                    .await;
                timer.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    ensure!(!timed_out.get(), "{name}: the app did not quit");
    armed
        .get()
        .ok_or_else(|| anyhow::anyhow!("{name}: the app quit too early"))
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn closing_while_playing_quits_if_the_desktop_controls_could_not_start() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    expect_quit("Closing without desktop controls", move |cx, armed| {
        let owner = zbus::blocking::Connection::session().unwrap();
        owner
            .request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .unwrap();
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            let music = window.entity(cx).unwrap();
            until(cx, "playing without desktop controls", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            armed.set(Some(Instant::now()));
            cx.update_window(window.into(), |_, window, cx| {
                crate::app::close_window(window, cx)
            })
            .unwrap();
            drop(owner);
        })
    })
    .map(drop)
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn closing_the_window_while_paused_quits() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    expect_quit("Closing while paused", move |cx, armed| {
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            let music = window.entity(cx).unwrap();
            until(cx, "the first song playing", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            music.update(cx, |view, cx| view.toggle_play(cx));
            until(cx, "paused", |cx| {
                music.read_with(cx, |view, _| view.playback.is_paused())
            })
            .await;
            armed.set(Some(Instant::now()));
            cx.update_window(window.into(), |_, window, cx| {
                crate::app::close_window(window, cx)
            })
            .unwrap();
        })
    })
    .map(drop)
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn a_windowless_app_quits_after_pausing_for_a_while() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    let paused = expect_quit("Idle without a window", move |cx, armed| {
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            close_while_playing(window, cx).await;
            armed.set(Some(Instant::now()));
            let _: () = mpris("org.mpris.MediaPlayer2.Player")
                .call("Pause", &())
                .unwrap();
        })
    })?;
    ensure!(
        paused.elapsed() >= lifecycle::IDLE_QUIT,
        "The app quit {:?} after pausing, before its idle wait",
        paused.elapsed()
    );
    Ok(())
}
