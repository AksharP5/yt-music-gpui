use crate::app::{
    AccountOperation, BrowserConnection, CatalogRequests, CatalogResult, CatalogTarget, Drag, Job,
    Music, Overlay, Playback, PlaybackQuery, PlaybackResult, Query, QueueUpdate, Route, Startup,
};
use crate::{
    account::{self, Connection, Mutation},
    assets::Assets,
    auth::{BrowserProfile, Operation, Session},
    catalog::{Account, BrowseLink, Item, Rating, Track},
    input,
    library::{LibraryWriter, Repeat, Store},
    media_controls,
    player::{Player, PlayerOptions},
    track_state,
    watch::{MediaPair, Watch, WatchMode},
};
use anyhow::{Result, ensure};
use gpui::{
    AppContext, Bounds, Context, TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions,
    point, px, size,
};
use serde_json::json;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) fn session(value: &str) -> Arc<Session> {
    let fields = json!({
        "cookie":format!("SAPISID={value}"),
        "playback_cookie":"# Netscape HTTP Cookie File\n",
        "authuser":"0", "delegated_session_id":null,
        "data_sync_id":"synthetic-user||", "client_version":"test"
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

fn track(id: &str) -> Track {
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
        window,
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
fn renewed_session_preserves_loaded_rows_and_can_continue_them() -> Result<()> {
    super::navigation::check_cache_window(async |window, cx| {
        let next = session("renewed-navigation");
        let (sender, commands) = async_channel::unbounded();
        let stale_metadata = window
            .update(cx, |view, window, cx| {
                view.account_commands = sender;
                *view.session.write().unwrap() =
                    Some(view.account.as_ref().unwrap().session.clone());
                view.player = Some(
                    Player::new(PlayerOptions {
                        audio_output: Some("null".into()),
                        volume: 0.,
                        ..Default::default()
                    })
                    .unwrap(),
                );
                view.navigate(
                    Route::Browse(BrowseLink::new("VLprevious", "Previous playlist")),
                    cx,
                );
                let mut previous = crate::app::sync::tests::page(100, true);
                previous.continuation = Some(
                    crate::catalog::Continuation::from_response(
                        "previous-visit-tail",
                        &json!({}),
                        Some(view.account.as_ref().unwrap().session.clone()),
                    )
                    .unwrap(),
                );
                super::navigation::reply(view, previous, cx);
                view.navigate(
                    Route::Browse(BrowseLink::new("VLrenewed", "Renewed playlist")),
                    cx,
                );
                let mut first = crate::app::sync::tests::page(100, true);
                first.continuation = Some(
                    crate::catalog::Continuation::from_response(
                        "old-first-tail",
                        &json!({}),
                        Some(view.account.as_ref().unwrap().session.clone()),
                    )
                    .unwrap(),
                );
                super::navigation::reply(view, first.clone(), cx);
                view.prefetch_page(100, 100, 0, cx);
                let mut tail = crate::app::sync::tests::response(
                    &[("Songs", (100..150).collect())],
                    None,
                    true,
                );
                tail.continuation = Some(
                    crate::catalog::Continuation::from_response(
                        "old-loaded-tail",
                        &json!({}),
                        Some(view.account.as_ref().unwrap().session.clone()),
                    )
                    .unwrap(),
                );
                super::navigation::reply(view, tail, cx);
                view.navigate(
                    Route::Browse(BrowseLink::new("VLfuture", "Forward playlist")),
                    cx,
                );
                let mut future = crate::app::sync::tests::page(100, true);
                future.continuation = Some(
                    crate::catalog::Continuation::from_response(
                        "forward-visit-tail",
                        &json!({}),
                        Some(view.account.as_ref().unwrap().session.clone()),
                    )
                    .unwrap(),
                );
                super::navigation::reply(view, future, cx);
                view.go_back(cx);
                super::navigation::reply(view, first, cx);
                assert_eq!(view.rows.len(), 150);

                view.sync.sidebar_continuation = Some(
                    crate::catalog::Continuation::from_response(
                        "old-sidebar-tail",
                        &json!({}),
                        Some(view.account.as_ref().unwrap().session.clone()),
                    )
                    .unwrap(),
                );
                view.refresh_playlist_metadata(
                    "renewed",
                    Vec::new(),
                    Some("old-occurrence".into()),
                    Some("occurrence-0"),
                    cx,
                );
                let failed = view.catalog_requests.pending.try_recv().unwrap();
                view.catalog_result(
                    CatalogResult {
                        id: failed.id,
                        account_revision: failed.account_revision,
                        account_generation: failed.account_generation,
                        history_generation: failed.history_generation,
                        append: false,
                        revalidate: false,
                        result: Err("Old-session readback failed".into()),
                        session_rejected: false,
                        target: CatalogTarget::PlaylistMetadata,
                    },
                    cx,
                );
                assert!(view.sync.playlist_failures.contains_key("renewed"));
                view.refresh_playlist_metadata("old-other", Vec::new(), None, None, cx);
                let metadata = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(metadata.query, Query::PlaylistMetadata(_)));
                renew(view, next.clone(), &commands, window, cx);
                metadata
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            super::render::wait_for_presented_frame(window, cx).await;
            if window
                .update(cx, |view, _, _| view.account_operation.is_none())
                .unwrap()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Synthetic renewal was not acknowledged"
            );
        }
        window
            .update(cx, |view, _, cx| {
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &next));
                assert!(view.sync.playlist_refreshes.is_empty());
                assert!(
                    view.sync.playlist_failures.is_empty(),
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
                    CatalogResult {
                        id: stale_metadata.id,
                        account_revision: stale_metadata.account_revision,
                        account_generation: stale_metadata.account_generation,
                        history_generation: stale_metadata.history_generation,
                        append: false,
                        revalidate: false,
                        result: Err("Old-session metadata must not publish".into()),
                        session_rejected: false,
                        target: CatalogTarget::PlaylistMetadata,
                    },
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
                let mut token =
                    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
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
                view.navigate(Route::Explore, cx);
                view.navigate(
                    Route::Browse(BrowseLink::new("VLrenewed", "Renewed playlist")),
                    cx,
                );
                assert!(
                    view.rows.is_empty(),
                    "A new visit must fetch its own first page after renewal"
                );
                assert!(matches!(
                    super::navigation::reply(view, fresh, cx),
                    crate::app::Query::Browse(_)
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
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated XDG runtime/data; set YT_MUSIC_NATIVE_TESTS=1"]
fn native_recovery_preserves_intent_and_revokes_cancelled_activation() -> Result<()> {
    super::isolate()?;
    let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
    let passed = Arc::new(AtomicBool::new(false));
    let result = passed.clone();
    gpui_platform::application().with_assets(Assets).run(move |cx| {
        cx.text_system().add_fonts(vec![Cow::Borrowed(include_bytes!("../../../assets/fonts/Roboto.ttf").as_slice())]).unwrap();
        input::init(cx);
        let bounds = Bounds::new(point(px(40.), px(40.)), size(px(850.), px(560.)));
        let (sender, commands) = async_channel::bounded(64);
        let window = cx.open_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)), kind: WindowKind::PopUp,
            titlebar: Some(TitlebarOptions { title: Some("Music account recovery test".into()), ..Default::default() }),
            focus: false, ..Default::default()
        }, move |window, cx| cx.new(|cx| {
            let mut view = Music::new(Startup::Guest, None, window, cx);
            view.account_commands.close();
            view.account_worker.take().unwrap().finish().unwrap();
            view.account_commands = sender;
            for target in CatalogTarget::ALL { view.catalog_requests.cancel(target); }
            view.catalog_requests = CatalogRequests::new();
            for generation in view.catalog_requests.generations.iter() { generation.store(1000, Ordering::Relaxed); }
            view.playback_jobs.close();
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = jobs;
            view.pending_playback_jobs = pending;
            view.track_state = track_state::Worker::idle();
            view.store = None;
            view.media_controls = None;
            view.video = None;
            view.player = Some(Player::new(PlayerOptions { audio_output: Some("null".into()), volume: 0., ..Default::default() }).unwrap());
            view.library.volume = 0.;
            prepare(&mut view, session("first"));
            view
        })).unwrap();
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
                assert!(view.set_volume(40., cx));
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
                view.account_event(account::Event::BrowserReady { operation: cancelled.clone(), result: Ok(profile.clone()) }, window, cx);
                assert!(commands.is_empty(), "Opening the browser must not import its existing account before a return");
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))));
                view.read_browser_account(cx);
                let account::Command::ReadBrowser { operation, profile: requested } = commands.try_recv().unwrap() else { panic!("Returning from sign-in must read the resolved profile"); };
                assert!(operation.matches(&cancelled));
                assert_eq!(serde_json::to_value(requested).unwrap(), serde_json::to_value(&profile).unwrap());
                view.read_browser_account(cx);
                assert!(commands.is_empty(), "Repeated activation must not duplicate an in-flight read");
                view.overlay = Some(Overlay::SignIn { error: None });
                view.close_overlay(window, cx);
                assert!(view.overlay.is_none());
                assert!(cancelled.is_cancelled());
                view.account_event(account::Event::AccountPreview { operation: cancelled, result: Ok(connection(session("cancelled-browser"))) }, window, cx);
                assert!(view.account_operation.is_none() && commands.is_empty());
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &previous));

                let operation = Operation::default();
                view.account_operation = Some(AccountOperation::Connecting(operation.clone(), BrowserConnection::Opening { left_app: false }));
                view.account_event(account::Event::BrowserReady { operation: operation.clone(), result: Ok(profile.clone()) }, window, cx);
                view.read_browser_account(cx);
                assert!(matches!(commands.try_recv().unwrap(), account::Command::ReadBrowser { .. }));
                view.account_event(account::Event::AccountPreview { operation: Operation::default(), result: Err("Superseded account read".into()) }, window, cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Reading(_)))));
                view.account_event(account::Event::AccountPreview { operation: operation.clone(), result: Err("Finish signing in".into()) }, window, cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Connecting(_, BrowserConnection::Ready(_)))));
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &previous));
                view.read_browser_account(cx);
                let account::Command::ReadBrowser { operation: retry, profile: requested } = commands.try_recv().unwrap() else { panic!("Returning after a failed read must retry the same profile"); };
                assert!(retry.matches(&operation));
                assert_eq!(serde_json::to_value(requested).unwrap(), serde_json::to_value(&profile).unwrap());
                let mut candidate = session("browser-sign-in");
                Arc::get_mut(&mut candidate).unwrap().source_profile = Some(profile);
                view.account_event(account::Event::AccountPreview { operation, result: Ok(connection(candidate.clone())) }, window, cx);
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
                let mutation = Mutation::RateSong { track: track("invalid-first"), rating: Rating::Like };
                view.pending_mutations.insert(mutation.key(), Vec::new());
                view.account_event(account::Event::Applied { session: current.clone(), mutation: Box::new(mutation), result: Err("Synthetic rejected edit".into()), session_rejected: true }, window, cx);
                let account::Command::Refresh { operation, expected } = commands.try_recv().unwrap() else { panic!("Rejected edits must refresh without replay"); };
                assert!(Arc::ptr_eq(&expected, &current));
                assert!(view.pending_mutations.is_empty());
                assert!(!view.refresh_session(false, cx));
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(current.clone()))), save_session: false }, window, cx);
                assert_eq!(view.active_id, Some(900));
                assert_eq!(view.position, 17.);
                assert!(view.error.is_some(), "The failed edit must remain visible for explicit retry");
                assert!(!view.refresh_session(false, cx));
                assert!(commands.is_empty());
                let retry = Mutation::RateSong { track: track("invalid-first"), rating: Rating::Like };
                assert!(view.mutate(retry, cx));
                assert!(view.error.is_none(), "An accepted explicit retry clears the reconnect message");
                let account::Command::Apply { session, .. } = commands.try_recv().unwrap() else { panic!("Retry must submit one edit"); };
                assert!(Arc::ptr_eq(&session, &current));
                assert!(commands.is_empty(), "Recovery never replays an edit automatically");
                view.next_session_refresh = Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
                let operation = refreshing(view, &commands, cx);
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(current.clone()))), save_session: false }, window, cx);
                current
            }).unwrap();
            window.update(cx, |view, window, cx| {
                prepare(view, original.clone());
                view.start_queue(PlaybackQuery::Watch { track: Box::new(track("invalid-radio")), mode: WatchMode::Radio }, cx);
                let job = view.pending_playback_jobs.try_recv().unwrap();
                view.playback_result(PlaybackResult::Watch { collection: None, id: job.id, account_revision: job.account_revision, update: QueueUpdate::Replace, result: Err("Synthetic rejected Radio read".into()), session_rejected: true }, cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Radio rejection must refresh"); };
                assert!(view.pending_playback_jobs.is_empty());
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                let retried = view.pending_playback_jobs.try_recv().unwrap();
                assert!(matches!(retried.query, PlaybackQuery::Watch { track, mode: WatchMode::Radio } if track.id == "invalid-radio"));
                assert!(retried.session.is_some_and(|session| Arc::ptr_eq(&session, &original)));
                assert!(view.active_id.is_none() && view.error.is_none());
                assert!(commands.is_empty());

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.start_queue(PlaybackQuery::Watch { track: Box::new(track("invalid-radio")), mode: WatchMode::Radio }, cx);
                let superseded = view.pending_playback_jobs.try_recv().unwrap();
                let operation = refreshing(view, &commands, cx);
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                let job = view.pending_playback_jobs.try_recv().unwrap();
                assert!(matches!(job.query, PlaybackQuery::Watch { track, mode: WatchMode::Radio } if track.id == "invalid-radio"));
                assert!(job.session.is_some_and(|session| Arc::ptr_eq(&session, &original)));
                view.playback_result(PlaybackResult::Watch { collection: None, id: superseded.id, account_revision: superseded.account_revision, update: QueueUpdate::Replace, result: Err("Superseded read".into()), session_rejected: true }, cx);
                assert!(view.active_id.is_none() && view.error.is_none() && commands.is_empty());

                for advance in [false, true] {
                    view.stop_playback(cx);
                    prepare(view, original.clone());
                    let operation = refreshing(view, &commands, cx);
                    view.start_queue(PlaybackQuery::Watch { track: Box::new(track("invalid-radio")), mode: WatchMode::Radio }, cx);
                    view.toggle_play(cx);
                    assert!(view.playback.is_paused());
                    if advance {
                        view.skip_next(cx);
                    }

                    let (jobs, receiver) = async_channel::bounded(1);
                    receiver.close();
                    let previous_jobs = std::mem::replace(&mut view.playback_jobs, jobs);
                    let previous_receiver = std::mem::replace(&mut view.pending_playback_jobs, receiver);
                    view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                    view.playback_jobs = previous_jobs;
                    view.pending_playback_jobs = previous_receiver;

                    assert_eq!(view.library.queue.index, Some(0), "A deferred Next belongs to the new queue");
                    assert_eq!(view.playback, Playback::Stopped, "A failed queue start must stay stopped");
                    assert!(view.active_id.is_none() && view.watch_pending.is_none() && view.queue_waiting.is_none());
                    assert!(view.error.as_deref().is_some_and(|error| error.contains("playback details connection stopped")));
                    assert!(commands.is_empty());
                }

                view.stop_playback(cx);
                prepare(view, original.clone());
                let operation = refreshing(view, &commands, cx);
                view.start_queue(PlaybackQuery::Watch { track: Box::new(track("invalid-radio")), mode: WatchMode::Radio }, cx);
                view.library.queue.select(1);
                view.play_current_at(13., false, WatchMode::Details, cx);
                view.seek_current(23., cx);
                view.toggle_play(cx);
                assert!(view.pending_playback_jobs.is_empty());
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                assert_eq!(view.library.queue.index, Some(1));
                assert_eq!(view.position, 23.);
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                assert!(view.pending_playback_jobs.is_empty() && commands.is_empty());

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.library.queue.replace(vec![track("invalid-first")], 0);
                view.playback_request(PlaybackQuery::Watch { track: Box::new(track("invalid-first")), mode: WatchMode::Issued }, cx);
                let job = view.pending_playback_jobs.try_recv().unwrap();
                view.next(false, cx);
                assert!(view.queue_waiting.is_some_and(|intent| !intent.playback.is_paused()), "Next from pause plays the song it reaches");
                view.playback_result(PlaybackResult::Watch { collection: None, id: job.id, account_revision: job.account_revision, update: QueueUpdate::Adopt, result: Err("Synthetic rejected playlist read".into()), session_rejected: true }, cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Issued rejection must retain the advance while refreshing"); };
                view.account_event(account::Event::Connected { operation, result: Err("Synthetic unavailable refresh".into()), save_session: false }, window, cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::RefreshFailed { .. })));
                assert!(view.pending_playback_jobs.is_empty());
                view.toggle_play(cx);
                let account::Command::Refresh { operation, .. } = commands.try_recv().unwrap() else { panic!("Pause during failed recovery must retry the pending read"); };
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                let job = view.pending_playback_jobs.try_recv().unwrap();
                assert!(matches!(job.query, PlaybackQuery::Watch { track, mode: WatchMode::Issued } if track.id == "invalid-first"));
                assert!(job.session.is_some_and(|session| Arc::ptr_eq(&session, &original)));
                assert!(view.queue_waiting.is_some_and(|intent| intent.playback.is_paused()) && view.playback.is_paused(), "Recovery must keep the pause pressed while it failed");
                assert!(view.error.is_none() && commands.is_empty());
                let watch = Watch { current: Some(track("invalid-first")), current_index: Some(0), queue: vec![track("invalid-first"), track("invalid-second")], source: None, lyrics: None, related: None, comments: None, alternatives: None, continuation: None, source_target: None, shuffle: None, chips: Vec::new() };
                view.playback_result(PlaybackResult::Watch { collection: None, id: job.id, account_revision: job.account_revision, update: QueueUpdate::Adopt, result: Ok(Box::new(watch)), session_rejected: false }, cx);
                assert_eq!(view.library.queue.index, Some(1));
                assert_eq!(view.library.queue.current().unwrap().id, "invalid-second");
                assert!(view.queue_waiting.is_none() && view.active_id.is_none());
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));

                view.stop_playback(cx);
                prepare(view, original.clone());
                view.library.repeat = Repeat::One;
                let operation = refreshing(view, &commands, cx);
                view.next(true, cx);
                assert_eq!(view.library.queue.index, Some(0));
                view.account_event(account::Event::Connected { operation, result: Ok(Some(connection(original.clone()))), save_session: false }, window, cx);
                assert_eq!(view.library.queue.index, Some(0), "Natural advance must preserve Repeat one through recovery");
                assert!(view.error.as_deref().is_some_and(|error| error.contains("invalid YouTube video ID")));
                view.library.repeat = Repeat::Off;

                view.stop_playback(cx);
                prepare(view, original.clone());
                let operation = refreshing(view, &commands, cx);
                view.account_event(account::Event::Connected { operation, result: Err("Synthetic unavailable library refresh".into()), save_session: false }, window, cx);
                view.toggle_play(cx);
                assert_eq!(view.active_id, Some(900));
                assert_eq!(view.position, 17.);
                assert_eq!(view.playback, Playback::Loaded { paused: false, buffering: false });
                assert!(commands.is_empty(), "Pause on the existing stream must not restart recovery");
            }).unwrap();
            for (case, value) in ["stopped", "restart", "selection", "radio", "video", "signout"].into_iter().zip(["second", "third", "fourth", "fifth", "sixth", "seventh"]) {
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
                        page: cached,
                        fetched_at: Instant::now(),
                        coverage: Default::default(),
                    });
                    if case == "signout" {
                        let operation = Operation::default();
                        let profile: BrowserProfile = serde_json::from_value(json!({
                            "browser":"Synthetic browser", "name":"Confirmed profile", "path":"/synthetic/profile"
                        })).unwrap();
                        view.account_operation = Some(AccountOperation::Connecting(operation.clone(), BrowserConnection::Reading(profile)));
                        view.account_event(account::Event::AccountPreview { operation, result: Ok(connection(replacement.clone())) }, window, cx);
                        assert!(matches!(view.account_operation, Some(AccountOperation::Activating { .. })));
                    } else {
                        renew(view, replacement.clone(), &commands, window, cx);
                    }
                    match case {
                        "stopped" => view.stop_playback(cx),
                        "restart" => view.play_current_at(0., false, WatchMode::Details, cx),
                        "selection" => {
                            view.library.queue.select(1);
                            view.play_current_at(7., true, WatchMode::Issued, cx);
                        }
                        "radio" => {
                            view.library.queue.select(1);
                            view.library.repeat = Repeat::Off;
                            view.library.autoplay = false;
                            view.start_queue(PlaybackQuery::Watch { track: Box::new(track("invalid-radio")), mode: WatchMode::Radio }, cx);
                            assert!(view.pending_playback_jobs.is_empty(), "Queue requests must wait for credential acknowledgment");
                            view.toggle_play(cx);
                            view.skip_next(cx);
                        }
                        "video" => {
                            view.media_pair = Some(Box::new(MediaPair { song: view.library.queue.current().unwrap().clone(), video: track("invalid-video") }));
                            view.set_video_mode(true, cx);
                        }
                        "signout" => view.disconnect_account(cx),
                        _ => panic!(),
                    }
                }).unwrap();
                if case == "signout" {
                    let account::Command::Disconnect { playback, .. } = commands.try_recv().unwrap() else { panic!("Expected sign-out cleanup"); };
                    if let Some(response) = playback.unwrap() { assert!(response.recv().await.unwrap().is_ok()); }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                }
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
                    assert!(view.page_cache.is_empty(), "Credential renewal and sign-out must discard pages bound to the old session");
                    if case == "signout" {
                        assert!(view.account.is_none());
                        assert!(view.session.read().unwrap().is_none());
                        assert!(commands.is_empty(), "Cancelled activation must not persist");
                        return;
                    }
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
                        assert!(view.playback.is_paused() && view.queue_waiting.is_some());
                        let job = view.pending_playback_jobs.try_recv().unwrap();
                        assert!(job.session.as_ref().is_some_and(|session| Arc::ptr_eq(session, &replacement)));
                        assert!(matches!(job.query, PlaybackQuery::Watch { track, mode: WatchMode::Radio } if track.id == "invalid-radio"));
                        assert!(view.pending_playback_jobs.is_empty());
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
            result.store(true, Ordering::Release);
            cx.update(|cx| cx.quit());
        }).detach();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(25)).await;
            cx.update(|cx| cx.quit());
        }).detach();
    });
    ensure!(
        passed.load(Ordering::Acquire),
        "Native account recovery assertions did not finish"
    );
    Ok(())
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
    super::isolate()?;
    let passed = Arc::new(AtomicBool::new(false));
    let result = passed.clone();
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx| {
            cx.text_system()
                .add_fonts(vec![Cow::Borrowed(
                    include_bytes!("../../../assets/fonts/Roboto.ttf").as_slice(),
                )])
                .unwrap();
            input::init(cx);
            let (sender, commands) = async_channel::unbounded();
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(40.), px(40.)),
                            size(px(1280.), px(800.)),
                        ))),
                        kind: WindowKind::PopUp,
                        focus: true,
                        ..Default::default()
                    },
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut view = Music::new_with_workers(
                                startup,
                                window,
                                cx,
                                move |session| {
                                    let (unused_commands, events, worker) = account::start(session);
                                    drop(unused_commands);
                                    (sender, events, worker)
                                },
                                |_, _| CatalogRequests::new(),
                            );
                            view.account_worker.take().unwrap().finish().unwrap();
                            view.playback_jobs.close();
                            let (jobs, pending) = async_channel::bounded(1);
                            view.playback_jobs = jobs;
                            view.pending_playback_jobs = pending;
                            view.track_state = track_state::Worker::idle();
                            view.store = None;
                            view.media_controls = None;
                            view.video = None;
                            view.player = Some(
                                Player::new(PlayerOptions {
                                    audio_output: Some("null".into()),
                                    volume: 0.,
                                    ..Default::default()
                                })
                                .unwrap(),
                            );
                            view.library.volume = 0.;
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
                result.store(true, Ordering::Relaxed);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    ensure!(
        passed.load(Ordering::Relaxed),
        "Startup check did not complete"
    );
    Ok(())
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
        window,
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

fn startup_result(job: &Job) -> CatalogResult {
    let mut page = crate::app::sync::tests::page(3, false);
    page.title = "Restored Home".into();
    for item in &mut page.shelves[0].items {
        if let Item::Track(track) = item {
            track.details.rating = Some(Rating::Like);
        }
    }
    if matches!(job.query, Query::SidebarPlaylists) {
        page.shelves[0].items = vec![Item::Collection(serde_json::from_value(json!({
            "id":"VLsynthetic-startup", "title":"Restored playlist", "subtitle":"Synthetic playlist"
        })).unwrap())];
    }
    CatalogResult {
        id: job.id,
        account_revision: job.account_revision,
        account_generation: job.account_generation,
        history_generation: job.history_generation,
        append: false,
        revalidate: false,
        result: Ok(page),
        session_rejected: false,
        target: job.query.target(),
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
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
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
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(saved.clone()))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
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
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(saved))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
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
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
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
                    window,
                    cx,
                );
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
                assert!(view.account.is_none());
                assert!(view.rows.is_empty());
                assert!(view.sidebar_playlists.is_empty());
                assert!(view.page_cache.is_empty());
                assert_eq!(view.error.as_deref(), Some("Synthetic verification failed"));
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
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
                    window,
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
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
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
                    window,
                    cx,
                );
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(saved))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
                assert_startup_hidden(view);
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn empty_saved_account_restores_guest_home() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let account::Command::Restore(operation) = commands.try_recv().unwrap() else {
                    panic!("Expected restore")
                };
                assert!(view.catalog_requests.pending.is_empty());
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(None),
                        save_session: false,
                    },
                    window,
                    cx,
                );
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3);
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
                    assert!(matches!(view.overlay, Some(Overlay::SignIn { .. })));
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
                    window,
                    cx,
                );
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3);
                assert!(view.account.is_none());
                assert!(view.sidebar_playlists.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn guest_startup_skips_saved_account_reads() -> Result<()> {
    guest_startup(Startup::Guest)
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
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
                view.account_event(
                    account::Event::Connected {
                        operation: operation.clone(),
                        result: Ok(Some(connection(saved))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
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
                    window,
                    cx,
                );
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
                assert_startup_hidden(view);
                assert!(view.account_operation.is_none());
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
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
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
                view.player = None;
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(saved))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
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
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn keyring_failure_keeps_guest_home_and_the_restore_error() -> Result<()> {
    startup_window(Startup::Restore, async |window, commands, cx| {
        window
            .update(cx, |view, window, cx| {
                let account::Command::Restore(operation) = commands.try_recv().unwrap() else {
                    panic!("Expected restore")
                };
                assert!(view.catalog_requests.pending.is_empty());
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Err("Synthetic keyring unavailable".into()),
                        save_session: false,
                    },
                    window,
                    cx,
                );
                let guest = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(guest.query, Query::Home));
                assert!(guest.session.is_none());
                assert!(view.catalog_requests.pending.is_empty());
                assert_eq!(view.error.as_deref(), Some("Synthetic keyring unavailable"));
                view.catalog_result(startup_result(&guest), cx);
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.error.as_deref(), Some("Synthetic keyring unavailable"));
            })
            .unwrap();
    })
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
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(saved.clone()))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
                assert_startup_hidden(view);
                (saved, jobs)
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, _, cx| {
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &saved));
                for job in &jobs {
                    view.catalog_result(startup_result(job), cx);
                }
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
                        window,
                        cx,
                    );
                    assert!(
                        matches!(&view.overlay, Some(Overlay::NoKeyring(offered)) if Arc::ptr_eq(offered, &current))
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
                assert!(matches!(view.overlay, Some(Overlay::NoKeyring(_))));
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
                        window,
                        cx,
                    );
                    assert!(view.account_operation.is_none());
                    assert!(matches!(&view.overlay, Some(Overlay::SignIn { error }) if error.as_deref() == Some(SIGN_IN_ERROR)));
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
fn browser_sign_in_can_be_checked_without_refocusing_the_app() -> Result<()> {
    use super::render::key;
    use super::render::wait_for_presented_frame;
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    startup_window(Startup::Guest, async |window, commands, cx| {
        cx.update_window(window.into(), |_, window, cx| {
            let sign_in = point(window.viewport_size().width - px(140.), px(32.));
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: sign_in,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: sign_in,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
        })
        .unwrap();
        let account::Command::Connect(operation) = commands.try_recv().unwrap() else {
            panic!("Expected the Sign in button to open the browser");
        };
        window
            .update(cx, |view, window, cx| {
                assert!(matches!(view.overlay, Some(Overlay::SignIn { .. })));
                let profile: BrowserProfile = serde_json::from_value(json!({
                    "browser":"Synthetic browser", "name":"Synthetic profile", "path":"/synthetic/profile"
                })).unwrap();
                view.account_event(
                    account::Event::BrowserReady {
                        operation: operation.clone(),
                        result: Ok(profile),
                    },
                    window,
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
fn playlist_picker_keeps_its_selection_when_the_account_reconnects() -> Result<()> {
    use super::render::{key, wait_for_presented_frame};
    use crate::app::PlaylistChoicesResult;
    use crate::playlist_choices::{Choice, Choices, Destination};

    super::navigation::check_cache_window(async |window, cx| {
        let renewed = session("renewed-playlist-picker");
        let (sender, commands) = async_channel::unbounded();
        let rejected = window
            .update(cx, |view, window, cx| {
                view.account_commands = sender;
                *view.session.write().unwrap() =
                    Some(view.account.as_ref().unwrap().session.clone());
                view.player = Some(
                    Player::new(PlayerOptions {
                        audio_output: Some("null".into()),
                        volume: 0.,
                        ..Default::default()
                    })
                    .unwrap(),
                );
                let mut song = track("00000000000");
                song.details.set_video_id = Some("old-occurrence".into());
                while view.catalog_requests.pending.try_recv().is_ok() {}
                view.playlist_picker(vec![song], window, cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(job.query, Query::PlaylistChoices(_)));
                job
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        window
            .update(cx, |view, window, cx| {
                let response = PlaylistChoicesResult {
                    job: rejected.clone(),
                    result: Err("Synthetic expired session".into()),
                    session_rejected: true,
                };
                view.playlist_choices_result(response, window, cx);
                let account::Command::Refresh {
                    operation,
                    expected,
                } = commands.try_recv().unwrap()
                else {
                    panic!("Expected the picker read to trigger a refresh");
                };
                assert!(Arc::ptr_eq(&expected, rejected.session.as_ref().unwrap()));
                view.account_event(
                    account::Event::Connected {
                        operation,
                        result: Ok(Some(connection(renewed.clone()))),
                        save_session: false,
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        wait_for_startup_activation(window, cx).await;
        window
            .update(cx, |view, window, cx| {
                assert!(Arc::ptr_eq(
                    &view.account.as_ref().unwrap().session,
                    &renewed
                ));
                let Some(Overlay::PlaylistPicker { tracks, .. }) = &view.overlay else {
                    panic!("Reconnecting the same account closed the destination picker");
                };
                assert_eq!(tracks[0].title, "00000000000");
                assert_eq!(tracks[0].details.set_video_id, None);
                let fresh = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                    .find(|job| matches!(job.query, Query::PlaylistChoices(_)))
                    .expect("Reconnect must retry the open picker's destination read");
                assert!(Arc::ptr_eq(fresh.session.as_ref().unwrap(), &renewed));
                assert!(
                    matches!(&fresh.query, Query::PlaylistChoices(ids) if ids == &["00000000000"])
                );
                view.playlist_choices_result(
                    PlaylistChoicesResult {
                        job: rejected,
                        result: Err("Late result from the old session".into()),
                        session_rejected: false,
                    },
                    window,
                    cx,
                );
                assert!(view.catalog_requests.playlist_choices_error.is_none());
                view.playlist_choices_result(
                    PlaylistChoicesResult {
                        job: fresh,
                        result: Ok(Choices {
                            destinations: vec![Choice {
                                target: Destination::Playlist("PLrenewed".into()),
                                title: "Fresh destination".into(),
                                byline: String::new(),
                                thumbnail: None,
                                privacy: None,
                                pinned: false,
                            }],
                            empty: None,
                        }),
                        session_rejected: false,
                    },
                    window,
                    cx,
                );
                assert!(commands.is_empty(), "Reconnect must not submit an edit");
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        key(window, cx, "tab").await;
        key(window, cx, "tab").await;
        key(window, cx, "enter").await;
        let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
            panic!("Expected Enter on the refreshed destination to save the original song");
        };
        assert!(Arc::ptr_eq(&session, &renewed));
        assert!(matches!(
            &*mutation,
            Mutation::AddToPlaylist { id, video_ids, duplicates: false }
                if id == "PLrenewed" && video_ids == &["00000000000"]
        ));
    })
}
