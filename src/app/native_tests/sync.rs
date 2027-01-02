//! Synthetic account UI checks. Never reads a saved account or sends network writes.
use super::navigation::{check_cache_window, confirm, deliver_page as deliver, reply};
use crate::app::sync::tests::{page, response};
use crate::{
    account::{self, Connection, Effect, Mutation, PlaylistEntry},
    app::{
        CatalogResult, CatalogTarget, Job, Music, Overlay, PendingNavigation, Query, Route, Startup,
    },
    auth::{self, Session},
    catalog::{Account, BrowseLink, Page, Rating, Track},
};
use anyhow::Result;
use gpui::{AppContext, Context, KeyDownEvent, Keystroke, ListOffset, Modifiers, point, px, size};
use serde_json::json;
use std::{sync::atomic::Ordering, time::Duration};

fn playlist_header(stats: &str, owner: Option<&str>) -> Option<crate::catalog::PageHeader> {
    crate::catalog::parse_page(
        &json!({"header":{"musicResponsiveHeaderRenderer":{
        "title":{"simpleText":"Sync validation playlist"}, "secondSubtitle":{"simpleText":stats},
        "facepile":owner.map(|owner| json!({"avatarStackViewModel":{"text":{"content":owner}}}))
    }},"contents":[]}),
        "Playlist",
    )
    .unwrap()
    .header
}

pub(super) fn playlist(rows: usize, continued: bool, stats: &str) -> Page {
    let mut page = page(rows, continued);
    page.header = playlist_header(stats, Some("Fixture owner"));
    page
}

fn open_two_page_playlist(
    view: &mut Music,
    id: &str,
    title: &str,
    [first, second]: [Page; 2],
    cx: &mut Context<Music>,
) {
    view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), title)), cx);
    assert!(matches!(reply(view, first, cx), Query::Browse(_)));
    view.prefetch_page(50, 50, 0, cx);
    assert!(matches!(reply(view, second, cx), Query::More { .. }));
}

fn check_playlist(
    check: impl FnOnce(&mut Music, &mut gpui::Window, &mut Context<Music>) + 'static,
) -> Result<()> {
    check_cache_window(async move |mut ui| {
        ui.update(check);
    })
}

fn check_two_page_playlist(
    check: fn(&mut Music, &mut gpui::Window, &mut Context<Music>),
) -> Result<()> {
    check_playlist(move |view, window, cx| {
        open_two_page_playlist(
            view,
            "alpha",
            "Alpha",
            [
                playlist(50, true, "150 tracks"),
                response(&[("Songs", (50..100).collect())], Some("page-three"), true),
            ],
            cx,
        );
        check(view, window, cx);
    })
}

fn remove_row(id: &str, row: usize) -> Mutation {
    Mutation::RemoveFromPlaylist {
        id: id.into(),
        entries: vec![PlaylistEntry {
            video_id: format!("{row:011}"),
            set_video_id: format!("occurrence-{row}"),
        }],
    }
}

fn move_before(id: &str, row: usize, before: usize) -> Mutation {
    Mutation::MoveInPlaylist {
        id: id.into(),
        set_video_id: format!("occurrence-{row}"),
        before: Some(format!("occurrence-{before}")),
    }
}

fn added_row(
    view: &Music,
    id: &str,
    video: &str,
    occurrence: &str,
    duplicates: bool,
) -> account::Event {
    let track = super::account::track(video);
    account::Event::Applied {
        session: view.account.as_ref().unwrap().session.clone(),
        mutation: Box::new(Mutation::AddToPlaylist {
            id: id.into(),
            tracks: crate::library::shared_tracks([track.clone()]),
            duplicates,
        }),
        result: Ok(Effect::PlaylistAdded {
            additions: vec![with_occurrence(track, occurrence)],
            toast: None,
        }),
        session_rejected: false,
    }
}

pub(super) fn with_occurrence(mut track: Track, occurrence: impl Into<String>) -> Track {
    track.details.set_video_id = Some(occurrence.into());
    track
}

fn reload_jobs(view: &mut Music, cx: &mut Context<Music>) -> (Job, Job) {
    view.reload_current_page(cx);
    let mut page = None;
    let mut guide = None;
    while let Ok(job) = view.catalog_requests.pending.try_recv() {
        match job.query.target() {
            CatalogTarget::Page => page = Some(job),
            CatalogTarget::Sidebar => guide = Some(job),
            _ => panic!("Reload must not submit a second metadata read"),
        }
    }
    (
        page.expect("Reload requests the page"),
        guide.expect("Reload requests the guide"),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadbackTiming {
    BeforeReload,
    BeforePage,
    AfterPage,
}

fn guide(id: &str, stats: &str) -> Page {
    let mut page = page(0, false);
    page.shelves[0].items.push(crate::catalog::Item::Collection(
        serde_json::from_value(json!({"id":format!("VL{id}"),"title":id,"subtitle":stats}))
            .unwrap(),
    ));
    page
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn confirmed_playlist_deletion_survives_stale_library_and_guide_replies() -> Result<()> {
    use crate::{account::Section, catalog::Item};

    check_playlist(|view, window, cx| {
        let deleted = "VLalpha";
        let remaining = "VLbeta";
        let mut stale = guide("alpha", "1 track");
        stale.shelves[0]
            .items
            .extend(guide("beta", "2 tracks").shelves.remove(0).items);
        let guide_ids = |view: &Music| {
            view.sidebar_playlists
                .iter()
                .map(|entry| entry.id.clone())
                .collect::<Vec<_>>()
        };
        view.request(Query::SidebarPlaylists, cx);
        let initial = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
            .find(|job| matches!(job.query, Query::SidebarPlaylists))
            .expect("Expected a guide read");
        deliver(view, initial, Ok(stale.clone()), cx);
        assert_eq!(guide_ids(view), [deleted, remaining]);
        // Deleting from the playlist's own page leads to the library.
        view.navigate(Route::Browse(BrowseLink::new(deleted, "Alpha")), cx);
        reply(view, page(3, false), cx);

        confirm(
            view,
            window,
            Mutation::DeletePlaylist { id: "alpha".into() },
            cx,
        );
        assert_eq!(guide_ids(view), [remaining]);
        // The deleted playlist stays on screen until the library arrives.
        assert!(matches!(
            view.pending_navigation,
            Some(PendingNavigation::Opening(Route::Library(
                Section::Playlists
            )))
        ));
        let guide = view.catalog_requests.pending.try_recv().unwrap();
        assert!(guide.query.target() == CatalogTarget::Sidebar);
        reply(view, stale.clone(), cx);
        assert!(matches!(view.route, Route::Library(Section::Playlists)));
        deliver(view, guide, Ok(stale), cx);

        let items = &view.page.shelves[0].items;
        let remaining_guide = guide_ids(view);
        assert!(
            matches!(items.as_slice(), [Item::Collection(entry)] if entry.id == remaining)
                && remaining_guide == [remaining],
            "Stale replies sent after a confirmed deletion returned {items:?} and {remaining_guide:?}",
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_late_playlist_reply_keeps_the_search_and_the_page_being_opened() -> Result<()> {
    check_playlist(|view, window, cx| {
        let create = |view: &mut Music, window: &mut gpui::Window, cx: &mut Context<Music>| {
            let session = view.account.as_ref().unwrap().session.clone();
            let mutation = Mutation::CreatePlaylist {
                title: "New playlist".into(),
                description: String::new(),
                privacy: account::Privacy::Private,
                initial_video_ids: Vec::new(),
            };
            view.account_event(
                account::Event::Applied {
                    session,
                    mutation: Box::new(mutation),
                    result: Ok(Effect::CreatedPlaylist {
                        id: "created".into(),
                        page: Some(Box::default()),
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert_eq!(view.toast.take().unwrap().text, "Playlist created");
        };
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, page(3, false), cx);

        let beta = Route::Browse(BrowseLink::new("VLbeta", "Beta"));
        view.navigate(beta.clone(), cx);
        create(view, window, cx);
        confirm(
            view,
            window,
            Mutation::DeletePlaylist { id: "alpha".into() },
            cx,
        );
        assert!(matches!(
            &view.pending_navigation,
            Some(PendingNavigation::Opening(route)) if *route == beta
        ));
        reply(view, page(3, false), cx);

        view.open_search(window, cx);
        create(view, window, cx);
        assert!(view.search.read(cx).is_open());
        assert!(view.route == beta);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn saving_a_playlist_survives_an_older_guide_reply() -> Result<()> {
    check_playlist(|view, window, cx| {
        for save in [true, false] {
            let (before, after) = if save {
                (guide("beta", "2 tracks"), guide("alpha", "1 track"))
            } else {
                (guide("alpha", "1 track"), guide("beta", "2 tracks"))
            };
            view.request(Query::SidebarPlaylists, cx);
            let older = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .find(|job| job.query.target() == CatalogTarget::Sidebar)
                .expect("Expected a guide read");
            let collection = serde_json::from_value(
                json!({"id":"VLalpha", "title":"alpha", "subtitle":"1 track"}),
            )
            .unwrap();
            confirm(
                view,
                window,
                Mutation::CollectionLibrary { collection, save },
                cx,
            );
            let shows_alpha = |view: &Music| {
                view.sidebar_playlists
                    .iter()
                    .any(|entry| entry.id == "VLalpha")
            };
            assert_eq!(shows_alpha(view), save);
            deliver(view, older, Ok(before), cx);
            assert_eq!(
                shows_alpha(view),
                save,
                "The older reply must not undo the change"
            );
            let newer = view.catalog_requests.pending.try_recv().unwrap();
            assert!(newer.query.target() == CatalogTarget::Sidebar);
            deliver(view, newer, Ok(after), cx);
            assert_eq!(shows_alpha(view), save);
        }
    })
}

// The service can use the same video ID for several independent playlist rows.
fn recording(occurrence: usize) -> String {
    format!(
        "{:011}",
        if matches!(occurrence, 50 | 100) {
            0
        } else {
            occurrence
        }
    )
}

#[derive(Clone, Copy, Debug)]
enum PlaylistEdit {
    Add(usize),
    Remove(usize),
    Move { row: usize, before: usize },
}

// This is the list after the accepted edits. Replies are snapshots of that
// list at chosen points in the history. The model never merges or replays pages.
struct PlaylistModel {
    rows: Vec<usize>,
}

impl PlaylistModel {
    fn acknowledge(&mut self, edit: PlaylistEdit) {
        let position = |rows: &[usize], row| rows.iter().position(|&id| id == row).unwrap();
        match edit {
            PlaylistEdit::Add(row) => self.rows.push(row),
            PlaylistEdit::Remove(row) => {
                self.rows.remove(position(&self.rows, row));
            }
            PlaylistEdit::Move { row, before } => {
                self.rows.remove(position(&self.rows, row));
                let target = position(&self.rows, before);
                self.rows.insert(target, row);
            }
        }
    }

    fn check_rows(&self, view: &Music, step: impl std::fmt::Debug) {
        assert_eq!(view.rows.len(), self.rows.len(), "{step:?}: row count");
        for (index, (&row, item)) in self.rows.iter().zip(view.row_items()).enumerate() {
            let crate::catalog::Row::Track(track) = item else {
                panic!("{step:?}: expected a track at row {index}");
            };
            let occurrence = format!("occurrence-{row}");
            assert_eq!(
                (track.details.set_video_id.as_deref(), track.id.as_str()),
                (Some(occurrence.as_str()), recording(row).as_str()),
                "{step:?}: row {index}"
            );
        }
    }
}

fn playlist_snapshot(rows: &[usize], total: usize, continued: bool) -> Page {
    let mut page = playlist(rows.len(), continued, &format!("{total} tracks"));
    for (&occurrence, item) in rows.iter().zip(&mut page.shelves[0].items) {
        let track = item.track_mut().expect("expected a track");
        track.id = recording(occurrence);
        track.title = format!("Song {}", occurrence + 1);
        track.details.set_video_id = Some(format!("occurrence-{occurrence}"));
    }
    page
}

fn submit_playlist_edit(
    view: &mut Music,
    id: &str,
    edit: PlaylistEdit,
    commands: &async_channel::Receiver<account::Command>,
    cx: &mut Context<Music>,
) -> account::Event {
    let (mutation, effect) = match edit {
        PlaylistEdit::Add(row) => {
            let track = super::account::track(&recording(row));
            (
                Mutation::AddToPlaylist {
                    id: id.into(),
                    tracks: crate::library::shared_tracks([track.clone()]),
                    duplicates: true,
                },
                Effect::PlaylistAdded {
                    additions: vec![with_occurrence(track, format!("occurrence-{row}"))],
                    toast: None,
                },
            )
        }
        PlaylistEdit::Remove(row) => (
            Mutation::RemoveFromPlaylist {
                id: id.into(),
                entries: vec![PlaylistEntry {
                    video_id: recording(row),
                    set_video_id: format!("occurrence-{row}"),
                }],
            },
            Effect::Changed,
        ),
        PlaylistEdit::Move { row, before } => (move_before(id, row, before), Effect::Changed),
    };
    assert!(view.mutate(mutation, cx), "submit {edit:?}");
    let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
        panic!("Expected an edit command");
    };
    account::Event::Applied {
        session,
        mutation,
        result: Ok(effect),
        session_rejected: false,
    }
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_confirmed_edits_survive_overlapping_page_details_and_guide() -> Result<()> {
    #[derive(Clone, Copy, Debug)]
    enum Reply {
        OlderDetails,
        LatestDetails,
        Page,
        Guide,
    }

    // Take both independently issued reads in either order, then insert them
    // at every pair of positions in the two successive metadata replies.
    use Reply::*;
    let mut orders = Vec::new();
    for pair in [[Page, Guide], [Guide, Page]] {
        for first in 0..3 {
            for second in (first + 1)..4 {
                let mut order = vec![OlderDetails, LatestDetails];
                order.insert(first, pair[0]);
                order.insert(second, pair[1]);
                orders.push(order);
            }
        }
    }

    check_cache_window(async move |mut ui| {
        ui.update(|view, window, cx| {
            let (sender, commands) = async_channel::bounded(1);
            view.account_commands = sender;
            let initial: Vec<_> = (0..100).collect();
            let cross_page = PlaylistEdit::Move { row: 51, before: 49 };
            let shift_target = PlaylistEdit::Move { row: 49, before: 48 };
            // The cross-page move lands in a different place if its target moves first.
            for (variant, edits) in [[cross_page, shift_target], [shift_target, cross_page]].into_iter().enumerate() {
                for (order_index, order) in orders.iter().enumerate() {
                    for old_fails in [false, true] {
                        let id = format!("overlap-{variant}-{order_index}-{old_fails}");
                        let step = |detail| (variant, order, old_fails, detail);
                        let mut model = PlaylistModel { rows: initial.clone() };
                        open_two_page_playlist(view, &id, "Overlapping playlist edits", [
                            playlist_snapshot(&initial[..50], initial.len(), true),
                            playlist_snapshot(&initial[50..], initial.len(), false),
                        ], cx);
                        view.request(Query::SidebarPlaylists, cx);
                        let sidebar = view.catalog_requests.pending.try_recv().unwrap();
                        deliver(view, sidebar, Ok(guide(&id, "Guide owner • 100 tracks")), cx);

                        let add = PlaylistEdit::Add(100);
                        let ack = submit_playlist_edit(view, &id, add, &commands, cx);
                        model.check_rows(view, step("submitted addition"));
                        view.account_event(ack, Some(window), cx);
                        model.acknowledge(add);
                        model.check_rows(view, step("acknowledged addition"));
                        let mut older = Some(view.catalog_requests.pending.try_recv().unwrap());
                        let old_snapshot = playlist_snapshot(&model.rows, model.rows.len(), false);
                        let (page, guide_read) = reload_jobs(view, cx);
                        let mut page = Some(page);
                        let mut guide_read = Some(guide_read);

                        for edit in edits.into_iter().chain([PlaylistEdit::Remove(50), PlaylistEdit::Remove(0)]) {
                            let ack = submit_playlist_edit(view, &id, edit, &commands, cx);
                            model.check_rows(view, (step("submitted edit"), edit));
                            view.account_event(ack, Some(window), cx);
                            model.acknowledge(edit);
                            model.check_rows(view, (step("acknowledged edit"), edit));
                            assert!(view.catalog_requests.pending.is_empty(), "Only one details read at a time: {id}");
                        }

                        let mut latest = None;
                        let mut verified_total = "100 tracks".to_owned();
                        for &event in order {
                            match event {
                                OlderDetails => {
                                    let result = if old_fails { Err("Superseded details failed".into()) } else { Ok(old_snapshot.clone()) };
                                    deliver(view, older.take().unwrap(), result, cx);
                                    let job = view.catalog_requests.pending.try_recv().expect("A superseded details reply must start the newest read");
                                    assert!(matches!(job.query.target(), CatalogTarget::PlaylistMetadata));
                                    latest = Some(job);
                                }
                                LatestDetails => {
                                    verified_total = format!("{} tracks", model.rows.len());
                                    let fresh = playlist_snapshot(&model.rows, model.rows.len(), false);
                                    deliver(view, latest.take().unwrap(), Ok(fresh), cx);
                                }
                                Page => {
                                    let stale = playlist_snapshot(&initial[..50], initial.len(), true);
                                    deliver(view, page.take().unwrap(), Ok(stale), cx);
                                }
                                Guide => {
                                    deliver(view, guide_read.take().unwrap(), Ok(guide(&id, "Guide owner • 100 tracks")), cx);
                                }
                            }
                            model.check_rows(view, (step("delivered reply"), event));
                            assert_eq!(view.page.header.as_ref().unwrap().stats, verified_total, "{id} {event:?}");
                            assert_eq!(view.sidebar_playlists[0].subtitle, format!("Guide owner • {verified_total}"), "{id} {event:?}");
                            assert!(view.page.continuation.is_none(), "The loaded tail had no next page: {id} {event:?}");
                            assert!(view.error.is_none(), "Superseded replies must keep the newer edit healthy: {id} {event:?}");
                            assert!(view.catalog_requests.pending.is_empty(), "Unexpected request: {id} {event:?}");
                        }
                    }
                }
            }
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reopen_keeps_edits_acknowledged_away_from_loaded_rows() -> Result<()> {
    check_playlist(|view, window, cx| {
        let (sender, commands) = async_channel::bounded(1);
        view.account_commands = sender;
        for acknowledge_away in [false, true] {
            for details_first in [false, true] {
                let id = format!("reopen-{acknowledge_away}-{details_first}");
                let route = Route::Browse(BrowseLink::new(format!("VL{id}"), "Reopened playlist"));
                let original = [0, 50, 51];
                let stale = playlist_snapshot(&original, original.len(), false);
                let mut model = PlaylistModel {
                    rows: original.to_vec(),
                };
                view.navigate(route.clone(), cx);
                reply(view, stale.clone(), cx);
                let add = PlaylistEdit::Add(100);
                let ack = submit_playlist_edit(view, &id, add, &commands, cx);
                model.check_rows(view, (&id, "submitted"));
                view.navigate(Route::Liked, cx);
                if view.catalog_requests.is_loading(CatalogTarget::Page) {
                    reply(view, page(0, false), cx);
                }

                if !acknowledge_away {
                    view.navigate(route.clone(), cx);
                    model.check_rows(view, (&id, "cached visit"));
                    // Reselecting the open playlist requests it again.
                    view.navigate(route.clone(), cx);
                    assert!(
                        matches!(&view.pending_navigation, Some(PendingNavigation::Opening(pending)) if *pending == route)
                            && view.catalog_requests.is_loading(CatalogTarget::Page),
                        "{id} must be a loading visit"
                    );
                }
                view.account_event(ack, Some(window), cx);
                model.acknowledge(add);
                if acknowledge_away {
                    assert!(matches!(view.route, Route::Liked));
                    view.navigate(route.clone(), cx);
                }

                let mut browse = None;
                let mut details = None;
                while let Ok(job) = view.catalog_requests.pending.try_recv() {
                    match job.query.target() {
                        CatalogTarget::Page => assert!(browse.replace(job).is_none()),
                        CatalogTarget::PlaylistMetadata => assert!(details.replace(job).is_none()),
                        _ => panic!("Unexpected read while reopening {id}"),
                    }
                }
                let fresh = playlist_snapshot(&model.rows, model.rows.len(), false);
                let mut details = Some(details.unwrap());
                if details_first {
                    deliver(view, details.take().unwrap(), Ok(fresh.clone()), cx);
                }
                deliver(view, browse.unwrap(), Ok(stale), cx);
                model.check_rows(view, (&id, "stale browse"));
                if let Some(details) = details {
                    deliver(view, details, Ok(fresh), cx);
                    model.check_rows(view, (&id, "fresh details"));
                }
                assert_eq!(view.page.header.as_ref().unwrap().stats, "4 tracks", "{id}");
                assert!(
                    view.forward_page.as_ref().unwrap().fetched_at.is_none(),
                    "A stale browse must be read again on reopen: {id}"
                );
                assert!(view.catalog_requests.pending.is_empty(), "{id}");

                view.navigate(Route::Liked, cx);
                if view.catalog_requests.is_loading(CatalogTarget::Page) {
                    reply(view, page(0, false), cx);
                }
                view.navigate(route, cx);
                let authoritative = playlist_snapshot(&model.rows, model.rows.len(), false);
                assert!(matches!(reply(view, authoritative, cx), Query::Browse(_)));
                model.check_rows(view, (&id, "next browse"));
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reload_verifies_confirmed_removals() -> Result<()> {
    use ReadbackTiming::*;
    const FAILURE: &str = "Older playlist details failed";

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let succeeded = [AfterPage, BeforePage]
            .into_iter()
            .map(|timing| (timing, false, "stale", 1, "1 track", Ok("0 tracks")));
        let failed = [BeforeReload, BeforePage, AfterPage]
            .into_iter()
            .flat_map(|timing| {
                [
                    (timing, true, "fresh", 0, "0 tracks", Ok("0 tracks")),
                    (timing, true, "stale", 1, "1 track", Err(FAILURE)),
                ]
            });
        for (timing, readback_failed, snapshot, rows, server_count, expected) in
            succeeded.chain(failed)
        {
            let id = &format!("remove-{timing:?}-{readback_failed}-{snapshot}");
            ui.update(|view, window, cx| {
                view.error = None;
                let route = Route::Browse(BrowseLink::new(format!("VL{id}"), id));
                view.navigate(route.clone(), cx);
                reply(view, playlist(1, false, "1 track"), cx);
                if readback_failed {
                    view.sidebar_playlists = vec![serde_json::from_value(
                        json!({"id":format!("VL{id}"),"title":id,"subtitle":"1 track"}),
                    ).unwrap()];
                }
                confirm(view, window, remove_row(id, 0), cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                let result = if readback_failed { Err(FAILURE.into()) } else { Ok(playlist(0, false, "0 tracks")) };
                let mut readback = Some((job, result));
                let mut finish_readback = |view: &mut Music, cx: &mut Context<Music>| {
                    let (job, result) = readback.take().unwrap();
                    deliver(view, job, result, cx);
                };
                if timing == BeforeReload {
                    finish_readback(view, cx);
                }
                let (page_read, guide_read) = reload_jobs(view, cx);
                if timing == BeforeReload {
                    assert!(view.sync.playlist_metadata_error.is_some(), "Reload keeps the readback error until its response verifies the removal: {id}");
                }
                if timing == BeforePage {
                    finish_readback(view, cx);
                }
                deliver(view, page_read, Ok(playlist(rows, false, server_count)), cx);
                assert!(view.rows.is_empty(), "Reload must retain the confirmed removal: {id}");
                if timing == AfterPage {
                    finish_readback(view, cx);
                }
                deliver(view, guide_read, Ok(guide(id, "1 track")), cx);
                assert!(view.rows.is_empty(), "The guide reply must retain the confirmed removal: {id}");

                match expected {
                    Ok(count) => {
                        assert!(view.error.is_none(), "Verified readback clears stale feedback: {id}: {:?}", view.error);
                        assert_eq!(view.page.header.as_ref().unwrap().stats, count, "{id}");
                        assert_eq!(view.sidebar_playlists[0].subtitle, count, "{id}");
                    }
                    Err(error) => {
                        assert_eq!(view.error.as_deref(), Some(error), "A lagging Reload must leave the readback error visible: {id}");
                        view.navigate(Route::Explore, cx);
                        if view.catalog_requests.is_loading(CatalogTarget::Page) {
                            reply(view, page(1, false), cx);
                        }
                        view.navigate(route, cx);
                        assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "A lagging Reload must not enter the forward cache: {id}");
                        reply(view, playlist(0, false, "0 tracks"), cx);
                    }
                }
            });
            if !readback_failed && timing == BeforePage {
                ui.frame().await;
                super::render::capture_frame(window, ui.cx, "playlist-empty-after-stale-reload");
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn confirmed_playlist_removal_survives_an_older_reload_continuation() -> Result<()> {
    check_playlist(|view, window, cx| {
        for (id, details_first) in [
            ("before-head", true),
            ("after-head", false),
            ("stale-inflight", true),
            ("fresh-inflight", true),
            ("late-complete-reload", true),
        ] {
            let first = || playlist_snapshot(&[1, 2], 5, true);
            let tail = playlist_snapshot(&[0, 50, 4], 5, false);
            let mut second = tail.clone();
            second.shelves[0].items.pop();
            second.continuation = response(&[], Some("old-page-three"), true).continuation;
            open_two_page_playlist(view, id, id, [first(), second], cx);

            let inflight = id.ends_with("-inflight").then(|| {
                view.prefetch_page(4, 4, 0, cx);
                super::navigation::take_page_request(view)
            });
            confirm(view, window, remove_row(id, 0), cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            let Query::PlaylistMetadata(refresh) = &metadata.query else {
                panic!("The removal must request playlist details");
            };
            let details = playlist_snapshot(&[1, 2], 4, true);
            assert!(crate::catalog::playlist_metadata_visible(
                &details,
                &refresh.edits.addition_ids(),
                &refresh.edits.removals
            ));
            let mut readback = Some((metadata, details));
            let late_reload = id == "late-complete-reload";
            let reload = (inflight.is_none() && !late_reload).then(|| reload_jobs(view, cx));
            if details_first {
                let (job, details) = readback.take().unwrap();
                deliver(view, job, Ok(details), cx);
            }
            if late_reload {
                let (page, guide_read) = reload_jobs(view, cx);
                let complete = playlist_snapshot(&[1, 2, 0, 50, 4], 5, false);
                deliver(view, page, Ok(complete), cx);
                deliver(view, guide_read, Ok(guide(id, "4 tracks")), cx);
            } else if let Some((page, guide_read)) = reload {
                deliver(view, page, Ok(first()), cx);
                if let Some((job, details)) = readback {
                    deliver(view, job, Ok(details), cx);
                }
                deliver(view, guide_read, Ok(guide(id, "5 tracks")), cx);
                view.prefetch_page(2, 2, 0, cx);
                assert!(matches!(
                    reply(view, tail, cx),
                    Query::More { token, .. } if token.token() == "next"
                ));
            } else {
                let rows: &[_] = if id == "fresh-inflight" {
                    &[4]
                } else {
                    &[0, 4]
                };
                deliver(
                    view,
                    inflight.unwrap(),
                    Ok(playlist_snapshot(rows, 4, false)),
                    cx,
                );
            }
            PlaylistModel {
                rows: vec![1, 2, 50, 4],
            }
            .check_rows(view, id);
            assert!(view.error.is_none(), "{id}");
            assert_eq!(
                view.sync.page_fetched_at.is_some(),
                id == "fresh-inflight",
                "{id}"
            );
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_readback_failure_keeps_edits_behind_a_page_error() -> Result<()> {
    check_playlist(|view, window, cx| {
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, playlist(1, false, "1 track"), cx);
        confirm(view, window, remove_row("alpha", 0), cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Err("Page failed".into()), cx);
        deliver(view, metadata, Err("Readback failed".into()), cx);
        deliver(view, guide_read, Ok(guide("alpha", "1 track")), cx);
        assert_eq!(view.error.as_deref(), Some("Page failed"));
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Ok(playlist(1, false, "1 track")), cx);
        deliver(view, guide_read, Ok(guide("alpha", "1 track")), cx);
        assert!(
            view.rows.is_empty(),
            "A different displayed error must not discard the confirmed removal"
        );
        assert!(view.forward_page.as_ref().unwrap().fetched_at.is_none());
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Ok(playlist(0, false, "0 tracks")), cx);
        deliver(view, guide_read, Ok(guide("alpha", "1 track")), cx);
        assert_eq!(view.sidebar_playlists[0].subtitle, "0 tracks");
        assert!(view.error.is_none());

        let (sender, commands) = async_channel::bounded(4);
        view.account_commands = sender;
        view.navigate(Route::Browse(BrowseLink::new("VLbeta", "Beta")), cx);
        reply(view, playlist(2, false, "2 tracks"), cx);
        confirm(view, window, remove_row("beta", 0), cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        let removal = remove_row("beta", 1);
        assert!(view.mutate(removal.clone(), cx));
        assert!(matches!(
            commands.try_recv().unwrap(),
            account::Command::Apply { .. }
        ));
        deliver(view, metadata, Err("Same read failure".into()), cx);
        view.revalidate_page(cx);
        let page_read = view.catalog_requests.pending.try_recv().unwrap();
        deliver(view, page_read, Err("Same read failure".into()), cx);
        confirm(view, window, removal, cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        deliver(view, metadata, Ok(playlist(0, false, "0 tracks")), cx);
        assert_eq!(
            view.error.as_deref(),
            Some("Same read failure"),
            "A completed readback cannot hide a page failure with identical text"
        );
        assert_eq!(view.sync.page_error.as_deref(), Some("Same read failure"));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_edits_coalesce_while_one_readback_is_loading() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            reply(view, playlist(4, false, "4 tracks"), cx);
            confirm(view, window, remove_row("alpha", 0), cx);
            let initial = view.catalog_requests.pending.try_recv().unwrap();
            for index in [1,2] {
                confirm(view, window, remove_row("alpha", index), cx);
            }
            assert!(view.catalog_requests.pending.is_empty(), "Rapid acknowledgements must not start overlapping readbacks");
            view.revalidate_page(cx);
            reply(view, playlist(4, false, "4 tracks"), cx);
            assert_eq!(view.rows.len(), 1, "Foreground page replies retain all three confirmed removals");
            deliver(view, initial, Err("Earlier read failed".into()), cx);
            assert!(view.error.is_none(), "An old read cannot report failure for a newer set of edits");
            let latest = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&latest.query, Query::PlaylistMetadata(refresh) if refresh.edits.removals.len()==3));
            assert!(view.catalog_requests.pending.is_empty(), "Only one successor is submitted");
            let mut fresh = playlist(4, false, "1 track");
            fresh.shelves[0].items.drain(..3);
            deliver(view, latest, Ok(fresh), cx);
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.row_at(0).id(), "00000000003");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reload_retains_a_move_until_its_order_is_visible() -> Result<()> {
    check_playlist(|view, window, cx| {
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, playlist(3, false, "3 tracks"), cx);
        confirm(view, window, move_before("alpha", 2, 0), cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Ok(playlist(3, false, "3 tracks")), cx);
        assert!(
            view.catalog_requests
                .is_loading(CatalogTarget::PlaylistMetadata),
            "A visibly old order cannot cancel the move readback"
        );
        assert_eq!(
            view.row_at(0).id(),
            "00000000002",
            "Reload must retain the acknowledged order"
        );
        let mut fresh = playlist(3, false, "3 tracks");
        fresh.shelves[0].items.rotate_right(1);
        deliver(view, metadata, Ok(fresh), cx);
        deliver(view, guide_read, Ok(guide("alpha", "3 tracks")), cx);
        assert_eq!(view.row_at(0).id(), "00000000002");
        assert!(view.error.is_none());

        view.navigate(Route::Browse(BrowseLink::new("VLbeta", "Beta")), cx);
        let mut initial = playlist(3, false, "3 tracks");
        initial.shelves[0].items.rotate_right(1);
        reply(view, initial.clone(), cx);
        confirm(view, window, move_before("beta", 0, 1), cx);
        let initial_read = view.catalog_requests.pending.try_recv().unwrap();
        confirm(view, window, move_before("beta", 1, 2), cx);
        assert!(view.catalog_requests.pending.is_empty());
        let track = view.page.tracks()[0].clone();
        confirm(
            view,
            window,
            Mutation::SongLibrary { track, save: true },
            cx,
        );
        view.account_event(
            added_row(view, "beta", "00000000000", "coalesced-append", true),
            Some(window),
            cx,
        );
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Ok(initial.clone()), cx);
        assert_eq!(
            view.page.tracks()[0].details.in_library,
            Some(true),
            "Retaining order must preserve a newer library edit"
        );
        assert_eq!(
            view.row_items().map(|row| row.id()).collect::<Vec<_>>(),
            ["00000000001", "00000000002", "00000000000", "00000000000"],
            "A retained order includes a newer acknowledged append"
        );
        deliver(view, initial_read, Ok(initial), cx);
        let latest = view.catalog_requests.pending.try_recv().unwrap();
        let mut fresh = playlist(3, false, "4 tracks");
        fresh.shelves[0].items.rotate_left(1);
        fresh.shelves[0].items.push(crate::catalog::Item::Track(
            view.page.playable_tracks().last().unwrap().clone(),
        ));
        deliver(view, latest, Ok(fresh), cx);
        deliver(view, guide_read, Ok(guide("beta", "3 tracks")), cx);
        assert_eq!(
            view.row_items().map(|row| row.id()).collect::<Vec<_>>(),
            ["00000000001", "00000000002", "00000000000", "00000000000"],
            "Coalesced moves retain their final order rather than replaying intermediate commands"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_revalidation_keeps_pages_loaded_after_an_edit() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        for failed in [false, true] {
            let id = if failed { "failed" } else { "pending" };
            let (metadata, model) = ui.update(|view, window, cx| {
                let first = playlist_snapshot(&(0..50).collect::<Vec<_>>(), 150, true);
                let mut second = playlist_snapshot(&(50..100).collect::<Vec<_>>(), 150, true);
                second.continuation = response(&[], Some("page-three"), true).continuation;
                open_two_page_playlist(view, id, id, [first, second], cx);
                let mut model = PlaylistModel {
                    rows: (0..100).collect(),
                };
                for (row, before) in [(75, 60), (1, 0)] {
                    confirm(view, window, move_before(id, row, before), cx);
                    model.acknowledge(PlaylistEdit::Move { row, before });
                    model.check_rows(view, (id, row));
                }
                let older = view.catalog_requests.pending.try_recv().unwrap();
                deliver(view, older, Err("Superseded details failed".into()), cx);
                let mut metadata = Some(view.catalog_requests.pending.try_recv().unwrap());
                if failed {
                    deliver(
                        view,
                        metadata.take().unwrap(),
                        Err("Readback failed; refresh the playlist".into()),
                        cx,
                    );
                }
                view.prefetch_page(100, 100, 0, cx);
                reply(
                    view,
                    playlist_snapshot(&(100..150).collect::<Vec<_>>(), 150, false),
                    cx,
                );
                model.rows.extend(100..150);
                model.check_rows(view, (id, "third page"));
                view.detail_list.state.scroll_to(ListOffset {
                    item_ix: 121,
                    offset_in_item: px(8.),
                });
                cx.notify();
                (metadata, model)
            });
            ui.frame().await;
            let before = ui.update(|view, window, cx| {
                let before = view.detail_list.state.logical_scroll_top();
                assert_eq!(before.item_ix, 121);
                super::render::capture(window, &format!("playlist-loaded-{id}-before"));
                view.revalidate_page(cx);
                let first_page = view.catalog_requests.pending.try_recv().unwrap();
                let stale = playlist_snapshot(&(0..50).collect::<Vec<_>>(), 150, true);
                deliver(view, first_page, Ok(stale), cx);
                model.check_rows(view, (id, "stale first page after loading the third page"));
                assert_eq!(view.page.header.as_ref().unwrap().stats, "150 tracks");
                assert!(view.page.continuation.is_none());
                if let Some(metadata) = metadata {
                    deliver(
                        view,
                        metadata,
                        Err("Readback failed; refresh the playlist".into()),
                        cx,
                    );
                }
                before
            });
            super::render::wait_for_quiescence(window, ui.cx).await;
            ui.update(|view, window, _| {
                let after = view.detail_list.state.logical_scroll_top();
                assert_eq!(
                    after.item_ix, before.item_ix,
                    "The loaded-page scroll anchor must survive revalidation"
                );
                assert_eq!(after.offset_in_item, before.offset_in_item);
                super::render::capture(window, &format!("playlist-loaded-{id}-after"));
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_move_across_a_page_boundary_keeps_the_displaced_song() -> Result<()> {
    check_two_page_playlist(|view, window, cx| {
        confirm(view, window, move_before("alpha", 50, 49), cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        let mut fresh = response(
            &[("Songs", (0..49).chain([50]).collect())],
            Some("next"),
            true,
        );
        fresh.header = playlist_header("150 tracks", Some("Fixture owner"));
        deliver(view, metadata, Ok(fresh.clone()), cx);
        view.revalidate_page(cx);
        let first_page = view.catalog_requests.pending.try_recv().unwrap();
        deliver(view, first_page, Ok(fresh), cx);
        assert_eq!(
            view.rows.len(),
            100,
            "A first-page refresh must keep the displaced last song of that page"
        );
        assert_eq!(view.row_at(49).id(), "00000000050");
        assert_eq!(view.row_at(50).id(), "00000000049");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_move_revalidation_keeps_loaded_page_boundaries() -> Result<()> {
    check_two_page_playlist(|view, window, cx| {
        assert_eq!(view.rows.len(), 100);
        confirm(view, window, move_before("alpha", 1, 0), cx);
        let metadata = view.catalog_requests.pending.try_recv().unwrap();
        view.revalidate_page(cx);
        let stale = view.catalog_requests.pending.try_recv().unwrap();
        deliver(view, stale, Ok(playlist(50, true, "150 tracks")), cx);
        assert_eq!(view.rows.len(), 100);
        let mut fresh = playlist(50, true, "150 tracks");
        fresh.shelves[0].items.swap(0, 1);
        deliver(view, metadata, Ok(fresh.clone()), cx);
        view.revalidate_page(cx);
        let latest = view.catalog_requests.pending.try_recv().unwrap();
        deliver(view, latest, Ok(fresh), cx);
        assert_eq!(
            view.rows.len(),
            100,
            "Revalidating the first page must keep the second loaded page"
        );
        assert_eq!(view.row_at(50).id(), "00000000050");
        assert!(view.page.continuation.is_some());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reload_cannot_settle_a_move_beyond_its_first_page() -> Result<()> {
    check_two_page_playlist(|view, window, cx| {
        view.detail_list.state.scroll_to(ListOffset {
            item_ix: 76,
            offset_in_item: px(8.),
        });
        confirm(view, window, move_before("alpha", 75, 60), cx);
        let _metadata = view.catalog_requests.pending.try_recv().unwrap();
        let (page_read, guide_read) = reload_jobs(view, cx);
        deliver(view, page_read, Ok(playlist(50, true, "150 tracks")), cx);
        assert!(
            view.catalog_requests
                .is_loading(CatalogTarget::PlaylistMetadata),
            "The unchanged first page cannot settle a move on the second page"
        );
        assert_eq!(
            view.rows.len(),
            100,
            "A short reply must retain the loaded order that includes the acknowledged move"
        );
        let index_of = |id: &str| {
            view.row_items()
                .position(|row| row.id() == id)
                .unwrap_or_else(|| panic!("Reload lost track {id}"))
        };
        assert!(
            index_of("00000000075") < index_of("00000000060"),
            "Reload lost the acknowledged move"
        );
        deliver(view, guide_read, Ok(guide("alpha", "150 tracks")), cx);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reload_keeps_a_known_added_row_when_readback_fails() -> Result<()> {
    use ReadbackTiming::*;
    let fail = || Err("Readback failed; refresh the playlist".into());
    check_cache_window(async move |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            for (timing, first_rows, stale_count, expected_rows, verified) in [
                (AfterPage, 1, "1 track", 2, false),
                (AfterPage, 50, "100 tracks", 101, false),
                (BeforePage, 50, "100 tracks", 101, true),
                (BeforeReload, 50, "101 tracks", 101, true),
            ] {
                let id = &format!("append-{first_rows}-{timing:?}");
                let partial = first_rows == 50;
                view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), id)), cx);
                reply(
                    view,
                    playlist(
                        first_rows,
                        partial,
                        if partial { "100 tracks" } else { "1 track" },
                    ),
                    cx,
                );
                if partial {
                    view.prefetch_page(50, 50, 0, cx);
                    reply(
                        view,
                        response(&[("Songs", (50..100).collect())], None, true),
                        cx,
                    );
                }
                view.account_event(
                    added_row(view, id, "00000000000", "acknowledged-append", true),
                    Some(window),
                    cx,
                );
                let mut metadata = Some(view.catalog_requests.pending.try_recv().unwrap());
                assert_eq!(view.rows.len(), expected_rows);
                if timing == BeforeReload {
                    deliver(view, metadata.take().unwrap(), fail(), cx);
                }
                let (page_read, guide_read) = reload_jobs(view, cx);
                if timing == BeforePage {
                    deliver(
                        view,
                        metadata.take().unwrap(),
                        Ok(playlist(50, true, "101 tracks")),
                        cx,
                    );
                }
                deliver(
                    view,
                    page_read,
                    Ok(playlist(first_rows, partial, stale_count)),
                    cx,
                );
                assert_eq!(
                    view.rows.len(),
                    expected_rows,
                    "Reload must retain the acknowledged added row: {id}"
                );
                if let Some(metadata) = metadata {
                    deliver(view, metadata, fail(), cx);
                }
                deliver(view, guide_read, Ok(guide(id, "1 track")), cx);
                assert_eq!(view.rows.len(), expected_rows, "{id}");
                let tracks = view.page.tracks();
                assert_eq!(
                    tracks.last().unwrap().details.set_video_id.as_deref(),
                    Some("acknowledged-append"),
                    "{id}"
                );
                assert!(
                    view.forward_page.as_ref().unwrap().fetched_at.is_none(),
                    "{id}"
                );
                if verified {
                    assert_eq!(view.page.header.as_ref().unwrap().stats, "101 tracks");
                    assert_eq!(view.sidebar_playlists[0].subtitle, "101 tracks");
                    assert!(view.error.is_none());
                }
            }
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "playlist-added-retained-after-reload");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reopening_during_a_move_does_not_capture_loading_rows() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            let route = Route::Browse(BrowseLink::new("VLreopening", "Reopening"));
            view.navigate(route.clone(), cx);
            reply(view, playlist(3, false, "3 tracks"), cx);
            let (commands, pending) = async_channel::bounded(1);
            view.account_commands = commands;
            let mutation = move_before("reopening", 2, 0);
            assert!(view.mutate(mutation.clone(), cx));
            assert!(matches!(pending.try_recv().unwrap(), account::Command::Apply { .. }));
            view.navigate(route, cx);
            let browse = view.catalog_requests.pending.try_recv().unwrap();
            // The moved rows stay on screen while the playlist is read again.
            assert!(view.pending_navigation.is_some());
            assert_eq!(view.rows.len(), 3);
            confirm(view, window, mutation, cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            deliver(view, browse, Ok(playlist(3, false, "3 tracks")), cx);
            assert_eq!(view.rows.len(), 3, "An acknowledgment during reopening must not replace valid rows with the loading placeholder");
            assert_eq!(view.row_at(0).id(), "00000000002");
            let mut fresh = playlist(3, false, "3 tracks");
            fresh.shelves[0].items.rotate_right(1);
            deliver(view, metadata, Ok(fresh), cx);
            assert_eq!(view.rows.len(), 3);
            assert_eq!(view.row_at(0).id(), "00000000002");
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "playlist-reopened-after-move");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_move_readback_can_adopt_a_later_server_order_on_reload() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
                for server in [&[0, 1][..], &[0, 2, 1]] {
                    for guide_first in [true, false] {
                        let id = format!("recovery-{}-{guide_first}", server.len());
                        let mut model = PlaylistModel { rows: vec![0, 1, 2] };
                        view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), "Playlist recovery")), cx);
                        reply(view, playlist_snapshot(&model.rows, model.rows.len(), false), cx);
                        confirm(view, window, move_before(&id, 2, 0), cx);
                        model.acknowledge(PlaylistEdit::Move { row: 2, before: 0 });
                        let older = view.catalog_requests.pending.try_recv().unwrap();
                        confirm(view, window, move_before(&id, 1, 0), cx);
                        model.acknowledge(PlaylistEdit::Move { row: 1, before: 0 });
                        deliver(view, older, Err("Superseded details failed".into()), cx);
                        assert!(view.error.is_none());
                        let metadata = view.catalog_requests.pending.try_recv().unwrap();
                        deliver(view, metadata, Err("Readback failed; refresh the playlist".into()), cx);
                        model.check_rows(view, (&id, "failed details"));

                        let (page_read, guide_read) = reload_jobs(view, cx);
                        let mut guide_read = Some(guide_read);
                        if guide_first {
                            deliver(view, guide_read.take().unwrap(), Ok(guide(&id, "3 tracks")), cx);
                            model.check_rows(view, (&id, "guide before recovery"));
                        }
                        // Another client has since removed or reordered an occurrence.
                        let fresh = playlist_snapshot(server, server.len(), false);
                        deliver(view, page_read, Ok(fresh), cx);
                        model.rows = server.to_vec();
                        model.check_rows(view, (&id, "authoritative Reload"));
                        if let Some(guide_read) = guide_read {
                            deliver(view, guide_read, Ok(guide(&id, "3 tracks")), cx);
                        }
                        let total = format!("{} tracks", server.len());
                        assert!(view.error.is_none(), "Reload must recover from a failed move readback: {id}");
                        assert_eq!(view.page.header.as_ref().unwrap().stats, total);
                        assert_eq!(view.sidebar_playlists[0].subtitle, total);
                        assert!(!view.sync.playlist_refreshes.iter().any(|refresh| refresh.readback == crate::app::sync::PlaylistReadback::Failed));
                        assert!(
                            view.forward_page.as_ref().unwrap().fetched_at.is_none(),
                            "A recovery without matching order evidence stays out of the forward cache: {id}"
                        );
                    }
                }
            });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "playlist-failed-move-reloaded");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_long_playlist_readback_can_recover_through_reload() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let mut removed = playlist(51, true, "499 tracks");
            removed.shelves[0].items.remove(0);
            for (id, server_page, count) in [
                ("removal", removed, "499 tracks"),
                ("append", playlist(50, true, "501 tracks"), "501 tracks"),
            ] {
                view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), id)), cx);
                reply(view, playlist(50, true, "500 tracks"), cx);
                if id == "removal" {
                    confirm(view, window, remove_row(id, 0), cx);
                } else {
                    view.account_event(added_row(view, id, "00000000000", "tail-append", true), Some(window), cx);
                }
                let metadata = view.catalog_requests.pending.try_recv().unwrap();
                deliver(view, metadata, Err("Readback failed; refresh the playlist".into()), cx);
                let (page_read, guide_read) = reload_jobs(view, cx);
                deliver(view, page_read, Ok(server_page), cx);
                deliver(view, guide_read, Ok(guide(id, "500 tracks")), cx);
                assert!(view.error.is_none(), "A failed long-playlist readback must recover through a post-acknowledgement Reload: {id}");
                assert_eq!(view.page.header.as_ref().unwrap().stats, count);
                assert_eq!(view.sidebar_playlists[0].subtitle, count);
                assert!(view.catalog_requests.pending.is_empty(), "Recovery does not scan the whole playlist");
                assert!(view.forward_page.as_ref().unwrap().fetched_at.is_none(), "Partial recovery cannot certify all rows for caching");
            }
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_metadata_cannot_make_an_older_page_cacheable() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Explore, cx);
            reply(view, page(1, false), cx);
            let track = view.page.tracks()[0].clone();
            view.account_event(added_row(view, "alpha", &track.id, "added-occurrence", false), Some(window), cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            assert!(metadata.query.target() == CatalogTarget::PlaylistMetadata);
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            let mut fresh = playlist(1, false, "1 track");
            let added = fresh.shelves[0].items[0].track_mut().unwrap();
            added.details.set_video_id = Some("added-occurrence".into());
            deliver(view, metadata, Ok(fresh), cx);
            reply(view, playlist(0, false, "0 tracks"), cx);
            assert_eq!(view.page.header.as_ref().unwrap().stats, "1 track");
            assert_eq!(view.rows.len(), 1, "Readback must retain the acknowledged addition over an older empty page");
            view.navigate(Route::Explore, cx);
            if view.catalog_requests.is_loading(CatalogTarget::Page) {
                reply(view, page(1, false), cx);
            }
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "Replaying fresh totals cannot certify an older response's empty rows for forward reuse");
            reply(view, playlist(1, false, "1 track"), cx);
            assert_eq!(view.rows.len(), 1);
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_reload_cannot_settle_an_edit_acknowledged_after_it_started() -> Result<()> {
    use crate::catalog::Item;

    fn row_ids(items: &[Item]) -> Vec<(&str, &str)> {
        items
            .iter()
            .map(|item| {
                let Item::Track(track) = item else {
                    panic!("Expected a playlist track")
                };
                (
                    track.details.set_video_id.as_deref().unwrap(),
                    track.id.as_str(),
                )
            })
            .collect()
    }

    check_playlist(|view, window, cx| {
        for (a, b) in [(0, 1), (1, 0)] {
            for shared_recording in [false, true] {
                for (new_rows, reflects_move) in [(0, false), (1, false), (2, false), (0, true)] {
                    let id = format!("reload-{a}-{shared_recording}-{new_rows}-{reflects_move}");
                    view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), &id)), cx);
                    let fixture = |count| {
                        let mut page = playlist(count, false, &format!("{count} tracks"));
                        for (item, occurrence) in page.shelves[0].items.iter_mut().zip([a, b]) {
                            let track = item.track_mut().expect("Expected a playlist track");
                            track.details.set_video_id = Some(format!("occurrence-{occurrence}"));
                            if shared_recording {
                                track.id = "00000000000".into();
                            }
                        }
                        page
                    };
                    reply(view, fixture(2), cx);
                    let (page_read, guide_read) = reload_jobs(view, cx);
                    deliver(view, guide_read, Ok(page(0, false)), cx);
                    confirm(view, window, move_before(&id, b, a), cx);
                    let metadata = view.catalog_requests.pending.try_recv().unwrap();
                    assert!(metadata.query.target() == CatalogTarget::PlaylistMetadata);

                    let server = fixture(2 + new_rows);
                    let mut fresh = server.clone();
                    fresh.shelves[0].items.swap(0, 1);
                    // A response issued before the edit is too old even when the rows match.
                    let reload = if reflects_move { fresh.clone() } else { server };
                    deliver(view, page_read, Ok(reload), cx);
                    assert_eq!(
                        row_ids(
                            &view
                                .row_items()
                                .map(|row| row.into_item())
                                .collect::<Vec<_>>()
                        ),
                        row_ids(&fresh.shelves[0].items),
                        "Reload lost the confirmed order or a server row in {id}"
                    );
                    assert!(
                        view.catalog_requests
                            .is_loading(CatalogTarget::PlaylistMetadata),
                        "A pre-edit Reload cannot cancel the post-edit readback"
                    );
                    fresh.header.as_mut().unwrap().thumbnail = Some("synthetic-new-cover".into());
                    deliver(view, metadata, Ok(fresh), cx);
                    assert_eq!(
                        view.page.header.as_ref().unwrap().thumbnail.as_deref(),
                        Some("synthetic-new-cover")
                    );
                }
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn partial_playlist_reload_keeps_queued_addition_readback() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            reply(view, playlist(1, false, "1 track"), cx);
            confirm(view, window, remove_row("alpha", 0), cx);
            let alpha = view.catalog_requests.pending.try_recv().unwrap();
            view.navigate(Route::Browse(BrowseLink::new("VLbeta", "Beta")), cx);
            reply(view, playlist(50, true, "500 tracks"), cx);
            view.account_event(
                added_row(view, "beta", "00000000000", "new-occurrence", true),
                Some(window),
                cx,
            );
            view.reload_current_page(cx);
            let jobs: Vec<_> =
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect();
            for job in jobs {
                let response = if job.query.target() == CatalogTarget::Page {
                    playlist(50, true, "500 tracks")
                } else {
                    page(0, false)
                };
                deliver(view, job, Ok(response), cx);
            }
            assert_eq!(
                view.sync
                    .playlist_refreshes
                    .iter()
                    .map(|refresh| refresh.id.as_str())
                    .collect::<Vec<_>>(),
                ["alpha", "beta"],
                "A partial Reload missing the new occurrence cannot remove Beta's queued readback"
            );
            deliver(view, alpha, Ok(playlist(0, false, "0 tracks")), cx);
            let beta = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&beta.query, Query::PlaylistMetadata(refresh) if refresh.id=="beta"));
            deliver(view, beta, Ok(playlist(50, true, "501 tracks")), cx);
            assert_eq!(view.page.header.as_ref().unwrap().stats, "501 tracks");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn confirmed_playlist_addition_survives_an_older_terminal_continuation() -> Result<()> {
    check_playlist(|view, window, cx| {
        let (sender, commands) = async_channel::bounded(1);
        view.account_commands = sender;
        let first: Vec<_> = (0..50).collect();
        let cases = [
            "details-first",
            "tail-first",
            "fresh-tail",
            "back",
            "back-move",
            "ordered",
            "complete-refresh",
            "removed",
            "stale-inflight",
            "fresh-inflight",
        ];
        for id in cases {
            let back = matches!(id, "back" | "back-move");
            let moved = id == "back-move";
            let ordered = id == "ordered";
            let removed = id == "removed";
            let included = matches!(id, "fresh-tail" | "removed" | "fresh-inflight");
            let inflight = id.ends_with("-inflight");
            let loaded = if back || ordered { 75 } else { 50 };
            let mut expected = PlaylistModel {
                rows: (0..101).collect(),
            };
            view.navigate(Route::Browse(BrowseLink::new(format!("VL{id}"), id)), cx);
            let mut initial = playlist_snapshot(&first, 100, true);
            initial.editable = true;
            reply(view, initial, cx);
            if loaded == 75 {
                view.prefetch_page(50, 50, 0, cx);
                let middle = (50..75).collect::<Vec<_>>();
                reply(view, playlist_snapshot(&middle, 100, true), cx);
            }
            let prefetch = |view: &mut Music, cx: &mut Context<Music>| {
                view.prefetch_page(loaded, loaded, 0, cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&job.query, Query::More { token, .. } if token.token() == "next"));
                job
            };
            let more = inflight.then(|| prefetch(view, cx));
            let ack = submit_playlist_edit(view, id, PlaylistEdit::Add(100), &commands, cx);
            view.account_event(ack, Some(window), cx);
            assert_eq!(
                view.rows.len(),
                loaded,
                "A confirmed tail row has no visible position yet"
            );

            let details = view.catalog_requests.pending.try_recv().unwrap();
            let Query::PlaylistMetadata(refresh) = &details.query else {
                panic!("The acknowledgement must request playlist details");
            };
            let mut new_head = playlist_snapshot(&first, 101, true);
            new_head.continuation = response(&[], Some("new-head-tail"), true).continuation;
            assert!(crate::catalog::playlist_metadata_visible(
                &new_head,
                &refresh.edits.addition_ids(),
                &refresh.edits.removals
            ));
            let mut metadata = Some((details, new_head.clone()));
            if id != "tail-first" && !inflight {
                let (job, result) = metadata.take().unwrap();
                deliver(view, job, Ok(result), cx);
            }

            if id == "complete-refresh" {
                view.revalidate_page(cx);
                expected.acknowledge(PlaylistEdit::Remove(100));
                assert!(matches!(
                    reply(view, playlist_snapshot(&expected.rows, 100, false), cx),
                    Query::Revalidate(_)
                ));
                expected.check_rows(view, id);
                continue;
            }
            if moved {
                let edit = PlaylistEdit::Move {
                    row: 60,
                    before: 55,
                };
                let ack = submit_playlist_edit(view, id, edit, &commands, cx);
                view.account_event(ack, Some(window), cx);
                expected.acknowledge(edit);
                let details = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&details.query, Query::PlaylistMetadata(_)));
                metadata = Some((details, playlist_snapshot(&expected.rows, 101, false)));
            }
            if back {
                view.navigate(Route::Explore, cx);
                reply(view, page(1, false), cx);
                view.go_back(cx);
                assert!(matches!(reply(view, new_head, cx), Query::Revalidate(_)));
                assert_eq!(view.rows.len(), loaded);
            }
            if ordered {
                view.revalidate_page(cx);
                let page = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&page.query, Query::Revalidate(_)));
                let edit = PlaylistEdit::Add(101);
                let ack = submit_playlist_edit(view, id, edit, &commands, cx);
                view.account_event(ack, Some(window), cx);
                expected.acknowledge(edit);
                let details = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&details.query, Query::PlaylistMetadata(_)));
                let new_head = playlist_snapshot(&first, 102, true);
                deliver(view, page, Ok(new_head.clone()), cx);
                deliver(view, details, Ok(new_head), cx);
            }
            if removed {
                expected.acknowledge(PlaylistEdit::Remove(100));
                let ack = submit_playlist_edit(view, id, PlaylistEdit::Remove(100), &commands, cx);
                view.account_event(ack, Some(window), cx);
                let details = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&details.query, Query::PlaylistMetadata(_)));
                metadata = Some((details, playlist_snapshot(&first, 100, true)));
            }

            let more = more.unwrap_or_else(|| prefetch(view, cx));
            let tail: Vec<_> = (loaded..if included { 101 } else { 100 }).collect();
            deliver(view, more, Ok(playlist_snapshot(&tail, 101, false)), cx);
            if inflight {
                assert_eq!(
                    view.sync.page_fetched_at.is_some(),
                    included,
                    "Only a server-confirmed tail can be reused as a fresh collection"
                );
            }
            if let Some((job, result)) = metadata {
                deliver(view, job, Ok(result), cx);
            }
            assert_eq!(
                view.page.header.as_ref().unwrap().stats,
                format!("{} tracks", expected.rows.len()),
                "{id}"
            );
            assert!(view.page.continuation.is_none());
            assert!(
                view.catalog_requests.pending.is_empty(),
                "There is no follow-up read"
            );
            expected.check_rows(view, id);
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn opening_a_playlist_after_save_keeps_the_confirmed_tail() -> Result<()> {
    check_playlist(|view, window, cx| {
        let (sender, commands) = async_channel::bounded(1);
        view.account_commands = sender;
        for destination in ["unopened", "interrupted", "back", "reload", "fresh-tail"] {
            super::navigation::visit_explore(view, cx);
            let route = Route::Browse(BrowseLink::new(format!("VL{destination}"), "Destination"));
            let added =
                submit_playlist_edit(view, destination, PlaylistEdit::Add(100), &commands, cx);
            view.account_event(added, Some(window), cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            let Query::PlaylistMetadata(refresh) = &metadata.query else {
                panic!()
            };
            let first = playlist_snapshot(&[0, 1], 4, true);
            assert!(crate::catalog::playlist_metadata_visible(
                &first,
                &refresh.edits.addition_ids(),
                &refresh.edits.removals
            ));
            let interrupted = (destination == "interrupted").then(|| {
                view.navigate(route.clone(), cx);
                view.catalog_requests.pending.try_recv().unwrap()
            });
            deliver(view, metadata, Ok(first.clone()), cx);
            if let Some(interrupted) = interrupted {
                // Leaving before the destination arrives drops its read; it never
                // reached the screen, so it is opened again rather than reached by Back.
                super::navigation::visit_explore(view, cx);
                deliver(view, interrupted, Ok(first.clone()), cx);
            }
            view.navigate(route, cx);
            assert!(matches!(reply(view, first.clone(), cx), Query::Browse(_)));
            if destination == "back" {
                super::navigation::visit_explore(view, cx);
                view.go_back(cx);
                assert!(matches!(
                    reply(view, first.clone(), cx),
                    Query::Revalidate(_)
                ));
            }
            if destination == "reload" {
                let (page_read, guide_read) = reload_jobs(view, cx);
                deliver(view, page_read, Ok(first), cx);
                deliver(view, guide_read, Ok(guide(destination, "4 tracks")), cx);
            }
            PlaylistModel { rows: vec![0, 1] }.check_rows(view, (destination, "first page"));
            view.prefetch_page(2, 2, 0, cx);
            let tail = if destination == "fresh-tail" {
                &[2, 100][..]
            } else {
                &[2][..]
            };
            assert!(matches!(
                reply(view, playlist_snapshot(tail, 4, false), cx),
                Query::More { .. }
            ));
            PlaylistModel {
                rows: vec![0, 1, 2, 100],
            }
            .check_rows(view, (destination, "terminal page"));
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn retrying_a_failed_like_at_the_same_spot_rates_the_same_song() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (sender, commands) = async_channel::bounded(1);
        ui.update(|view, _, cx| {
            view.account_commands = sender;
            view.navigate(Route::Browse(BrowseLink::new("VLplaylist", "Playlist")), cx);
            let mut songs = page(12, false);
            songs.shelves[0].title.clear();
            reply(view, songs, cx);
        });
        ui.frame().await;
        let like = ui.update(|view, _, _| {
            let second = view.detail_list.state.bounds_for_item(1).unwrap();
            point(px(992.), second.center().y)
        });
        for retry in [false, true] {
            ui.hover(like).await;
            ui.click(like, gpui::MouseButton::Left);
            let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
                panic!("Expected a rating");
            };
            let Mutation::RateSong { track, rating } = &*mutation else {
                panic!("Expected a song rating");
            };
            assert_eq!(track.title, "Song 2", "retry = {retry}");
            assert_eq!(*rating, Rating::Like);
            ui.update(|view, window, cx| {
                view.account_event(
                    account::Event::Applied {
                        session,
                        mutation,
                        result: if retry {
                            Ok(Effect::Changed)
                        } else {
                            Err("Like failed".into())
                        },
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                );
            });
            ui.frame().await;
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn queued_likes_survive_confirmations_and_roll_back_on_rejection() -> Result<()> {
    check_playlist(|view, window, cx| {
        let (sender, commands) = async_channel::bounded(1);
        view.account_commands = sender;
        let track = view.page.tracks()[0].clone();
        let save = |save| Mutation::SongLibrary {
            track: track.clone(),
            save,
        };
        let submitted = || {
            let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
                panic!("Expected a submitted song edit");
            };
            (session, mutation)
        };

        assert!(view.mutate(save(true), cx));
        view.toggle_like(&track, cx);
        assert!(view.is_liked(&track));
        let (_, mutation) = submitted();
        assert!(matches!(
            *mutation,
            Mutation::SongLibrary { save: true, .. }
        ));
        assert!(commands.is_empty());
        confirm(view, window, *mutation, cx);
        let (session, mutation) = submitted();
        assert!(matches!(
            *mutation,
            Mutation::RateSong {
                rating: Rating::Like,
                ..
            }
        ));
        view.account_event(
            account::Event::Applied {
                session,
                mutation,
                result: Err("Like failed".into()),
                session_rejected: false,
            },
            Some(window),
            cx,
        );
        assert!(!view.is_liked(&track), "The rejected Like must be undone");
        assert!(view.error.is_none());
        assert_eq!(
            view.toast.as_ref().map(|t| t.text.as_ref()),
            Some("Like failed")
        );

        view.toggle_like(&track, cx);
        assert!(view.toast.is_none());
        let (_, like) = submitted();
        assert!(view.mutate(save(false), cx));
        view.toggle_like(&track, cx);
        assert!(!view.is_liked(&track));
        confirm(view, window, *like, cx);
        let (_, unsave) = submitted();
        assert!(matches!(*unsave, Mutation::SongLibrary { save: false, .. }));
        assert!(
            !view.is_liked(&track),
            "The most recent click stays visible during Save"
        );
        confirm(view, window, *unsave, cx);
        let (_, unlike) = submitted();
        assert!(matches!(
            *unlike,
            Mutation::RateSong {
                rating: Rating::Indifferent,
                ..
            }
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_guide_replay_ends_with_its_read() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.navigate(Route::Explore, cx);
            reply(view, page(1, false), cx);
            for terminal in ["continuation", "failure", "superseded"] {
                view.request(Query::SidebarPlaylists, cx);
                let initial = view.catalog_requests.pending.try_recv().unwrap();
                assert!(initial.query.target() == CatalogTarget::Sidebar);
                let mut guide = page(0, true);
                guide.shelves[0]
                    .items
                    .push(crate::catalog::Item::Collection(
                        serde_json::from_value(
                            json!({"id":"VLalpha", "title":"Alpha", "subtitle":"3 tracks"}),
                        )
                        .unwrap(),
                    ));
                deliver(view, initial, Ok(guide.clone()), cx);
                view.request(
                    Query::SidebarMore(view.sync.sidebar_continuation.clone().unwrap()),
                    cx,
                );
                let older_guide = view.catalog_requests.pending.try_recv().unwrap();
                view.refresh_playlist_metadata("alpha", Vec::new(), Vec::new(), None, cx);
                let metadata = view.catalog_requests.pending.try_recv().unwrap();
                deliver(view, metadata, Ok(playlist(2, false, "2 tracks")), cx);
                assert_eq!(view.sidebar_playlists[0].subtitle, "2 tracks");
                match terminal {
                    "continuation" => {
                        deliver(view, older_guide, Ok(page(0, false)), cx);
                    }
                    "failure" => {
                        deliver(view, older_guide, Err("Guide read failed".into()), cx);
                    }
                    _ => {
                        view.request(Query::SidebarPlaylists, cx);
                        let newer_guide = view.catalog_requests.pending.try_recv().unwrap();
                        deliver(
                            view,
                            older_guide,
                            Err("Superseded guide failure".into()),
                            cx,
                        );
                        deliver(view, newer_guide, Ok(guide), cx);
                        assert_eq!(
                            view.sidebar_playlists[0].subtitle, "3 tracks",
                            "A new guide read must not inherit the previous read's replay"
                        );
                        continue;
                    }
                }
                view.refresh_playlist_metadata("alpha", Vec::new(), Vec::new(), None, cx);
                let metadata = view.catalog_requests.pending.try_recv().unwrap();
                deliver(view, metadata, Ok(playlist(1, false, "1 track")), cx);
                view.request(Query::SidebarPlaylists, cx);
                let newer_guide = view.catalog_requests.pending.try_recv().unwrap();
                let crate::catalog::Item::Collection(alpha) = &mut guide.shelves[0].items[0] else {
                    panic!()
                };
                std::sync::Arc::make_mut(alpha).subtitle = "1 track".into();
                deliver(view, newer_guide, Ok(guide), cx);
                assert_eq!(
                    view.sidebar_playlists[0].subtitle, "1 track",
                    "A completed {terminal} must not leave an older replay for the next guide read"
                );
            }
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_refreshes_expire_cached_pages_and_cancel_deleted_playlists() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Explore, cx);
            reply(view, page(1, false), cx);
            let video_id = "unloaded001";
            view.account_event(added_row(view, "alpha", video_id, "added-occurrence", false), Some(window), cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&metadata.query, Query::PlaylistMetadata(refresh) if refresh.id=="alpha"), "The held response must belong to Alpha's metadata read");
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "Opening the destination requests its first page");
            let mut fresh = playlist(1, false, "1 track");
            let added = fresh.shelves[0].items[0].track_mut().unwrap();
            added.id = video_id.into();
            added.details.set_video_id = Some("added-occurrence".into());
            let mut stale = fresh.clone();
            stale.header = playlist_header("0 tracks", Some("Fixture owner"));
            reply(view, stale, cx);
            view.navigate(Route::Explore, cx);
            if view.catalog_requests.is_loading(CatalogTarget::Page) {
                reply(view, page(1, false), cx);
            }
            assert!(view.page_cache.iter().any(|entry| matches!(&entry.route, Route::Browse(link) if link.id=="VLalpha")), "The lagging destination must have entered the forward cache");
            deliver(view, metadata, Ok(fresh.clone()), cx);
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            assert!(view.route == Route::Explore && view.pending_navigation.is_some(), "Forward must not reuse the playlist with stale details");
            assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "Verified metadata expires the stale forward visit");
            assert!(matches!(reply(view, fresh.clone(), cx), Query::Browse(_)));
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.page.header.as_ref().unwrap().stats, "1 track");

            view.refresh_playlist_metadata("alpha", Vec::new(), Vec::new(), None, cx);
            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            deliver(view, metadata, Ok(fresh), cx);
            assert!(view.forward_page.as_ref().unwrap().fetched_at.is_none(), "Metadata alone cannot certify the active page's full rows for caching");

            confirm(view, window, Mutation::RemoveFromPlaylist { id: "alpha".into(), entries: vec![PlaylistEntry { video_id: video_id.into(), set_video_id: "added-occurrence".into() }] }, cx);
            let deleted_read = view.catalog_requests.pending.try_recv().unwrap();
            view.refresh_playlist_metadata("beta", Vec::new(), Vec::new(), None, cx);
            view.refresh_playlist_metadata("gamma", Vec::new(), Vec::new(), None, cx);
            confirm(view, window, Mutation::DeletePlaylist { id:"beta".into() }, cx);
            assert_eq!(view.sync.playlist_refreshes.iter().map(|refresh| refresh.id.as_str()).collect::<Vec<_>>(), ["alpha", "gamma"], "Deleting a queued playlist removes only that work");
            assert_eq!(view.catalog_requests.generations[CatalogTarget::PlaylistMetadata as usize].load(Ordering::Relaxed), deleted_read.id);
            confirm(view, window, Mutation::DeletePlaylist { id:"alpha".into() }, cx);
            let next = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .find(|job| matches!(&job.query, Query::PlaylistMetadata(refresh) if refresh.id=="gamma"))
                .expect("Deleting the active playlist must start the next retained read");
            deliver(view, deleted_read, Err("Deleted playlist no longer exists".into()), cx);
            assert!(view.error.is_none(), "A deleted playlist's late read must not put an error on Library");
            let guide_generation = view.catalog_requests.generations[CatalogTarget::Sidebar as usize].load(Ordering::Relaxed);
            deliver(view, next, Ok(playlist(0, false, "0 tracks")), cx);
            assert!(view.sync.playlist_refreshes.is_empty());
            assert!(view.error.is_none());
            assert_eq!(view.catalog_requests.generations[CatalogTarget::Sidebar as usize].load(Ordering::Relaxed), guide_generation, "Finishing content readback must not reload guide membership");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_refreshes_keep_independent_edits_and_scope_failures() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
            reply(view, playlist(3, false, "3 tracks"), cx);
            confirm(view, window, remove_row("alpha", 0), cx);
            let older_alpha = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&older_alpha.query, Query::PlaylistMetadata(refresh) if refresh.id=="alpha"));

            view.navigate(Route::Browse(BrowseLink::new("VLbeta", "Beta")), cx);
            reply(view, playlist(1, false, "1 track"), cx);
            confirm(view, window, remove_row("beta", 0), cx);
            let beta = view.page.clone();
            assert!(view.catalog_requests.pending.is_empty(), "Editing Beta must not cancel Alpha's pending readback");
            assert_eq!(view.sync.playlist_refreshes.len(), 2);
            assert_eq!(view.catalog_requests.generations[CatalogTarget::PlaylistMetadata as usize].load(Ordering::Relaxed), older_alpha.id);

            view.go_back(cx);
            let loaded = view.page.clone();
            reply(view, loaded, cx);
            confirm(view, window, move_before("alpha", 2, 1), cx);
            assert!(view.catalog_requests.pending.is_empty(), "A move coalesces behind the in-flight read");
            view.account_event(added_row(view, "alpha", "00000000001", "new-occurrence", true), Some(window), cx);
            assert!(view.catalog_requests.pending.is_empty(), "An addition coalesces behind the in-flight read");
            confirm(view, window, Mutation::RemoveFromPlaylist { id: "alpha".into(), entries: vec![PlaylistEntry { video_id: "00000000001".into(), set_video_id: "new-occurrence".into() }] }, cx);
            assert!(view.catalog_requests.pending.is_empty());
            deliver(view, older_alpha, Err("Superseded metadata failure".into()), cx);
            let alpha = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&alpha.query, Query::PlaylistMetadata(refresh) if refresh.edits.additions.is_empty() && refresh.edits.removals.contains(&"occurrence-0".into()) && refresh.edits.removals.contains(&"new-occurrence".into()) && refresh.moved && refresh.rows.is_some()), "The single successor retains the removal, move and undone addition");
            assert!(view.error.is_none(), "An obsolete readback cannot publish an error or consume the current refresh");

            confirm(view, window, Mutation::EditPlaylist {
                id:"alpha".into(), title:"Renamed Alpha".into(), description:"New description".into(), privacy:account::Privacy::Public,
            }, cx);
            let collection = serde_json::from_value(json!({"id":"VLalpha", "title":"Renamed Alpha", "subtitle":"Playlist"})).unwrap();
            confirm(view, window, Mutation::CollectionLibrary { collection, save:true }, cx);
            let mut fresh = playlist(3, false, "2 tracks");
            fresh.shelves[0].items.remove(0);
            fresh.shelves[0].items.rotate_right(1);
            deliver(view, alpha, Ok(fresh), cx);
            assert_eq!(view.page.title, "Renamed Alpha");
            assert_eq!(view.page.privacy.as_deref(), Some("PUBLIC"));
            assert_eq!(view.page.header.as_ref().unwrap().collection.saved, Some(true), "Readback owns totals and cover, not a newer save state");
            assert_eq!(view.page.tracks()[0].details.set_video_id.as_deref(), Some("occurrence-2"));
            let requests:Vec<_> = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect();
            assert!(!requests.iter().any(|job| job.query.target()==CatalogTarget::Sidebar), "Content edits patch guide details without reloading membership");
            let beta_job = requests.into_iter()
                .find(|job| matches!(&job.query, Query::PlaylistMetadata(refresh) if refresh.id=="beta"))
                .expect("Finishing Alpha must start Beta's retained refresh");

            view.navigate(Route::Browse(BrowseLink::new("VLbeta", "Beta")), cx);
            reply(view, beta, cx);
            deliver(view, beta_job, Ok(playlist(0, false, "0 tracks")), cx);
            assert!(view.rows.is_empty());
            assert_eq!(view.page.header.as_ref().unwrap().stats, "0 tracks");
            assert!(view.catalog_requests.pending.is_empty(), "The second edited playlist must not trigger a guide read that can roll back the first");
            view.go_back(cx);
            assert_eq!(view.page.header.as_ref().unwrap().stats, "2 tracks", "Back retains the other playlist's verified totals");
            assert_eq!(view.page.title, "Renamed Alpha");
            let loaded = view.page.clone();
            reply(view, loaded, cx);

            view.refresh_playlist_metadata("alpha", Vec::new(), Vec::new(), None, cx);
            let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).find(|job| job.query.target()==CatalogTarget::PlaylistMetadata).unwrap();
            view.error = Some("A newer save failed".into());
            deliver(view, job, Err("Older details refresh failed".into()), cx);
            assert_eq!(view.error.as_deref(), Some("A newer save failed"));
            assert!(view.sync.playlist_metadata_error.is_none());

            view.error = None;
            view.refresh_playlist_metadata("alpha", Vec::new(), Vec::new(), None, cx);
            let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).find(|job| job.query.target()==CatalogTarget::PlaylistMetadata).unwrap();
            deliver(view, job, Err("Details refresh failed".into()), cx);
            assert_eq!(view.error.as_deref(), Some("Details refresh failed"));
            view.reload_current_page(cx);
            assert_eq!(view.error.as_deref(), Some("Details refresh failed"), "Reload retains its warning until the response verifies the edit");
            assert!(view.sync.playlist_metadata_error.is_some());
            reply(view, playlist(2, false, "2 tracks"), cx);
            assert!(view.error.is_none());
            assert!(view.sync.playlist_metadata_error.is_none());
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn refresh_deselects_missing_copies_after_the_last_page() -> Result<()> {
    check_playlist(|view, window, cx| {
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, playlist_snapshot(&[0, 50], 2, false), cx);
        let copies = view.page.tracks();
        for track in &copies {
            view.toggle_selected(track, cx);
        }

        view.revalidate_page(cx);
        reply(view, playlist_snapshot(&[1], 2, true), cx);
        assert_eq!(view.selected_songs, copies);
        view.prefetch_page(1, 1, 0, cx);
        reply(view, playlist_snapshot(&[50], 2, false), cx);
        assert_eq!(view.selected_songs, copies[1..]);

        view.open_overlay(Overlay::Selection, window, cx);
        view.revalidate_page(cx);
        reply(view, playlist_snapshot(&[1], 1, false), cx);
        assert!(view.selected_songs.is_empty());
        assert!(view.overlay.is_none());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_removal_deselects_only_the_removed_copy() -> Result<()> {
    check_playlist(|view, window, cx| {
        let mut songs = playlist_snapshot(&[0, 50], 2, false);
        songs.editable = true;
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, songs, cx);
        let copies = view.page.tracks();
        assert_eq!(copies[0].id, copies[1].id);
        for track in &copies {
            view.toggle_selected(track, cx);
        }

        confirm(view, window, remove_row("beta", 0), cx);
        assert_eq!(view.selected_songs, copies);
        confirm(view, window, remove_row("alpha", 0), cx);
        assert_eq!(view.selected_songs, copies[1..]);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn selected_songs_leave_your_own_playlist_in_one_edit() -> Result<()> {
    check_playlist(|view, window, cx| {
        let (commands, sent) = async_channel::unbounded();
        view.account_commands = commands;
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);
        reply(view, playlist_snapshot(&[0, 1, 50], 3, false), cx);
        let songs = view.page.tracks();
        view.toggle_selected(&songs[0], cx);
        view.toggle_selected(&songs[2], cx);
        assert_eq!(
            view.selection_actions(cx).len(),
            3,
            "Only the playlist's owner can remove songs"
        );

        view.page.editable = true;
        assert_eq!(view.selection_actions(cx).len(), 4);
        view.remove_selection(cx);
        assert!(view.selected_songs.is_empty());
        let account::Command::Apply { mutation, .. } = sent.try_recv().unwrap() else {
            panic!("Expected a playlist edit");
        };
        assert!(sent.is_empty());
        confirm(view, window, *mutation, cx);
        let left = view.page.tracks();
        assert_eq!(left.len(), 1);
        assert!(left[0].same_playlist_entry(&songs[1]));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn revalidating_a_cached_playlist_refreshes_selected_entries_and_sorting_clears_selection()
-> Result<()> {
    check_playlist(|view, window, cx| {
        let (commands, sent) = async_channel::unbounded();
        view.account_commands = commands;
        view.navigate(Route::Browse(BrowseLink::new("VLalpha", "Alpha")), cx);

        // Simulate a disk-cached editable playlist whose tracks lack set_video_id until live data arrives.
        let mut cached = playlist_snapshot(&[0, 1], 2, true);
        cached.editable = true;
        for shelf in &mut cached.shelves {
            for item in &mut shelf.items {
                if let crate::catalog::Item::Track(track) = item {
                    std::sync::Arc::make_mut(track).details.set_video_id = None;
                }
            }
        }
        reply(view, cached, cx);
        let songs = view.page.tracks();
        view.toggle_selected(&songs[0], cx);
        assert_eq!(
            view.selection_actions(cx).len(),
            3,
            "Cached entries without set_video_id cannot yet offer Remove from playlist"
        );

        // Live revalidation (even with continuation remaining) reconciles selected_songs with live set_video_id.
        let mut live = playlist_snapshot(&[0, 1], 2, true);
        live.editable = true;
        view.revalidate_page(cx);
        reply(view, live, cx);
        assert_eq!(view.selected_songs.len(), 1);
        assert!(view.selected_songs[0].details.set_video_id.is_some());
        assert_eq!(view.selection_actions(cx).len(), 4);
        view.remove_selection(cx);
        assert!(view.selected_songs.is_empty());
        assert!(matches!(
            sent.try_recv().unwrap(),
            account::Command::Apply { .. }
        ));

        // Re-sorting the playlist clears any active multi-selection and closes its menu.
        let songs = view.page.tracks();
        view.toggle_selected(&songs[0], cx);
        view.open_overlay(Overlay::Selection, window, cx);
        view.request(Query::Reload(super::session_cursor(view, "sort-alpha")), cx);
        let mut sorted = playlist_snapshot(&[1, 0], 2, true);
        sorted.editable = true;
        reply(view, sorted, cx);
        assert!(view.selected_songs.is_empty());
        assert!(view.overlay.is_none());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn an_open_song_menu_stays_beside_its_song_when_rows_move() -> Result<()> {
    use crate::app::{OverlayPlacement, pages::items::track_menu};

    check_two_page_playlist(|view, window, cx| {
        view.open_item_menu(7, window, cx);
        view.overlay.as_mut().unwrap().placement = Some(OverlayPlacement::MoreButton(
            track_menu(7),
            Default::default(),
        ));
        for (edit, row) in [
            (remove_row("alpha", 2), 6),
            (move_before("alpha", 20, 0), 7),
            (remove_row("alpha", 30), 7),
        ] {
            confirm(view, window, edit, cx);
            assert!(
                view.open_menu_anchor(&track_menu(row)).is_some(),
                "The menu must be beside row {row}"
            );
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_edits_refresh_details_without_replacing_loaded_songs() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            let (sender, commands) = async_channel::bounded(4);
            view.account_commands = sender;
            view.navigate(Route::Browse(BrowseLink::new("VLsynthetic", "Sync validation playlist")), cx);
            let mut initial = page(1, false);
            initial.header = playlist_header("1 track • 2 minutes, 17 seconds", None);
            reply(view, initial.clone(), cx);
            view.sidebar_playlists = vec![
                serde_json::from_value(json!({"id":"VLprefix", "title":"First loaded playlist", "subtitle":"10 tracks"})).unwrap(),
                serde_json::from_value(json!({"id":"VLsynthetic", "title":"Sync validation playlist", "subtitle":"1 track"})).unwrap(),
            ];
            view.sync.sidebar_coverage = crate::app::sync::PageCoverage { first_page_len:1, continued:true };
            view.request(Query::Revalidate(Box::new(Query::SidebarPlaylists)), cx);
            let older_guide = view.catalog_requests.pending.try_recv().unwrap();
            view.revalidate_page(cx);
            let older_page = view.catalog_requests.pending.try_recv().unwrap();
            let track = view.page.tracks()[0].clone();
            let removal = Mutation::RemoveFromPlaylist { id: "synthetic".into(), entries: vec![PlaylistEntry { video_id: track.id, set_video_id: "occurrence-0".into() }] };
            assert!(view.mutate(removal.clone(), cx));
            assert!(matches!(commands.try_recv().unwrap(), account::Command::Apply { .. }));
            confirm(view, window, removal, cx);
            assert!(view.rows.is_empty(), "Confirmed removal immediately removes the row");
            let job = view.catalog_requests.pending.try_recv().expect("Confirmed removal refreshes the playlist details");
            assert!(matches!(&job.query, Query::PlaylistMetadata(refresh) if refresh.id=="synthetic" && refresh.edits.removals==["occurrence-0"]));
            let mut fresh = initial.clone();
            // Keep an old row in this response to prove that metadata publication
            // cannot undo the confirmed edit, even if service reads disagree.
            fresh.header.as_mut().unwrap().stats = "0 tracks".into();
            deliver(view, job, Ok(fresh), cx);
            assert!(view.rows.is_empty());
            assert_eq!(view.page.header.as_ref().unwrap().stats, "0 tracks");
            deliver(view, older_page, Ok(initial), cx);
            assert!(view.rows.is_empty(), "An older page response must keep the confirmed removal");
            assert_eq!(view.page.header.as_ref().unwrap().stats, "0 tracks", "An older page response must keep verified totals");
            let job = older_guide;
            assert!(job.query.target() == CatalogTarget::Sidebar);
            let mut guide = page(0, true);
            guide.shelves[0].items.push(crate::catalog::Item::from(view.sidebar_playlists[0].clone()));
            deliver(view, job, Ok(guide), cx);
            assert_eq!(view.sidebar_playlists[1].subtitle, "0 tracks", "A playlist in the loaded guide tail must update without scanning it again");
            assert!(view.error.is_none());
            assert!(view.catalog_requests.pending.is_empty());

            view.page = page(500, true);
            view.page.header = playlist_header("500 tracks", None);
            view.rebuild_rows();
            // Far enough from the end that scrolling there asks for no next page.
            view.detail_list.state.scroll_to(ListOffset { item_ix:401, offset_in_item:px(8.) });
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            let before = view.detail_list.state.logical_scroll_top();
            assert_eq!(before.item_ix, 401);
            let anchor = view.row_at(400).id().to_owned();
            view.request(Query::Revalidate(Box::new(Query::SidebarPlaylists)), cx);
            let older_guide = view.catalog_requests.pending.try_recv().unwrap();
            confirm(view, window, remove_row("synthetic", 0), cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            let mut fresh = page(50, true);
            fresh.header = playlist_header("499 tracks", None);
            deliver(view, job, Ok(fresh), cx);
            assert_eq!(view.rows.len(), 499, "Refreshing details must retain all loaded songs");
            assert_eq!(view.row_at(399).id(), anchor);
            assert_eq!(view.page.header.as_ref().unwrap().stats, "499 tracks");
            assert!(view.page.continuation.is_some());
            let after = view.detail_list.state.logical_scroll_top();
            assert_eq!(after.item_ix, 400, "The visible occurrence stays in place after removing an earlier row");
            assert_eq!(after.offset_in_item, before.offset_in_item);
            let job = older_guide;
            let mut guide = page(0, false);
            guide.shelves[0].items.push(crate::catalog::Item::Collection(serde_json::from_value(json!({"id":"VLsynthetic", "title":"Sync validation playlist", "subtitle":"500 tracks"})).unwrap()));
            deliver(view, job, Ok(guide), cx);
            assert_eq!(view.sidebar_playlists[0].subtitle, "499 tracks", "A lagging guide reply must keep verified totals");
            cx.notify();
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "playlist-details-after-removal");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; set YT_MUSIC_NATIVE_TESTS=1; synthetic account only"]
fn native_sync_preserves_loaded_pages_and_rolls_back_ratings() -> Result<()> {
    super::run_window_test("Playlist sync", Some(Duration::from_secs(20)), move |cx| {
        let (sender, commands) = async_channel::bounded(64);
        let window = cx.open_window(super::popup(point(px(40.),px(40.)), size(px(1280.),px(700.)), true, Some("Music sync validation")), move |window,cx| cx.new(|cx| {
            let mut view = Music::new(Startup::Guest,None,window,cx);
            super::intercept_guest_requests(&mut view, sender);
            super::isolate_playback(&mut view);
                            view.player = None;
            let session: Session = serde_json::from_value(json!({"cookie":"SAPISID=synthetic","playback_cookie":"# Netscape HTTP Cookie File\n","authuser":"0","delegated_session_id":null,"data_sync_id":"synthetic||","client_version":"test"})).unwrap();
            view.session = auth::shared(Some(session));
            let session = view.session.read().unwrap().clone().unwrap();
            view.account = Some(Connection { session, account:Account { name:"Synthetic account".into(),handle:String::new(),thumbnail:None } });
            view.route = Route::Browse(BrowseLink::new("VLsynthetic","Sync validation playlist"));
            view.page = page(500,true);
            let tail = view.page.shelves[0].items.split_off(50);
            let mut shelf = view.page.shelves[0].clone();
            shelf.items = tail;
            view.page.shelves.push(shelf);
            view.sync.page_coverage = crate::app::sync::PageCoverage { first_page_len: 1, continued: true };
            view.page.title = "Sync validation playlist".into();
            view.rebuild_rows();
            view
        })).unwrap();
        cx.activate(true);
        cx.spawn(async move |cx| {
            window.update(cx,|view,_,cx| {
                view.detail_list.state.scroll_to(ListOffset { item_ix:450, offset_in_item:px(0.) });
                let track = view.page.tracks()[450].clone();
                view.overlay = Some(crate::app::OpenOverlay::new(Overlay::Track { track, index: Some(450), queue_entry: None }));
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(600)).await;
            window.update(cx,|view,window,cx| {
                let revision = view.account_revision;
                let scroll = super::page_top(view);
                view.refresh_remote(cx);
                assert_eq!(view.account_revision,revision,"Refresh is not an account switch");
                let job = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(job.query,Query::Revalidate(_)));
                view.catalog_result(CatalogResult::fixture(job, Ok(page(50,true))), cx);
                assert_eq!(view.rows.len(),500);
                assert!(matches!(view.overlay_kind(),Some(Overlay::Track { index:Some(450),.. })));
                assert_eq!(super::page_top(view), scroll);
                view.overlay = None;
                assert!(view.error.is_none(),"Synthetic fixture error: {:?}",view.error);
                view.navigate(Route::Explore,cx);
                view.go_back(cx);
                assert_eq!(view.rows.len(),500,"Back renders cached rows before a network reply");
                let track = view.page.tracks()[450].clone();
                let rate = Mutation::RateSong { track:track.clone(),rating:Rating::Like };
                assert!(view.mutate(rate.clone(),cx));
                assert!(view.is_liked(&track),"Rating must change before a reply");
                assert!(matches!(commands.try_recv().unwrap(),account::Command::Apply { .. }));
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session, mutation:Box::new(rate),result:Err("Synthetic save failure".into()),session_rejected:false }, Some(window), cx);
                assert!(!view.is_liked(&track));
                assert_eq!(view.toast.as_ref().map(|toast| toast.text.as_ref()),Some("Synthetic save failure"));
                assert_eq!(view.rows.len(),500);
                let other = view.page.tracks()[453].clone();
                view.toggle_like(&other,cx);
                view.toggle_like(&other,cx);
                assert!(!view.is_liked(&other),"A second click before YouTube replies unlikes the song at once");
                view.toggle_like(&other,cx);
                assert!(view.is_liked(&other),"A third click likes it again");
                assert_eq!(view.pending_mutations[&other.id].len(),1,"Only the newest rating waits to be sent");
                let Ok(account::Command::Apply { mutation:first, .. }) = commands.try_recv() else { panic!("The first click is sent at once") };
                assert!(commands.try_recv().is_err(),"Later clicks wait for the first reply");
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:first,result:Ok(Effect::Changed),session_rejected:false },Some(window),cx);
                assert!(view.is_liked(&other),"Confirming the first click keeps the newest rating on screen");
                let Ok(account::Command::Apply { mutation:newest, .. }) = commands.try_recv() else { panic!("The newest rating is sent after the first reply") };
                assert!(matches!(*newest,Mutation::RateSong { rating:Rating::Like,.. }));
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:newest,result:Ok(Effect::Changed),session_rejected:false },Some(window),cx);
                assert!(view.is_liked(&other) && view.pending_mutations.is_empty() && commands.is_empty());
                for _ in 0..2 {
                    let shown = view.page.tracks()[454].clone();
                    view.toggle_like(&shown,cx);
                }
                for _ in 0..2 {
                    let Ok(account::Command::Apply { mutation, .. }) = commands.try_recv() else { panic!("Each rating is sent") };
                    let session = view.account.as_ref().unwrap().session.clone();
                    view.account_event(account::Event::Applied { session,mutation,result:Err("Synthetic save failure".into()),session_rejected:false },Some(window),cx);
                }
                assert!(!view.is_liked(&view.page.tracks()[454]),"A like and its removal both failed, so the song is as unrated as before");
                let disliked = view.page.tracks()[451].clone();
                view.ratings.insert(disliked.id.clone(),Rating::Dislike);
                view.library.queue.replace(vec![track.clone(),disliked,view.page.tracks()[452].clone()],0);
                view.active_id = Some(77);
                view.playback = crate::app::Playback::Loaded { paused:false,buffering:false };
                assert!(view.mutate(Mutation::RateSong { track:track.clone(),rating:Rating::Dislike },cx));
                assert_eq!(view.library.queue.index,Some(2),"Disliking the current song skips it and other disliked songs");
                while commands.try_recv().is_ok() {}
                view.error = None;
                let saved = view.page.tracks()[455].clone();
                view.autoplay_tracks.push_back(saved.clone());
                let mut related = page(0,false);
                related.shelves[0].items.push(crate::catalog::Item::from(saved.clone()));
                view.show_related("MPTRt_related",related,cx);
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:Box::new(Mutation::SongLibrary { track:saved,save:true }),result:Ok(Effect::Changed),session_rejected:false },Some(window),cx);
                assert_eq!(view.autoplay_tracks[0].details.in_library,Some(true),"An autoplay song's menu offers to remove what it just saved");
                assert_eq!(view.player_page.related_shelves_mut()[0].items[0].track().unwrap().details.in_library,Some(true),"So does one in Related");
                view.autoplay_tracks.clear();
                let add = Mutation::AddToPlaylist { id:"VLsynthetic".into(),tracks:crate::library::shared_tracks([track.clone()]),duplicates:false };
                assert!(view.mutate(add.clone(),cx));
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:Box::new(add),result:Ok(Effect::AlreadyAdded),session_rejected:false },Some(window),cx);
                assert!(view.overlay.is_none());
                assert!(view.toast.as_ref().is_some_and(|toast| toast.text == "This track is already in the playlist" && toast.action.is_some()));
                while view.catalog_requests.pending.try_recv().is_ok() {}
                view.request(Query::SidebarPlaylists,cx);
                let first = view.catalog_requests.pending.try_recv().unwrap();
                let mut choices = page(0,true);
                choices.shelves[0].items.push(crate::catalog::Item::Collection(serde_json::from_value(json!({"id":"VLfirst","title":"First playlist","subtitle":"Playlist"})).unwrap()));
                view.catalog_result(CatalogResult::fixture(first, Ok(choices)), cx);
                let token = view.sync.sidebar_continuation.clone().expect("Sidebar retains continuation");
                view.request(Query::SidebarMore(token),cx);
                let more = view.catalog_requests.pending.try_recv().unwrap();
                let mut choices = page(0,false);
                choices.shelves[0].items.push(crate::catalog::Item::Collection(serde_json::from_value(json!({"id":"VLsecond","title":"Second playlist","subtitle":"Playlist"})).unwrap()));
                view.catalog_result(CatalogResult::fixture(more, Ok(choices)), cx);
                assert_eq!(view.sidebar_playlists.len(),2);
                assert!(view.sync.sidebar_continuation.is_none());
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:Box::new(Mutation::CreatePlaylist { title:"New playlist".into(),description:String::new(),privacy:account::Privacy::Private,initial_video_ids:Vec::new() }),result:Ok(Effect::CreatedPlaylist { id:"created".into(), page:Some(Box::default()) }),session_rejected:false },Some(window),cx);
                assert!(std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).any(|job| job.query.target()==CatalogTarget::Sidebar),"Creating a playlist reloads sidebar membership");
                let session = view.account.as_ref().unwrap().session.clone();
                view.account_event(account::Event::Applied { session,mutation:Box::new(Mutation::DeletePlaylist { id:"first".into() }),result:Ok(Effect::Changed),session_rejected:false },Some(window),cx);
                assert!(!view.sidebar_playlists.iter().any(|playlist| playlist.id=="VLfirst"));
                assert!(std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).any(|job| job.query.target()==CatalogTarget::Sidebar),"Deleting a playlist reloads sidebar membership");
                view.go_back(cx);
                assert_eq!(view.rows.len(),500);
                view.navigate(Route::Browse(BrowseLink::new("VLtarget","Target playlist")),cx);
                view.library.queue = Default::default();
                let ack = added_row(view, "target", &track.id, "new-occurrence", false);
                view.account_event(ack, Some(window), cx);
                assert_eq!(view.rows.len(),500,"The loaded page stays on screen until the destination arrives");
                let job = super::navigation::take_page_request(view);
                view.catalog_result(CatalogResult::fixture(job, Ok(page(0,false))), cx);
                assert_eq!(view.rows.len(),1,"An older page reply must carry the acknowledged addition into the destination");
                assert_eq!(view.page.tracks()[0].details.set_video_id.as_deref(),Some("new-occurrence"));
                view.go_back(cx);
                assert_eq!(view.rows.len(),500);
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(600)).await;
            window.update(cx,|view,_,cx| {
                view.overlay = None;
                view.library.queue = Default::default();
                view.navigate(Route::Liked,cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect::<Vec<_>>().into_iter().find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Songs",(0..50).collect())],Some("page-2"),true))), cx);
                view.error = Some("Synthetic playback failure".into());
                view.prefetch_page(50,50,12,cx);
                let job = view.catalog_requests.pending.try_recv().expect("A playback failure must not block page continuation");
                assert!(matches!(job.query,Query::More { .. }));
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Songs",(50..500).collect())],Some("page-11"),true))), cx);
                view.prefetch_page(500,500,12,cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                view.catalog_result(CatalogResult::fixture(job, Err("Synthetic page failure".into())), cx);
                view.error = Some("Another playback failure".into());
                assert!(view.mutate(Mutation::RateSong { track:view.page.tracks()[0].clone(), rating:Rating::Like },cx));
                assert_eq!(view.error,view.sync.page_error,"An accepted edit must leave the page failure and its retry path visible");
                view.prefetch_page(500,500,12,cx);
                assert!(view.catalog_requests.pending.try_recv().is_err(),"Page errors block automatic retry even if playback replaces the banner");
                view.detail_list.state.scroll_to(ListOffset { item_ix:450, offset_in_item:px(0.) });
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            window.update(cx,|view,window,cx| {
                window.focus(&view.focus,cx);
                let track = view.page.tracks()[450].clone();
                view.overlay = Some(crate::app::OpenOverlay::new(Overlay::Track { track,index:Some(450),queue_entry:None }));
                // The keyboard ignores refresh while a menu is open; the reload
                // method also supports keeping an already-open menu anchored.
                view.reload_current_page(cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect::<Vec<_>>().into_iter().find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                let mut first = vec![900];
                first.extend((0..49).rev());
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Songs",first)],Some("fresh-page-2"),true))), cx);
                assert_eq!(view.rows.len(),50,"Ctrl R replaces stale loaded pages");
                assert!(view.sync.page_error.is_none(),"Reload retries the page error");
                let job = view.catalog_requests.pending.try_recv().expect("Reload follows the fresh continuation to find the visible occurrence");
                assert!(matches!(job.query,Query::More { ref token,.. } if token.token()=="fresh-page-2"));
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Songs",(50..500).rev().collect())],Some("fresh-tail"),true))), cx);
                assert_eq!(view.row_at(0).id(),format!("{:011}",900));
                assert!(matches!(view.overlay_kind(),Some(Overlay::Track { index:Some(99),.. })),"Menu follows the occurrence after the server reorder");
                assert!(view.sync.page_reload.is_none());
                view.overlay = None;
                assert_eq!(super::page_top(view),(99,px(0.)),"Scroll follows occurrence 450 into row 99");
                let event = KeyDownEvent { keystroke:Keystroke { key:"r".into(),modifiers:Modifiers { control:true,..Default::default() },..Default::default() },is_held:false,prefer_character_input:false };
                view.key_down(&event,window,cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect::<Vec<_>>().into_iter().find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                let mut fresh = response(&[("Songs",(50..500).rev().collect())],None,true);
                fresh.shelves[0].items.insert(0,view.row_at(0).into_item());
                view.catalog_result(CatalogResult::fixture(job, Ok(fresh)), cx);
                assert_eq!(view.rows.len(),451);
                assert_eq!(view.row_at(50).id(),format!("{:011}",450));
                assert!(view.page.continuation.is_none());
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            window.update(cx,|view,_,cx| {
                view.route = Route::Browse(BrowseLink::new("VLsynthetic","Collection anchor"));
                view.page = response(&[("Songs",(0..500).collect())],Some("tail"),true);
                view.page.header = crate::catalog::parse_page(&json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Collection anchor"}}},"contents":[]}),"Collection anchor").unwrap().header;
                view.page.title = "Collection anchor".into();
                view.sync.page_coverage = crate::app::sync::PageCoverage { first_page_len:1,continued:false };
                view.rebuild_rows();
                view.detail_list.state.scroll_to(ListOffset { item_ix:401,offset_in_item:px(8.) });
                let track = view.page.tracks()[400].clone();
                view.overlay = Some(crate::app::OpenOverlay::new(Overlay::Track { track,index:Some(400),queue_entry:None }));
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let expected_collection_top = window.update(cx,|view,_,cx| {
                let before = view.detail_list.state.logical_scroll_top();
                assert_eq!(before.item_ix,401);
                let mut fresh = response(&[("Songs",(0..500).rev().collect())],None,true);
                fresh.header = view.page.header.clone();
                fresh.title = "Collection anchor".into();
                view.revalidate_page(cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect::<Vec<_>>().into_iter().find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(fresh)), cx);
                let after = view.detail_list.state.logical_scroll_top();
                assert_eq!(after.item_ix,100,"Collection scroll follows occurrence 400 into row 99, after its heading");
                assert_eq!(after.offset_in_item,before.offset_in_item);
                assert!(matches!(view.overlay_kind(),Some(Overlay::Track { index:Some(99),.. })));
                (after.item_ix,after.offset_in_item)
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            window.update(cx,|view,_,_| {
                let top = view.detail_list.state.logical_scroll_top();
                assert_eq!((top.item_ix,top.offset_in_item),expected_collection_top,"The rendered collection must preserve the anchor");
            }).unwrap();
            window.update(cx,|view,_,cx| {
                view.overlay = None;
                view.request(Query::SidebarPlaylists,cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                let mut choices = page(0,true);
                choices.shelves[0].items.push(crate::catalog::Item::Collection(serde_json::from_value(json!({"id":"VLretry","title":"Retry playlist","subtitle":"Playlist"})).unwrap()));
                view.catalog_result(CatalogResult::fixture(job, Ok(choices)), cx);
                let token = view.sync.sidebar_continuation.clone().unwrap();
                view.request(Query::SidebarMore(token),cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                view.catalog_result(CatalogResult::fixture(job, Err("Synthetic sidebar failure".into())), cx);
                view.error = None;
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            cx.background_executor().timer(Duration::from_millis(800)).await;
            window.update(cx,|view,_,cx| {
                assert!(view.catalog_requests.pending.try_recv().is_err(),"Rendering near the sidebar end must not retry a failed continuation");
                assert_eq!(view.sidebar_error.as_deref(),Some("Synthetic sidebar failure"));
                view.request(Query::SidebarPlaylists,cx);
                let job = view.catalog_requests.pending.try_recv().expect("Explicit sidebar Retry remains available");
                view.catalog_result(CatalogResult::fixture(job, Ok(page(0,false))), cx);
                assert!(view.sidebar_error.is_none());
                view.route = Route::Home;
                view.overlay = None;
                view.player_open = false;
                view.library.queue = Default::default();
                view.page = page(4,false);
                let shelf = view.page.shelves[0].clone();
                view.page.shelves = (0..8).map(|index| {
                    let mut shelf = shelf.clone();
                    shelf.title = format!("Home shelf {index}");
                    shelf
                }).collect();
                view.rebuild_rows();
                view.detail_list.state.reset(9);
                view.detail_list.state.scroll_to(ListOffset { item_ix:4,offset_in_item:px(0.) });
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let expected = window.update(cx,|view,_,cx| {
                let before = view.detail_list.state.logical_scroll_top();
                let before = (before.item_ix,before.offset_in_item);
                assert!(before.0 >= 3,"The Home fixture must be scrolled before refresh");
                let visible_title = view.page.shelves[before.0-1].title.clone();
                let mut fresh = view.page.clone();
                fresh.shelves.reverse();
                view.request(Query::Revalidate(Box::new(Query::Home)),cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect::<Vec<_>>().into_iter().find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(fresh)), cx);
                let after = view.detail_list.state.logical_scroll_top();
                assert_eq!(view.page.shelves[after.item_ix-1].title,visible_title,"Home follows the visible shelf after the server reorders it");
                assert_eq!(after.offset_in_item,before.1);
                let expected = (after.item_ix,after.offset_in_item);
                let track = view.page.tracks()[0].clone();
                view.patch_confirmed(&Mutation::RateSong { track,rating:Rating::Like },cx);
                let after = view.detail_list.state.logical_scroll_top();
                assert_eq!((after.item_ix,after.offset_in_item),expected,"A save acknowledgement must keep the visible shelf");
                expected
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(300)).await;
            window.update(cx,|view,_,_| {
                let after = view.detail_list.state.logical_scroll_top();
                assert_eq!((after.item_ix,after.offset_in_item),expected,"The next frame must preserve Home's scroll position");
            }).unwrap();
            window.update(cx,|view,_,cx| {
                view.navigate(Route::Recent,cx);
                let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).find(|job| job.query.target()==CatalogTarget::Page).unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Today",vec![0]),("Yesterday",vec![1])],Some("older"),false))), cx);
                view.request(Query::More { token:view.page.continuation.clone().unwrap(), search:None },cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Yesterday",vec![2,5]),("Last week",vec![3])],Some("oldest"),false))), cx);
                let headings = view.list_rows.iter().filter_map(|row| match row { crate::app::ListRow::Heading(index)=>Some(view.page.shelves[*index].title.as_str()),_=>None }).collect::<Vec<_>>();
                assert_eq!(headings,["Today","Yesterday","Last week"],"A continued day gets one heading");
                view.detail_list.state.scroll_to(ListOffset { item_ix:3,offset_in_item:px(0.) });
                view.revalidate_page(cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                view.catalog_result(CatalogResult::fixture(job, Ok(response(&[("Today",vec![2,0]),("Yesterday",vec![4])],Some("fresh"),false))), cx);
                let display = view.list_rows.iter().map(|row| match row {
                    crate::app::ListRow::Heading(index)=>view.page.shelves[*index].title.clone(),
                    crate::app::ListRow::Item(index)=>view.row_at(*index).id().to_owned(),
                    _=>panic!("Unexpected History row")
                }).collect::<Vec<_>>();
                assert_eq!(display,vec!["Today".into(),format!("{:011}",2),format!("{:011}",0),"Yesterday".into(),format!("{:011}",4),format!("{:011}",5),"Last week".into(),format!("{:011}",3)]);
                assert_eq!(view.detail_list.state.item_count(),8);
                view.page.title = "History".into();
                view.detail_list.state.scroll_to(ListOffset::default());
                cx.notify();
            }).unwrap();
            cx.background_executor().timer(Duration::from_millis(400)).await;
            window.update(cx,|_,window,_| { super::render::capture(window,"history-day-groups"); }).unwrap();
        })
    })
}
