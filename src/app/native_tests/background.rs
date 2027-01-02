//! Closing the window keeps playing on Linux, and MPRIS Raise or the tray icon opens it again.
use crate::{
    app::{CatalogRequests, Music, Playback, Route, Startup, lifecycle},
    library::Repeat,
    player::{Player, PlayerOptions, tests::local_song_extractor},
    queue_source::tests::watch,
    search::{Search, SearchFilter, SearchScope},
};
use anyhow::{Result, ensure};
use gpui::{AnyWindowHandle, App, AppContext, AsyncApp, Entity, Keystroke, Task, WindowHandle};
use std::{
    cell::Cell,
    collections::HashMap,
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
        view.track_state = crate::track_state::Worker::new();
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
#[ignore = "requires a private session bus"]
fn second_launch_waits_for_the_first_to_publish_its_window_controls() -> Result<()> {
    use crate::media_controls::{Event, MediaControls};

    super::isolate()?;
    let _lock = crate::auth::lock_instance()?;
    let second = std::thread::spawn(|| crate::wait_for_instance(Startup::Restore, None));
    std::thread::sleep(Duration::from_millis(100));
    let first = MediaControls::new()?;
    assert!(second.join().unwrap()?.is_none());
    assert_eq!(first.events().try_recv()?, Event::Raise);
    Ok(())
}

#[test]
#[ignore = "requires a private session bus"]
fn second_launch_hands_its_link_to_the_first() -> Result<()> {
    use crate::media_controls::{Event, MediaControls};

    super::isolate()?;
    let _lock = crate::auth::lock_instance()?;
    let first = MediaControls::new()?;
    let link = "https://youtu.be/kTJczUoc26U";
    assert!(crate::wait_for_instance(Startup::Restore, Some(link))?.is_none());
    assert_eq!(first.events().try_recv()?, Event::OpenLink(link.into()));
    assert_eq!(first.events().try_recv()?, Event::Raise);
    Ok(())
}

#[test]
#[ignore = "requires a private session bus"]
fn explicit_account_modes_never_raise_the_current_window() -> Result<()> {
    super::isolate()?;
    let _lock = crate::auth::lock_instance()?;
    let first = crate::media_controls::MediaControls::new()?;
    for (startup, flag) in [(Startup::Guest, "--guest"), (Startup::Connect, "--connect")] {
        let error = crate::wait_for_instance(startup, None).unwrap_err();
        assert!(error.to_string().contains(flag));
    }
    assert!(first.events().is_empty());
    Ok(())
}

#[test]
#[ignore = "requires a private session bus"]
fn second_launch_stops_waiting_when_the_running_app_does_not_answer() -> Result<()> {
    super::isolate()?;
    let _lock = crate::auth::lock_instance()?;
    let stalled = zbus::blocking::Connection::session()?;
    stalled.request_name(NAME)?;

    let (send, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(crate::wait_for_instance(Startup::Restore, None));
    });
    assert!(result.recv_timeout(Duration::from_secs(5))?.is_err());
    Ok(())
}

#[test]
#[ignore = "requires a private session bus"]
fn reopening_while_quitting_waits_for_the_previous_instance_lock() -> Result<()> {
    super::isolate()?;
    for startup in [Startup::Restore, Startup::Guest] {
        let first = crate::auth::lock_instance()?;
        let second = std::thread::spawn(move || crate::wait_for_instance(startup, None));
        std::thread::sleep(Duration::from_millis(100));
        drop(first);
        let _lock = second.join().unwrap()?.expect("new instance owns the lock");
        assert!(crate::auth::instance_running(
            &crate::auth::lock_instance().unwrap_err()
        ));
    }
    Ok(())
}

#[test]
#[ignore = "requires a private session bus"]
fn reopening_while_quitting_recovers_when_mpris_disconnects_mid_call() -> Result<()> {
    super::isolate()?;
    let lock = crate::auth::lock_instance()?;
    let quitting = zbus::blocking::Connection::session()?;
    quitting.request_name(NAME)?;

    let second = std::thread::spawn(|| crate::wait_for_instance(Startup::Restore, None));
    std::thread::sleep(Duration::from_millis(100));
    drop(quitting);
    drop(lock);
    let _lock = second.join().unwrap()?.expect("new instance owns the lock");
    Ok(())
}

#[test]
#[ignore = "mutates DBUS_SESSION_BUS_ADDRESS in its own test process"]
fn reopening_while_quitting_waits_without_a_session_bus() -> Result<()> {
    super::isolate()?;
    unsafe { std::env::remove_var("DBUS_SESSION_BUS_ADDRESS") };
    let lock = crate::auth::lock_instance()?;
    let second = std::thread::spawn(|| crate::wait_for_instance(Startup::Restore, None));
    std::thread::sleep(Duration::from_millis(100));
    drop(lock);
    let _lock = second.join().unwrap()?.expect("new instance owns the lock");
    Ok(())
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
                let received = Rc::new(Cell::new(false));
                let changed = received.clone();
                let _stats = window
                    .update(cx, |view, _, cx| {
                        view.toggle_stats(cx);
                        cx.observe(&view.stats_view, move |_, _, _| changed.set(true))
                    })
                    .unwrap();
                until(cx, "the first stats reading", |_| received.get()).await;
                let music = close_while_playing(window, cx).await;
                received.set(false);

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
                assert!(!received.get(), "Stats kept updating with no window");

                // A second launch asks for the window through Raise.
                let _: () = mpris("org.mpris.MediaPlayer2").call("Raise", &()).unwrap();
                until(cx, "the window reopened", |cx| {
                    cx.update(|cx| cx.windows().len() == 1)
                })
                .await;
                let reopened = cx.update(|cx| cx.windows()[0].downcast::<Music>()).unwrap();
                assert_eq!(reopened.entity(cx).unwrap(), music);
                super::render::wait_for_presented_frame(reopened, cx).await;
                until(cx, "stats after reopening", |_| received.get()).await;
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
                        ListRow::Item(i) => Some(view.row_at(*i).title()),
                        _ => None,
                    });
                    assert_eq!(titles.collect::<Vec<_>>(), ["Song 1", "Song 2"]);
                });
            })
        },
    )
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn closing_window_during_sign_in_cancels_connecting_operation() -> Result<()> {
    use crate::app::{AccountOperation, BrowserConnection, OpenOverlay, Overlay};

    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    super::run_window_test(
        "Closing window cancels sign-in",
        Some(Duration::from_secs(60)),
        move |cx| {
            let window = open(cx, &path);
            cx.spawn(async move |cx| {
                let music = window.entity(cx).unwrap();
                let operation = music.update(cx, |view, cx| {
                    let op = crate::auth::Operation::default();
                    view.overlay = Some(OpenOverlay::new(Overlay::SignIn { error: None }));
                    view.account_operation = Some(AccountOperation::Connecting(
                        op.clone(),
                        BrowserConnection::Opening { left_app: false },
                    ));
                    cx.notify();
                    op
                });
                let music = close_while_playing(window, cx).await;
                music.read_with(cx, |view, _| {
                    assert!(
                        view.account_operation.is_none(),
                        "closing the window must not leave SignIn Connecting orphaned"
                    );
                    assert!(operation.is_cancelled());
                });
            })
        },
    )
}

/// The desktop's tray host, which hears every item that registers.
struct TrayHost(async_channel::Sender<String>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl TrayHost {
    fn register_status_notifier_item(&self, service: String) {
        self.0.try_send(service).unwrap();
    }
}

/// Owns the tray host's name on the session bus until dropped.
fn start_tray_host() -> (zbus::blocking::Connection, async_channel::Receiver<String>) {
    let (registered, registrations) = async_channel::unbounded();
    let host = zbus::blocking::connection::Builder::session()
        .unwrap()
        .serve_at("/StatusNotifierWatcher", TrayHost(registered))
        .unwrap()
        .name("org.kde.StatusNotifierWatcher")
        .unwrap()
        .build()
        .unwrap();
    (host, registrations)
}

fn tray(name: &str, path: &'static str, interface: &'static str) -> zbus::blocking::Proxy<'static> {
    let connection = zbus::blocking::Connection::session().unwrap();
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'static>>::new(&connection)
        .destination(name.to_owned())
        .unwrap()
        .path(path)
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
enum TrayEntry {
    Action {
        id: i32,
        label: String,
        enabled: bool,
    },
    Separator,
}

fn tray_menu_entries(name: &str) -> (u32, Vec<TrayEntry>) {
    use zbus::zvariant::{OwnedValue, Value};
    let menu = tray(name, "/MenuBar", "com.canonical.dbusmenu");
    type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
    let (revision, (_, _, children)): (u32, Layout) = menu
        .call("GetLayout", &(0, -1, Vec::<&str>::new()))
        .unwrap();
    let entries = children
        .iter()
        .map(|child| {
            let Value::Structure(item) = &**child else {
                panic!("A menu item is a structure, not {child:?}")
            };
            let (Value::I32(id), Value::Dict(properties)) = (&item.fields()[0], &item.fields()[1])
            else {
                panic!("Unexpected menu item {item:?}")
            };
            if properties.get::<&str, String>(&"type").unwrap().as_deref() == Some("separator") {
                return TrayEntry::Separator;
            }
            TrayEntry::Action {
                id: *id,
                label: properties.get::<&str, String>(&"label").unwrap().unwrap(),
                enabled: properties
                    .get::<&str, bool>(&"enabled")
                    .unwrap()
                    .unwrap_or(true),
            }
        })
        .collect();
    (revision, entries)
}

fn tray_labels(name: &str) -> Vec<(String, bool)> {
    tray_menu_entries(name)
        .1
        .into_iter()
        .map(|entry| match entry {
            TrayEntry::Action { label, enabled, .. } => (label, enabled),
            TrayEntry::Separator => ("---".into(), true),
        })
        .collect()
}

fn click_tray_menu(name: &str, label: &str) {
    use zbus::zvariant::Value;
    let menu = tray(name, "/MenuBar", "com.canonical.dbusmenu");
    let (_, entries) = tray_menu_entries(name);
    let id = entries
        .iter()
        .find_map(|entry| match entry {
            TrayEntry::Action {
                id, label: text, ..
            } if text == label => Some(*id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("Tray menu had no {label:?}: {entries:?}"));
    let _: () = menu
        .call("Event", &(id, "clicked", Value::from(""), 0_u32))
        .unwrap();
}

fn has_owner(name: &str) -> bool {
    let connection = zbus::blocking::Connection::session().unwrap();
    zbus::blocking::fdo::DBusProxy::new(&connection)
        .unwrap()
        .name_has_owner(name.try_into().unwrap())
        .unwrap()
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn the_tray_icon_controls_an_open_window_and_brings_back_a_closed_one() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    expect_quit("Quitting from the tray", move |cx, armed| {
        let (host, registrations) = start_tray_host();
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            let music = window.entity(cx).unwrap();
            until(cx, "the first song playing", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            let item = registrations.recv().await.unwrap();
            assert_eq!(
                item,
                format!("org.kde.StatusNotifierItem-{}-1", std::process::id())
            );
            // Hosts read the item's properties all at once.
            let mut icon: HashMap<String, zbus::zvariant::OwnedValue> = tray(
                &item,
                "/StatusNotifierItem",
                "org.freedesktop.DBus.Properties",
            )
            .call("GetAll", &("org.kde.StatusNotifierItem",))
            .unwrap();
            assert_eq!(
                String::try_from(icon.remove("IconName").unwrap()).unwrap(),
                "",
                "A name the icon theme lacks would hide the pixels"
            );
            assert!(
                !bool::try_from(icon.remove("ItemIsMenu").unwrap()).unwrap(),
                "A left click shows the window instead of the menu"
            );
            let pixmaps: Vec<(i32, i32, Vec<u8>)> =
                icon.remove("IconPixmap").unwrap().try_into().unwrap();
            assert!(!pixmaps.is_empty());
            for (width, height, argb) in pixmaps {
                assert_eq!(argb.len(), (width * height * 4) as usize);
                assert!(argb.chunks(4).any(|pixel| pixel[0] == 255));
            }

            // A restarted tray host hears from the item again.
            drop(host);
            let (_host, registrations) = start_tray_host();
            assert_eq!(registrations.recv().await.unwrap(), item);

            // Playback controls appear in the menu and update live as playback changes.
            assert_eq!(
                tray_labels(&item),
                [
                    ("Pause".into(), true),
                    ("Next".into(), true),
                    ("Previous".into(), false),
                    ("---".into(), true),
                    ("Show".into(), true),
                    ("Quit".into(), true),
                ]
            );
            click_tray_menu(&item, "Pause");
            until(cx, "paused from tray menu", |cx| {
                music.read_with(cx, |view, _| view.playback.is_paused())
            })
            .await;
            until(cx, "tray menu label flipped to Play", |_| {
                tray_labels(&item)
                    .first()
                    .is_some_and(|(label, enabled)| label == "Play" && *enabled)
            })
            .await;

            // Middle-clicking the tray icon (SecondaryActivate) resumes playback.
            let _: () = tray(&item, "/StatusNotifierItem", "org.kde.StatusNotifierItem")
                .call("SecondaryActivate", &(0_i32, 0_i32))
                .unwrap();
            until(cx, "resumed via tray middle-click", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            until(cx, "tray menu label flipped back to Pause", |_| {
                tray_labels(&item)
                    .first()
                    .is_some_and(|(label, enabled)| label == "Pause" && *enabled)
            })
            .await;

            // The same icon stays when the window closes, and its menu opens no window.
            close_while_playing(window, cx).await;
            assert!(has_owner(&item));
            click_tray_menu(&item, "Next");
            until(cx, "tray Next advanced to song 2", |cx| {
                playing(&music, cx, SONGS[1])
            })
            .await;
            until(cx, "tray Previous enabled on song 2", |_| {
                tray_labels(&item)
                    .get(2)
                    .is_some_and(|(label, enabled)| label == "Previous" && *enabled)
            })
            .await;
            assert!(cx.update(|cx| cx.windows().is_empty()));
            click_tray_menu(&item, "Previous");
            until(cx, "tray Previous returned to song 1", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;

            click_tray_menu(&item, "Show");
            until(cx, "the window reopened from the tray", |cx| {
                cx.update(|cx| cx.windows().len() == 1)
            })
            .await;
            let reopened = cx.update(|cx| cx.windows()[0].downcast::<Music>()).unwrap();
            assert_eq!(reopened.entity(cx).unwrap(), music);

            click_tray_menu(&item, "Show");
            click_tray_menu(&item, "Next");
            until(cx, "tray Next with the window open", |cx| {
                playing(&music, cx, SONGS[1])
            })
            .await;
            assert_eq!(
                cx.update(|cx| cx.windows()),
                [reopened.into()],
                "Show brings the open window forward instead of opening another"
            );
            assert!(
                registrations.is_empty(),
                "The icon must not leave and come back with the window"
            );
            armed.set(Some(Instant::now()));
            click_tray_menu(&item, "Quit");
        })
    })
    .map(drop)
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

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn the_mini_player_takes_the_windows_place_and_gives_it_back() -> Result<()> {
    use super::render::{key, wait_for_presented_frame};
    use crate::app::mini_player::MiniPlayer;

    fn press(window: AnyWindowHandle, key: &'static str, cx: &mut AsyncApp) {
        let key = Keystroke::parse(key).unwrap();
        cx.update_window(window, |_, window, cx| window.dispatch_keystroke(key, cx))
            .unwrap();
    }
    async fn only_window<V: 'static>(stage: &str, cx: &mut AsyncApp) -> WindowHandle<V> {
        until(cx, stage, |cx| {
            cx.update(|cx| matches!(*cx.windows(), [window] if window.downcast::<V>().is_some()))
        })
        .await;
        cx.update(|cx| cx.windows()[0].downcast::<V>()).unwrap()
    }

    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    expect_quit("Mini player", move |cx, armed| {
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            let music = window.entity(cx).unwrap();
            until(cx, "the first song playing", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            for stroke in ["ctrl-k", "m", "i", "x", "left", "shift-left"] {
                key(window, cx, stroke).await;
            }
            let query = |cx: &AsyncApp| {
                music.read_with(cx, |view, cx| view.search.read(cx).value(cx).to_owned())
            };
            assert_eq!(query(cx), "mix");
            press(window.into(), "ctrl-shift-m", cx);
            let mini = only_window::<MiniPlayer>("the mini player alone", cx).await;
            let position = music.read_with(cx, |view, _| view.position);
            until(cx, "the song playing on", |cx| {
                music.read_with(cx, |view, _| view.position > position + 0.5)
            })
            .await;

            // Shift+Tab past Close and Next to Pause.
            for _ in 0..3 {
                key(mini, cx, "shift-tab").await;
            }
            key(mini, cx, "enter").await;
            until(cx, "Enter to pause the mini player", |cx| {
                music.read_with(cx, |view, _| view.playback.is_paused())
            })
            .await;
            wait_for_presented_frame(mini, cx).await;
            key(mini, cx, "enter").await;
            until(cx, "a second Enter to resume the mini player", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;

            press(mini.into(), "=", cx);
            let volume = music.read_with(cx, |view, _| view.library.effective_volume());
            assert_eq!(volume, 10., "Volume up in the mini player");
            press(mini.into(), "m", cx);
            assert_eq!(
                music.read_with(cx, |view, _| view.library.effective_volume()),
                0.
            );
            press(mini.into(), "j", cx);
            until(cx, "the next song in the mini player", |cx| {
                playing(&music, cx, SONGS[1])
            })
            .await;

            press(mini.into(), "escape", cx);
            let window = only_window::<Music>("the window alone", cx).await;
            assert_eq!(window.entity(cx).unwrap(), music);
            assert!(playing(&music, cx, SONGS[1]));
            wait_for_presented_frame(window, cx).await;
            key(window, cx, "j").await;
            assert_eq!(
                query(cx),
                "mjx",
                "J edits the selection instead of skipping"
            );
            assert!(playing(&music, cx, SONGS[1]));
            key(window, cx, "ctrl-z").await;
            assert_eq!(query(cx), "mix");

            press(window.into(), "ctrl-shift-m", cx);
            let mini = only_window::<MiniPlayer>("the mini player again", cx).await;
            press(mini.into(), "space", cx);
            until(cx, "paused", |cx| {
                music.read_with(cx, |view, _| view.playback.is_paused())
            })
            .await;
            let paused = music.read_with(cx, |view, _| view.position);
            press(mini.into(), "l", cx);
            until(cx, "the mini player to seek forward while paused", |cx| {
                music.read_with(cx, |view, _| (view.position - paused - 10.).abs() < 0.5)
            })
            .await;
            armed.set(Some(Instant::now()));
            mini.update(cx, |_, window, _| window.remove_window())
                .unwrap();
        })
    })
    .map(drop)
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native desktop, private D-Bus and libmpv; local streams and null audio"]
fn reopening_while_video_detaches_opens_a_fresh_window_instead_of_quitting() -> Result<()> {
    use crate::app::{close_window, show_window};

    let directory = tempfile::tempdir()?;
    let path = directory.path().to_owned();
    expect_quit("Reopen during video close", move |cx, armed| {
        let window = open(cx, &path);
        cx.spawn(async move |cx| {
            let music = window.entity(cx).unwrap();
            let first_id = window.window_id();
            until(cx, "the first song playing", |cx| {
                playing(&music, cx, SONGS[0])
            })
            .await;
            music.update(cx, |view, cx| view.toggle_play(cx));
            until(cx, "playback paused", |cx| {
                music.read_with(cx, |view, _| view.playback.is_paused())
            })
            .await;

            // Hold video cleanup open while closing the paused main window.
            let release = music.read_with(cx, |view, _| {
                view.video
                    .as_ref()
                    .expect("window has a video attachment")
                    .defer_close_for_test()
            });
            cx.update_window(window.into(), |_, window, cx| close_window(window, cx))
                .unwrap();
            assert!(music.read_with(cx, |view, _| {
                view.video
                    .as_ref()
                    .is_some_and(crate::player::VideoAttachment::is_closing)
            }));

            // Reopen arrives before video cleanup finishes.
            cx.update(|cx| show_window(music.clone(), cx));
            assert!(music.read_with(cx, |view, _| view.reopen_after_close));

            // Finish video cleanup: the old window closes and a fresh main window opens.
            drop(release);
            until(cx, "a fresh main window after deferred close", |cx| {
                music.read_with(cx, |view, _| {
                    view.window_handle
                        .is_some_and(|handle| handle.window_id() != first_id)
                })
            })
            .await;

            // Toggling mini player with a pending video detach can be cancelled cleanly.
            let second = music.read_with(cx, |view, _| view.window_handle).unwrap();
            let release = music.read_with(cx, |view, _| {
                view.video
                    .as_ref()
                    .expect("reopened window has a video attachment")
                    .defer_close_for_test()
            });
            cx.update(|cx| crate::app::mini_player::toggle(music.clone(), cx));
            until(cx, "mini player waits for video detach", |cx| {
                music.read_with(cx, |view, _| view.opening_mini.is_some())
            })
            .await;
            cx.update(|cx| show_window(music.clone(), cx));
            assert!(music.read_with(cx, |view, _| {
                view.opening_mini.is_none() && view.mini_player.is_none()
            }));
            drop(release);

            armed.set(Some(Instant::now()));
            cx.update_window(second, |_, window, cx| close_window(window, cx))
                .unwrap();
        })
    })
    .map(drop)
}
