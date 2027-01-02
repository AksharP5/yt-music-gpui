use super::{playlist, playlist_id};
use crate::app::{
    AccountOperation, BrowserConnection, CatalogRequests, CatalogResult, CatalogTarget, Drag, Job,
    Music, Overlay, PendingNavigation, Playback, PlaybackQuery, Query, Route, Startup,
};
use crate::{
    account::{self, Connection, Mutation},
    auth::{BrowserProfile, Operation, RejectedSession, Session},
    catalog::{Account, BrowseLink, Item, Rating, Track},
    library::{LibraryWriter, Repeat, Store},
    media_controls,
    player::{Player, PlayerOptions},
    watch::{MediaPair, Watch, WatchMode},
};
use anyhow::Result;
use gpui::{AppContext, Context, Window, point, px, size};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) fn session(value: &str) -> Arc<Session> {
    session_for(value, "synthetic-user||")
}

pub(super) fn session_for(value: &str, identity: &str) -> Arc<Session> {
    let fields = json!({
        "cookie":format!("SAPISID={value}"),
        "playback_cookie":"# Netscape HTTP Cookie File\n",
        "authuser":"0", "delegated_session_id":null,
        "data_sync_id":identity, "client_version":"test"
    });
    Arc::new(serde_json::from_value(fields).unwrap())
}

pub(super) fn connection(session: Arc<Session>) -> Connection {
    Connection {
        session,
        account: Account {
            name: "Synthetic account".into(),
            handle: String::new(),
            thumbnail: None,
        },
    }
}

fn muted_player() -> Player {
    Player::new(PlayerOptions {
        audio_output: Some("null".into()),
        volume: 0.,
        ..Default::default()
    })
    .unwrap()
}

pub(super) fn track(id: &str) -> Track {
    serde_json::from_value(json!({"id":id,"title":id,"artist":"Synthetic"})).unwrap()
}

fn prepare(view: &mut Music, current: Arc<Session>) {
    *view.session.write().unwrap() = Some(current.clone());
    view.account = Some(connection(current));
    view.account_operation = None;
    view.next_session_refresh = None;
    view.route = Route::Browse(BrowseLink::new("synthetic-route", "Synthetic playlist"));
    view.library
        .queue
        .replace(vec![track("invalid-first"), track("invalid-second")], 0);
    view.active_id = Some(900);
    view.playback = Playback::Loaded {
        paused: true,
        buffering: false,
    };
    view.position = 17.;
    view.library.video = false;
    view.player_open = false;
    view.media_pair = None;
    view.error = None;
}

fn refreshing(
    view: &mut Music,
    commands: &async_channel::Receiver<account::Command>,
    cx: &mut Context<Music>,
) -> Operation {
    assert!(view.refresh_session(false, cx));
    match commands.try_recv().unwrap() {
        account::Command::Refresh {
            operation,
            expected,
        } => {
            assert!(Arc::ptr_eq(
                &expected,
                &view.account.as_ref().unwrap().session
            ));
            operation
        }
        _ => panic!("Recovery must only request a current-session refresh"),
    }
}

fn verified_session(operation: Operation, session: Arc<Session>) -> account::Event {
    account::Event::Connected {
        operation,
        result: Ok(Some(connection(session))),
        save_session: false,
    }
}

fn renew(
    view: &mut Music,
    replacement: Arc<Session>,
    commands: &async_channel::Receiver<account::Command>,
    window: &mut Window,
    cx: &mut Context<Music>,
) {
    let old = view.account.as_ref().unwrap().session.clone();
    let operation = refreshing(view, commands, cx);
    view.account_event(
        account::Event::Connected {
            operation,
            result: Ok(Some(connection(replacement))),
            save_session: true,
        },
        Some(window),
        cx,
    );
    assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &old));
    let shared = view.session.read().unwrap();
    assert!(Arc::ptr_eq(shared.as_ref().unwrap(), &old));
    assert!(matches!(
        view.account_operation,
        Some(AccountOperation::Activating { .. })
    ));
    assert!(
        commands.is_empty(),
        "Persist must wait for player acknowledgment"
    );
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn renewing_the_session_keeps_saved_pages_opening_at_once() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let album = Route::Browse(BrowseLink::new("MPREdisk", "Disk album"));
        let (sender, commands) = async_channel::unbounded();
        let renewed = async |ui: &mut super::NativeWindow<'_>, name: &'static str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            ui.update(|view, window, cx| {
                view.next_session_refresh = None;
                renew(view, session(name), &commands, window, cx);
            });
            loop {
                ui.frame().await;
                if ui.update(|view, _, _| view.account_operation.is_none()) {
                    break;
                }
                assert!(Instant::now() < deadline, "Synthetic renewal stalled");
            }
            ui.update(|view, _, cx| {
                view.navigate(album.clone(), cx);
                view.route == album
            })
        };
        ui.update(|view, _, cx| {
            view.account_commands = sender.clone();
            *view.session.write().unwrap() = Some(view.account.as_ref().unwrap().session.clone());
            view.player = Some(muted_player());
            view.navigate(album.clone(), cx);
            super::navigation::reply(view, crate::app::sync::tests::page(2, false), cx);
            view.navigate(Route::Explore, cx);
        });
        assert!(
            renewed(&mut ui, "renewed-disk").await,
            "Renewal changes no saved page, so the album opens from disk at once"
        );
        ui.update(|view, _, cx| {
            assert!(view.sync.page_from_disk);
            view.navigate(Route::Explore, cx);
            assert!(matches!(view.route, Route::Explore));
            assert!(view.mutate(
                Mutation::SongLibrary {
                    track: track("in-flight"),
                    save: true,
                },
                cx
            ));
            assert!(
                std::iter::from_fn(|| commands.try_recv().ok())
                    .any(|command| matches!(command, account::Command::Apply { .. }))
            );
        });
        assert!(
            renewed(&mut ui, "renewed-with-edit").await,
            "An edit in flight during renewal must not make the album wait for its read"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn renewed_session_preserves_loaded_rows_and_can_continue_them() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let next = session("renewed-navigation");
        let (sender, commands) = async_channel::unbounded();
        let stale_metadata = ui.update(|view, window, cx| {
            view.account_commands = sender;
            *view.session.write().unwrap() = Some(view.account.as_ref().unwrap().session.clone());
            view.player = Some(muted_player());
            view.navigate(
                Route::Browse(BrowseLink::new("VLprevious", "Previous playlist")),
                cx,
            );
            let mut previous = crate::app::sync::tests::page(100, true);
            previous.continuation = Some(super::session_cursor(view, "previous-visit-tail"));
            super::navigation::reply(view, previous, cx);
            view.navigate(
                Route::Browse(BrowseLink::new("VLrenewed", "Renewed playlist")),
                cx,
            );
            let mut first = crate::app::sync::tests::page(100, true);
            first.continuation = Some(super::session_cursor(view, "old-first-tail"));
            super::navigation::reply(view, first.clone(), cx);
            view.prefetch_page(100, 100, 0, cx);
            let mut tail =
                crate::app::sync::tests::response(&[("Songs", (100..150).collect())], None, true);
            tail.continuation = Some(super::session_cursor(view, "old-loaded-tail"));
            super::navigation::reply(view, tail, cx);
            view.navigate(
                Route::Browse(BrowseLink::new("VLfuture", "Forward playlist")),
                cx,
            );
            let mut future = crate::app::sync::tests::page(100, true);
            future.continuation = Some(super::session_cursor(view, "forward-visit-tail"));
            super::navigation::reply(view, future, cx);
            view.go_back(cx);
            super::navigation::reply(view, first, cx);
            assert_eq!(view.rows.len(), 150);

            view.sync.sidebar_continuation = Some(super::session_cursor(view, "old-sidebar-tail"));
            view.refresh_playlist_metadata(
                "renewed",
                Vec::new(),
                vec!["old-occurrence".into()],
                Some("occurrence-0"),
                cx,
            );
            let failed = view.catalog_requests.pending.try_recv().unwrap();
            view.catalog_result(
                CatalogResult::fixture(failed, Err("Old-session readback failed".into())),
                cx,
            );
            assert!(
                view.sync
                    .playlist_refreshes
                    .iter()
                    .any(|refresh| refresh.id == "renewed"
                        && refresh.readback == crate::app::sync::PlaylistReadback::Failed)
            );
            view.refresh_playlist_metadata("old-other", Vec::new(), Vec::new(), None, cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(metadata.query, Query::PlaylistMetadata(_)));
            renew(view, next.clone(), &commands, window, cx);
            metadata
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            ui.frame().await;
            if ui.update(|view, _, _| view.account_operation.is_none()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Synthetic renewal was not acknowledged"
            );
        }
        ui.update(|view, _, cx| {
            assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &next));
            assert!(
                view.sync.playlist_refreshes.is_empty(),
                "Renewal releases failed readback facts and old-session row snapshots"
            );
            assert!(
                !view
                    .catalog_requests
                    .is_loading(CatalogTarget::PlaylistMetadata)
            );
            assert_ne!(
                stale_metadata.id,
                view.catalog_requests.generations[CatalogTarget::PlaylistMetadata as usize]
                    .load(Ordering::Relaxed),
                "Cookie renewal cancels further reads with the old session"
            );
            view.catalog_result(
                CatalogResult::fixture(
                    stale_metadata,
                    Err("Old-session metadata must not publish".into()),
                ),
                cx,
            );
            assert!(view.error.is_none());
            let mut fresh = crate::app::sync::tests::page(100, true);
            fresh.continuation = Some(
                crate::catalog::Continuation::from_response(
                    "renewed-first-tail",
                    &json!({}),
                    Some(next.clone()),
                )
                .unwrap(),
            );
            assert!(matches!(
                super::navigation::reply(view, fresh.clone(), cx),
                crate::app::Query::Revalidate(_)
            ));
            assert_eq!(
                view.rows.len(),
                150,
                "Renewal must preserve the active loaded rows as on main"
            );
            assert_eq!(
                view.page.continuation.as_ref().unwrap().token(),
                "old-loaded-tail",
                "Renewal must keep the cursor at the end of the loaded rows"
            );
            view.prefetch_page(150, 150, 0, cx);
            let mut token = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .find_map(|job| match job.query {
                    Query::More { token, .. } => Some(token),
                    _ => None,
                })
                .expect("The renewed active page can request its next page");
            token
                .renew_session(&next, &next)
                .expect("Active Load more must use the renewed session");
            let mut sidebar = view.sync.sidebar_continuation.clone().unwrap();
            sidebar
                .renew_session(&next, &next)
                .expect("Sidebar Load more must use the renewed session");
            view.navigate_history(gpui::NavigationDirection::Forward, cx);
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLfuture"));
            assert_eq!(view.rows.len(), 100);
            let mut future = view.page.continuation.clone().unwrap();
            assert_eq!(future.token(), "forward-visit-tail");
            future
                .renew_session(&next, &next)
                .expect("Forward must restore the cursor under the renewed session");
            view.go_back(cx);
            assert_eq!(view.rows.len(), 150);

            view.navigate(Route::Explore, cx);
            super::navigation::reply(view, crate::app::sync::tests::page(1, false), cx);
            view.go_back(cx);
            assert_eq!(
                view.rows.len(),
                150,
                "Back must immediately restore the page invalidated by renewal"
            );
            assert!(matches!(
                super::navigation::reply(view, fresh.clone(), cx),
                crate::app::Query::Revalidate(_)
            ));
            assert_eq!(
                view.page.continuation.as_ref().unwrap().token(),
                "old-loaded-tail"
            );
            super::navigation::visit_explore(view, cx);
            view.navigate(
                Route::Browse(BrowseLink::new("VLrenewed", "Renewed playlist")),
                cx,
            );
            // Renewal changes no saved page, so the visit opens its saved copy, which
            // keeps no continuation, and reads its first page under the renewed session.
            assert!(view.sync.page_from_disk && view.page.continuation.is_none());
            assert!(matches!(
                super::navigation::reply(view, fresh, cx),
                crate::app::Query::Revalidate(_)
            ));
            view.prefetch_page(100, 100, 0, cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            let crate::app::Query::More { mut token, .. } = job.query else {
                panic!("Expected load more after renewal")
            };
            assert_eq!(token.token(), "renewed-first-tail");
            token
                .renew_session(&next, &next)
                .expect("Load more must be bound to the renewed session");

            view.go_back(cx);
            view.go_back(cx);
            view.go_back(cx);
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLprevious"));
            assert_eq!(view.rows.len(), 100);
            let mut previous = view.page.continuation.clone().unwrap();
            assert_eq!(previous.token(), "previous-visit-tail");
            previous
                .renew_session(&next, &next)
                .expect("Back must restore the cursor under the renewed session");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated XDG runtime/data; set YT_MUSIC_NATIVE_TESTS=1"]
fn native_recovery_preserves_playback_intent() -> Result<()> {
    super::run_window_test(
        "Account recovery",
        Some(Duration::from_secs(25)),
        move |cx| {
            let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());

            let (sender, commands) = async_channel::bounded(64);
            let window = cx
                .open_window(
                    super::popup(
                        point(px(40.), px(40.)),
                        size(px(850.), px(560.)),
                        false,
                        Some("Music account recovery test"),
                    ),
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut view = Music::new(Startup::Guest, None, window, cx);
                            super::intercept_guest_requests(&mut view, sender);
                            super::isolate_playback(&mut view);
                            view.player = Some(muted_player());
                            prepare(&mut view, session("first"));
                            view
                        })
                    },
                )
                .unwrap();
            cx.spawn(async move |cx| {
            window.update(cx, |view, _, cx| {
                let path = data.join("yt-music-gpui/library.json");
                assert!(!path.exists());
                let (store, _) = Store::load().unwrap();
                let (writer, errors) = LibraryWriter::new(store);
                view.store = Some(writer);
                view.desktop_event(media_controls::Event::Volume(view.library.volume), cx);
                view.drag = Some(Drag::Seek {
                    track_id: view.active_id,
                    generation: view.playback_generation.load(Ordering::Relaxed),
                    seconds: 42.,
                });
                view.end_drag(cx);
                drop(view.store.take());
                assert!(errors.is_empty());
                assert!(!path.exists(), "Seeking and unchanged volume must not save an identical library");

                let (store, _) = Store::load().unwrap();
                let (writer, errors) = LibraryWriter::new(store);
                view.store = Some(writer);
                view.save();
                view.set_volume(40., cx);
                view.drag = Some(Drag::Volume);
                view.end_drag(cx);
                drop(view.store.take());
                assert!(errors.is_empty());
                let (_, saved) = Store::load().unwrap();
                assert_eq!(saved.volume, 40., "Changed volume must still be saved on release");
                assert_eq!(saved.queue.index, view.library.queue.index);
                view.pending_seek = None;
                view.set_volume(0., cx);
            }).unwrap();
            let signed_in = window.update(cx, |view, window, cx| {
                let previous = view.account.as_ref().unwrap().session.clone();
                let profile: BrowserProfile = serde_json::from_value(json!({
                    "browser":"Synthetic browser", "name":"Confirmed profile", "path":"/synthetic/profile"
                })).unwrap();
                let cancelled = Operation::default();
                view.account_operation = Some(AccountOperation::Connecting(cancelled.clone(), BrowserConnection::Opening { left_app: false }));
                view.account_event(account::Event::BrowserReady { operation: cancelled.clone(), result: Ok(profile.clone()) }, Some(window), cx);
                assert!(commands.is_empty(), "Opening the browser must not import its existing account before a return");
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))));
                view.read_browser_account(cx);
                let account::Command::ReadBrowser { operation, profile: requested } = commands.try_recv().unwrap() else { panic!("Returning from sign-in must read the resolved profile"); };
                assert!(operation.matches(&cancelled));
                assert_eq!(serde_json::to_value(requested).unwrap(), serde_json::to_value(&profile).unwrap());
                view.read_browser_account(cx);
                assert!(commands.is_empty(), "Repeated activation must not duplicate an in-flight read");
                view.overlay = Some(crate::app::OpenOverlay::new(Overlay::SignIn { error: None }));
                view.close_overlay(window, cx);
                assert!(view.overlay.is_none());
                assert!(cancelled.is_cancelled());
                view.account_event(account::Event::AccountPreview { operation: cancelled, result: Ok(connection(session("cancelled-browser"))) }, Some(window), cx);
                assert!(view.account_operation.is_none() && commands.is_empty());
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &previous));

                let operation = Operation::default();
                view.account_operation = Some(AccountOperation::Connecting(operation.clone(), BrowserConnection::Opening { left_app: false }));
                view.account_event(account::Event::BrowserReady { operation: operation.clone(), result: Ok(profile.clone()) }, Some(window), cx);
                view.read_browser_account(cx);
                assert!(matches!(commands.try_recv().unwrap(), account::Command::ReadBrowser { .. }));
                view.account_event(account::Event::AccountPreview { operation: Operation::default(), result: Err("Superseded account read".into()) }, Some(window), cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Reading(_)))));
                view.account_event(account::Event::AccountPreview { operation: operation.clone(), result: Err("Finish signing in".into()) }, Some(window), cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))));
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &previous));
                view.read_browser_account(cx);
                let account::Command::ReadBrowser { operation: retry, profile: requested } = commands.try_recv().unwrap() else { panic!("Returning after a failed read must retry the same profile"); };
                assert!(retry.matches(&operation));
                assert_eq!(serde_json::to_value(requested).unwrap(), serde_json::to_value(&profile).unwrap());
                let mut candidate = session("browser-sign-in");
                Arc::get_mut(&mut candidate).unwrap().source_profile = Some(profile);
                view.account_event(account::Event::AccountPreview { operation, result: Ok(connection(candidate.clone())) }, Some(window), cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Activating { .. })), "A verified sign-in must activate without another confirmation button");
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &previous));
                assert!(commands.is_empty(), "Saving must wait for the actual player acknowledgment");
                candidate
            }).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                cx.background_executor().timer(Duration::from_millis(10)).await;
                let pending = window.update(cx, |view, _, _| matches!(view.account_operation, Some(AccountOperation::Activating { .. }))).unwrap();
                if !pending { break; }
                assert!(Instant::now() < deadline, "Player did not acknowledge browser sign-in");
            }
            window.update(cx, |view, _, cx| {
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &signed_in));
                assert!(Arc::ptr_eq(view.session.read().unwrap().as_ref().unwrap(), &signed_in));
                let account::Command::Persist(saved) = commands.try_recv().unwrap() else { panic!("Successful sign-in must persist without another button"); };
                assert!(Arc::ptr_eq(&saved, &signed_in));
                assert!(saved.source_profile.is_some());
                view.read_browser_account(cx);
                assert!(commands.is_empty());
                view.stop_playback(cx);
                prepare(view, signed_in.clone());
            }).unwrap();
            let original = window.update(cx, |view, window, cx| {
                let current = view.account.as_ref().unwrap().session.clone();
                let song = track("invalid-first");
                assert!(view.mutate(Mutation::RateSong { track: song.clone(), rating: Rating::Like }, cx));
                let account::Command::Apply { mutation, .. } = commands.try_recv().unwrap() else { panic!("The first edit is submitted"); };
                assert!(view.mutate(Mutation::SongLibrary { track: song.clone(), save: true }, cx));
                assert!(view.mutate(Mutation::RateSong { track: song, rating: Rating::Indifferent }, cx));
                assert!(commands.is_empty(), "Both later edits wait for the first");
                view.account_event(account::Event::Applied { session: current.clone(), mutation, result: Err("Synthetic rejected edit".into()), session_rejected: true }, Some(window), cx);
                let account::Command::Refresh { operation, expected } = commands.try_recv().unwrap() else { panic!("Rejected edits must refresh without replay"); };
                assert!(Arc::ptr_eq(&expected, &current));
                assert!(view.pending_mutations.is_empty());
                assert!(!view.refresh_session(false, cx));
                view.account_event(verified_session(operation, current.clone()), Some(window), cx);
                assert_eq!(view.active_id, Some(900));
                assert_eq!(view.position, 17.);
                assert!(view.error.is_some(), "The failed edit must remain visible for explicit retry");
                assert!(!view.refresh_session(false, cx));
                assert!(commands.is_empty());
                let retry = Mutation::RateSong { track: track("invalid-first"), rating: Rating::Like };
                assert!(view.mutate(retry, cx));
                assert!(view.error.is_none(), "An accepted explicit retry clears the reconnect message");
                let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else { panic!("Retry must submit one edit"); };
                assert!(Arc::ptr_eq(&session, &current));
                view.account_event(account::Event::Applied { session, mutation, result: Ok(account::Effect::Changed), session_rejected: false }, Some(window), cx);
                assert!(commands.is_empty(), "A completed retry must not send the interrupted edits");
                view.next_session_refresh = Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
                let operation = refreshing(view, &commands, cx);
                view.account_event(verified_session(operation, current.clone()), Some(window), cx);
                current
            }).unwrap();
            window.update(cx, |view, window, cx| {
                prepare(view, original.clone());
                view.start_queue(playlist("invalid-radio"), cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                view.playback_result(job.watch_result(Err(anyhow::Error::new(RejectedSession).context("Synthetic rejected playlist read"))), cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Playlist rejection must refresh"); };
                assert!(view.playback_jobs.captured().is_empty());
                view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                let retried = view.playback_jobs.captured().try_recv().unwrap();
                assert!(playlist_id(&retried.query) == "invalid-radio");
                assert!(retried.session.is_some_and(|session| Arc::ptr_eq(&session, &original)));
                assert!(view.active_id.is_none() && view.error.is_none());
                assert!(commands.is_empty());

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.start_queue(playlist("invalid-radio"), cx);
                let superseded = view.playback_jobs.captured().try_recv().unwrap();
                let operation = refreshing(view, &commands, cx);
                view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(playlist_id(&job.query) == "invalid-radio");
                assert!(job.session.is_some_and(|session| Arc::ptr_eq(&session, &original)));
                view.playback_result(superseded.watch_result(Err(anyhow::Error::new(RejectedSession).context("Superseded read"))), cx);
                assert!(view.active_id.is_none() && view.error.is_none() && commands.is_empty());

                for advance in [false, true] {
                    view.stop_playback(cx);
                    prepare(view, original.clone());
                    let operation = refreshing(view, &commands, cx);
                    view.start_queue(playlist("invalid-radio"), cx);
                    view.toggle_play(cx);
                    assert!(view.playback.is_paused());
                    if advance {
                        view.skip_next(cx);
                    }
                    view.remove_queue_track(0, cx);
                    assert!(matches!(
                        view.account_operation,
                        Some(AccountOperation::Refreshing {
                            resume: Some(crate::app::PlaybackIntent::Queue { .. }), ..
                        })
                    ), "Removing an old row must preserve the mix waiting for reconnect");

                    let (jobs, receiver) = async_channel::bounded(1);
                    receiver.close();
                    let previous_jobs = std::mem::replace(&mut view.playback_jobs, crate::app::PlaybackJobs::capture(jobs, receiver));
                    view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                    view.playback_jobs = previous_jobs;

                    assert_eq!(view.library.queue.index, Some(0), "A deferred Next belongs to the new queue");
                    assert_eq!(view.playback, Playback::Stopped, "A failed queue start must stay stopped");
                    assert!(view.active_id.is_none() && view.watch_pending.is_none() && view.pending_advance.is_none());
                    assert!(view.error.as_deref().is_some_and(|error| error.contains("playback details connection stopped")));
                    assert!(commands.is_empty());
                }

                view.stop_playback(cx);
                prepare(view, original.clone());
                let operation = refreshing(view, &commands, cx);
                view.start_queue(playlist("invalid-radio"), cx);
                view.library.queue.select(1);
                view.play_current_at(Some(13.), false, WatchMode::Details, cx);
                view.seek_current(23., cx);
                view.toggle_play(cx);
                assert!(view.playback_jobs.captured().is_empty());
                view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                assert_eq!(view.library.queue.index, Some(1));
                assert_eq!(view.position, 23.);
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                assert!(view.playback_jobs.captured().is_empty() && commands.is_empty());

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.library.queue.replace(vec![track("invalid-first")], 0);
                view.playback_request(PlaybackQuery::Watch { track: Box::new(track("invalid-first")), mode: WatchMode::Issued }, cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                view.next(false, cx);
                assert!(view.pending_advance.is_some_and(|pending| pending.is_queue() && !pending.intent().playback.is_paused()), "Next from pause plays the song it reaches");
                view.playback_result(job.watch_result(Err(anyhow::Error::new(RejectedSession).context("Synthetic rejected playlist read"))), cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Issued rejection must retain the advance while refreshing"); };
                view.account_event(account::Event::Connected { operation, result: Err("Synthetic unavailable refresh".into()), save_session: false }, Some(window), cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::RefreshFailed { .. })));
                assert!(view.playback_jobs.captured().is_empty());
                view.toggle_play(cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Play after a failed recovery must retry the pending read"); };
                assert!(matches!(view.playback, Playback::Loading { paused: false, .. }), "The player showed Play");
                view.toggle_play(cx);
                view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(&job.query, PlaybackQuery::Watch { track, mode: WatchMode::Issued } if track.id == "invalid-first"));
                assert!(job.session.as_ref().is_some_and(|session| Arc::ptr_eq(session, &original)));
                assert!(view.pending_advance.is_some_and(|pending| pending.is_queue() && pending.intent().playback.is_paused()) && view.playback.is_paused(), "Recovery must keep the pause pressed meanwhile");
                assert!(view.error.is_none() && commands.is_empty());
                let watch = Watch { current: Some(track("invalid-first")), current_index: Some(0), queue: vec![track("invalid-first"), track("invalid-second")], source: None, lyrics: None, related: None, comments: None, alternatives: None, continuation: None, source_target: None, shuffle: None, chips: Vec::new() };
                view.playback_result(job.watch_result(Ok(watch)), cx);
                assert_eq!(view.library.queue.index, Some(1));
                assert_eq!(view.library.queue.current().unwrap().id, "invalid-second");
                assert!(view.pending_advance.is_none() && view.active_id.is_none());
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.library.repeat = Repeat::One;
                let operation = refreshing(view, &commands, cx);
                view.next(true, cx);
                assert_eq!(view.library.queue.index, Some(0));
                view.account_event(verified_session(operation, original.clone()), Some(window), cx);
                assert_eq!(view.library.queue.index, Some(0), "Natural advance must preserve Repeat one through recovery");
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                view.library.repeat = Repeat::Off;

                view.stop_playback(cx);
                prepare(view, original.clone());
                let operation = refreshing(view, &commands, cx);
                view.account_event(account::Event::Connected { operation, result: Err("Synthetic unavailable library refresh".into()), save_session: false }, Some(window), cx);
                view.toggle_play(cx);
                assert_eq!(view.active_id, Some(900));
                assert_eq!(view.position, 17.);
                assert_eq!(view.playback, Playback::Loaded { paused: false, buffering: false });
                assert!(commands.is_empty(), "Pause on the existing stream must not restart recovery");
            }).unwrap();
            for (case, value) in ["stopped", "restart", "selection", "radio", "video"].into_iter().zip(["second", "third", "fourth", "fifth", "sixth"]) {
                let replacement = session(value);
                window.update(cx, |view, window, cx| {
                    view.stop_playback(cx);
                    prepare(view, original.clone());
                    let mut cached = crate::app::sync::tests::page(1, false);
                    cached.continuation = Some(crate::catalog::Continuation::from_response(
                        "old-session-tail", &json!({}), Some(original.clone())
                    ).unwrap());
                    view.page_cache.push_back(crate::app::CachedPage {
                        route: Route::Home,
                        account_revision: view.account_revision,account_generation:view.account_generation,history_generation:view.history_generation,
                        page: Arc::new(cached),
                        fetched_at: Instant::now(),
                        coverage: Default::default(),
                    });
                    renew(view, replacement.clone(), &commands, window, cx);
                    match case {
                        "stopped" => view.stop_playback(cx),
                        "restart" => view.play_current_at(Some(0.), false, WatchMode::Details, cx),
                        "selection" => {
                            view.library.queue.select(1);
                            view.play_current_at(Some(7.), true, WatchMode::Issued, cx);
                        }
                        "radio" => {
                            view.library.queue.select(1);
                            view.library.repeat = Repeat::Off;
                            view.library.autoplay = false;
                            view.start_queue(playlist("invalid-radio"), cx);
                            assert!(view.playback_jobs.captured().is_empty(), "Queue requests must wait for credential acknowledgment");
                            view.toggle_play(cx);
                            view.skip_next(cx);
                            assert_eq!(view.transport().status, media_controls::PlaybackStatus::Playing);
                            view.toggle_play(cx);
                            assert_eq!(view.transport().status, media_controls::PlaybackStatus::Paused, "Pause after Next must pause the waiting mix");
                        }
                        "video" => {
                            view.media_pair = Some(Box::new(MediaPair { song: view.library.queue.current().unwrap().clone(), video: track("invalid-video") }));
                            view.set_video_mode(true, cx);
                        }
                        _ => panic!(),
                    }
                }).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                    let pending = window.update(cx, |view, _, _| matches!(view.account_operation, Some(AccountOperation::Activating { .. }))).unwrap();
                    if !pending { break; }
                    assert!(Instant::now() < deadline, "Player did not acknowledge synthetic credentials");
                }
                window.update(cx, |view, _, _| {
                    assert_eq!(view.library.queue.tracks.len(), 2);
                    assert!(view.active_id.is_none());
                    assert!(view.page_cache.is_empty(), "Credential renewal must discard pages bound to the old session");
                    assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &replacement));
                    assert!(matches!(&view.route, Route::Browse(link) if link.id == "synthetic-route"));
                    match commands.try_recv().unwrap() {
                        account::Command::Persist(saved) => assert!(Arc::ptr_eq(&saved, &replacement)),
                        _ => panic!("Renewal must never replay a change"),
                    }
                    assert!(commands.is_empty());
                    if case == "stopped" { assert!(view.error.is_none()); assert_eq!(view.position, 0.); }
                    else if case == "radio" {
                        assert!(view.error.is_none());
                        assert!(view.playback.is_paused() && view.pending_advance.is_some_and(crate::app::PendingAdvance::is_queue));
                        let job = view.playback_jobs.captured().try_recv().unwrap();
                        assert!(job.session.as_ref().is_some_and(|session| Arc::ptr_eq(session, &replacement)));
                        assert!(playlist_id(&job.query) == "invalid-radio");
                        assert!(view.playback_jobs.captured().is_empty());
                    }
                    else if case == "video" {
                        assert!(view.library.video && view.player_open);
                        assert_eq!(view.library.queue.current().unwrap().id, "invalid-video");
                        assert_eq!(view.position, 17.);
                        assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                    }
                    else {
                        assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                        assert_eq!(view.position, if case == "restart" { 0. } else { 7. });
                        assert_eq!(view.library.queue.index, Some(usize::from(case == "selection")));
                    }
                }).unwrap();
            }
        })
        },
    )
}

// Exercise the production constructor and event handlers without allowing account
// or catalog commands to reach keyring, browser, or network workers.
fn startup_window(
    startup: Startup,
    check: impl AsyncFnOnce(
        gpui::WindowHandle<Music>,
        async_channel::Receiver<account::Command>,
        &mut gpui::AsyncApp,
    ) + 'static,
) -> Result<()> {
    super::run_window_test("Account startup", None, move |cx| {
        let (sender, commands) = async_channel::unbounded();
        let window = cx
            .open_window(
                super::popup(
                    point(px(40.), px(40.)),
                    size(px(1280.), px(800.)),
                    true,
                    None,
                ),
                move |window, cx| {
                    cx.new(|cx| {
                        let mut view = Music::new_with_workers(
                            startup,
                            window,
                            cx,
                            Player::new,
                            move |session| {
                                let (unused_commands, events, worker) = account::start(session);
                                drop(unused_commands);
                                (sender, events, worker)
                            },
                            |_| CatalogRequests::new(),
                        );
                        view.account_worker.take().unwrap().finish().unwrap();
                        super::isolate_playback(&mut view);
                        view.player = Some(muted_player());
                        view
                    })
                },
            )
            .unwrap();
        cx.activate(true);
        cx.spawn(async move |cx| {
            super::render::wait_for_presented_frame(window, cx).await;
            check(window, commands, cx).await;
            super::render::wait_for_presented_frame(window, cx).await;
        })
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn account_handoff_discards_earlier_pages_and_playback_lookups() -> Result<()> {
    use super::navigation::{deliver_page, take_page_request};
    use super::render::wait_for_presented_frame;
    use crate::app::playback::PlaybackJob;

    startup_window(Startup::Guest, async |window, commands, cx| {
        let a = session_for("account-a", "synthetic-a||");
        let b = session_for("account-b", "synthetic-b||");
        assert!(a.require_same_account(&b).is_err());
        let page = |title: &str, rows| {
            let mut page = crate::app::sync::tests::page(rows, false);
            page.title = title.into();
            page
        };
        let watch_reply = |job: PlaybackJob| {
            let track = track(&playlist_id(&job.query));
            job.watch_result(Ok(Watch {
                current: Some(track.clone()),
                queue: vec![track],
                current_index: Some(0),
                ..Watch::default()
            }))
        };

        // Each old reply can land before B is verified, while its playback
        // activation is pending, or after the handoff. Ties deliver page first.
        for (page_at, watch_at, sign_out) in
            (0..3).flat_map(|p| (0..3).flat_map(move |w| [false, true].map(|out| (p, w, out))))
        {
            let history = (page_at, watch_at, sign_out);
            eprintln!("Handoff {history:?}");
            window
                .update(cx, |view, _, cx| {
                    view.stop_playback(cx);
                    *view.session.write().unwrap() = Some(a.clone());
                    let mut current = connection(a.clone());
                    current.account.name = "Account A".into();
                    view.account = Some(current);
                    view.clear_account_state(cx);
                    view.library
                        .queue
                        .replace(vec![track("local"), track("local-tail")], 0);

                    view.navigate(
                        Route::Browse(BrowseLink::new("VLprivate-a", "A private")),
                        cx,
                    );
                    let private = take_page_request(view);
                    assert!(Arc::ptr_eq(private.session.as_ref().unwrap(), &a));
                    deliver_page(view, private, Ok(page("A private", 1)), cx);
                    // A page reaches the cache once the next one replaces it.
                    view.navigate(
                        Route::Browse(BrowseLink::new("VLlibrary-a", "A library")),
                        cx,
                    );
                    let library = take_page_request(view);
                    deliver_page(view, library, Ok(page("A library", 1)), cx);
                    assert_eq!(view.page.title, "A library");
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;

            let (mut old_page, mut old_watch, operation) = window
                .update(cx, |view, window, cx| {
                    view.navigate(Route::Browse(BrowseLink::new("VLpending-a", "A loading")), cx);
                    assert!(!view.page_cache.is_empty(), "A has a cache entry to discard");
                    let old_page = take_page_request(view);
                    assert!(Arc::ptr_eq(old_page.session.as_ref().unwrap(), &a));
                    view.start_queue(playlist("selected-a"), cx);
                    let old_watch = view.playback_jobs.captured().try_recv().unwrap();
                    assert!(Arc::ptr_eq(old_watch.session.as_ref().unwrap(), &a));

                    view.connect_account(window, cx);
                    let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
                        panic!("Expected sign-in");
                    };
                    let profile = serde_json::from_value(json!({
                        "browser":"Synthetic", "name":"Test", "path":"/synthetic/profile"
                    })).unwrap();
                    view.account_event(account::Event::BrowserReady {
                        operation: operation.clone(),
                        result: Ok(profile),
                    }, Some(window), cx);
                    view.read_browser_account(cx);
                    assert!(matches!(commands.try_recv().unwrap(), account::Command::ReadBrowser { operation: pending, .. } if pending.matches(&operation)));
                    (Some(old_page), Some(watch_reply(old_watch)), operation)
                })
                .unwrap();

            let mut selected = "local";
            // A's page stays up while the next one loads.
            let mut displayed = ("A library", 1);
            for phase in 0..3 {
                let disconnect = window
                    .update(cx, |view, window, cx| {
                        if phase == 1 {
                            let mut replacement = connection(b.clone());
                            replacement.account.name = "Account B".into();
                            view.account_event(
                                account::Event::AccountPreview {
                                    operation: operation.clone(),
                                    result: Ok(replacement),
                                },
                                Some(window),
                                cx,
                            );
                            assert!(
                                matches!(
                                    view.account_operation,
                                    Some(AccountOperation::Activating { .. })
                                ),
                                "{:?}",
                                view.error
                            );
                            assert_eq!(view.account.as_ref().unwrap().account.name, "Account A");
                            assert!(Arc::ptr_eq(
                                view.session.read().unwrap().as_ref().unwrap(),
                                &a
                            ));
                            assert!(
                                commands.is_empty(),
                                "Credentials must be acknowledged before persistence"
                            );
                        }
                        if phase == 2 {
                            // The first Back can close Now Playing. The next must stay on Home.
                            view.go_back(cx);
                            view.go_back(cx);
                            assert!(
                                matches!(view.route, Route::Home),
                                "{history:?}: Back displayed {}",
                                view.page.title
                            );
                            let home = take_page_request(view);
                            displayed = if sign_out {
                                assert!(
                                    view.account.is_none()
                                        && view.session.read().unwrap().is_none()
                                );
                                assert!(home.session.is_none());
                                assert!(view.playback_jobs.captured().is_empty());
                                ("Guest Home", 3)
                            } else {
                                assert_eq!(
                                    view.account.as_ref().unwrap().account.name,
                                    "Account B"
                                );
                                assert!(Arc::ptr_eq(home.session.as_ref().unwrap(), &b));
                                assert!(Arc::ptr_eq(
                                    view.session.read().unwrap().as_ref().unwrap(),
                                    &b
                                ));
                                let account::Command::Persist(saved) = commands.try_recv().unwrap()
                                else {
                                    panic!("Expected persistence after activation");
                                };
                                assert!(Arc::ptr_eq(&saved, &b));
                                let job = view
                                    .playback_jobs
                                    .captured()
                                    .try_recv()
                                    .expect("B's deferred lookup must resume");
                                assert!(playlist_id(&job.query) == "selected-b");
                                assert!(Arc::ptr_eq(job.session.as_ref().unwrap(), &b));
                                view.playback_result(watch_reply(job), cx);
                                selected = "selected-b";
                                ("B Home", 4)
                            };
                            assert!(matches!(home.query, Query::Home));
                            deliver_page(view, home, Ok(page(displayed.0, displayed.1)), cx);
                        }
                        if phase == page_at {
                            deliver_page(
                                view,
                                old_page.take().unwrap(),
                                Ok(page("A delayed reply", 2)),
                                cx,
                            );
                            if phase < 2 {
                                displayed = ("A delayed reply", 2);
                            }
                        }
                        if phase == watch_at {
                            view.playback_result(old_watch.take().unwrap(), cx);
                            if phase == 0 {
                                selected = "selected-a";
                            }
                        }
                        assert_eq!(
                            (view.page.title.as_str(), view.rows.len()),
                            displayed,
                            "{history:?}, phase {phase}"
                        );
                        assert_eq!(
                            view.library.queue.current().unwrap().id,
                            selected,
                            "{history:?}, phase {phase}"
                        );
                        assert!(
                            view.active_id.is_none(),
                            "Synthetic track IDs cannot load media"
                        );
                        if phase == 2 {
                            assert_eq!(view.playback, Playback::Stopped);
                            assert!(view.page_cache.is_empty());
                            assert_eq!(
                                view.library.queue.tracks.len(),
                                if selected == "local" { 2 } else { 1 }
                            );
                            assert_eq!(
                                view.now_playing
                                    .as_ref()
                                    .and_then(|watch| watch.current.as_ref())
                                    .map(|track| track.id.as_str()),
                                (!sign_out).then_some("selected-b"),
                            );
                            assert!(
                                commands.is_empty(),
                                "Late replies must not restart account work"
                            );
                        }
                        if phase != 1 {
                            return None;
                        }
                        view.start_queue(playlist("selected-b"), cx);
                        assert!(
                            view.playback_jobs.captured().is_empty(),
                            "Playback must wait for B's credentials"
                        );
                        if !sign_out {
                            return None;
                        }
                        view.disconnect_account(cx);
                        assert!(operation.is_cancelled());
                        let account::Command::Disconnect {
                            operation,
                            playback,
                        } = commands.try_recv().unwrap()
                        else {
                            panic!("Expected sign-out to cancel activation");
                        };
                        Some((operation, playback.unwrap().unwrap()))
                    })
                    .unwrap();

                if let Some((operation, playback)) = disconnect {
                    assert!(playback.recv().await.unwrap().is_ok());
                    window
                        .update(cx, |view, window, cx| {
                            view.account_event(
                                account::Event::Disconnected {
                                    operation,
                                    result: Ok(()),
                                },
                                Some(window),
                                cx,
                            );
                        })
                        .unwrap();
                }
                if phase == 1 {
                    wait_for_startup_activation(window, cx).await;
                } else {
                    wait_for_presented_frame(window, cx).await;
                }
            }
        }
    })
}

fn restored_requests(
    view: &mut Music,
    commands: &async_channel::Receiver<account::Command>,
    window: &mut Window,
    cx: &mut Context<Music>,
) -> (Operation, Arc<Session>, [Job; 2]) {
    let account::Command::Restore(operation) = commands.try_recv().unwrap() else {
        panic!("Expected saved-account restore")
    };
    assert!(
        view.catalog_requests.pending.is_empty(),
        "Restore must not request guest Home"
    );
    let saved = session("saved-startup");
    view.account_event(
        account::Event::RestoreLoaded {
            operation: operation.clone(),
            session: saved.clone(),
        },
        Some(window),
        cx,
    );
    let jobs = std::array::from_fn(|_| {
        view.catalog_requests
            .pending
            .try_recv()
            .expect("Home and sidebar must start before verification")
    });
    assert!(matches!(jobs[0].query, Query::Home));
    assert!(matches!(jobs[1].query, Query::SidebarPlaylists));
    for job in &jobs {
        assert!(Arc::ptr_eq(job.session.as_ref().unwrap(), &saved));
        assert_eq!(job.account_revision, view.account_revision.wrapping_add(1));
    }
    assert!(commands.is_empty());
    (operation, saved, jobs)
}

fn only_guest_home(view: &Music) -> Job {
    let guest = view
        .catalog_requests
        .pending
        .try_recv()
        .expect("Expected guest Home");
    assert!(matches!(guest.query, Query::Home));
    assert!(guest.session.is_none());
    assert!(view.catalog_requests.pending.is_empty());
    guest
}

fn startup_result(job: &Job) -> CatalogResult {
    let mut page = crate::app::sync::tests::page(3, false);
    page.title = "Restored Home".into();
    for item in &mut page.shelves[0].items {
        if let Some(track) = item.track_mut() {
            track.details.rating = Some(Rating::Like);
        }
    }
    if matches!(job.query, Query::SidebarPlaylists) {
        page.shelves[0].items = vec![Item::Collection(serde_json::from_value(json!({
            "id":"VLsynthetic-startup", "title":"Restored playlist", "subtitle":"Synthetic playlist"
        })).unwrap())];
    }
    CatalogResult::fixture(job.clone(), Ok(page))
}

fn deliver_startup_reads(view: &mut Music, jobs: &[Job; 2], cx: &mut Context<Music>) {
    for job in jobs {
        view.catalog_result(startup_result(job), cx);
    }
}

fn assert_startup_hidden(view: &Music) {
    assert!(view.account.is_none());
    assert!(view.session.read().unwrap().is_none());
    assert!(view.rows.is_empty());
    assert!(view.page.shelves.is_empty());
    assert!(view.page_cache.is_empty());
    assert!(view.back.is_empty());
    assert!(view.ratings.is_empty());
    assert!(view.sidebar_playlists.is_empty());
    assert!(view.sync.page_fetched_at.is_none());
    assert!(view.error.is_none());
}

async fn wait_for_startup_activation(window: gpui::WindowHandle<Music>, cx: &mut gpui::AsyncApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        super::render::wait_for_presented_frame(window, cx).await;
        if window
            .update(cx, |view, _, _| {
                !matches!(
                    view.account_operation,
                    Some(AccountOperation::Activating { .. })
                )
            })
            .unwrap()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Synthetic startup activation was not acknowledged"
        );
    }
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn restored_home_is_hidden_until_verification_and_playback_activation() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        let (operation, saved) = window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                deliver_startup_reads(view, &jobs, cx);
                assert_startup_hidden(view);
                assert!(view.catalog_requests.is_loading(CatalogTarget::Page));
                (operation, saved)
            })
            .unwrap();
        super::render::wait_for_presented_frame(window, cx).await;
        window
            .update(cx, |view, window, cx| {
                assert_startup_hidden(view);
                super::render::capture(window, "restored-startup-pending");
                view.account_event(verified_session(operation, saved.clone()), Some(window), cx);
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Activating { .. })
                ));
                assert_startup_hidden(view);
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, window, _| {
                assert!(view.account_operation.is_none());
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &saved));
                assert!(Arc::ptr_eq(
                    view.session.read().unwrap().as_ref().unwrap(),
                    &saved
                ));
                assert_eq!(view.page.title, "Restored Home");
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.ratings.len(), 3);
                assert_eq!(view.sidebar_playlists[0].title, "Restored playlist");
                assert!(
                    view.catalog_requests.pending.is_empty(),
                    "Activation must reuse both requests"
                );
                assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
                assert!(!view.catalog_requests.is_loading(CatalogTarget::Sidebar));
                assert!(
                    commands.is_empty(),
                    "Saved credentials must not be persisted again"
                );
                super::render::capture(window, "restored-startup-home");
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn restored_home_can_finish_after_activation_without_a_duplicate_request() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        let jobs = window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                view.account_event(verified_session(operation, saved), Some(window), cx);
                assert_startup_hidden(view);
                jobs
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, _, cx| {
                assert!(view.account.is_some());
                assert!(view.rows.is_empty());
                assert!(view.catalog_requests.pending.is_empty());
                assert!(view.catalog_requests.is_loading(CatalogTarget::Page));
                deliver_startup_reads(view, &jobs, cx);
                assert_eq!(view.page.title, "Restored Home");
                assert_eq!(view.sidebar_playlists.len(), 1);
                view.navigate(Route::Explore, cx);
                view.navigate(Route::Home, cx);
                assert_eq!(
                    view.page.title, "Restored Home",
                    "Adopted Home uses the normal navigation cache"
                );
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_link_opened_at_launch_waits_for_the_saved_account() -> Result<()> {
    fn opened(view: &Music) -> bool {
        matches!(
            &view.pending_navigation,
            Some(PendingNavigation::Opening(Route::Search(search))) if search.query == "daft punk"
        )
    }

    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                deliver_startup_reads(view, &jobs, cx);
                let link = "https://music.youtube.com/search?q=daft+punk";
                assert!(view.follow_link(link.into(), cx));
                view.account_event(verified_session(operation, saved), Some(window), cx);
                assert!(!opened(view), "The account would replace the page");
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, _, _| {
                assert!(view.account.is_some());
                assert!(opened(view));
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_song_started_before_the_saved_account_connects_keeps_its_place() -> Result<()> {
    use crate::player::record_play_requests;

    startup_window(Startup::Restore, async |window, commands, cx| {
        for paused in [false, true] {
            let (player, played) = record_play_requests();
            let activating = window
                .update(cx, |view, window, cx| {
                    let operation = if paused {
                        let operation = Operation::default();
                        view.account_operation =
                            Some(AccountOperation::Restoring(operation.clone()));
                        operation
                    } else {
                        restored_requests(view, &commands, window, cx).0
                    };
                    view.library.queue.replace(vec![track("song-000001")], 0);
                    view.active_id = Some(900);
                    view.playback = Playback::Loaded {
                        paused,
                        buffering: false,
                    };
                    view.position = 42.;
                    view.account_event(
                        verified_session(operation, session("saved-startup")),
                        Some(window),
                        cx,
                    );
                    view.player.replace(player)
                })
                .unwrap();
            wait_for_startup_activation(window, cx).await;
            window
                .update(cx, |view, _, _| {
                    assert!(view.account.is_some());
                    assert_eq!(view.playback, Playback::loading(paused));
                    assert_eq!(played(), [(42., paused)]);
                    view.player = activating;
                })
                .unwrap();
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_restore_discards_early_home_and_sidebar() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let (operation, _, jobs) = restored_requests(view, &commands, window, cx);
                view.catalog_result(startup_result(&jobs[0]), cx);
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Err("Synthetic verification failed".into()),
                        save_session: false,
                    },
                    Some(window),
                    cx,
                );
                deliver_startup_reads(view, &jobs, cx);
                assert!(view.account.is_none());
                assert!(view.rows.is_empty());
                assert!(view.sidebar_playlists.is_empty());
                assert!(view.page_cache.is_empty());
                assert_eq!(view.error.as_deref(), Some("Synthetic verification failed"));
                let guest = only_guest_home(view);
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3, "Guest fallback still loads");
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn browser_refreshed_session_discards_saved_cookie_responses() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        let (jobs, refreshed) = window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                view.catalog_result(startup_result(&jobs[0]), cx);
                // Even byte-identical cookies from a new verification are a different session.
                let refreshed = Arc::new((*saved).clone());
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(refreshed.clone()))),
                        save_session: true,
                    },
                    Some(window),
                    cx,
                );
                assert_startup_hidden(view);
                (jobs, refreshed)
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, _, cx| {
                assert!(Arc::ptr_eq(
                    &view.account.as_ref().unwrap().session,
                    &refreshed
                ));
                deliver_startup_reads(view, &jobs, cx);
                assert!(view.rows.is_empty());
                assert!(view.sidebar_playlists.is_empty());
                assert!(view.page_cache.is_empty());
                for query in [Query::Home, Query::SidebarPlaylists] {
                    let job = view.catalog_requests.pending.try_recv().unwrap();
                    assert!(job.query.target() == query.target());
                    assert!(Arc::ptr_eq(job.session.as_ref().unwrap(), &refreshed));
                    view.catalog_result(startup_result(&job), cx);
                }
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.sidebar_playlists.len(), 1);
                let account::Command::Persist(saved) = commands.try_recv().unwrap() else {
                    panic!("Expected refreshed credentials to be persisted")
                };
                assert!(Arc::ptr_eq(&saved, &refreshed));
                assert!(commands.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn cancelled_restore_discards_early_and_late_account_responses() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                view.catalog_result(startup_result(&jobs[0]), cx);
                view.cancel_connection(cx);
                assert!(operation.is_cancelled());
                view.account_event(
                    account::Event::RestoreLoaded {
                        operation: operation.clone(),
                        session: saved.clone(),
                    },
                    Some(window),
                    cx,
                );
                view.account_event(verified_session(operation, saved), Some(window), cx);
                deliver_startup_reads(view, &jobs, cx);
                assert_startup_hidden(view);
                only_guest_home(view);
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn empty_saved_account_restores_guest_home() -> Result<()> {
    guest_after_restore(None)
}

fn guest_after_restore(error: Option<&'static str>) -> Result<()> {
    startup_window(Startup::Restore, async move |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let account::Command::Restore(operation) = commands.try_recv().unwrap() else {
                    panic!("Expected restore")
                };
                assert!(view.catalog_requests.pending.is_empty());
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: error.map_or(Ok(None), |message| Err(message.to_owned())),
                        save_session: false,
                    },
                    Some(window),
                    cx,
                );
                let guest = only_guest_home(view);
                assert_eq!(view.error.as_deref(), error);
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.error.as_deref(), error);
            })
            .unwrap();
    })
}

fn guest_startup(startup: Startup) -> Result<()> {
    startup_window(startup, async move |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let operation = if startup == Startup::Connect {
                    let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
                        panic!("Connect must open sign-in without restoring saved credentials")
                    };
                    assert!(matches!(view.overlay_kind(), Some(Overlay::SignIn { .. })));
                    operation
                } else {
                    assert!(commands.is_empty(), "Guest must not read saved credentials");
                    Operation::default()
                };
                // A stale restore notification cannot start account reads in either mode.
                view.account_event(
                    account::Event::RestoreLoaded {
                        operation,
                        session: session("ignored-startup"),
                    },
                    Some(window),
                    cx,
                );
                let guest = only_guest_home(view);
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3);
                assert!(view.account.is_none());
                assert!(view.sidebar_playlists.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires an isolated guest window and library"]
fn guest_home_keeps_the_prefetch_with_saved_content_settings() -> Result<()> {
    use crate::app::{HomePrefetch, StartupData};
    use crate::catalog::{Location, content_settings};
    use std::sync::mpsc;
    super::run_window_test("Guest Home with Restricted Mode", None, |cx| {
        let (mut store, mut library) = Store::load().unwrap();
        library.restricted_mode = true;
        library.location = Location::from_code("CA");
        library.volume = 0.;
        store.save(&library).unwrap();
        let (fetched, home) = mpsc::channel();
        let (disk, cached) = mpsc::channel();
        fetched
            .send(Ok(crate::app::sync::tests::page(3, false)))
            .unwrap();
        disk.send(None).unwrap();
        let prefetch = HomePrefetch::Guest {
            session: None,
            home,
            cached,
        };
        let data = StartupData::load(|| {
            let settings = content_settings();
            assert!(settings.restricted);
            assert_eq!(settings.location.unwrap().code, "CA");
            Some(prefetch)
        });
        let window = cx
            .open_window(
                super::popup(
                    point(px(40.), px(40.)),
                    size(px(1000.), px(640.)),
                    true,
                    None,
                ),
                move |window, cx| {
                    cx.new(|cx| {
                        let view = Music::new(Startup::Guest, Some(data), window, cx);
                        assert_eq!(content_settings(), view.library.content_settings());
                        assert_eq!(view.rows.len(), 3, "Home discarded the ready guest page");
                        assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
                        view
                    })
                },
            )
            .unwrap();
        cx.spawn(async move |cx| super::render::wait_for_presented_frame(window, cx).await)
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn guest_startup_skips_saved_account_reads() -> Result<()> {
    guest_startup(Startup::Guest)
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn late_guest_home_does_not_stop_explore_recovery() -> Result<()> {
    use super::navigation::{deliver_page, reply, take_page_request};

    startup_window(Startup::Guest, async |window, _, cx| {
        window
            .update(cx, |view, _, cx| {
                view.player = None;
                let home = only_guest_home(view);
                view.navigate(Route::Explore, cx);
                let explore = take_page_request(view);
                assert!(matches!(explore.query, Query::Explore));
                deliver_page(view, explore, Err("Connection refused".into()), cx);
                view.catalog_result(startup_result(&home), cx);
                assert!(view.rows.is_empty());
                assert!(view.catalog_requests.pending.is_empty());

                view.back_online(cx);
                let mut page = crate::app::sync::tests::page(2, false);
                page.title = "Explore recovered".into();
                assert!(matches!(
                    reply(view, page, cx),
                    Query::Revalidate(query) if matches!(*query, Query::Explore)
                ));
                assert_eq!(view.page.title, "Explore recovered");
                assert_eq!(view.rows.len(), 2);
                assert!(view.sync.page_error.is_none());
                assert!(view.catalog_requests.pending.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn connect_startup_keeps_guest_home_and_explicit_signin() -> Result<()> {
    guest_startup(Startup::Connect)
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn cancelled_startup_activation_discards_early_home() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        let jobs = window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                deliver_startup_reads(view, &jobs, cx);
                view.account_event(verified_session(operation.clone(), saved), Some(window), cx);
                assert_startup_hidden(view);
                view.disconnect_account(cx);
                assert!(operation.is_cancelled());
                jobs
            })
            .unwrap();
        let account::Command::Disconnect {
            operation,
            playback,
        } = commands.try_recv().unwrap()
        else {
            panic!("Expected sign-out to cancel activation")
        };
        if let Some(response) = playback.unwrap() {
            assert!(response.recv().await.unwrap().is_ok());
        }
        super::render::wait_for_presented_frame(window, cx).await;
        window
            .update(cx, |view, window, cx| {
                view.account_event(
                    account::Event::Disconnected {
                        operation,
                        result: Ok(()),
                    },
                    Some(window),
                    cx,
                );
                deliver_startup_reads(view, &jobs, cx);
                assert_startup_hidden(view);
                assert!(view.account_operation.is_none());
                only_guest_home(view);
                assert!(commands.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_startup_playback_activation_discards_early_home() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                deliver_startup_reads(view, &jobs, cx);
                view.player = None;
                view.account_event(verified_session(operation, saved), Some(window), cx);
                deliver_startup_reads(view, &jobs, cx);
                assert!(view.account.is_none());
                assert!(view.session.read().unwrap().is_none());
                assert!(view.rows.is_empty());
                assert!(view.sidebar_playlists.is_empty());
                assert!(view.page_cache.is_empty());
                assert!(view.ratings.is_empty());
                assert!(
                    view.error
                        .as_deref()
                        .unwrap()
                        .contains("Could not activate playback credentials")
                );
                only_guest_home(view);
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn offline_restore_tries_again_but_never_after_youtube_refuses_the_session() -> Result<()> {
    const OFFLINE: &str = "Could not reach YouTube Music. Check your connection and try again.";
    startup_window(Startup::Restore, async |window, commands, cx| {
        let restores = |commands: &async_channel::Receiver<account::Command>| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    account::Command::Restore(operation) => Some(operation),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        window
            .update(cx, |view, window, cx| {
                let mut sent = restores(&commands);
                assert_eq!(sent.len(), 1, "Startup restores once");
                let operation = sent.pop().unwrap();
                view.account_event(
                    account::Event::RestoreUnreachable {
                        operation,
                        error: OFFLINE.into(),
                    },
                    Some(window),
                    cx,
                );
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::RestoreFailed)
                ));
                assert_eq!(view.error.as_deref(), Some(OFFLINE));
            })
            .unwrap();
        // The first retry waits two seconds.
        cx.background_executor()
            .timer(Duration::from_millis(2500))
            .await;
        window
            .update(cx, |view, window, cx| {
                let mut sent = restores(&commands);
                assert_eq!(sent.len(), 1, "An offline restore tries again by itself");
                let operation = sent.pop().unwrap();
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Restoring(_))
                ));
                assert_eq!(view.error, None, "The retry replaces the offline message");
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Err("Synthetic refused session".into()),
                        save_session: false,
                    },
                    Some(window),
                    cx,
                );
            })
            .unwrap();
        // The next offline retry would have come after four seconds.
        cx.background_executor()
            .timer(Duration::from_millis(4500))
            .await;
        assert!(
            restores(&commands).is_empty(),
            "A session YouTube refused is not retried"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn keyring_failure_keeps_guest_home_and_the_restore_error() -> Result<()> {
    guest_after_restore(Some("Synthetic keyring unavailable"))
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn rejected_early_read_discards_both_results_before_verification() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        let (saved, jobs) = window
            .update(cx, |view, window, cx| {
                let (operation, saved, jobs) = restored_requests(view, &commands, window, cx);
                view.catalog_result(startup_result(&jobs[0]), cx);
                let mut rejected = startup_result(&jobs[1]);
                rejected.result = Err("Synthetic identity rejection".into());
                rejected.session_rejected = true;
                view.catalog_result(rejected, cx);
                assert_startup_hidden(view);
                assert!(
                    commands.is_empty(),
                    "Early rejection must not start recovery before verification"
                );
                view.account_event(verified_session(operation, saved.clone()), Some(window), cx);
                assert_startup_hidden(view);
                (saved, jobs)
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, _, cx| {
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &saved));
                deliver_startup_reads(view, &jobs, cx);
                assert!(view.rows.is_empty());
                assert!(view.ratings.is_empty());
                assert!(view.sidebar_playlists.is_empty());
                for query in [Query::Home, Query::SidebarPlaylists] {
                    let job = view.catalog_requests.pending.try_recv().unwrap();
                    assert!(job.query.target() == query.target());
                    assert!(Arc::ptr_eq(job.session.as_ref().unwrap(), &saved));
                    view.catalog_result(startup_result(&job), cx);
                }
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.sidebar_playlists.len(), 1);
                assert!(commands.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn missing_keyring_offers_to_save_the_session_in_a_file() -> Result<()> {
    use gpui::Focusable;

    startup_window(Startup::Guest, async |window, commands, cx| {
        let current = session("no-keyring");
        let search = window
            .update(cx, |view, window, cx| {
                *view.session.write().unwrap() = Some(current.clone());
                view.account = Some(connection(current.clone()));
                view.search.update(cx, |search, cx| {
                    search.set_query("An unfinished search".into(), cx);
                });
                let search = view.search.focus_handle(cx);
                window.focus(&search, cx);
                search
            })
            .unwrap();
        super::render::wait_for_presented_frame(window, cx).await;

        let offer_storage = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |view, window, cx| {
                    view.account_event(
                        account::Event::Persisted {
                            session: current.clone(),
                            result: Err("No desktop keyring is running".into()),
                            keyring_unavailable: true,
                        },
                        Some(window),
                        cx,
                    );
                    assert!(
                        matches!(view.overlay_kind(), Some(Overlay::NoKeyring(offered)) if Arc::ptr_eq(offered, &current))
                    );
                    assert!(view.error.is_none());
                })
                .unwrap();
        };
        offer_storage(cx);
        super::render::wait_for_presented_frame(window, cx).await;
        super::render::key(window, cx, "enter").await;
        window
            .update(cx, |view, _, _| {
                assert!(
                    !matches!(view.route, Route::Search(_)),
                    "Enter must not submit a search behind the account-storage prompt"
                );
                assert!(matches!(view.overlay_kind(), Some(Overlay::NoKeyring(_))));
                assert!(commands.is_empty());
            })
            .unwrap();
        super::render::key(window, cx, "escape").await;
        window
            .update(cx, |view, window, _| {
                assert!(view.overlay.is_none());
                assert!(search.is_focused(window));
                assert!(commands.is_empty());
            })
            .unwrap();

        offer_storage(cx);
        super::render::wait_for_presented_frame(window, cx).await;
        for key in ["tab", "tab", "enter"] {
            super::render::key(window, cx, key).await;
        }
        window
            .update(cx, |view, _, _| {
                let Ok(account::Command::SaveWithoutKeyring(saved)) = commands.try_recv() else {
                    panic!("Choosing a file must save without a keyring")
                };
                assert!(Arc::ptr_eq(&saved, &current));
                assert!(commands.is_empty());
                assert!(view.overlay.is_none());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn browser_open_failure_stays_in_its_sign_in_dialog() -> Result<()> {
    use super::render::{key, wait_for_presented_frame};

    startup_window(Startup::Guest, async |window, commands, cx| {
        const PAGE_ERROR: &str = "Could not save preferences";
        const SIGN_IN_ERROR: &str = "Could not identify one browser profile directory";
        window
            .update(cx, |view, window, cx| {
                view.error = Some(PAGE_ERROR.into());
                view.connect_account(window, cx);
            })
            .unwrap();

        for dismiss in [false, true] {
            let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
                panic!("Expected to start a browser handoff");
            };
            window
                .update(cx, |view, window, cx| {
                    view.account_event(
                        account::Event::BrowserReady {
                            operation,
                            result: Err(SIGN_IN_ERROR.into()),
                        },
                        Some(window),
                        cx,
                    );
                    assert!(view.account_operation.is_none());
                    assert!(matches!(view.overlay_kind(), Some(Overlay::SignIn { error }) if error.as_deref() == Some(SIGN_IN_ERROR)));
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            if dismiss {
                key(window, cx, "escape").await;
            } else {
                for press in ["tab", "tab", "enter"] {
                    key(window, cx, press).await;
                }
            }
        }

        window
            .update(cx, |view, _, _| {
                assert!(view.overlay.is_none());
                assert_eq!(view.error.as_deref(), Some(PAGE_ERROR));
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn an_offered_browser_opens_only_after_the_user_accepts_it() -> Result<()> {
    use super::render::{key, wait_for_presented_frame};

    startup_window(Startup::Guest, async |window, commands, cx| {
        for dismiss in [true, false] {
            window
                .update(cx, |view, window, cx| view.connect_account(window, cx))
                .unwrap();
            let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
                panic!("Expected to start a browser handoff");
            };
            window
                .update(cx, |view, window, cx| {
                    let offer = serde_json::from_value(json!({
                        "handler":"SyntheticURL", "browser":"Synthetic browser", "reason":"Synthetic reason"
                    }))
                    .unwrap();
                    view.account_event(
                        account::Event::BrowserOffered { operation: operation.clone(), offer },
                        Some(window),
                        cx,
                    );
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            assert!(
                commands.is_empty(),
                "The offered browser opened without consent"
            );
            if dismiss {
                key(window, cx, "escape").await;
                assert!(operation.is_cancelled());
                assert!(commands.is_empty());
                continue;
            }
            for press in ["tab", "tab", "enter"] {
                key(window, cx, press).await;
            }
            assert!(matches!(
                commands.try_recv().unwrap(),
                account::Command::ConnectOffered { offer, .. } if offer.browser == "Synthetic browser"
            ));
        }
        window
            .update(cx, |view, _, _| {
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Connecting(
                        _,
                        BrowserConnection::Opening { .. }
                    ))
                ));
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn browser_sign_in_can_be_checked_without_refocusing_the_app() -> Result<()> {
    use super::render::key;
    use super::render::wait_for_presented_frame;

    startup_window(Startup::Guest, async |window, commands, cx| {
        cx.update_window(window.into(), |_, window, cx| {
            let sign_in = point(window.viewport_size().width - px(140.), px(32.));
            for event in super::left_click(sign_in) {
                window.dispatch_event(event, cx);
            }
        })
        .unwrap();
        let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
            panic!("Expected the Sign in button to open the browser");
        };
        window
            .update(cx, |view, window, cx| {
                assert!(matches!(view.overlay_kind(), Some(Overlay::SignIn { .. })));
                let profile: BrowserProfile = serde_json::from_value(json!({
                    "browser":"Synthetic browser", "name":"Synthetic profile", "path":"/synthetic/profile"
                })).unwrap();
                view.account_event(
                    account::Event::BrowserReady {
                        operation: operation.clone(),
                        result: Ok(profile),
                    },
                    Some(window),
                    cx,
                );
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        assert!(
            commands.is_empty(),
            "Opening a browser in the background must not use its account before an explicit check"
        );

        key(window, cx, "enter").await;
        assert!(
            commands.is_empty(),
            "Enter must not activate Sign in behind its dialog"
        );

        // Close is first in the dialog, followed by Check sign-in when the browser is ready.
        for press in ["tab", "tab", "enter"] {
            key(window, cx, press).await;
        }
        let account::Command::ReadBrowser {
            operation: checked, ..
        } = commands
            .try_recv()
            .expect("Check sign-in must be reachable while the app stays focused")
        else {
            panic!("Expected Check sign-in to read the browser selected by this operation");
        };
        assert!(checked.matches(&operation));
        key(window, cx, "escape").await;
        window
            .update(cx, |view, _, _| {
                assert!(view.overlay.is_none());
                assert!(view.account_operation.is_none());
                assert!(operation.is_cancelled());
                assert!(commands.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn signing_out_discards_a_pending_save_to_playlist_collection() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let load = ui.update(|view, _, cx| {
            let (sender, _commands) = async_channel::unbounded();
            view.account_commands = sender;
            let song = track("00000000000");
            let load = view.apply_collection_tracks(
                gpui::Task::ready(Ok(vec![Arc::new(song)])),
                cx,
                |view, tracks, window, cx| {
                    if let Some(window) = window {
                        view.playlist_picker_for_snapshot(Arc::new(tracks), window, cx);
                    }
                },
            );
            view.disconnect_account(cx);
            load
        });
        load.await;
        ui.update(|view, _, _| {
            assert!(view.account.is_none());
            assert!(
                view.overlay.is_none(),
                "A signed-out user must not see the old playlist picker"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn signing_out_keeps_the_place_in_the_playing_song() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (sender, _commands) = async_channel::unbounded();
            view.account_commands = sender;
            view.library.queue.replace(vec![track("00000000000")], 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.position = 90.;
            view.disconnect_account(cx);
            assert_eq!(view.playback, Playback::Stopped);
            view.seek_current(30., cx);
            let current = view.library.queue.current();
            assert_eq!(view.listening.take_restored(current), Some(30.));
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_picker_keeps_its_selection_when_the_account_reconnects() -> Result<()> {
    use crate::playlist_choices::{Choice, Choices, Destination};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let renewed = session("renewed-playlist-picker");
        let (sender, commands) = async_channel::unbounded();
        let rejected = ui.update(|view, window, cx| {
            view.account_commands = sender;
            *view.session.write().unwrap() = Some(view.account.as_ref().unwrap().session.clone());
            view.player = Some(muted_player());
            let mut song = track("00000000000");
            song.details.set_video_id = Some("old-occurrence".into());
            while view.catalog_requests.pending.try_recv().is_ok() {}
            view.playlist_picker(vec![song], window, cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(job.query, Query::PlaylistChoices(_)));
            job
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            let response = CatalogResult {
                job: rejected.clone(),
                result: Err("Synthetic expired session".into()),
                session_rejected: true,
            };
            view.playlist_choices_result(response, Some(window), cx);
            let account::Command::Refresh {
                operation,
                expected,
            } = commands.try_recv().unwrap()
            else {
                panic!("Expected the picker read to trigger a refresh");
            };
            assert!(Arc::ptr_eq(&expected, rejected.session.as_ref().unwrap()));
            view.account_event(
                verified_session(operation, renewed.clone()),
                Some(window),
                cx,
            );
        });
        wait_for_startup_activation(window, ui.cx).await;
        ui.update(|view, window, cx| {
            assert!(Arc::ptr_eq(
                &view.account.as_ref().unwrap().session,
                &renewed
            ));
            let Some(Overlay::PlaylistPicker { tracks }) = view.overlay_kind() else {
                panic!("Reconnecting the same account closed the destination picker");
            };
            assert_eq!(tracks[0].title, "00000000000");
            assert_eq!(tracks[0].details.set_video_id, None);
            let fresh = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .find(|job| matches!(job.query, Query::PlaylistChoices(_)))
                .expect("Reconnect must retry the open picker's destination read");
            assert!(Arc::ptr_eq(fresh.session.as_ref().unwrap(), &renewed));
            assert!(matches!(&fresh.query, Query::PlaylistChoices(songs) if matches!(songs.as_slice(), [track] if track.id == "00000000000")));
            view.playlist_choices_result(
                CatalogResult::fixture(rejected, Err("Late result from the old session".into())),
                Some(window),
                cx,
            );
            assert!(view.catalog_requests.playlist_choices_error.is_none());
            view.playlist_choices_result(
                CatalogResult::fixture(
                    fresh,
                    Ok(Choices {
                        destinations: vec![Choice {
                            target: Destination::Playlist("PLrenewed".into()),
                            title: "Fresh destination".into(),
                            byline: String::new(),
                            thumbnail: None,
                            privacy: None,
                            pinned: false,
                        }],
                        ..Default::default()
                    }),
                ),
                Some(window),
                cx,
            );
            assert!(commands.is_empty(), "Reconnect must not submit an edit");
        });
        ui.frame().await;
        ui.key("tab").await;
        ui.key("tab").await;
        ui.key("enter").await;
        let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
            panic!("Expected Enter on the refreshed destination to save the original song");
        };
        assert!(Arc::ptr_eq(&session, &renewed));
        assert!(matches!(
            &*mutation,
            Mutation::AddToPlaylist { id, tracks, duplicates: false }
                if id == "PLrenewed" && matches!(tracks.as_slice(), [track] if track.id == "00000000000")
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn restoring_an_account_dismisses_the_open_settings_dropdown() -> Result<()> {
    use super::render::key;

    startup_window(Startup::Restore, async |window, commands, cx| {
        let (operation, saved, _) = window
            .update(cx, |view, window, cx| {
                restored_requests(view, &commands, window, cx)
            })
            .unwrap();
        for name in ["g", ",", "tab", "tab", "down", "enter", "tab", "enter"] {
            key(window, cx, name).await;
        }
        window
            .update(cx, |view, window, cx| {
                assert!(view.settings_focus.contains_focused(window, cx));
                view.account_event(verified_session(operation, saved), Some(window), cx);
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        key(window, cx, "?").await;
        window
            .update(cx, |view, _, _| {
                assert!(matches!(view.overlay_kind(), Some(Overlay::Help)))
            })
            .unwrap();
        key(window, cx, "escape").await;
        window
            .update(cx, |view, _, _| {
                assert!(
                    view.overlay.is_none(),
                    "One Escape must dismiss Help after account restore"
                );
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_refresh_and_disconnect_never_leave_stuck_loading_or_seek_state() -> Result<()> {
    startup_window(Startup::Guest, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let current = session("state-cleanup");
                prepare(view, current.clone());
                view.active_id = None;
                view.playback = Playback::Stopped;
                view.account_operation = Some(AccountOperation::RefreshFailed { resume: None });
                view.play_current_at(Some(12.), false, WatchMode::Details, cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap()
                else {
                    panic!("Expected refresh retry");
                };
                assert!(matches!(view.playback, Playback::Loading { .. }));
                assert!(view.active_id.is_none());

                // Cancelling a refresh with no active stream must reset Playback::Loading.
                view.cancel_connection(cx);
                assert!(operation.is_cancelled());
                assert_eq!(view.playback, Playback::Stopped);

                // Starting Switch account after RefreshFailed with no active stream resets Loading.
                view.playback = Playback::loading(false);
                view.account_operation = Some(AccountOperation::RefreshFailed { resume: None });
                view.connect_account(window, cx);
                assert_eq!(view.playback, Playback::Stopped);
                let _ = commands.try_recv();

                // Disconnect retires stream, clearing seekable and pending_seek as well as active_id.
                view.account_operation = None;
                view.active_id = Some(42);
                view.seekable = true;
                view.pending_seek = Some(crate::app::SeekIntent {
                    track_id: 42,
                    revision: 1,
                    seconds: 33.,
                });
                view.disconnect_account(cx);
                assert!(view.active_id.is_none());
                assert!(!view.seekable);
                assert!(view.pending_seek.is_none());
                assert_eq!(view.playback, Playback::Stopped);
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_link_followed_during_session_renewal_still_opens() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let next = session("renewed-link");
        let (sender, commands) = async_channel::unbounded();
        ui.update(|view, window, cx| {
            view.account_commands = sender;
            *view.session.write().unwrap() = Some(view.account.as_ref().unwrap().session.clone());
            view.player = Some(muted_player());
            renew(view, next.clone(), &commands, window, cx);
            view.navigate(
                Route::Browse(BrowseLink::new("VLfollowed", "Followed playlist")),
                cx,
            );
            assert!(view.pending_navigation.is_some());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while ui.update(|view, _, _| view.account_operation.is_some()) {
            ui.frame().await;
            assert!(
                Instant::now() < deadline,
                "Synthetic renewal was not acknowledged"
            );
        }
        ui.update(|view, _, cx| {
            assert!(
                view.catalog_requests.is_loading(CatalogTarget::Page),
                "Renewal cancelled the followed link's read, so it must ask again"
            );
            let job = super::navigation::take_page_request(view);
            assert!(Arc::ptr_eq(job.session.as_ref().unwrap(), &next));
            super::navigation::deliver_page(
                view,
                job,
                Ok(crate::app::sync::tests::page(3, false)),
                cx,
            );
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLfollowed"));
            assert!(view.pending_navigation.is_none());
        });
    })
}

fn interrupt_playlist(
    view: &mut Music,
    commands: &async_channel::Receiver<account::Command>,
    window: &mut Window,
    cx: &mut Context<Music>,
) {
    view.start_queue(playlist("invalid-radio"), cx);
    let job = view.playback_jobs.captured().try_recv().unwrap();
    view.playback_result(job.watch_result(Err(RejectedSession.into())), cx);
    let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else {
        panic!("The playlist read should ask to reconnect");
    };
    view.account_event(
        account::Event::Connected {
            operation,
            result: Err("Offline".into()),
            save_session: false,
        },
        Some(window),
        cx,
    );
    assert_eq!(view.playback, Playback::Stopped);
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn next_on_a_stopped_reconnect_waits_for_play() -> Result<()> {
    use crate::app::playback::sleep::SleepChoice;

    startup_window(Startup::Guest, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let current = session("stopped-next");
                prepare(view, current.clone());
                view.set_sleep_timer(SleepChoice::Minutes(5), cx);
                interrupt_playlist(view, &commands, window, cx);
                view.skip_next(cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap()
                else {
                    panic!("Next should retry the connection");
                };
                assert_eq!(
                    view.transport().status,
                    media_controls::PlaybackStatus::Stopped
                );
                view.account_event(verified_session(operation, current), Some(window), cx);
                assert_eq!(
                    view.transport().status,
                    media_controls::PlaybackStatus::Stopped
                );
                view.sleep_minute(0, cx);
                let retry = view.playback_jobs.captured().try_recv().unwrap();
                let watch = Watch {
                    current: Some(track("invalid-mix-start")),
                    current_index: Some(0),
                    queue: vec![track("invalid-mix-start"), track("invalid-mix-next")],
                    ..Default::default()
                };
                view.playback_result(retry.watch_result(Ok(watch)), cx);
                assert_eq!(view.library.queue.current().unwrap().id, "invalid-mix-next");
                assert_eq!(view.playback, Playback::Stopped);
                assert!(view.active_id.is_none());
                assert!(
                    view.error.is_none(),
                    "Unexpected playback attempt: {:?}",
                    view.error
                );
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_reconnect_after_the_sleep_timer_keeps_the_waiting_playlist_paused() -> Result<()> {
    use crate::app::playback::sleep::SleepChoice;

    startup_window(Startup::Guest, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let current = session("sleep-reconnect");
                prepare(view, current.clone());
                view.set_sleep_timer(SleepChoice::Minutes(5), cx);
                interrupt_playlist(view, &commands, window, cx);
                view.sleep_minute(0, cx);
                view.toggle_like(&track("invalid-first"), cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap()
                else {
                    panic!("Liking a song should retry the connection");
                };
                view.account_event(verified_session(operation, current), Some(window), cx);
                let retry = view.playback_jobs.captured().try_recv().unwrap();
                assert_eq!(playlist_id(&retry.query), "invalid-radio");
                assert_eq!(
                    view.transport().status,
                    media_controls::PlaybackStatus::Paused
                );
                view.toggle_play(cx);
                assert_eq!(
                    view.transport().status,
                    media_controls::PlaybackStatus::Playing
                );
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn an_edit_after_a_failed_reconnect_retries_it_and_closing_sign_in_keeps_it() -> Result<()> {
    startup_window(Startup::Guest, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                prepare(view, session("failed-reconnect"));
                view.account_operation = Some(AccountOperation::RefreshFailed { resume: None });
                // A dialog left open by an earlier sign-in that failed.
                view.overlay = Some(crate::app::OpenOverlay::new(Overlay::SignIn {
                    error: Some("Synthetic sign-in failure".into()),
                }));
                view.toggle_like(&track("invalid-first"), cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap()
                else {
                    panic!("An edit after a failed reconnect must reconnect");
                };
                assert!(commands.is_empty(), "The edit waits for the account");
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Refreshing { .. })
                ));
                view.close_overlay(window, cx);
                assert!(
                    !operation.is_cancelled(),
                    "Closing the stale sign-in dialog must not cancel the reconnect"
                );
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Refreshing { .. })
                ));
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_confirmed_delete_leaves_only_the_deleted_playlist_page() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let session = view.account.as_ref().unwrap().session.clone();
            let deleted = |id: &str| account::Event::Applied {
                session: session.clone(),
                mutation: Box::new(Mutation::DeletePlaylist { id: id.into() }),
                result: Ok(account::Effect::Changed),
                session_rejected: false,
            };
            assert!(matches!(view.route, Route::Explore));
            view.account_event(deleted("VLelsewhere"), Some(window), cx);
            assert!(
                matches!(view.route, Route::Explore) && view.pending_navigation.is_none(),
                "Deleting a playlist from another page must leave the page on screen"
            );
            view.navigate(
                Route::Browse(BrowseLink::new("VLdeleted", "Deleted playlist")),
                cx,
            );
            super::navigation::reply(view, crate::app::sync::tests::page(3, false), cx);
            view.account_event(deleted("VLdeleted"), Some(window), cx);
            assert!(
                matches!(
                    view.pending_navigation,
                    Some(PendingNavigation::Opening(Route::Library(
                        crate::account::Section::Playlists
                    )))
                ) || matches!(
                    view.route,
                    Route::Library(crate::account::Section::Playlists)
                )
            );
            super::navigation::reply(view, crate::app::sync::tests::page(3, false), cx);
            view.go_back(cx);
            assert!(
                matches!(view.route, Route::Explore),
                "Back must skip the playlist that is gone"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn dialogs_say_an_edit_waits_for_the_reconnect_it_started() -> Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point};
    const RECONNECTING: &str = "Reconnecting your account. Try again once it's connected.";

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let (sender, commands) = async_channel::unbounded();
        let failed_reconnect = |view: &mut Music| {
            view.account_operation = Some(AccountOperation::RefreshFailed { resume: None });
            view.error = None;
            while commands.try_recv().is_ok() {}
        };
        let reconnecting = |view: &Music, dialog: &str| {
            assert!(
                matches!(
                    view.account_operation,
                    Some(AccountOperation::Refreshing { .. })
                ),
                "{dialog} must start the reconnect"
            );
            assert_eq!(
                view.submission_error(),
                Some(RECONNECTING),
                "{dialog} must say why it stayed open"
            );
        };
        ui.update(|view, _, cx| {
            view.account_commands = sender;
            view.navigate(Route::Browse(BrowseLink::new("VLPLmine", "Mine")), cx);
            super::navigation::reply(view, crate::app::sync::tests::page(2, false), cx);
            view.page.title = "Mine".into();
            view.page.editable = true;
            view.page.privacy = Some("PRIVATE".into());
            view.rebuild_rows();
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            failed_reconnect(view);
            view.playlist_form(true, Vec::new(), window, cx);
        });
        ui.frame().await;
        // Enter in the title saves the form.
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::PlaylistForm { .. })
            ));
            reconnecting(view, "Save in the playlist form");
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "reconnect-playlist-form");
        ui.update(|view, window, cx| {
            let account::Command::Refresh {
                operation,
                expected,
            } = commands.try_recv().unwrap()
            else {
                panic!("Save must have asked to reconnect");
            };
            view.account_event(verified_session(operation, expected), Some(window), cx);
            assert_eq!(
                view.submission_error(),
                Some("Your account is connected. Retry the failed change.")
            );
        });

        ui.update(|view, window, cx| {
            view.close_overlay(window, cx);
            failed_reconnect(view);
            view.delete_playlist_prompt(window, cx);
        });
        ui.frame().await;
        for key in ["shift-tab", "enter"] {
            ui.key(key).await;
        }
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::DeletePlaylist { .. })
            ));
            reconnecting(view, "Delete playlist");
        });
        super::render::capture_frame(window, ui.cx, "reconnect-delete-playlist");

        ui.update(|view, window, cx| {
            let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else {
                panic!("Delete must have asked to reconnect");
            };
            view.account_event(
                account::Event::Connected {
                    operation,
                    result: Err("Could not reconnect".into()),
                    save_session: false,
                },
                Some(window),
                cx,
            );
            assert_eq!(view.submission_error(), Some("Could not reconnect"));
            view.close_overlay(window, cx);
            failed_reconnect(view);
            view.sidebar_playlists = vec![crate::catalog::Collection {
                id: "VLPLother".into(),
                title: "Other".into(),
                subtitle: String::new(),
                thumbnail: None,
                details: crate::catalog::CollectionDetails {
                    editable: true,
                    ..Default::default()
                },
            }];
            view.playlist_picker(view.page.tracks()[..1].to_vec(), window, cx);
        });
        ui.frame().await;
        let position = ui.update(|view, _, _| {
            let scroll = view.picker_scroll.0.borrow();
            let bounds = scroll.base_handle.bounds();
            let row_height = scroll.last_item_size.unwrap().item.height;
            point(bounds.center().x, bounds.top() + row_height / 2.)
        });
        for event in [
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Default::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
            }),
        ] {
            ui.cx
                .update_window(window.into(), |_, window, cx| {
                    window.dispatch_event(event, cx);
                })
                .unwrap();
        }
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::PlaylistPicker { .. })
            ));
            reconnecting(view, "Save to playlist");
        });
        super::render::capture_frame(window, ui.cx, "reconnect-save-to-playlist");
    })
}
