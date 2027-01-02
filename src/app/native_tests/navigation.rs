//! Cached navigation with intercepted catalog reads and synthetic account state only.
use super::account::{connection, session};
use super::render::wait_for_presented_frame;
use crate::{
    account::{self, Effect, Mutation, PlaylistEntry, Section},
    app::{
        CatalogRequests, CatalogResult, CatalogTarget, Destination, Music, Overlay,
        PendingNavigation, Query, Route, Search, Startup,
    },
    catalog::{BrowseLink, Continuation, LibraryFilters, Page, Rating, SortChoice},
    page_cache::CacheKey,
    search::{SearchFilter, SearchScope},
    track_state,
};
use anyhow::Result;
use gpui::Focusable;
use gpui::{AppContext, Context, Window, point, px, size};
use std::{
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

pub(super) fn reply(view: &mut Music, page: Page, cx: &mut Context<Music>) -> Query {
    let job = take_page_request(view);
    deliver_page(view, job, Ok(page), cx)
}

pub(super) fn take_page_request(view: &Music) -> super::super::Job {
    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
        .find(|job| job.query.target() == CatalogTarget::Page)
        .expect("Expected a page request")
}

pub(super) fn deliver_page(
    view: &mut Music,
    job: super::super::Job,
    result: Result<Page, String>,
    cx: &mut Context<Music>,
) -> Query {
    let query = job.query.clone();
    view.catalog_result(CatalogResult::fixture(job, result), cx);
    query
}

fn reply_playlist_metadata(view: &mut Music, job: super::super::Job, cx: &mut Context<Music>) {
    assert!(job.query.target() == CatalogTarget::PlaylistMetadata);
    let mut page = view.page.clone();
    page.header = crate::catalog::parse_page(
        &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
            "title":{"simpleText":"Destination"},
            "secondSubtitle":{"simpleText":"100 tracks"}
        }},"contents":[]}),
        "Playlist",
    )
    .unwrap()
    .header;
    deliver_page(view, job, Ok(page), cx);
}

pub(super) fn confirm(
    view: &mut Music,
    window: &mut Window,
    mutation: Mutation,
    cx: &mut Context<Music>,
) {
    view.account_event(
        account::Event::Applied {
            session: view.account.as_ref().unwrap().session.clone(),
            mutation: Box::new(mutation),
            result: Ok(Effect::Changed),
            session_rejected: false,
        },
        Some(window),
        cx,
    );
}

fn page(title: &str, token: &str) -> Page {
    let mut page =
        crate::app::sync::tests::response(&[("Songs", (0..100).collect())], Some(token), true);
    page.title = title.into();
    page
}

fn check_cache(check: fn(&mut Music, &mut Window, &mut Context<Music>)) -> Result<()> {
    check_cache_window(async move |mut ui| {
        ui.update(check);
    })
}

pub(super) fn check_cache_window(
    check: impl AsyncFnOnce(super::NativeWindow<'_>) + 'static,
) -> Result<()> {
    super::run_window_test("Cache regression check", None, move |cx| {
        let window = navigation_window(cx, |view, cx| {
            view.account = Some(connection(session("cache-regression")));
            view.clear_account_state(cx);
            view.navigate(Route::Explore, cx);
            reply(view, page("Explore", "explore-tail"), cx);
        });
        cx.spawn(async move |cx| {
            wait_for_presented_frame(window, cx).await;
            check(super::NativeWindow { window, cx }).await;
            wait_for_presented_frame(window, cx).await;
        })
    })
}

fn navigation_window(
    cx: &mut gpui::App,
    prepare: fn(&mut Music, &mut Context<Music>),
) -> gpui::WindowHandle<Music> {
    let window = cx
        .open_window(
            super::popup(
                point(px(40.), px(40.)),
                size(px(1280.), px(800.)),
                true,
                None,
            ),
            |window, cx| {
                cx.new(|cx| {
                    let mut view = Music::new(Startup::Guest, None, window, cx);
                    view.account_commands.close();
                    view.account_worker.take().unwrap().finish().unwrap();
                    for target in CatalogTarget::ALL {
                        view.catalog_requests.cancel(target);
                    }
                    view.catalog_requests = CatalogRequests::new();
                    for generation in view.catalog_requests.generations.iter() {
                        generation.store(1000, Ordering::Relaxed);
                    }
                    view.track_state = track_state::Worker::new();
                    view.player = None;
                    view.video = None;
                    view.media_controls = None;
                    view.store = None;
                    view.library.volume = 0.;
                    prepare(&mut view, cx);
                    view
                })
            },
        )
        .unwrap();
    cx.activate(true);
    window
}

fn prefetch_songs(
    view: &mut Music,
    rows: impl Iterator<Item = usize>,
    tail: Option<&str>,
    editable: bool,
    cx: &mut Context<Music>,
) -> Query {
    let loaded = view.rows.len();
    view.prefetch_page(loaded, loaded, 0, cx);
    reply(
        view,
        crate::app::sync::tests::response(&[("Songs", rows.collect())], tail, editable),
        cx,
    )
}

fn reply_if_loading(view: &mut Music, title: &str, tail: &str, cx: &mut Context<Music>) {
    if view.catalog_requests.is_loading(CatalogTarget::Page) {
        reply(view, page(title, tail), cx);
    }
}

pub(super) fn visit_explore(view: &mut Music, cx: &mut Context<Music>) {
    view.navigate(Route::Explore, cx);
    reply_if_loading(view, "Explore", "explore-tail", cx);
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_add_does_not_copy_a_saved_song_from_an_invalidated_page() -> Result<()> {
    check_cache_window(async |mut ui| {
        let track = ui.update(|view, window, cx| {
            view.navigate(
                Route::Search(Search {
                    query: "song to save".into(),
                    filter: SearchFilter::Songs,
                    scope: SearchScope::Catalog,
                    params: None,
                }),
                cx,
            );
            let mut unsaved = page("Unsaved song", "search-tail");
            let track = unsaved.shelves[0].items[0].track_mut().unwrap();
            track.details.in_library = Some(false);
            let mut track = track.clone();
            reply(view, unsaved, cx);
            view.navigate(
                Route::Browse(BrowseLink::new("VLdestination", "Destination")),
                cx,
            );
            reply(
                view,
                crate::app::sync::tests::response(&[("Songs", (100..200).collect())], None, true),
                cx,
            );
            confirm(
                view,
                window,
                Mutation::SongLibrary {
                    track: track.clone(),
                    save: true,
                },
                cx,
            );
            view.back.clear();
            track.details.in_library = Some(true);
            view.account_event(
                account::Event::Applied {
                    session: view.account.as_ref().unwrap().session.clone(),
                    mutation: Box::new(Mutation::AddToPlaylist {
                        id: "destination".into(),
                        tracks: crate::library::shared_tracks([track.clone()]),
                        duplicates: false,
                    }),
                    result: Ok(Effect::PlaylistAdded {
                        additions: vec![super::sync::with_occurrence(
                            track.clone(),
                            "added-occurrence",
                        )],
                        toast: None,
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert!(
                view.page
                    .tracks()
                    .iter()
                    .all(|item| item.id != track.id || item.details.in_library == Some(true)),
                "Adding a song must not resurrect the cached pre-save library state"
            );
            assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
            assert!(view.page.tracks().iter().any(|item| item.id == track.id));

            let metadata = view.catalog_requests.pending.try_recv().unwrap();
            reply_playlist_metadata(view, metadata, cx);

            track
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
                super::render::capture(window, "playlist-added-from-submission");
                assert!(
                    view.page.tracks().iter().any(|item| item.id == track.id),
                    "The added song must remain in the presented destination"
                );

                view.navigate(Route::Explore, cx);
                reply(view, page("Explore", "explore-tail"), cx);
                view.account_event(
                    account::Event::Applied {
                        session: view.account.as_ref().unwrap().session.clone(),
                        mutation: Box::new(Mutation::AddToPlaylist {
                            id: "destination".into(),
                            tracks: crate::library::shared_tracks([track.clone()]),
                            duplicates: false,
                        }),
                        result: Ok(Effect::PlaylistAdded {
                            additions: vec![super::sync::with_occurrence(track.clone(), "inactive-occurrence")],
                            toast: None,
                        }),
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                );
                let requests:Vec<_> = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect();
                assert!(!requests.iter().any(|job| job.query.target()==CatalogTarget::Page), "An inactive destination needs no page read");
                assert!(requests.iter().any(|job| matches!(&job.query, Query::PlaylistMetadata(refresh) if refresh.id=="destination")), "Its guide details still refresh");
                view.navigate(
                    Route::Browse(BrowseLink::new("VLdestination", "Destination")),
                    cx,
                );
                assert!(
                    view.page_loading(),
                    "The inactive destination must fail the forward generation check"
                );
                assert!(matches!(
                    reply(view, page("Updated destination", "new-tail"), cx),
                    Query::Browse(_)
                ));
            });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn stale_forward_revisit_replaces_loaded_tail_and_continuation() -> Result<()> {
    check_cache(|view, _, cx| {
        let route = Route::Browse(BrowseLink::new("VLexpired", "Expired playlist"));
        view.navigate(route.clone(), cx);
        reply(view, page("Playlist", "first-tail"), cx);
        prefetch_songs(view, 100..200, Some("old-tail"), true, cx);
        assert_eq!(view.rows.len(), 200);
        view.forward_page.as_mut().unwrap().fetched_at = Some(
            Instant::now()
                .checked_sub(Duration::from_secs(181))
                .unwrap(),
        );
        view.navigate(Route::Explore, cx);
        view.navigate(route, cx);
        assert_eq!(
            view.rows.len(),
            200,
            "The expired page is visible until its refresh arrives"
        );
        reply(view, page("Refreshed playlist", "fresh-tail"), cx);
        assert_eq!(
            view.rows.len(),
            100,
            "Forward refresh must discard loaded tails outside the fresh response"
        );
        assert_eq!(
            view.page.continuation.as_ref().unwrap().token(),
            "fresh-tail"
        );
        assert!(!view.sync.page_coverage.continued);
        prefetch_songs(
            view,
            (100..200).filter(|index| *index != 149),
            None,
            true,
            cx,
        );
        assert_eq!(view.rows.len(), 199);
        assert!(
            view.page
                .tracks()
                .iter()
                .all(|track| track.id != format!("{:011}", 149))
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn explore_pages_keep_their_titled_shelves() -> Result<()> {
    check_cache(|view, _, cx| {
        use crate::app::ListRow;
        use crate::app::sync::tests::response;
        let sections = response(
            &[
                ("Video charts", (0..4).collect()),
                ("Top songs", (4..8).collect()),
                ("", (8..10).collect()),
            ],
            None,
            false,
        );
        view.navigate(
            Route::Browse(BrowseLink::new("FEmusic_charts", "Charts")),
            cx,
        );
        reply(view, sections, cx);
        assert!(
            matches!(
                view.list_rows.as_slice(),
                [
                    ListRow::Shelf(0),
                    ListRow::Shelf(1),
                    ListRow::Item(8),
                    ListRow::Item(9)
                ]
            ),
            "Titled shelves show as sections and an untitled one as plain rows"
        );
        view.navigate(Route::Browse(BrowseLink::new("FEmusic_more", "More")), cx);
        reply(view, page("More", "more-tail"), cx);
        assert!(
            !view.grouped_rows(),
            "A single shelf keeps the plain list or grid"
        );
        let token = view.page.continuation.clone().unwrap();
        view.request(
            Query::More {
                token,
                search: None,
            },
            cx,
        );
        reply(
            view,
            response(&[("Albums", (100..104).collect())], None, false),
            cx,
        );
        assert!(
            matches!(
                view.list_rows.as_slice(),
                [ListRow::Shelf(0), ListRow::Shelf(1)]
            ),
            "A continuation that adds a second titled shelf regroups the whole page"
        );
        assert_eq!(
            view.detail_list.state.item_count(),
            view.list_rows.len(),
            "The section list must hold every regrouped row"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn history_buttons_restore_visited_pages() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let navigate = |direction, window: gpui::WindowHandle<Music>, cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                let position = point(px(640.), px(400.));
                let button = gpui::MouseButton::Navigate(direction);
                window.dispatch_event(
                    gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .unwrap();
        };
        let playlist = Route::Browse(BrowseLink::new("VLback", "Back target"));
        ui.update(|view, _, cx| {
            view.navigate(playlist.clone(), cx);
            reply(view, page("Back target", "back-tail"), cx);
            prefetch_songs(view, 100..200, Some("loaded-tail"), true, cx);
        });
        ui.frame().await;
        navigate(gpui::NavigationDirection::Back, window, ui.cx);
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(matches!(view.route, Route::Explore));
            confirm(
                view,
                window,
                Mutation::RemoveFromPlaylist {
                    id: "back".into(),
                    entries: vec![PlaylistEntry {
                        video_id: format!("{:011}", 149),
                        set_video_id: "occurrence-149".into(),
                    }],
                },
                cx,
            );
        });
        ui.update(|view, _, cx| {
            view.overlay = Some(crate::app::OpenOverlay::new(crate::app::Overlay::Help));
            cx.notify();
        });
        ui.frame().await;
        navigate(gpui::NavigationDirection::Forward, window, ui.cx);
        ui.update(|view, _, cx| {
            assert!(
                matches!(view.route, Route::Explore),
                "The dialog blocks mouse Forward"
            );
            view.overlay = None;
            cx.notify();
        });
        ui.frame().await;
        navigate(gpui::NavigationDirection::Forward, window, ui.cx);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.route == playlist, "Mouse Forward restores the visit");
            assert_eq!(
                view.rows.len(),
                199,
                "Forward keeps the loaded tail with confirmed edits"
            );
            assert_eq!(
                view.page.continuation.as_ref().unwrap().token(),
                "loaded-tail"
            );
            assert!(
                view.page
                    .tracks()
                    .iter()
                    .all(|track| track.id != format!("{:011}", 149))
            );
        });

        ui.key("alt-left").await;
        ui.update(|view, _, _| assert!(matches!(view.route, Route::Explore)));
        ui.key("alt-right").await;
        ui.update(|view, _, _| assert!(view.route == playlist));

        ui.key("alt-left").await;
        ui.update(|view, _, cx| {
            view.navigate(Route::Library(Section::Songs), cx);
            reply(view, page("Songs", "songs-tail"), cx);
        });
        ui.key("alt-right").await;
        ui.update(|view, _, _| {
            assert!(matches!(view.route, Route::Library(Section::Songs)));
        });
    })
}

/// As on the web, a song menu leaves the page live: a press outside closes it and still
/// reaches what it landed on, and mouse Back closes it and goes back, wherever the pointer
/// is. Only the wheel stays with the menu.
#[test]
#[ignore = "requires an isolated native window"]
fn a_press_outside_a_song_menu_closes_it_and_still_acts() -> Result<()> {
    use crate::app::{ListRow, Overlay};
    use gpui::{MouseButton, NavigationDirection, PlatformInput, ScrollDelta, ScrollEvent};

    check_cache_window(async |mut ui| {
        let album = Route::Browse(BrowseLink::new("MPREboutside", "Album"));
        ui.update(|view, window, cx| {
            view.account = None;
            let mut page = crate::app::sync::tests::page(30, false);
            page.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Album"}}},"contents":[]}),
                "Album",
            )
            .unwrap()
            .header;
            view.navigate_with_page(album.clone(), Some(page), cx);
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        // Each row's number, which plays it, and a spot on its title.
        let rows = ui.update(|view, window, _| {
            (0..3)
                .map(|index| {
                    let item = view
                        .list_rows
                        .iter()
                        .position(|row| matches!(row, ListRow::Item(i) if *i == index))
                        .unwrap()
                        + usize::from(view.detail_list.inline_header);
                    let bounds = view.detail_list.state.bounds_for_item(item).unwrap();
                    let left = bounds.left() + super::row_left(view, window);
                    (
                        point(left + px(40.), bounds.center().y),
                        point(left + px(160.), bounds.center().y),
                    )
                })
                .collect::<Vec<_>>()
        });
        let menu_for = |view: &Music| match view.overlay_kind() {
            Some(Overlay::Track { track, .. }) => Some(track.title.clone()),
            _ => None,
        };

        ui.hover(rows[0].1).await;
        ui.click(rows[0].1, MouseButton::Right);
        ui.frame().await;
        ui.update(|view, _, _| assert_eq!(menu_for(view).as_deref(), Some("Song 1")));
        ui.hover(rows[2].1).await;
        ui.click(rows[2].1, MouseButton::Right);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                menu_for(view).as_deref(),
                Some("Song 3"),
                "A right-click on another row moves the menu there"
            );
        });

        let scroll = ui.update(|view, _, _| view.detail_list.state.logical_scroll_top());
        ui.dispatch([PlatformInput::Scroll(ScrollEvent {
            position: rows[2].0,
            delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
            ..Default::default()
        })]);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(menu_for(view).as_deref(), Some("Song 3"));
            assert_eq!(
                view.detail_list.state.logical_scroll_top(),
                scroll,
                "The wheel does not scroll the page under an open menu"
            );
        });

        // The menu opens at the pointer, so this spot is inside it.
        let inside = rows[0].1 + point(px(40.), px(40.));
        for (position, place) in [(rows[2].0, "the page"), (inside, "the menu")] {
            ui.click(position, MouseButton::Navigate(NavigationDirection::Back));
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(view.overlay.is_none(), "Back over {place} closes the menu");
                assert!(
                    matches!(view.route, Route::Explore),
                    "Back over {place} goes back in the same press"
                );
            });
            ui.click(
                position,
                MouseButton::Navigate(NavigationDirection::Forward),
            );
            ui.frame().await;
            ui.update(|view, _, _| assert!(view.route == album));
            ui.hover(rows[0].1).await;
            ui.click(rows[0].1, MouseButton::Right);
            ui.frame().await;
            ui.update(|view, _, _| assert!(menu_for(view).is_some()));
        }

        ui.hover(rows[1].0).await;
        ui.click(rows[1].0, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none(), "A press outside closes the menu");
            assert_eq!(
                view.library
                    .queue
                    .current()
                    .map(|track| track.title.as_str()),
                Some("Song 2"),
                "The same press plays the song it landed on"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn liking_a_song_refetches_cached_library_songs() -> Result<()> {
    check_cache(|view, window, cx| {
        let songs = Route::Library(Section::Songs);
        view.navigate(songs.clone(), cx);
        reply(view, page("Library Songs", "songs-tail"), cx);
        view.navigate(Route::Explore, cx);
        let track = view.page.tracks()[0].clone();
        confirm(
            view,
            window,
            Mutation::RateSong {
                track,
                rating: Rating::Like,
            },
            cx,
        );
        view.navigate(songs, cx);
        assert!(
            view.page_loading(),
            "A like adds to Library Songs, so its old response must not be served"
        );
        assert!(matches!(
            reply(view, page("Updated Library Songs", "fresh-tail"), cx),
            Query::Library(Section::Songs)
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn confirmed_edits_keep_other_saved_pages_opening_at_once() -> Result<()> {
    check_cache(|view, window, cx| {
        let album = Route::Browse(BrowseLink::new("MPREdisk", "Disk album"));
        let songs = Route::Library(Section::Songs);
        view.navigate(songs.clone(), cx);
        reply(view, page("Library Songs", "songs-tail"), cx);
        view.navigate(album.clone(), cx);
        reply(view, page("Disk album", "album-tail"), cx);
        let track = view.page.tracks()[0].clone();
        assert_ne!(track.details.rating, Some(Rating::Like));
        let (commands, sent) = async_channel::unbounded();
        view.account_commands = commands;
        view.toggle_like(&track, cx);
        let account::Command::Apply { mutation, .. } = sent.try_recv().unwrap() else {
            panic!("Expected the like to be sent");
        };
        view.navigate(Route::Explore, cx);
        confirm(view, window, *mutation, cx);

        view.navigate(album.clone(), cx);
        assert!(view.route == album, "The album must open from disk at once");
        assert!(view.sync.page_from_disk);
        assert_eq!(
            view.page.tracks()[0].details.rating,
            Some(Rating::Like),
            "The saved album must show the like made after it was saved"
        );
        reply(view, page("Disk album", "album-tail"), cx);

        view.navigate(songs, cx);
        assert!(
            view.page_loading(),
            "A like adds to Library Songs, so its saved copy must not open"
        );
        reply(view, page("Updated Library Songs", "fresh-tail"), cx);

        // The refresh on returning to the window drops the rating overlay, and saving
        // another song or album changes no row here except its own.
        view.refresh_remote(cx);
        reply(view, page("Updated Library Songs", "fresh-tail"), cx);
        let saved = view.page.tracks()[1].clone();
        assert_ne!(saved.details.in_library, Some(true));
        let mutation = Mutation::SongLibrary {
            track: saved,
            save: true,
        };
        confirm(view, window, mutation, cx);
        let collection = serde_json::from_value(serde_json::json!({
            "id": "MPREother", "title": "Other album", "subtitle": "Album"
        }))
        .unwrap();
        let mutation = Mutation::CollectionLibrary {
            collection,
            save: true,
        };
        confirm(view, window, mutation, cx);
        view.page_cache.clear();
        view.navigate(album.clone(), cx);
        assert!(
            view.route == album && view.sync.page_from_disk,
            "The album must still open from disk after other edits"
        );
        let tracks = view.page.tracks();
        assert_eq!(tracks[0].details.rating, Some(Rating::Like));
        assert_eq!(tracks[1].details.in_library, Some(true));
        assert_ne!(tracks[2].details.in_library, Some(true));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_dismissed_home_card_leaves_and_undo_puts_it_back_in_its_place() -> Result<()> {
    use crate::catalog::{Dismissal, DismissalKind, DismissalUndo};

    check_cache(|view, window, cx| {
        let (commands, sent) = async_channel::unbounded();
        view.account_commands = commands;
        let next_edit = || {
            let account::Command::Apply { mutation, .. } = sent.try_recv().unwrap() else {
                panic!("Expected an edit to be sent")
            };
            *mutation
        };
        let ids = |view: &Music| {
            view.page
                .tracks()
                .into_iter()
                .map(|track| track.id)
                .collect::<Vec<_>>()
        };
        let dismissal = Dismissal {
            label: "Hide artist recommendations".into(),
            kind: DismissalKind::HideCreator,
            token: "hide".into(),
            confirmation: "Artist will be hidden".into(),
            undo: Some(DismissalUndo {
                token: "unhide".into(),
                confirmation: Some("Artist added".into()),
            }),
        };
        view.navigate(Route::Home, cx);
        let mut home = page("Home", "home-tail");
        let card = home.shelves[0].items[1]
            .track_mut()
            .expect("Expected a song card");
        card.details.dismissals = [dismissal.clone()].into();
        reply(view, home, cx);
        let before = ids(view);

        assert!(view.mutate(Mutation::DismissCard { dismissal }, cx));
        confirm(view, window, next_edit(), cx);
        let mut remaining = before.clone();
        remaining.remove(1);
        assert_eq!(ids(view), remaining);
        assert_eq!(view.toast.as_ref().unwrap().text, "Artist will be hidden");

        assert!(view.run_toast_action(cx));
        confirm(view, window, next_edit(), cx);
        assert_eq!(ids(view), before);
        assert_eq!(view.toast.as_ref().unwrap().text, "Artist added");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn rejected_optimistic_like_does_not_survive_navigation() -> Result<()> {
    check_cache(|view, window, cx| {
        let (commands, pending) = async_channel::unbounded();
        view.account_commands = commands;
        let route = Route::Browse(BrowseLink::new("VLrejected", "Rejected like"));
        view.navigate(route.clone(), cx);
        reply(view, page("Playlist", "playlist-tail"), cx);
        let track = view.page.tracks()[0].clone();
        view.toggle_like(&track, cx);
        assert_eq!(view.page.tracks()[0].details.rating, Some(Rating::Like));
        let account::Command::Apply { mutation, .. } = pending.try_recv().unwrap() else {
            panic!("Expected an intercepted rating")
        };
        visit_explore(view, cx);
        view.account_event(
            account::Event::Applied {
                session: view.account.as_ref().unwrap().session.clone(),
                mutation,
                result: Err("Synthetic rejection".into()),
                session_rejected: false,
            },
            Some(window),
            cx,
        );
        view.navigate(route, cx);
        assert_ne!(
            view.page.tracks()[0].details.rating,
            Some(Rating::Like),
            "The saved page must open without the rejected rating"
        );
        reply(view, page("Playlist after rejection", "fresh-tail"), cx);
        assert_ne!(view.page.tracks()[0].details.rating, Some(Rating::Like));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn header_play_pauses_the_playlist_already_playing() -> Result<()> {
    use crate::player::{Player, PlayerOptions};

    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        view.startup_settled = false;
        let (jobs, pending) = async_channel::unbounded();
        view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
        view.player = Some(
            Player::new(PlayerOptions {
                audio_output: Some("null".into()),
                volume: 0.,
                ..Default::default()
            })
            .unwrap(),
        );
        for (id, paged) in [("VLPLplaying", true), ("VLPLcomplete", false)] {
            let mut songs = page("Playing playlist", "playing-tail");
            if !paged {
                songs.continuation = None;
            }
            view.navigate(Route::Browse(BrowseLink::new(id, "Playlist")), cx);
            reply(view, songs, cx);
            view.replace_page_queue(2, cx);
            assert!(!view.playback.is_paused());

            view.play_page(cx);
            assert!(view.playback.is_paused(), "Pause {id} on the current song");
            assert_eq!(view.library.queue.index, Some(2));
            view.play_page(cx);
            assert!(!view.playback.is_paused());
            assert_eq!(view.library.queue.index, Some(2), "Resume {id} in place");
        }

        view.navigate(Route::Browse(BrowseLink::new("VLPLother", "Playlist")), cx);
        reply(view, page("Other playlist", "other-tail"), cx);
        view.play_page(cx);
        assert_eq!(view.library.queue.index, Some(0));
        assert_eq!(
            view.library
                .queue
                .source
                .as_ref()
                .and_then(|source| source.browse_id()),
            Some("VLPLother"),
            "Another playlist's Play starts that playlist"
        );

        let of_playlist = |id: &str| {
            Some(std::sync::Arc::new(
                crate::catalog::WatchTarget::try_from(
                    serde_json::json!({"videoId": "aaaaaaaaaaa", "playlistId": id}),
                )
                .unwrap(),
            ))
        };
        view.library.queue.track_mut(0).details.watch = of_playlist("PLother");
        view.library.queue.track_mut(1).details.watch = of_playlist("RDAMPLPLother");
        assert!(view.queue_plays("VLPLother", Some("PLother")));
        assert!(!view.queue_plays("VLPLplaying", Some("PLplaying")));
        view.library.queue.index = Some(1);
        assert!(
            !view.queue_plays("VLPLother", Some("PLother")),
            "Autoplay's songs after the playlist aren't the playlist"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn quick_edits_to_one_playlist_are_sent_in_order() -> Result<()> {
    check_cache(|view, window, cx| {
        let (commands, pending) = async_channel::unbounded();
        view.account_commands = commands;
        let remove = |video: &str| Mutation::RemoveFromPlaylist {
            id: "VLPLquick".into(),
            entries: vec![PlaylistEntry {
                video_id: video.into(),
                set_video_id: format!("{video}-occurrence"),
            }],
        };
        assert!(view.mutate(remove("first"), cx));
        assert!(
            view.mutate(remove("second"), cx),
            "a second edit must not be dropped"
        );
        assert!(view.mutate(
            Mutation::AddToPlaylist {
                id: "PLquick".into(),
                tracks: crate::library::shared_tracks([super::account::track("00000000000")]),
                duplicates: false,
            },
            cx,
        ));
        let sent = |pending: &async_channel::Receiver<account::Command>| {
            let Ok(account::Command::Apply { mutation, .. }) = pending.try_recv() else {
                return None;
            };
            let Mutation::RemoveFromPlaylist { entries, .. } = *mutation else {
                panic!("Expected a playlist removal")
            };
            Some(entries[0].video_id.clone())
        };
        assert_eq!(sent(&pending).as_deref(), Some("first"));
        assert!(pending.is_empty(), "Both later edits wait for the first");
        confirm(view, window, remove("first"), cx);
        assert_eq!(sent(&pending).as_deref(), Some("second"));
        assert!(pending.is_empty(), "The save waits for the second edit");
        confirm(view, window, remove("second"), cx);
        let account::Command::Apply { mutation, .. } = pending.try_recv().unwrap() else {
            panic!("Expected the queued save");
        };
        assert!(
            matches!(*mutation, Mutation::AddToPlaylist { id, tracks, duplicates: false }
            if id == "PLquick" && matches!(tracks.as_slice(), [track] if track.id == "00000000000"))
        );
        assert!(view.pending_mutations["PLquick"].is_empty());
    })
}

/// A guest's empty Albums filter keeps its chips and says saved albums will show
/// there, since guests save albums locally. Artists need an account, so that filter
/// keeps the sign-in prompt, still under its chips.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_library_filter_keeps_its_chips_when_empty() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        view.library.saved = Default::default();
        for (section, prompt) in [(Section::Albums, false), (Section::Artists, true)] {
            view.navigate(Route::Library(section), cx);
            assert!(view.rows.is_empty());
            assert_eq!(view.guest_empty_prompt(), prompt, "{section:?}");
            let filters = view.page.library.as_ref().unwrap();
            assert!(filters.clear.is_some() && filters.chips[0].selected);
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_library_cards_follow_filters_and_removals() -> Result<()> {
    check_cache(|view, window, cx| {
        view.account = None;
        view.clear_account_state(cx);
        let cover = "https://img.invalid/shared-album";
        view.library.saved = serde_json::from_value(serde_json::json!([
            {"id":"VLfirst", "title":"First", "subtitle":"Playlist"},
            {"id":"MPREsecond", "title":"Second", "subtitle":"Album", "thumbnail":cover}
        ]))
        .unwrap();
        let mut track = crate::app::sync::tests::page(1, false).tracks().remove(0);
        track.thumbnail = Some(cover.into());
        view.library.queue.replace(vec![track], 0);
        view.navigate(Route::Saved, cx);
        assert_eq!(view.row_at(0).id(), "VLLM");
        assert_eq!(view.row_at(2).id(), "MPREsecond");

        view.navigate(Route::Library(Section::Albums), cx);
        assert!(matches!(view.row_route(0), Some(Route::Browse(link)) if link.id == "MPREsecond"));
        assert!(view.artwork_targets(cover, false, Some(window), cx).content);
        let album = (*view.library.saved[1]).clone();
        view.save_collection(album, cx);
        assert!(view.rows.is_empty());
        assert!(!view.artwork_targets(cover, false, Some(window), cx).content);
        view.go_back(cx);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.row_at(1).id(), "VLfirst");
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_library_edits_warn_when_the_writer_is_unavailable() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        assert!(view.store.is_none());
        let track = view.page.tracks()[0].clone();
        view.navigate(Route::Saved, cx);
        let album = serde_json::from_value(serde_json::json!({
            "id":"MPREguest", "title":"Guest album", "subtitle":"Album"
        }))
        .unwrap();
        view.save_collection(album, cx);
        assert_eq!(view.library.saved[0].id, "MPREguest");
        assert_eq!(
            view.toast.as_ref().unwrap().text,
            "Library changes are temporary"
        );
        view.toast = None;
        view.toggle_like(&track, cx);
        assert!(view.is_liked(&track));
        assert_eq!(
            view.toast.as_ref().unwrap().text,
            "Library changes are temporary"
        );
    })
}

#[test]
#[ignore = "requires a native window with isolated guest data"]
fn pressing_add_to_queue_keeps_the_song_menu_under_the_pointer() -> Result<()> {
    check_cache_window(async |mut ui| {
        for (route, width, more, song) in [
            (Route::Home, 1200., point(px(756.), px(204.)), 0),
            (Route::Liked, 360., point(px(309.), px(240.)), 0),
            (Route::Home, 1200., point(px(756.), px(204.)), 3),
            (Route::Liked, 1200., point(px(1002.), px(244.)), 3),
        ] {
            let expected = ui.update(|view, window, cx| {
                window.resize(size(px(width), px(750.)));
                view.account = None;
                view.library.queue = Default::default();
                let songs = crate::app::sync::tests::page(12, false);
                if route == Route::Home {
                    view.route = Route::Home;
                    view.page = songs;
                    // Keep enough shelves below Quick picks to scroll three rows.
                    view.page.shelves.resize(3, view.page.shelves[0].clone());
                    view.rebuild_rows();
                } else {
                    view.library.liked = songs.tracks().into();
                    view.navigate(Route::Liked, cx);
                }
                cx.notify();
                view.row_at(song).id().to_owned()
            });
            ui.frame().await;
            ui.hover(more).await;
            if song != 0 {
                // Scroll three rows under the pointer without moving it again.
                ui.dispatch([gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: more,
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-192.))),
                    modifiers: Default::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                })]);
                ui.frame().await;
            }
            ui.click(more, gpui::MouseButton::Left);
            ui.frame().await;
            let add = ui.update(|view, _, _| {
                let scroll = &view.menu_scroll;
                // Start mix, Play next, Add to queue.
                let row = scroll.bounds_for_item(3).expect("Add to queue") + scroll.offset();
                point(row.left() + px(24.), row.center().y)
            });
            ui.hover(add).await;
            ui.press(add).await;
            ui.release(add);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.library.queue.current().map(|song| &song.id),
                    Some(&expected),
                    "Add to queue missed song {song} at {width} px"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires a native window with isolated guest data"]
fn guest_likes_redraw_shared_artwork_when_the_cover_arrives() -> Result<()> {
    check_cache(|view, window, cx| {
        view.account = None;
        view.clear_account_state(cx);
        let cover = "https://img.invalid/cover";
        let mut song = crate::app::sync::tests::page(1, false).tracks().remove(0);
        song.thumbnail = Some(cover.into());
        view.library.liked = vec![song.clone()].into();
        view.library.queue.replace(vec![song.clone()], 0);
        view.navigate(Route::Liked, cx);

        let targets = view.artwork_targets(cover, false, Some(window), cx);
        assert!(targets.player_bar && targets.content);

        view.toggle_like(&song, cx);
        let targets = view.artwork_targets(cover, false, Some(window), cx);
        assert!(targets.player_bar && !targets.content);
    })
}

#[test]
#[ignore = "requires a native window with isolated guest data"]
fn history_link_shows_what_a_guest_played() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        let song = crate::app::sync::tests::page(1, false).tracks().remove(0);
        view.library.record_play(&song);
        view.navigate(Route::of_link(Section::History.link()), cx);
        assert_eq!(view.page.tracks()[0].id, song.id);
    })
}

#[test]
#[ignore = "requires a native window with isolated guest data"]
fn guest_likes_queue_skips_unavailable_songs_and_survives_unlikes() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        super::isolate_playback(view);
        let (player, requests) = crate::player::record_play_requests();
        view.player = Some(player);
        let mut songs = crate::app::sync::tests::page(3, false).tracks();
        songs[1].details.unavailable = true;
        let selected = songs[2].clone();
        view.library.liked = songs.into();
        view.navigate(Route::Liked, cx);
        assert!(std::ptr::eq(
            view.row_at(2).track().unwrap(),
            view.library.liked.iter().next_back().unwrap()
        ));
        view.play_item(2, cx);
        assert_eq!(requests().len(), 1);
        assert_eq!(
            view.library.queue.playing_from.as_deref(),
            Some("Liked songs")
        );
        assert_eq!(view.library.queue.index, Some(1));
        assert_eq!(view.library.queue.tracks.len(), 2);
        assert_eq!(view.library.queue.current(), Some(&selected));
        assert!(std::ptr::eq(
            view.library.queue.current().unwrap(),
            view.library.liked.iter().next_back().unwrap()
        ));

        view.toggle_like(&selected, cx);
        assert!(!view.library.liked.contains(&selected.id));
        assert_eq!(view.library.queue.current(), Some(&selected));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn guest_like_edits_keep_the_same_song_in_view() -> Result<()> {
    check_cache(|view, window, cx| {
        view.account = None;
        view.clear_account_state(cx);
        let songs = page("Songs", "tail").tracks();
        let new_like = &songs[0];
        view.library.liked = songs[1..].to_vec().into();
        view.navigate(Route::Liked, cx);
        view.detail_list.state.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(12.),
        });
        let visible = view.row_at(0).id().to_owned();
        view.open_item_menu(0, window, cx);
        for expected in [100, 99] {
            view.toggle_like(new_like, cx);
            let top = view.detail_list.state.logical_scroll_top();
            assert_eq!(view.row_at(top.item_ix).id(), visible);
            assert!(
                matches!(view.overlay_kind(), Some(Overlay::Track { index: Some(index), .. }) if *index == top.item_ix)
            );
            assert_eq!(top.offset_in_item, px(12.));
            assert_eq!(view.detail_list.state.item_count(), expected);
            assert!(
                view.row_items().map(|row| row.id()).eq(view
                    .library
                    .liked
                    .iter()
                    .map(|song| song.id.as_str()))
            );
        }

        view.detail_list.state.scroll_to(Default::default());
        view.toggle_like(new_like, cx);
        assert_eq!(view.detail_list.state.logical_scroll_top().item_ix, 0);
        let first = view.row_at(0).playable_track().unwrap();
        assert_eq!(first.id, new_like.id);
        assert!(first.details.set_video_id.is_none());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn guest_history_keeps_scroll_positions_without_copying_local_lists() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        view.library.liked = page("Songs", "tail").tracks().into();
        view.navigate(Route::Liked, cx);
        view.detail_list.state.scroll_to(gpui::ListOffset {
            item_ix: 30,
            offset_in_item: px(12.),
        });
        view.navigate(Route::Recent, cx);
        assert!(view.back.last().unwrap().page.is_none());

        let removed = view.library.liked.iter().next_back().unwrap().clone();
        view.library.liked.toggle(&removed, |_| {});
        view.go_back(cx);
        assert_eq!(view.rows.len(), view.library.liked.iter().len());
        assert_eq!(view.detail_list.state.logical_scroll_top().item_ix, 30);
        assert!(view.forward.last().unwrap().page.is_none());

        view.library.record_play(&removed);
        view.navigate_history(gpui::NavigationDirection::Forward, cx);
        assert_eq!(view.row_at(0).id(), removed.id);
        assert!(!view.page_loading());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn guest_likes_and_saves_invalidate_cached_catalog_pages() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.clear_account_state(cx);
        for save in [false, true] {
            view.navigate(Route::Home, cx);
            reply(view, page("Guest Home", "home-tail"), cx);
            let track = view.page.tracks()[0].clone();
            view.navigate(Route::Explore, cx);
            reply(view, page("Guest Explore", "explore-tail"), cx);
            if save {
                view.save_collection(serde_json::from_value(serde_json::json!({"id":"MPREguest", "title":"Guest album", "subtitle":"Album"})).unwrap(), cx);
            } else {
                view.toggle_like(&track, cx);
            }
            view.navigate(Route::Home, cx);
            assert!(
                view.page_loading(),
                "A guest library edit must discard older catalog pages too"
            );
            reply(view, page("Updated guest Home", "fresh-tail"), cx);
            view.forward_page.as_mut().unwrap().fetched_at = None;
            view.navigate(Route::Explore, cx);
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playback_report_invalidates_cached_and_inflight_history_only() -> Result<()> {
    check_cache(|view, window, cx| {
        let playlist = Route::Browse(BrowseLink::new("VLretained", "Retained playlist"));
        view.navigate(playlist.clone(), cx);
        reply(view, page("Playlist", "playlist-tail"), cx);
        for watchtime in [false, true] {
            for route in [
                Route::Recent,
                Route::Library(Section::History),
                Route::Browse(Section::History.link()),
            ] {
                // Exercise both a loaded History and a reply issued before the report.
                for inflight in [false, true] {
                    view.navigate(route.clone(), cx);
                    if !inflight {
                        reply(view, page("History", "history-tail"), cx);
                    }
                    let generation = view.history_generation;
                    let current = view.account.as_ref().unwrap().session.clone();
                    for (session, result) in [
                        (current.clone(), Err("Synthetic report failure".into())),
                        (session("other-account"), Ok(())),
                    ] {
                        view.account_event(
                            account::Event::PlaybackReported {
                                session,
                                video_id: "00000000000".into(),
                                result,
                                session_rejected: false,
                                watchtime,
                                resume_seconds: None,
                            },
                            Some(window),
                            cx,
                        );
                        assert_eq!(view.history_generation, generation);
                    }
                    // Keep active History's normal automatic revalidation out of this ordering test.
                    view.navigate(playlist.clone(), cx);
                    if inflight {
                        view.navigate(route.clone(), cx);
                    }
                    view.account_event(
                        account::Event::PlaybackReported {
                            session: current,
                            video_id: "00000000000".into(),
                            result: Ok(()),
                            session_rejected: false,
                            watchtime,
                            resume_seconds: None,
                        },
                        Some(window),
                        cx,
                    );
                    if inflight {
                        reply(view, page("History issued before report", "old-tail"), cx);
                        assert!(
                            matches!(take_page_request(view).query, Query::Revalidate(_)),
                            "History read before a report must read again to show the play"
                        );
                        view.navigate(playlist.clone(), cx);
                    }
                    assert_eq!(view.page.title, "Playlist");
                    assert!(
                        view.catalog_requests.pending.is_empty(),
                        "Playback reports must retain unrelated cached pages"
                    );
                    view.navigate(route.clone(), cx);
                    assert!(
                        !view.page_loading(),
                        "Cached History from before a report must open immediately without blocking"
                    );
                    assert!(
                        view.route == Route::Recent,
                        "Cached History must switch routes immediately while revalidating"
                    );
                    assert!(
                        view.catalog_requests.is_loading(CatalogTarget::Page),
                        "History from before a successful report must revalidate in the background on revisit"
                    );
                    reply(view, page("Fresh History", "fresh-tail"), cx);
                    assert_eq!(view.page.title, "Fresh History");
                    assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
                    view.forward_page.as_mut().unwrap().fetched_at = None;
                    view.navigate(playlist.clone(), cx);
                }
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn history_prefetch_warms_all_history_routes_and_short_circuits_open() -> Result<()> {
    check_cache(|view, _, cx| {
        let playlist = Route::Browse(BrowseLink::new("VLretained", "Retained playlist"));
        view.navigate(playlist.clone(), cx);
        reply(view, page("Playlist", "playlist-tail"), cx);
        assert!(view.catalog_requests.pending.is_empty());

        // 1. Background prefetch warms the shared History cache without touching foreground pending.
        view.catalog_requests.prefetch_queue = Some(async_channel::bounded(1));
        view.prefetch_history();
        assert!(view.catalog_requests.pending.is_empty());
        let prefetch = view
            .catalog_requests
            .prefetch_queue
            .as_ref()
            .unwrap()
            .1
            .try_recv()
            .expect("prefetch_history must queue a background History read");
        assert!(matches!(prefetch.query, Query::PrefetchHistory));
        view.catalog_result(
            CatalogResult::fixture(prefetch, Ok(page("Prefetched History", "history-1"))),
            cx,
        );
        for route in [
            Route::Recent,
            Route::Library(Section::History),
            Route::Browse(Section::History.link()),
        ] {
            view.navigate(route, cx);
            assert!(view.route == Route::Recent);
            assert_eq!(view.page.title, "Prefetched History");
            assert!(
                !view.catalog_requests.is_loading(CatalogTarget::Page),
                "Prefetched History must open immediately across all History routes"
            );
            view.navigate(playlist.clone(), cx);
        }

        // 2. Opened while a prefetch is in flight, History shows its disk copy at once and
        //    leaves the refresh to the prefetch.
        view.page_cache.clear();
        view.prefetch_history();
        let prefetch = view
            .catalog_requests
            .prefetch_queue
            .as_ref()
            .unwrap()
            .1
            .try_recv()
            .expect("prefetch queued");
        view.navigate(Route::Recent, cx);
        assert!(view.route == Route::Recent);
        assert!(!view.page_loading());
        assert_eq!(view.page.title, "Prefetched History");
        assert!(
            view.catalog_requests.pending.is_empty(),
            "The prefetch must be the only History read"
        );
        let list = view.list_id;
        view.catalog_result(
            CatalogResult::fixture(prefetch, Ok(page("Refreshed History", "history-2"))),
            cx,
        );
        assert_eq!(view.page.title, "Refreshed History");
        assert_eq!(
            view.list_id, list,
            "The refresh must merge into the open list"
        );
        assert!(!view.sync.page_from_disk);

        // 3. Without a disk copy, the prefetch fulfills the open and cancels the duplicate
        //    foreground read.
        view.navigate(playlist.clone(), cx);
        view.page_cache.clear();
        view.disk_page_cache
            .invalidate(CacheKey::Library(Section::History));
        view.prefetch_history();
        let prefetch = view
            .catalog_requests
            .prefetch_queue
            .as_ref()
            .unwrap()
            .1
            .try_recv()
            .expect("prefetch queued");
        view.navigate(Route::Recent, cx);
        assert!(view.page_loading());
        let foreground = view
            .catalog_requests
            .pending
            .try_recv()
            .expect("foreground History read queued while prefetch is in flight");
        view.catalog_result(
            CatalogResult::fixture(prefetch, Ok(page("Fast Prefetch History", "history-2"))),
            cx,
        );
        assert!(!view.page_loading());
        assert!(view.route == Route::Recent);
        assert_eq!(view.page.title, "Fast Prefetch History");
        assert!(
            !view
                .catalog_requests
                .is_current(CatalogTarget::Page, foreground.id),
            "Prefetch completion must cancel the duplicate foreground read"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn open_history_recovers_from_an_outdated_prefetch_and_a_failed_read() -> Result<()> {
    check_cache(|view, window, cx| {
        let start_prefetch = |view: &mut Music| {
            view.page_cache.clear();
            view.prefetch_history();
            let (_, pending) = view.catalog_requests.prefetch_queue.as_ref().unwrap();
            pending.try_recv().expect("prefetch queued")
        };
        view.catalog_requests.prefetch_queue = Some(async_channel::bounded(1));
        view.navigate(Route::Recent, cx);
        reply(view, page("Saved History", "history-1"), cx);
        visit_explore(view, cx);

        // An account edit outdates the prefetch that History on screen is waiting for.
        let prefetch = start_prefetch(view);
        view.navigate(Route::Recent, cx);
        assert!(view.sync.page_from_disk);
        let collection = serde_json::from_value(serde_json::json!({
            "id": "MPREother", "title": "Other album", "subtitle": "Album"
        }))
        .unwrap();
        let mutation = Mutation::CollectionLibrary {
            collection,
            save: true,
        };
        confirm(view, window, mutation, cx);
        assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
        view.catalog_result(
            CatalogResult::fixture(prefetch, Ok(page("Outdated History", "history-2"))),
            cx,
        );
        assert_eq!(view.page.title, "Saved History");
        reply(view, page("Fresh History", "history-3"), cx);
        assert_eq!(view.page.title, "Fresh History");

        // A prefetch that lands after the page's own read failed clears that failure.
        for error in ["Synthetic failure", "Connection refused"] {
            visit_explore(view, cx);
            view.disk_page_cache
                .invalidate(CacheKey::Library(Section::History));
            let prefetch = start_prefetch(view);
            view.navigate(Route::Recent, cx);
            let foreground = take_page_request(view);
            deliver_page(view, foreground, Err(error.into()), cx);
            assert_eq!(view.error.as_deref(), Some(error));
            view.catalog_result(
                CatalogResult::fixture(prefetch, Ok(page("Prefetched History", "history-4"))),
                cx,
            );
            assert!(!view.rows.is_empty());
            assert_eq!(view.error, None, "The loaded page must not show the error");
            assert_eq!(view.sync.page_error, None);
            assert!(
                view.catalog_requests.pending.is_empty(),
                "already have History"
            );
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn reopening_a_playlist_after_back_reuses_only_an_unchanged_copy() -> Result<()> {
    check_cache(|view, _, cx| {
        let route = Route::Browse(BrowseLink::new("VLPLagain", "Playlist"));
        let save = |view: &Music, title| {
            view.disk_page_cache.save_page(
                view.cache_scope(),
                CacheKey::browse_id("VLPLagain"),
                &page(title, "tail"),
                None,
            );
            view.disk_page_cache.flush();
        };
        save(view, "Original");
        view.navigate(route.clone(), cx);
        let original = Arc::clone(view.page.disk_source.as_ref().unwrap());
        view.go_back(cx);
        view.press_link(route.clone(), cx);
        view.navigate(route.clone(), cx);
        assert!(
            Arc::ptr_eq(&original, view.page.disk_source.as_ref().unwrap()),
            "Back followed by the same link should not decode every song again"
        );
        assert!(view.forward.is_empty());

        view.go_back(cx);
        view.press_link(route.clone(), cx);
        save(view, "Updated");
        view.navigate(route, cx);
        assert_eq!(view.page.title, "Updated");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn visited_browse_pages_and_explore_reopen_from_disk_and_refresh_in_place() -> Result<()> {
    check_cache(|view, _, cx| {
        let playlist = Route::Browse(BrowseLink::new("VLPLdisk", "Disk playlist"));
        view.navigate(playlist.clone(), cx);
        reply(view, page("Disk playlist", "disk-tail"), cx);
        view.navigate(Route::Home, cx);
        reply_if_loading(view, "Home", "home-tail", cx);
        // Nothing is left in memory, as after a relaunch or once the visits fall out of it.
        view.page_cache.clear();
        for (route, title) in [(playlist, "Disk playlist"), (Route::Explore, "Explore")] {
            view.navigate(route.clone(), cx);
            assert!(view.route == route, "{title} must open without waiting");
            assert_eq!(view.page.title, title);
            assert!(!view.rows.is_empty());
            assert!(!view.page_loading());
            let job = take_page_request(view);
            assert!(
                matches!(&job.query, Query::Revalidate(inner)
                    if matches!((inner.as_ref(), &route),
                        (Query::Browse(read), Route::Browse(link)) if read.id == link.id)
                    || matches!((inner.as_ref(), &route), (Query::Explore, Route::Explore))),
                "{title} must refresh in the background"
            );
            let list = view.list_id;
            let fresh = format!("{title} refreshed");
            deliver_page(view, job, Ok(page(&fresh, "fresh-tail")), cx);
            assert_eq!(view.page.title, fresh);
            assert_eq!(view.list_id, list, "{title} must refresh in place");
            assert!(!view.sync.page_from_disk);
            view.navigate(Route::Home, cx);
            reply_if_loading(view, "Home", "home-tail", cx);
            view.page_cache.clear();
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_edits_and_account_switches_keep_stale_pages_off_disk() -> Result<()> {
    check_cache(|view, window, cx| {
        let edited = Route::Browse(BrowseLink::new("VLPLedited", "Edited"));
        view.navigate(edited.clone(), cx);
        reply(view, page("Edited", "edited-tail"), cx);
        view.navigate(Route::Explore, cx);
        let key = CacheKey::browse_id("VLPLedited");
        assert!(view.disk_page_cache.has_entry(&view.cache_scope(), key));
        let video_id = view
            .row_items()
            .find_map(|item| item.track().map(|track| track.id.clone()))
            .unwrap_or_default();
        confirm(
            view,
            window,
            Mutation::RemoveFromPlaylist {
                id: "PLedited".into(),
                entries: vec![PlaylistEntry {
                    video_id,
                    set_video_id: "occurrence".into(),
                }],
            },
            cx,
        );
        assert!(
            !view.disk_page_cache.has_entry(&view.cache_scope(), key),
            "An edit away from the playlist must drop its saved page"
        );
        view.page_cache.clear();
        view.navigate(edited.clone(), cx);
        assert!(
            matches!(&view.pending_navigation, Some(PendingNavigation::Opening(route)) if *route == edited),
            "The edited playlist must wait for its read"
        );
        reply(view, page("Edited after removal", "edited-tail"), cx);

        // Another account never opens the first account's saved page.
        let shared = Route::Browse(BrowseLink::new("MPREshared", "Shared album"));
        view.navigate(shared.clone(), cx);
        reply(view, page("First account's album", "album-tail"), cx);
        view.account = Some(connection(super::account::session_for(
            "second-account",
            "second-user||",
        )));
        view.clear_account_state(cx);
        view.open_account_home(cx);
        reply_if_loading(view, "Second account's Home", "home-tail", cx);
        // Account reads queued by the switch are not part of this check.
        while view.catalog_requests.pending.try_recv().is_ok() {}
        view.navigate(shared.clone(), cx);
        assert!(view.route != shared || view.page.title != "First account's album");
        let job = take_page_request(view);
        assert!(matches!(&job.query, Query::Browse(link) if link.id == "MPREshared"));
        assert_ne!(view.page.title, "First account's album");
        deliver_page(
            view,
            job,
            Ok(page("Second account's album", "album-tail")),
            cx,
        );
        assert_eq!(view.page.title, "Second account's album");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn pressing_a_link_reads_its_page_but_only_a_click_opens_it() -> Result<()> {
    check_cache_window(async |mut ui| {
        let link = BrowseLink::new("VLPLpressed", "Pressed playlist");
        // Search results lay their rows out in the detail list.
        let shown = Route::Search(Search::new("Song", SearchScope::Catalog));
        ui.update(|view, _, cx| {
            view.route = shown.clone();
            view.page.shelves[0].items[0] = crate::catalog::Item::from(link.clone());
            // A settled page: no next page to read, and nothing loading, so the
            // press is free to start its own read.
            view.page.continuation = None;
            while view.catalog_requests.pending.try_recv().is_ok() {}
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            view.error = Some("An earlier warning".into());
            cx.notify();
        });
        ui.frame().await;
        let (on_link, elsewhere) = ui.update(|view, _, _| {
            let ix = view
                .list_rows
                .iter()
                .position(|row| matches!(row, crate::app::ListRow::Item(0)))
                .unwrap()
                + usize::from(view.detail_list.inline_header);
            let row = view.detail_list.state.bounds_for_item(ix).unwrap();
            (row.center(), point(row.center().x, row.bottom() + px(120.)))
        });
        let untouched = |view: &Music| {
            assert!(view.route == shown);
            assert_eq!(view.page.title, "Explore");
            assert_eq!(view.error.as_deref(), Some("An earlier warning"));
        };

        // The read starts on the press, and its reply waits for the click.
        ui.hover(on_link).await;
        ui.press(on_link).await;
        ui.update(|view, _, cx| {
            let job = take_page_request(view);
            assert!(matches!(&job.query, Query::Browse(pressed) if pressed.id == link.id));
            deliver_page(view, job, Ok(page("Pressed playlist", "pressed-tail")), cx);
            untouched(view);
            assert!(matches!(
                view.pending_navigation,
                Some(PendingNavigation::Pressed { reply: Some(_), .. })
            ));
        });
        // Dragging off before the release drops the read and leaves everything as it was.
        ui.drag_to(elsewhere).await;
        ui.release(elsewhere);
        ui.frame().await;
        ui.update(|view, _, _| {
            untouched(view);
            assert!(view.pending_navigation.is_none());
            assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
        });

        // A click opens the page from the read its press started, with no second read.
        ui.hover(on_link).await;
        ui.press(on_link).await;
        let job = ui.update(|view, _, _| take_page_request(view));
        ui.release(on_link);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                    .all(|job| job.query.target() != CatalogTarget::Page)
            );
            assert!(matches!(
                view.pending_navigation,
                Some(PendingNavigation::Opening(_))
            ));
            deliver_page(view, job, Ok(page("Pressed playlist", "pressed-tail")), cx);
            assert!(matches!(&view.route, Route::Browse(opened) if opened.id == link.id));
            assert_eq!(view.page.title, "Pressed playlist");
        });
    })
}

fn take_read_ahead(view: &Music) -> Option<super::super::Job> {
    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
        .find(|job| job.query.target() == CatalogTarget::ReadAhead)
}

fn requested_page(view: &Music) -> bool {
    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
        .any(|job| job.query.target() == CatalogTarget::Page)
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_link_the_pointer_rests_on_opens_from_the_read_made_meanwhile() -> Result<()> {
    check_cache_window(async |mut ui| {
        let shown = Route::Search(Search::new("Song", SearchScope::Catalog));
        let on_link = async |ui: &mut super::NativeWindow<'_>, id: &str| {
            let link = BrowseLink::new(id, "Rested playlist");
            ui.update(|view, _, cx| {
                view.route = shown.clone();
                view.page = page("Explore", "tail");
                view.page.shelves[0].items[0] = crate::catalog::Item::from(link);
                view.page.continuation = None;
                view.page_cache.clear();
                while view.catalog_requests.pending.try_recv().is_ok() {}
                view.catalog_requests.cancel(CatalogTarget::Page);
                view.rebuild_rows();
                view.error = None;
                cx.notify();
            });
            ui.frame().await;
            ui.update(|view, _, _| {
                let ix = view
                    .list_rows
                    .iter()
                    .position(|row| matches!(row, crate::app::ListRow::Item(0)))
                    .unwrap()
                    + usize::from(view.detail_list.inline_header);
                view.detail_list.state.bounds_for_item(ix).unwrap().center()
            })
        };
        let opened = |view: &Music, id: &str| {
            assert!(matches!(&view.route, Route::Browse(opened) if opened.id == id));
            assert_eq!(view.page.title, "Rested playlist");
            assert!(view.pending_navigation.is_none());
            assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
        };

        // The page arrives before the click, which opens it at once.
        let position = on_link(&mut ui, "VLPLready").await;
        ui.hover(position).await;
        ui.update(|view, _, cx| {
            view.pointer_rested(cx);
            let job = take_read_ahead(view).expect("a read for the link under the pointer");
            deliver_page(view, job, Ok(page("Rested playlist", "rested-tail")), cx);
            assert!(view.route == shown);
            assert!(view.pending_navigation.is_none());
        });
        ui.press(position).await;
        ui.release(position);
        ui.frame().await;
        ui.update(|view, _, _| {
            opened(view, "VLPLready");
            assert!(!requested_page(view));
        });

        // It still opens after the connection is lost, but doesn't bring the connection back.
        let position = on_link(&mut ui, "VLPLoffline").await;
        ui.hover(position + point(px(0.), px(200.))).await;
        ui.hover(position).await;
        ui.update(|view, _, cx| {
            view.pointer_rested(cx);
            let job = take_read_ahead(view).expect("a read for the link under the pointer");
            deliver_page(view, job, Ok(page("Rested playlist", "rested-tail")), cx);
            view.connection_lost(cx);
        });
        ui.press(position).await;
        ui.release(position);
        ui.frame().await;
        ui.update(|view, _, _| {
            opened(view, "VLPLoffline");
            assert!(matches!(
                view.network,
                super::super::window::Network::Offline(_)
            ));
            assert!(view.network_recheck.take().is_some());
            view.network = super::super::window::Network::Online;
        });

        // The click comes while the page is on its way, and waits for that read.
        let position = on_link(&mut ui, "VLPLcoming").await;
        ui.hover(position + point(px(0.), px(200.))).await;
        ui.hover(position).await;
        let job = ui.update(|view, _, cx| {
            view.pointer_rested(cx);
            take_read_ahead(view).expect("a read for the link under the pointer")
        });
        ui.press(position).await;
        ui.release(position);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(!requested_page(view));
            assert!(matches!(
                view.pending_navigation,
                Some(PendingNavigation::Opening(_))
            ));
            deliver_page(view, job, Ok(page("Rested playlist", "rested-tail")), cx);
            opened(view, "VLPLcoming");
        });

        // An edit made after the read could have changed the page, so the click reads it again.
        let position = on_link(&mut ui, "VLPLedited").await;
        ui.hover(position + point(px(0.), px(200.))).await;
        ui.hover(position).await;
        ui.update(|view, _, cx| {
            view.pointer_rested(cx);
            let job = take_read_ahead(view).expect("a read for the link under the pointer");
            deliver_page(view, job, Ok(page("Before the edit", "rested-tail")), cx);
            view.library_changed();
        });
        ui.press(position).await;
        let job = ui.update(|view, _, _| take_page_request(view));
        ui.release(position);
        ui.frame().await;
        ui.update(|view, _, cx| {
            deliver_page(view, job, Ok(page("Rested playlist", "rested-tail")), cx);
            opened(view, "VLPLedited");
        });

        // Nobody asked for this page yet, so its failure says nothing.
        let position = on_link(&mut ui, "VLPLfailed").await;
        ui.hover(position + point(px(0.), px(200.))).await;
        ui.hover(position).await;
        ui.update(|view, _, cx| {
            view.pointer_rested(cx);
            let job = take_read_ahead(view).expect("a read for the link under the pointer");
            deliver_page(view, job, Err("YouTube Music returned 500".into()), cx);
            assert!(view.route == shown);
            assert!(view.error.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn resting_on_a_filter_reads_it_but_another_search_waits_for_the_click() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let shown = Search::new("Song", SearchScope::Catalog);
            view.route = Route::Search(shown.clone());
            view.catalog_requests.cancel(CatalogTarget::Page);
            while view.catalog_requests.pending.try_recv().is_ok() {}
            let mut rest = |view: &mut Music, search: &Search| {
                let link = Destination::Page(Route::Search(search.clone()));
                view.touch(&Rc::new(link));
                view.pointer_moved(false, cx);
                view.pointer_rested(cx);
                take_read_ahead(view)
            };

            // An account's search history would keep a search nobody made.
            assert!(rest(view, &Search::new("Song title", SearchScope::Catalog)).is_none());

            let songs = Search {
                filter: SearchFilter::Songs,
                params: Some("songs".into()),
                ..shown
            };
            let job = rest(view, &songs).expect("a read for the filter under the pointer");
            assert!(matches!(
                job.query,
                Query::ReadAhead(query) if matches!(&*query, Query::Search(read) if *read == songs)
            ));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn resting_on_a_suggestion_reads_the_page_it_opens() -> Result<()> {
    check_cache_window(async |mut ui| {
        let row = point(px(420.), px(97.));
        let rest = async |ui: &mut super::NativeWindow<'_>, signed_in: bool, artist: bool| {
            ui.hover(row + point(px(0.), px(400.))).await;
            ui.update(|view, window, cx| {
                view.route = Route::Home;
                if !signed_in {
                    view.account = None;
                }
                view.read_ahead.clear();
                view.catalog_requests.cancel(CatalogTarget::ReadAhead);
                while view.catalog_requests.pending.try_recv().is_ok() {}
                window.focus(&view.search.focus_handle(cx), cx);
                view.search.update(cx, |search, cx| {
                    search.set_query("song".into(), cx);
                    if artist {
                        let link = BrowseLink::new("UCrested", "Rested artist");
                        search.show_items(vec![crate::catalog::Item::from(link)], cx);
                    } else {
                        search.show_suggestions(&["song title"], cx);
                    }
                });
            });
            ui.frame().await;
            ui.hover(row).await;
            ui.update(|view, _, cx| {
                view.pointer_rested(cx);
                take_read_ahead(view).map(|job| job.query)
            })
        };

        assert!(ui.update(|view, _, _| view.account.is_some()));
        assert!(matches!(
            rest(&mut ui, true, true).await,
            Some(Query::ReadAhead(query)) if matches!(&*query, Query::Browse(link) if link.id == "UCrested")
        ));
        // An account's search history would keep a search nobody made.
        assert!(rest(&mut ui, true, false).await.is_none());
        assert!(matches!(
            rest(&mut ui, false, false).await,
            Some(Query::ReadAhead(query)) if matches!(&*query, Query::Search(search) if search.query == "song title")
        ));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_late_page_keeps_keyboard_focus_in_the_guide() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            window.resize(size(px(900.), px(620.)));
            window.focus(&view.focus, cx);
            view.search_for("summer".into(), cx);
        });
        ui.frame().await;
        for key in ["tab", "enter", "tab"] {
            ui.key(key).await;
        }
        let close = ui.update(|view, window, cx| {
            assert!(view.guide_drawer && view.guide_focus.contains_focused(window, cx));
            let close = window.focused(cx).unwrap();
            reply(view, page("Summer", "songs"), cx);
            close
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|view, window, _| {
            assert!(matches!(view.route, Route::Search(_)));
            assert!(view.guide_drawer && close.is_focused(window));
        });
        ui.key("enter").await;
        ui.update(|view, _, _| assert!(!view.guide_drawer));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_late_page_keeps_the_selected_country_focused() -> Result<()> {
    use crate::catalog::Location;
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            window.resize(size(px(900.), px(620.)));
            window.focus(&view.focus, cx);
            view.library.location = Location::from_code("US");
            view.navigate(Route::Browse(BrowseLink::new("VLmix", "Mix")), cx);
        });
        ui.frame().await;
        for key in ["g", ",", "tab", "tab", "tab", "tab", "enter"] {
            ui.key(key).await;
        }
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(view.settings_selection_focus.is_focused(window));
            reply(view, page("Mix", "tail"), cx);
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|view, window, _| {
            assert_eq!(view.page.title, "Mix");
            assert!(view.settings_selection_focus.is_focused(window));
        });
        ui.key("down").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert_eq!(view.library.location.unwrap().code, "UY");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_page_arriving_leaves_a_search_being_typed_alone() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (artist, renamed) = (
            BrowseLink::new("UCarrivingArtistPage0001", "Artist"),
            BrowseLink::new("UCarrivingArtistPage0001", "Arriving artist"),
        );
        let steps = ui.update(|view, window, cx| {
            view.account = None;
            view.back.clear();
            window.focus(&view.focus, cx);
            view.navigate(Route::Browse(artist), cx);
            view.back.len()
        });
        ui.key("/").await;
        for key in ["j", "a"] {
            ui.key(key).await;
        }
        ui.update(|view, _, cx| {
            let job = take_page_request(view);
            deliver_page(view, job, Ok(page("Arriving artist", "tail")), cx);
            assert_eq!(view.page.title, "Arriving artist");
        });
        ui.key("m").await;
        ui.update(|view, _, cx| {
            assert_eq!(view.search.read(cx).value(cx), "jam");
            assert!(!view.library.muted);
            assert_eq!(view.back.len(), steps + 1);
        });
        ui.key("escape").await;
        ui.update(|view, window, cx| {
            // The player bar names the artist, while a song's menu links to just "Artist".
            view.navigate(Route::Browse(renamed), cx);
            let job = take_page_request(view);
            view.open_overlay(Overlay::Selection, window, cx);
            deliver_page(view, job, Ok(page("Arriving artist", "tail")), cx);
            assert_eq!(
                view.back.len(),
                steps + 1,
                "The same page again is no step back"
            );
            assert!(
                view.overlay_kind().is_none(),
                "The selection went with its page"
            );
            assert_eq!(
                view.search.read(cx).value(cx),
                "",
                "Nobody is typing any more"
            );
        });
    })
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn unreadable_library_warning_survives_an_offline_page_until_dismissed() -> Result<()> {
    use std::{fs, io::Write};

    super::run_window_test("Unreadable library", None, |cx| {
        let directory = crate::dirs::data().unwrap();
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("library.json");
        let broken = b"{\"liked\":[";
        fs::File::create_new(&path)
            .unwrap()
            .write_all(broken)
            .unwrap();
        let window = navigation_window(cx, |view, cx| {
            view.navigate(Route::Explore, cx);
            let request = take_page_request(view);
            deliver_page(view, request, Err("Connection refused".into()), cx);
        });
        cx.spawn(async move |cx| {
            let mut ui = super::NativeWindow { window, cx };
            ui.update(|_, win, _| win.resize(size(px(900.), px(800.))));
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(
                    view.library_error
                        .as_ref()
                        .unwrap()
                        .contains("library.json")
                );
            });
            let close = point(px(818.), px(84.));
            ui.hover(close).await;
            ui.click(close, gpui::MouseButton::Left);
            ui.update(|view, _, _| {
                assert!(view.library_error.is_none());
                assert!(view.sync.page_error.is_some());
            });
            ui.frame().await;
            let retry = point(px(480.), px(446.));
            ui.hover(retry).await;
            ui.click(retry, gpui::MouseButton::Left);
            ui.update(|view, _, cx| {
                reply(view, page("Recovered", "tail"), cx);
                assert!(view.library_error.is_none());
                assert!(view.sync.page_error.is_none());
            });
            assert_eq!(fs::read(path).unwrap(), broken);
        })
    })
}

fn short_window_with_playlist(view: &mut Music, window: &mut Window) -> crate::catalog::Collection {
    window.resize(size(px(1200.), px(480.)));
    view.library.queue.replace(view.page.tracks(), 0);
    view.network = crate::app::window::Network::Offline(
        Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
    );
    crate::catalog::Collection {
        id: "VLwalk".into(),
        title: "Morning walk".into(),
        subtitle: "Playlist".into(),
        thumbnail: None,
        details: Default::default(),
    }
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_saved_playlist_is_clickable_above_the_player_in_a_short_window() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            view.clear_account_state(cx);
            let playlist = short_window_with_playlist(view, window);
            view.library.saved = vec![Arc::new(playlist)].into();
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(96.), px(350.)), gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            let route = super::keyboard::destination(view);
            assert!(matches!(route, Route::Browse(link) if link.id == "VLwalk"));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_short_sidebar_keeps_retry_visible_below_cached_playlists() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.sidebar_playlists = vec![short_window_with_playlist(view, window)];
            view.sync.has_saved_episodes = true;
            view.sidebar_error = Some("Could not refresh playlists".into());
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(px(72.), px(351.)), gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(view.sidebar_error.is_none());
            assert!(
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                    .any(|job| matches!(job.query, Query::SidebarPlaylists))
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn offline_retry_stays_above_the_player_in_a_short_window() -> Result<()> {
    use crate::app::window::Network;

    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(360.), px(480.)));
            view.account = None;
            view.library.queue.replace(view.page.tracks(), 0);
            view.player_open = false;
            view.navigate(Route::Explore, cx);
            let request = take_page_request(view);
            deliver_page(view, request, Err("Connection refused".into()), cx);
            view.network =
                Network::Offline(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
        });
        ui.frame().await;
        // Retry sits below the message, centered with it between the header and the bar.
        let retry = point(px(180.), px(266.));
        ui.hover(retry).await;
        ui.click(retry, gpui::MouseButton::Left);
        ui.update(|view, _, cx| {
            reply(view, page("Recovered", "tail"), cx);
            assert_eq!(view.page.title, "Recovered");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn retry_reloads_explore_after_the_first_request_fails() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(900.), px(800.)));
            view.account = None;
            view.navigate(Route::Explore, cx);
            let request = take_page_request(view);
            deliver_page(view, request, Err("Connection refused".into()), cx);
            // A later, unrelated error must not sit above a Retry that reloads the page.
            view.error = Some("Could not load the playlist".into());
        });
        ui.frame().await;
        // Retry sits 428 to 464 px from the window's top, where the web's offline page
        // puts "Go to downloads".
        let retry = point(px(480.), px(446.));
        ui.hover(retry).await;
        ui.click(retry, gpui::MouseButton::Left);
        ui.update(|view, _, cx| {
            assert!(view.sync.page_error.is_some());
            view.error = None;
            cx.notify();
        });
        ui.frame().await;
        ui.hover(retry).await;
        ui.click(retry, gpui::MouseButton::Left);
        ui.update(|view, _, cx| {
            assert!(matches!(
                reply(view, page("Explore recovered", "explore-tail"), cx),
                Query::Revalidate(query) if matches!(*query, Query::Explore)
            ));
            assert_eq!(view.page.title, "Explore recovered");
            assert!(view.sync.page_error.is_none());
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn skipping_to_an_unprepared_song_offline_keeps_the_offline_page_and_retry() -> Result<()> {
    use crate::app::{PlaybackResult, QueueUpdate};
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(900.), px(800.)));
            super::isolate_playback(view);
            view.player = None;
            view.account = None;
            view.navigate(Route::Explore, cx);
            let request = take_page_request(view);
            deliver_page(view, request, Err("Connection refused".into()), cx);
            // Next while offline: the song's details and its stream both fail to reach YouTube.
            view.active_id = Some(1);
            view.playback_result(
                PlaybackResult::Watch {
                    id: view.playback_generation.load(Ordering::Relaxed),
                    account_revision: view.account_revision,
                    update: QueueUpdate::Preserve,
                    collection: None,
                    result: Err(
                        "Could not reach YouTube Music. Check your connection and try again.: \
                        error sending request: client error (Connect): tcp connect error: \
                        Connection refused (os error 111)"
                            .into(),
                    ),
                    session_rejected: false,
                },
                cx,
            );
            view.player_event(
                crate::player::PlayerEvent::Error {
                    track_id: None,
                    message: crate::player::CONNECTION_FAILED.into(),
                    lookup_failed: false,
                },
                cx,
            );
            let notice = view.notice.clone().unwrap_or_default();
            assert!(
                !notice.contains("error sending request"),
                "The details notice must not show the raw error chain: {notice}"
            );
        });
        ui.frame().await;
        let retry = point(px(480.), px(446.));
        ui.hover(retry).await;
        ui.click(retry, gpui::MouseButton::Left);
        ui.update(|view, _, cx| {
            assert!(
                view.sync.page_error.is_none(),
                "Retry must still be on the offline page and reload it"
            );
            let request = take_page_request(view);
            deliver_page(view, request, Err("Connection refused".into()), cx);
            view.library
                .queue
                .replace(crate::app::sync::tests::page(1, false).tracks(), 0);
            view.back_online(cx);
            assert!(
                view.error.is_none(),
                "Back Online must clear the playback connection error"
            );
            assert!(
                view.notice.is_none(),
                "Back Online must clear the details notice"
            );
            assert!(
                view.playback == crate::app::Playback::Stopped,
                "The connection's return must not start playback"
            );
            assert!(
                view.watch_pending.is_some(),
                "Back Online must load the details the song missed"
            );
            reply(view, page("Explore recovered", "explore-tail"), cx);
            assert_eq!(view.page.title, "Explore recovered");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn back_online_keeps_errors_that_are_not_about_the_connection() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.navigate(Route::Explore, cx);
        let request = take_page_request(view);
        deliver_page(view, request, Err("Connection refused".into()), cx);
        // A failed save over the lost connection still needs the user's attention.
        let failed_save = "Could not save cardigan to YouTube Music history: error sending \
            request: client error (Connect): dns error: failed to lookup address information";
        view.error = Some(failed_save.into());
        view.back_online(cx);
        assert_eq!(view.error.as_deref(), Some(failed_save));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn back_online_reloads_the_offline_page_without_retry() -> Result<()> {
    check_cache(|view, _, cx| {
        view.account = None;
        view.navigate(Route::Explore, cx);
        let request = take_page_request(view);
        deliver_page(view, request, Err("Connection refused".into()), cx);
        let offline = view.network;
        assert!(matches!(offline, super::super::window::Network::Offline(_)));
        view.back_online(cx);
        // The connection check can succeed while the actual page still fails.
        assert!(
            view.network == offline,
            "wait for the page before announcing recovery"
        );
        assert!(view.sync.page_failed_offline(), "Retry should stay visible");
        assert!(
            !view.page_loading(),
            "no progress bar over a background retry"
        );
        view.back_online(cx);
        let retry = take_page_request(view);
        assert!(
            view.catalog_requests.pending.is_empty(),
            "keep the outstanding request"
        );
        deliver_page(view, retry, Err("operation timed out".into()), cx);
        assert!(view.network == offline, "do not restart the banner slide");
        view.back_online(cx);
        assert!(matches!(
            reply(view, page("Explore recovered", "explore-tail"), cx),
            Query::Revalidate(query) if matches!(*query, Query::Explore)
        ));
        assert!(matches!(
            view.network,
            super::super::window::Network::BackOnline(_)
        ));
        assert_eq!(view.page.title, "Explore recovered");
        assert!(view.sync.page_error.is_none());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_sidebar_reply_after_an_outage_retries_only_the_failed_page() -> Result<()> {
    check_cache(|view, _, cx| {
        view.navigate(Route::Home, cx);
        let home = take_page_request(view);
        view.request(Query::SidebarPlaylists, cx);
        let sidebar = view.catalog_requests.pending.try_recv().unwrap();
        assert!(matches!(sidebar.query, Query::SidebarPlaylists));
        deliver_page(view, home, Err("Connection refused".into()), cx);

        // The guide comes back before the connection timer fires.
        deliver_page(view, sidebar, Ok(page("Playlists", "guide-tail")), cx);
        assert_eq!(view.catalog_requests.pending.len(), 1, "retry Home once");
        assert!(matches!(
            reply(view, page("Home recovered", "home-tail"), cx),
            Query::Revalidate(query) if matches!(*query, Query::Home)
        ));
        assert_eq!(view.page.title, "Home recovered");
        assert!(view.sync.page_error.is_none());
        assert!(view.catalog_requests.pending.is_empty());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn continuation_errors_are_not_forward_cached() -> Result<()> {
    check_cache(|view, _, cx| {
        let route = Route::Browse(BrowseLink::new("VLretry", "Retry playlist"));
        view.navigate(route.clone(), cx);
        reply(view, page("Playlist", "retry-tail"), cx);
        view.prefetch_page(100, 100, 0, cx);
        let job = view.catalog_requests.pending.try_recv().unwrap();
        assert!(matches!(job.query, Query::More { .. }));
        deliver_page(view, job, Err("Synthetic continuation failure".into()), cx);
        assert!(view.sync.page_error.is_some());
        view.navigate(Route::Explore, cx);
        view.navigate(route, cx);
        // Its saved first page may show at once, but the visit still reads the page.
        assert!(
            view.catalog_requests.is_loading(CatalogTarget::Page),
            "A page with a continuation error must fetch on forward navigation"
        );
        assert!(view.sync.page_error.is_none());
        assert!(view.error.is_none());
        if view.catalog_requests.is_loading(CatalogTarget::Page) {
            reply(view, page("Retry succeeded", "retry-tail"), cx);
        }
        view.prefetch_page(100, 100, 0, cx);
        reply(
            view,
            crate::app::sync::tests::response(&[("Songs", (100..200).collect())], None, true),
            cx,
        );
        assert_eq!(
            view.rows.len(),
            200,
            "Continuation loading must work again without an explicit reload"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn edited_loaded_and_inflight_pages_are_not_recached() -> Result<()> {
    check_cache(|view, window, cx| {
        let songs = Route::Browse(Section::Songs.link());
        for inflight in [false, true] {
            view.navigate(songs.clone(), cx);
            if !inflight {
                reply(view, page("Songs", "songs-tail"), cx);
            }
            let track = crate::app::sync::tests::page(1, false).tracks().remove(0);
            confirm(
                view,
                window,
                Mutation::SongLibrary { track, save: true },
                cx,
            );
            if inflight {
                reply(view, page("Old songs response", "songs-tail"), cx);
            }
            visit_explore(view, cx);
            view.go_back(cx);
            assert_eq!(
                view.rows.len(),
                100,
                "Back must retain even an unpatchable loaded response"
            );
            assert!(matches!(
                reply(view, page("Revalidated songs", "songs-tail"), cx),
                Query::Revalidate(_)
            ));
            visit_explore(view, cx);
            view.navigate(songs.clone(), cx);
            assert!(
                view.page_loading(),
                "An unpatchable active page must not become a forward cached hit after leaving"
            );
            reply(view, page("Songs after save", "songs-tail"), cx);
            // Remove this valid entry before exercising the initial response in flight.
            view.forward_page.as_mut().unwrap().fetched_at = None;
            visit_explore(view, cx);
        }

        let playlist = Route::Browse(BrowseLink::new("VLmoving", "Moving playlist"));
        view.navigate(playlist.clone(), cx);
        reply(view, page("Playlist", "playlist-tail"), cx);
        confirm(
            view,
            window,
            Mutation::MoveInPlaylist {
                id: "moving".into(),
                set_video_id: "occurrence-0".into(),
                before: Some("unloaded-occurrence".into()),
            },
            cx,
        );
        view.prefetch_page(100, 100, 0, cx);
        reply(
            view,
            crate::app::sync::tests::response(
                &[("Songs", (100..200).collect())],
                Some("deeper-tail"),
                true,
            ),
            cx,
        );
        visit_explore(view, cx);
        view.navigate(playlist, cx);
        assert!(
            view.page_loading(),
            "A continuation reply must not make an unpatchable playlist cacheable again"
        );
        reply(view, page("Playlist after move", "fresh-tail"), cx);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; set YT_MUSIC_NATIVE_TESTS=1; synthetic accounts only"]
fn native_navigation_reuses_pages_and_preserves_account_isolation() -> Result<()> {
    super::run_window_test("Navigation checks", None, |cx| {
        let window = navigation_window(cx, |view, cx| {
            view.navigate(Route::Home, cx);
            reply(view, page("Home recommendations", "home-tail"), cx);
        });
        cx.spawn(async move |cx| {
            let playlist = Route::Browse(BrowseLink::new("VLcached", "Cached playlist"));
            wait_for_presented_frame(window, cx).await;
            window.update(cx, |view, _, cx| {
                let fetched_at = view.sync.page_fetched_at;
                view.navigate(Route::Explore, cx);
                reply(view, page("Explore", "explore-tail"), cx);
                view.navigate(Route::Home, cx);
                assert_eq!(view.page.title, "Home recommendations");
                assert_eq!(view.rows.len(), 100, "Fresh pages must be available synchronously");
                assert_eq!(view.sync.page_fetched_at, fetched_at);
                assert!(view.catalog_requests.pending.is_empty(), "Fresh Home must not reshuffle recommendations");
                assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
                view.navigate(Route::Home, cx);
                assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "Like the web, clicking the current route loads it again");
                reply(view, page("Home recommendations", "home-tail"), cx);
                view.navigate(Route::Explore, cx);
                assert!(view.catalog_requests.pending.is_empty());
                view.navigate(Route::Browse(BrowseLink::new("FEmusic_home", "Home link")), cx);
                assert_eq!(view.page.title, "Home recommendations");
                assert!(view.catalog_requests.pending.is_empty(), "An unfiltered Home link shares the primary Home cache entry");
                assert!(matches!(&view.route, Route::Browse(link) if link.id == "FEmusic_home"), "Cache aliases must not rewrite the route recorded for Back");
            }).unwrap();
            wait_for_presented_frame(window, cx).await;
            window.update(cx, |view, window, cx| {
                assert_eq!(view.page.title, "Home recommendations");
                super::render::capture(window, "cached-home-first-frame");
                view.account = Some(connection(session("first")));
                view.clear_account_state(cx);
                view.navigate(playlist.clone(), cx);
                reply(view, page("Cached playlist", "playlist-tail"), cx);
                let fetched_at = Instant::now().checked_sub(Duration::from_secs(181)).unwrap();
                view.forward_page.as_mut().unwrap().fetched_at = Some(fetched_at);
                let token = view.page.continuation.clone().unwrap();
                view.request(Query::More { token, search: None }, cx);
                reply(view, crate::app::sync::tests::response(&[("Songs", (100..150).collect())], Some("deeper-tail"), false), cx);
                assert_eq!(view.forward_page.as_ref().unwrap().fetched_at, Some(fetched_at), "Loading a continuation must not renew the first page's cache age");
                view.detail_list.state.scroll_to(gpui::ListOffset { item_ix: 80, offset_in_item: px(0.) });
                cx.notify();
            }).unwrap();
            wait_for_presented_frame(window, cx).await;
            window.update(cx, |view, window, cx| {
                let track = view.page.tracks()[0].clone();
                confirm(view, window, Mutation::RateSong { track, rating: Rating::Like }, cx);
                visit_explore(view, cx);
                view.navigate(playlist.clone(), cx);
                assert!(view.sync.page_from_disk, "The visit must open its saved copy, not the reply issued before the rating");
                assert_eq!(view.page.tracks()[0].details.rating, Some(Rating::Like));
                reply(view, page("Fresh playlist", "fresh-tail"), cx);
                assert_eq!(super::page_top(view), (0, px(0.)), "Forward navigation resets scroll");
                view.forward_page.as_mut().unwrap().fetched_at = Some(Instant::now().checked_sub(Duration::from_secs(181)).unwrap());
                view.navigate(Route::Explore, cx);
                view.navigate(playlist.clone(), cx);
                assert_eq!(view.rows.len(), 100, "Stale forward navigation shows its page synchronously");
                reply(view, page("Revisited playlist", "fresh-tail"), cx);
                assert_eq!(view.rows.len(), 100, "Forward refresh replaces expired continuation pages");
                view.navigate(Route::Explore, cx);
                confirm(view, window, Mutation::RemoveFromPlaylist { id: "VLcached".into(), entries: vec![PlaylistEntry { video_id: "00000000000".into(), set_video_id: "occurrence-0".into() }] }, cx);
                view.navigate(playlist.clone(), cx);
                assert!(view.page_loading(), "A playlist with invalidated order or continuations must be evicted");
                assert!(view.catalog_requests.is_loading(CatalogTarget::Page));
                reply(view, page("After edit", "edit-tail"), cx);
                view.navigate(Route::Explore, cx);
                reply(view, page("Explore", "explore-tail"), cx);
                confirm(view, window, Mutation::DeletePlaylist { id: "VLcached".into() }, cx);
                view.navigate(playlist, cx);
                assert!(view.page_loading(), "Deleted playlists must be evicted");
                reply(view, page("Replacement", "replacement-tail"), cx);

                let mut filtered = BrowseLink::new("FEmusic_charts", "Filtered charts");
                filtered.params = Some("workout".into());
                filtered.chart_country = Some("US".into());
                let mut other = filtered.clone();
                other.params = Some("relax".into());
                for (link, title, token) in [(&filtered, "Workout", "workout-tail"), (&other, "Relax", "relax-tail")] {
                    view.navigate(Route::Browse(link.clone()), cx);
                    assert!(view.page_loading(), "Different browse params must not share content");
                    reply(view, page(title, token), cx);
                }
                view.navigate(Route::Browse(filtered.clone()), cx);
                assert_eq!(view.page.title, "Workout");
                assert_eq!(view.page.continuation.as_ref().unwrap().token(), "workout-tail");
                assert!(view.catalog_requests.pending.is_empty());
                let mut renamed = filtered.clone();
                renamed.title = "Another label for Workout".into();
                renamed.accent = Some(0xff0000);
                view.navigate(Route::Browse(BrowseLink::new("VLspacer", "Spacer")), cx);
                reply(view, page("Spacer", "spacer-tail"), cx);
                view.navigate(Route::Browse(renamed), cx);
                assert_eq!(view.page.title, "Workout");
                assert!(view.catalog_requests.pending.is_empty(), "Display labels and colors must not change the request's cache identity");
                filtered.chart_country = Some("CA".into());
                view.navigate(Route::Browse(filtered), cx);
                assert!(view.page_loading(), "Country filters are part of the route");
                reply(view, page("Canada", "canada-tail"), cx);
                for filter in [SearchFilter::Songs, SearchFilter::Albums] {
                    view.navigate(Route::Search(Search { query: "same query".into(), filter, scope: SearchScope::Catalog, params: None }), cx);
                    assert!(view.page_loading(), "Search filters must not collide");
                    reply(view, page("Search", "search-tail"), cx);
                }
                view.navigate(Route::Search(Search { query: "same query".into(), filter: SearchFilter::Songs, scope: SearchScope::Library, params: None }), cx);
                assert!(view.page_loading(), "Search scopes must not collide");
                reply(view, page("Library search", "library-tail"), cx);

                view.navigate(Route::Library(Section::Songs), cx);
                reply(view, page("Songs", "sort-request"), cx);
                let sort = view.page.continuation.clone().unwrap();
                view.request(Query::Reload(sort), cx);
                reply(view, page("Sorted songs", "sorted-tail"), cx);
                view.navigate(Route::Explore, cx);
                reply(view, page("Explore", "explore-tail"), cx);
                view.navigate(Route::Library(Section::Songs), cx);
                assert_eq!(view.page.title, "Sorted songs");
                assert_eq!(view.page.continuation.as_ref().unwrap().token(), "sorted-tail");
                assert!(view.catalog_requests.pending.is_empty());
                view.reload_current_page(cx);
                let job = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(job.query, Query::Revalidate(query) if matches!(&*query, Query::Library(Section::Songs))), "Explicit reload keeps main's route revalidation behavior");
                while view.catalog_requests.pending.try_recv().is_ok() {}
                view.navigate(Route::Saved, cx);
                reply(view, page("Saved collections", "saved-tail"), cx);
                view.navigate(Route::Explore, cx);
                let collection = serde_json::from_value(serde_json::json!({"id":"MPREnew", "title":"New album", "subtitle":"Album"})).unwrap();
                confirm(view, window, Mutation::CollectionLibrary { collection, save: true }, cx);
                view.navigate(Route::Saved, cx);
                assert!(view.page_loading(), "Unpatchable library membership must be evicted before display");
                assert!(view.catalog_requests.is_loading(CatalogTarget::Page), "Saving a new collection must invalidate cached library membership");
                reply(view, page("Updated collections", "updated-tail"), cx);

                view.account = Some(connection(session("second")));
                view.clear_account_state(cx);
                assert!(view.page_cache.is_empty());
                view.navigate(Route::Home, cx);
                assert!(view.page_loading(), "Another account must not see the guest or first account's cached Home");
                reply(view, page("Second account", "second-tail"), cx);
                view.account = None;
                view.clear_account_state(cx);
                view.navigate(Route::Home, cx);
                assert!(view.page_loading(), "Sign-out must not restore the account's Home");
                reply(view, page("Guest again", "guest-tail"), cx);

                for index in 0..14 {
                    view.navigate(Route::Browse(BrowseLink::new(format!("VLlru{index}"), "LRU")), cx);
                    reply(view, page(&format!("Page {index}"), "lru-tail"), cx);
                    assert!(view.page_cache.len() <= 12);
                }
                view.navigate(Route::Browse(BrowseLink::new("VLlru1", "LRU")), cx);
                assert_eq!(view.page.title, "Page 1", "The least recent cached page must survive the outgoing page's insertion");
                assert!(view.catalog_requests.pending.is_empty());
                view.navigate(Route::Browse(BrowseLink::new("VLlru0", "LRU")), cx);
                assert!(view.page_loading(), "The oldest page must be evicted at the cache limit");
                reply(view, page("Evicted page reloaded", "new-tail"), cx);
            }).unwrap();
            wait_for_presented_frame(window, cx).await;
        })
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn back_owns_each_visits_loaded_page_and_ignores_forward_cache() -> Result<()> {
    check_cache(|view, window, cx| {
        let route = Route::Browse(BrowseLink::new("VLsnapshots", "Snapshots"));
        view.navigate(route.clone(), cx);
        reply(view, page("First visit", "first-tail"), cx);
        prefetch_songs(view, 100..200, Some("loaded-tail"), true, cx);
        view.navigate(Route::Explore, cx);
        confirm(
            view,
            window,
            Mutation::RemoveFromPlaylist {
                id: "snapshots".into(),
                entries: vec![PlaylistEntry {
                    video_id: format!("{:011}", 149),
                    set_video_id: "occurrence-149".into(),
                }],
            },
            cx,
        );
        view.navigate(route, cx);
        let mut second = crate::app::sync::tests::page(50, true);
        second.title = "Second visit".into();
        reply(view, second, cx);
        visit_explore(view, cx);
        view.page_cache.clear();
        view.go_back(cx);
        assert_eq!(view.page.title, "Second visit");
        assert_eq!(view.rows.len(), 50);
        assert!(view.catalog_requests.is_loading(CatalogTarget::Page));
        view.go_back(cx);
        view.go_back(cx);
        assert_eq!(view.page.title, "First visit");
        assert_eq!(
            view.rows.len(),
            199,
            "Each visit retains its own loaded tail"
        );
        assert!(
            view.page
                .tracks()
                .iter()
                .all(|track| track.id != format!("{:011}", 149)),
            "Confirmed removals patch stashed tails"
        );
        assert_eq!(
            view.page.continuation.as_ref().unwrap().token(),
            "loaded-tail"
        );
        assert!(
            view.page_cache.is_empty(),
            "Back never populates the forward cache"
        );
        let job = take_page_request(view);
        assert!(
            matches!(job.query, Query::Revalidate(_)),
            "Signed-in Back always revalidates as on main"
        );
        deliver_page(view, job, Err("Synthetic revalidation error".into()), cx);
        visit_explore(view, cx);
        view.go_back(cx);
        assert_eq!(
            view.rows.len(),
            199,
            "A catalog error must not discard Back content"
        );

        let incomplete = Route::Browse(BrowseLink::new("VLincomplete", "Incomplete"));
        view.navigate(incomplete.clone(), cx);
        // A visit whose page never arrived leaves Back nothing to restore.
        let job = take_page_request(view);
        deliver_page(view, job, Err("Synthetic page failure".into()), cx);
        assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLincomplete"));
        visit_explore(view, cx);
        view.page_cache.push_back(crate::app::CachedPage {
            route: incomplete,
            account_revision: view.account_revision,
            account_generation: view.account_generation,
            history_generation: view.history_generation,
            page: Arc::new(page("Must not restore from forward cache", "wrong-tail")),
            fetched_at: Instant::now(),
            coverage: Default::default(),
        });
        let cache_len = view.page_cache.len();
        view.go_back(cx);
        assert!(
            view.rows.is_empty(),
            "Back without a snapshot fetches fresh as on main"
        );
        assert_eq!(
            view.page_cache.len(),
            cache_len,
            "Back never consumes forward cache entries"
        );
        assert!(matches!(
            reply(view, page("Fetched incomplete", "fresh-tail"), cx),
            Query::Browse(_)
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn refresh_after_back_supersedes_the_forward_cache_entry() -> Result<()> {
    check_cache_window(async |mut ui| {
        for leave_with_back in [false, true] {
            let link = BrowseLink::new(format!("VLrefresh-{leave_with_back}"), "Playlist");
            let route = Route::Browse(link.clone());
            ui.update(|view, _, cx| {
                assert!(matches!(view.route, Route::Explore));
                view.navigate(route.clone(), cx);
                reply(view, page("Original", "original-tail"), cx);
                view.navigate(Route::Home, cx);
                reply_if_loading(view, "Home", "home-tail", cx);
            });
            ui.frame().await;
            ui.key("alt-left").await;
            ui.update(|view, _, cx| {
                assert_eq!(view.page.title, "Original");
                assert!(matches!(reply(view, page("Refreshed", "refreshed-tail"), cx),
                    Query::Revalidate(query) if matches!(query.as_ref(), Query::Browse(target) if target == &link)));
                assert_eq!(view.page.title, "Refreshed");
            });
            if leave_with_back {
                ui.frame().await;
                ui.key("alt-left").await;
            }
            ui.update(|view, _, cx| {
                if !leave_with_back {
                    view.navigate(Route::Explore, cx);
                }
                view.navigate(route.clone(), cx);
                // The disk keeps the newest read, so only the forward entry is stale.
                assert_ne!(
                    view.page.title, "Original",
                    "A newer Back response supersedes the old forward entry"
                );
                let read = reply(view, page("Current", "current-tail"), cx);
                let read = match read {
                    Query::Revalidate(inner) => *inner,
                    read => read,
                };
                assert!(matches!(read, Query::Browse(target) if target == link));

                view.navigate(Route::Home, cx);
                reply_if_loading(view, "Home", "home-tail", cx);
                view.navigate(route.clone(), cx);
                assert_eq!(
                    view.page.title, "Current",
                    "A newer forward visit can be reused"
                );
                assert_eq!(
                    view.page.continuation.as_ref().unwrap().token(),
                    "current-tail"
                );
                assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));

                visit_explore(view, cx);
            });
        }
    })
}

const LIBRARY_SONGS: Route = Route::Library(Section::Songs);
const ALPHABETICAL: &str = "A to Z";
const SORT_CURSOR: &str = "alphabetical";
const VISIT_HEAD_ROWS: usize = 64;

fn song_visit_page(view: &Music, title: &str, rows: Vec<usize>, tail: &str, sorted: bool) -> Page {
    let mut page = crate::app::sync::tests::response(&[("Songs", rows)], Some(tail), false);
    page.title = title.into();
    page.library = Some(LibraryFilters {
        sort: vec![SortChoice {
            label: ALPHABETICAL.into(),
            selected: sorted,
            reload: Some(super::session_cursor(view, SORT_CURSOR)),
        }],
        ..Default::default()
    });
    page
}

#[derive(Debug, PartialEq)]
struct Viewport {
    top_song: String,
    offset_in_row: gpui::Pixels,
}

fn song_viewport(view: &Music) -> Viewport {
    let top = view.detail_list.state.logical_scroll_top();
    Viewport {
        top_song: view.row_at(top.item_ix).id().into(),
        offset_in_row: top.offset_in_item,
    }
}

struct SongVisit {
    title: &'static str,
    songs: Vec<usize>,
    tail: String,
    sorted: bool,
    viewport: Viewport,
}

impl SongVisit {
    fn check(&self, view: &Music) {
        assert!(
            view.route == LIBRARY_SONGS,
            "{}: history destination",
            self.title
        );
        assert_eq!(view.page.title, self.title, "visit title");
        assert_song_rows(view, self.songs.iter().copied());
        assert_eq!(
            view.page.continuation.as_ref().map(Continuation::token),
            Some(self.tail.as_str())
        );
        assert_eq!(
            view.page.selected_sort().map(|sort| sort.label.as_str()),
            self.sorted.then_some(ALPHABETICAL),
            "{}: selected sort",
            self.title,
        );
        let after = song_viewport(view);
        assert_eq!(
            after.top_song, self.viewport.top_song,
            "{}: top visible song",
            self.title
        );
        assert!(
            f32::from(after.offset_in_row - self.viewport.offset_in_row).abs() < 1.,
            "{}: viewport changed from {:?} to {after:?}",
            self.title,
            self.viewport,
        );
    }
}

fn assert_song_rows(view: &Music, songs: impl Iterator<Item = usize>) {
    assert!(
        view.row_items()
            .map(|item| item.id().parse::<usize>().unwrap())
            .eq(songs),
        "{}: visible songs must belong to this visit, including its continuation",
        view.page.title,
    );
}

async fn scroll_song_visit(
    window: gpui::WindowHandle<Music>,
    cx: &mut gpui::AsyncApp,
    distance: f32,
) -> Viewport {
    cx.update_window(window.into(), |_, window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: point(window.viewport_size().width * 0.7, px(400.)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-distance))),
                modifiers: Default::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            }),
            cx,
        );
    })
    .unwrap();
    wait_for_presented_frame(window, cx).await;
    window.update(cx, |view, _, _| song_viewport(view)).unwrap()
}

fn acknowledge_unrelated_song_rating(
    view: &mut Music,
    window: &mut Window,
    cx: &mut Context<Music>,
) {
    confirm(
        view,
        window,
        Mutation::RateSong {
            track: crate::app::sync::tests::page(1, false).tracks().remove(0),
            rating: Rating::Like,
        },
        cx,
    );
}

async fn load_song_visit(
    window: gpui::WindowHandle<Music>,
    cx: &mut gpui::AsyncApp,
    title: &'static str,
    rows: std::ops::Range<usize>,
    sorted: bool,
    distance: f32,
) -> (SongVisit, u64) {
    let first_tail = format!("{title}-next");
    let loaded_tail = format!("{title}-loaded");
    let head = rows.start..rows.start + VISIT_HEAD_ROWS;
    let tail = head.end..rows.end;
    let mut songs: Vec<_> = head.clone().collect();
    let generation = window.update(cx, |view, _, cx| {
        view.disk_page_cache.invalidate(CacheKey::Library(Section::Songs));
        view.navigate(LIBRARY_SONGS, cx);
        assert!(view.page_loading(), "An older generation cannot supply a new visit");
        let job = take_page_request(view);
        assert!(matches!(job.query, Query::Library(Section::Songs)));
        let generation = job.account_generation;
        deliver_page(view, job, Ok(song_visit_page(view, title, songs.clone(), &first_tail, false)), cx);
        if sorted {
            songs.reverse();
            view.request(Query::Reload(super::session_cursor(view, SORT_CURSOR)), cx);
            let page = song_visit_page(view, title, songs.clone(), &first_tail, true);
            assert!(matches!(reply(view, page, cx), Query::Reload(token) if token.token() == SORT_CURSOR));
        }
        let query = prefetch_songs(view, tail.clone(), Some(&loaded_tail), false, cx);
        assert!(matches!(query, Query::More { token, .. } if token.token() == first_tail));
        generation
    }).unwrap();
    wait_for_presented_frame(window, cx).await;
    let viewport = scroll_song_visit(window, cx, distance).await;
    assert!(
        tail.contains(&viewport.top_song.parse().unwrap()),
        "the wheel must reach a loaded continuation: {viewport:?}"
    );
    songs.extend(tail);
    (
        SongVisit {
            title,
            songs,
            tail: loaded_tail,
            sorted,
            viewport,
        },
        generation,
    )
}

fn revalidation_query(job: &super::super::Job) -> &Query {
    let Query::Revalidate(query) = &job.query else {
        panic!("Expected a revalidation request");
    };
    query
}

fn check_home_history_visit(view: &Music) {
    assert!(view.route == Route::Home);
    assert_eq!(view.page.title, "Between visits");
    assert_song_rows(view, 0..100);
    assert_eq!(
        view.page.continuation.as_ref().map(Continuation::token),
        Some("divider-tail")
    );
    assert!(view.page.selected_sort().is_none());
    revalidation_query(&take_page_request(view));
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn history_restores_each_visit_while_reads_complete_out_of_order() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        for (first_sorted, late_first) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let (mut earlier, earlier_generation) = load_song_visit(
                window,
                ui.cx,
                "Earlier songs",
                1000..1108,
                first_sorted,
                4217.,
            )
            .await;
            ui.update(|view, window, cx| {
                earlier.check(view);
                view.navigate(Route::Home, cx);
                acknowledge_unrelated_song_rating(view, window, cx);
                reply_if_loading(view, "Between visits", "divider-tail", cx);
            });
            ui.frame().await;

            let (later, later_generation) =
                load_song_visit(window, ui.cx, "Later songs", 2000..2122, true, 4435.).await;
            assert!(later_generation > earlier_generation);
            ui.update(|view, _, cx| {
                later.check(view);
                visit_explore(view, cx);
            });
            ui.frame().await;

            ui.key("alt-left").await;
            let late = ui.update(|view, _, _| {
                later.check(view);
                take_page_request(view)
            });
            ui.key("alt-left").await;
            ui.update(|view, _, _| check_home_history_visit(view));

            ui.key("alt-left").await;
            ui.update(|view, _, cx| {
                earlier.check(view);
                let job = take_page_request(view);
                assert_eq!(job.account_generation, late.account_generation);
                assert!(
                    match revalidation_query(&job) {
                        Query::Reload(token) => earlier.sorted && token.token() == SORT_CURSOR,
                        Query::Library(Section::Songs) => !earlier.sorted,
                        _ => false,
                    },
                    "Back must revalidate the sort selected on this visit"
                );

                let stale = song_visit_page(
                    view,
                    "Late later visit",
                    vec![9999],
                    "wrong-tail",
                    !earlier.sorted,
                );
                // The service inserted a row ahead of the already-loaded continuation.
                let head = std::iter::once(999)
                    .chain(earlier.songs.iter().take(VISIT_HEAD_ROWS).copied())
                    .collect();
                let fresh = song_visit_page(
                    view,
                    "Earlier songs refreshed",
                    head,
                    "revalidated-next",
                    earlier.sorted,
                );
                if late_first {
                    deliver_page(view, late, Ok(stale), cx);
                    earlier.check(view);
                    assert!(view.catalog_requests.is_loading(CatalogTarget::Page));
                    deliver_page(view, job, Ok(fresh), cx);
                } else {
                    deliver_page(view, job, Ok(fresh), cx);
                    deliver_page(view, late, Ok(stale), cx);
                }
            });
            earlier.title = "Earlier songs refreshed";
            earlier.songs.insert(0, 999);
            ui.frame().await;
            ui.update(|view, _, _| earlier.check(view));

            ui.key("alt-right").await;
            ui.update(|view, _, _| check_home_history_visit(view));
            ui.key("alt-right").await;
            ui.update(|view, _, cx| {
                later.check(view);
                revalidation_query(&take_page_request(view));
                visit_explore(view, cx);
            });
            ui.frame().await;
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn an_earlier_generation_reply_cannot_enter_the_forward_cache() -> Result<()> {
    check_cache(|view, window, cx| {
        let songs = Route::Library(Section::Songs);
        for append in [false, true] {
            view.navigate(songs.clone(), cx);
            if append {
                reply(view, page("Before rating", "before-tail"), cx);
                view.prefetch_page(100, 100, 0, cx);
            }
            let old_read = take_page_request(view);
            assert_eq!(matches!(old_read.query, Query::More { .. }), append);
            acknowledge_unrelated_song_rating(view, window, cx);
            assert!(view.account_generation > old_read.account_generation);
            let data = crate::app::sync::tests::response(
                &[("Songs", (100..130).collect())],
                Some("old-generation-tail"),
                false,
            );
            deliver_page(view, old_read, Ok(data), cx);
            assert_eq!(view.rows.len(), if append { 130 } else { 30 });
            visit_explore(view, cx);
            // A separate guard also rejects older generations on lookup.
            assert!(view.page_cache.iter().all(|entry| entry.route != songs));
            view.navigate(songs.clone(), cx);
            assert!(view.page_loading());
            assert!(matches!(
                take_page_request(view).query,
                Query::Library(Section::Songs)
            ));
            visit_explore(view, cx);
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn default_order_revalidation_clears_the_sort_on_an_expired_revisit() -> Result<()> {
    check_cache_window(async |mut ui| {
        let songs = Route::Library(Section::Songs);
        ui.update(|view, _, cx| {
            view.navigate(songs.clone(), cx);
            let default =
                song_visit_page(view, "Default", (0..64).collect(), "default-tail", false);
            reply(view, default.clone(), cx);
            view.request(Query::Reload(super::session_cursor(view, SORT_CURSOR)), cx);
            let sorted = song_visit_page(view, "Sorted", (100..164).collect(), "sorted-tail", true);
            reply(view, sorted, cx);
            assert_eq!(view.page.selected_sort().unwrap().label, ALPHABETICAL);

            // The server stopped honoring the old sort and returned default order.
            view.revalidate_page(cx);
            assert!(matches!(reply(view, default, cx), Query::Revalidate(query)
                if matches!(query.as_ref(), Query::Reload(token) if token.token() == SORT_CURSOR)));
            assert!(view.page.selected_sort().is_none());
        });
        ui.frame().await;
        ui.key(crate::input::secondary!("r")).await;
        ui.update(|view, _, cx| {
            let default = song_visit_page(
                view,
                "Default refreshed",
                (200..264).collect(),
                "new-tail",
                false,
            );
            assert!(matches!(reply(view, default, cx), Query::Revalidate(query)
                if matches!(*query, Query::Library(Section::Songs))));
            view.forward_page.as_mut().unwrap().fetched_at =
                Instant::now().checked_sub(Duration::from_secs(181));
            view.navigate(Route::Home, cx);
            view.navigate(songs, cx);
            assert_eq!(view.page.title, "Default refreshed");
            assert!(view.page.selected_sort().is_none());
            assert_eq!(view.page.continuation.as_ref().unwrap().token(), "new-tail");
            assert!(
                matches!(
                    take_page_request(view).query,
                    Query::Library(Section::Songs)
                ),
                "An expired visit must refresh in the last displayed order"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn library_selections_request_their_own_sections_and_open_the_saved_show() -> Result<()> {
    use crate::catalog::{
        Row, parse_page,
        tests::{episode_row, library_page},
    };
    use serde_json::json;

    check_cache(|view, _, cx| {
        let categories = [
            ("Podcasts", "FEmusic_library_non_music_audio_list"),
            ("Channels", "FEmusic_library_non_music_audio_channels_list"),
        ];
        let landing = parse_page(&library_page(&categories, None), "Library").unwrap();
        let chips = landing.library.unwrap().chips;
        let collection = |id, title| {
            json!({"musicTwoRowItemRenderer":{
                "title":{"simpleText":title}, "navigationEndpoint":{"browseEndpoint":{"browseId":id}}
            }})
        };
        for (section, row, item_id) in [
            (
                Section::Podcasts,
                collection("MPSPPLshow", "Saved show"),
                "MPSPPLshow",
            ),
            (Section::Episodes, episode_row(), "abcdefghijk"),
            (
                Section::Channels,
                collection("UCchannel", "Channel"),
                "UCchannel",
            ),
        ] {
            let (route, id, params) = match section {
                Section::Podcasts => (
                    Route::of_link(chips[0].target.clone()),
                    categories[0].1,
                    None,
                ),
                Section::Channels => (
                    Route::of_link(chips[1].target.clone()),
                    categories[1].1,
                    Some("ggMCCAQ%3D"),
                ),
                _ => (Route::Library(Section::Episodes), "VLSE", None),
            };
            view.navigate(route, cx);
            let data = json!({"contents":[{"gridRenderer":{"items":[row]}}]});
            let Query::Library(requested) =
                reply(view, parse_page(&data, section.title()).unwrap(), cx)
            else {
                panic!("expected a library request for {section:?}");
            };
            assert_eq!(requested, section);
            let link = requested.link();
            assert_eq!((link.id.as_str(), link.params.as_deref()), (id, params));
            assert_eq!(view.row_at(0).id(), item_id);
        }
        // A fresh cached visit in the opposite order must restore that section's rows.
        for (section, item) in [
            (Section::Episodes, "abcdefghijk"),
            (Section::Podcasts, "MPSPPLshow"),
        ] {
            view.navigate(Route::Library(section), cx);
            assert_eq!(view.row_at(0).id(), item);
        }
        let Row::Collection(show) = view.row_at(0) else {
            panic!("expected a saved show")
        };
        assert!(view.is_saved(show));
        view.play_item(0, cx);
        assert!(
            matches!(reply(view, page("Saved show", "next"), cx), Query::Browse(link) if link.id == "MPSPPLshow" && link.title == "Saved show")
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn unsubscribing_in_the_library_removes_the_channel() -> Result<()> {
    use crate::catalog::{Row, parse_page};
    use serde_json::json;

    check_cache(|view, window, cx| {
        for section in [Section::Channels, Section::Profiles] {
            view.navigate(Route::Library(section), cx);
            let data = json!({"contents":[{"gridRenderer":{"items":[
                {"musicTwoRowItemRenderer":{
                    "title":{"simpleText":"Channel"},
                    "navigationEndpoint":{"browseEndpoint":{"browseId":"UCchannel"}}
                }}
            ]}}]});
            reply(view, parse_page(&data, section.title()).unwrap(), cx);
            let Row::Collection(channel) = view.row_at(0) else {
                panic!("expected a channel in {section:?}")
            };
            let collection = channel.as_ref().clone();
            assert!(view.is_saved(&collection), "{section:?} offered Subscribe");
            let mut found_in_search = collection.clone();
            found_in_search.id = "UCother".into();
            assert!(!view.is_saved(&found_in_search));
            confirm(
                view,
                window,
                Mutation::CollectionLibrary {
                    collection,
                    save: false,
                },
                cx,
            );
            assert!(view.rows.is_empty(), "{section:?} kept the channel");
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn library_refresh_keeps_the_selected_order_and_its_continuation() -> Result<()> {
    check_cache(|view, _, cx| {
        let songs = LIBRARY_SONGS;
        let session = view.account.as_ref().unwrap().session.clone();
        let library = |selected, range: std::ops::Range<_>, tail| {
            let mut page =
                crate::app::sync::tests::response(&[("Songs", range.collect())], Some(tail), false);
            page.library = Some(LibraryFilters {
                sort: [("Recently saved", "saved"), (ALPHABETICAL, SORT_CURSOR)]
                    .into_iter()
                    .map(|(label, token)| SortChoice {
                        label: label.into(),
                        selected: selected == label,
                        reload: Continuation::from_response(
                            token,
                            &serde_json::Value::Null,
                            Some(session.clone()),
                        )
                        .ok(),
                    })
                    .collect(),
                ..Default::default()
            });
            page
        };
        let default = library("Recently saved", 20..23, "saved-next");
        let sorted = library("A to Z", 0..3, "alphabetical-next");
        let tail = crate::app::sync::tests::response(
            &[("Songs", (3..6).collect())],
            Some("alphabetical-deeper"),
            false,
        );
        view.navigate(songs.clone(), cx);
        reply(view, default.clone(), cx);
        let sort = view.page.library.as_ref().unwrap().sort[1]
            .reload
            .clone()
            .unwrap();
        view.request(Query::Reload(sort), cx);
        reply(view, sorted.clone(), cx);
        view.request(
            Query::More {
                token: view.page.continuation.clone().unwrap(),
                search: None,
            },
            cx,
        );
        reply(view, tail.clone(), cx);

        view.revalidate_page(cx);
        let job = take_page_request(view);
        let alphabetic = matches!(revalidation_query(&job), Query::Reload(token) if token.token() == SORT_CURSOR);
        let response = if alphabetic {
            sorted.clone()
        } else {
            default.clone()
        };
        deliver_page(view, job, Ok(response), cx);
        let titles = view
            .page
            .tracks()
            .into_iter()
            .map(|track| track.title)
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            ["Song 1", "Song 2", "Song 3", "Song 4", "Song 5", "Song 6"]
        );
        assert_eq!(
            view.page.continuation.as_ref().unwrap().token(),
            "alphabetical-deeper"
        );

        view.navigate(Route::Explore, cx);
        let entry = view
            .page_cache
            .iter_mut()
            .find(|entry| entry.route == songs)
            .unwrap();
        entry.fetched_at = Instant::now()
            .checked_sub(Duration::from_secs(181))
            .unwrap();
        view.navigate(songs, cx);
        assert!(
            matches!(reply(view, sorted.clone(), cx), Query::Reload(token) if token.token() == SORT_CURSOR)
        );

        view.navigate(Route::Explore, cx);
        view.go_back(cx);
        assert!(
            matches!(reply(view, sorted.clone(), cx), Query::Revalidate(query) if matches!(query.as_ref(), Query::Reload(token) if token.token() == SORT_CURSOR))
        );
        view.reload_current_page(cx);
        assert!(
            matches!(reply(view, sorted.clone(), cx), Query::Revalidate(query) if matches!(query.as_ref(), Query::Reload(token) if token.token() == SORT_CURSOR))
        );
        view.request(
            Query::More {
                token: view.page.continuation.clone().unwrap(),
                search: None,
            },
            cx,
        );
        reply(view, tail, cx);

        // A response in a different order must take its own continuation.
        view.revalidate_page(cx);
        reply(view, default, cx);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(
            view.page.continuation.as_ref().unwrap().token(),
            "saved-next"
        );
    })
}

#[test]
#[ignore = "requires an isolated desktop; synthetic sorted song table"]
fn revalidating_a_sorted_song_table_keeps_the_playlist_cover_hidden() -> Result<()> {
    use crate::catalog::SortChoice;

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let route = Route::Browse(BrowseLink::new("VLOLAK_artist_songs", "Songs"));
            view.navigate(route, cx);
            let sort_az = super::session_cursor(view, "sort-az");
            let sort_default = super::session_cursor(view, "sort-default");
            let mut initial = crate::app::sync::tests::page(3, false);
            initial.title = "Songs".into();
            initial.header = None;
            initial.playlist_sort = vec![
                SortChoice {
                    label: "Default".into(),
                    selected: true,
                    reload: None,
                },
                SortChoice {
                    label: "A to Z".into(),
                    selected: false,
                    reload: Some(sort_az.clone()),
                },
            ];
            reply(view, initial, cx);
            assert!(view.song_table());

            let mut sorted = crate::app::sync::tests::page(3, false);
            sorted.title = "Playlist".into();
            sorted.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Playlist"}
                }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            sorted.playlist_sort = vec![
                SortChoice {
                    label: "Default".into(),
                    selected: false,
                    reload: Some(sort_default),
                },
                SortChoice {
                    label: "A to Z".into(),
                    selected: true,
                    reload: Some(sort_az.clone()),
                },
            ];

            view.request(Query::Reload(sort_az), cx);
            assert!(matches!(reply(view, sorted.clone(), cx), Query::Reload(_)));
            assert!(view.page.header.is_none());
            assert_eq!(view.page.title, "Songs");

            view.reload_current_page(cx);
            assert!(matches!(
                reply(view, sorted, cx),
                Query::Revalidate(inner) if matches!(inner.as_ref(), Query::Reload(_))
            ));
            assert!(
                view.page.header.is_none(),
                "revalidating a sorted song table must not restore the underlying playlist cover"
            );
            assert_eq!(view.page.title, "Songs");
        });
    })
}

const COVERS: [(&str, &str, &str); 5] = [
    (
        "Road trip",
        "Synthetic account • 42 songs",
        "https://i.ytimg.com/vi/native-picker-0/cover.png",
    ),
    (
        "Late night",
        "Synthetic account • 18 songs",
        "https://i.ytimg.com/vi/native-picker-1/cover.png",
    ),
    (
        "Focus",
        "Synthetic account • 7 songs",
        "https://i.ytimg.com/vi/native-picker-2/cover.png",
    ),
    (
        "Gym",
        "Synthetic account • 63 songs",
        "https://i.ytimg.com/vi/native-picker-3/cover.png",
    ),
    (
        "Sunday morning",
        "Synthetic account • 12 songs",
        "https://i.ytimg.com/vi/native-picker-4/cover.png",
    ),
];

fn picker_playlists(prefix: &str) -> Vec<crate::catalog::Collection> {
    COVERS
        .iter()
        .enumerate()
        .map(|(index, &(title, subtitle, url))| {
            let cover = image::RgbaImage::from_fn(96, 96, |x, y| {
                image::Rgba([80 + index as u8 * 30, (x * 2) as u8, (y * 2) as u8, 255])
            });
            super::cache_artwork(url, cover);
            crate::catalog::Collection {
                id: format!("VL{prefix}{index}"),
                title: title.into(),
                subtitle: subtitle.into(),
                thumbnail: Some(url.into()),
                details: crate::catalog::CollectionDetails {
                    editable: true,
                    ..Default::default()
                },
            }
        })
        .collect()
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn keyboard_reaches_offscreen_save_destinations() -> Result<()> {
    check_cache_window(async |mut ui| {
        let submitted = ui.update(|view, window, cx| {
            let (commands, submitted) = async_channel::bounded(1);
            view.account_commands = commands;
            view.sidebar_playlists = (0..40)
                .map(|index| crate::catalog::Collection {
                    id: format!("VLPLkeyboard-{index}"),
                    title: format!("Playlist {index:02}"),
                    subtitle: String::new(),
                    thumbnail: None,
                    details: crate::catalog::CollectionDetails {
                        editable: true,
                        ..Default::default()
                    },
                })
                .collect();
            let tracks = view.page.tracks()[..2].to_vec();
            view.playlist_picker(tracks, window, cx);
            submitted
        });
        ui.frame().await;
        // Close is the first stop, then the playlist destinations in order.
        for _ in 0..18 {
            ui.key("tab").await;
        }
        ui.key("shift-tab").await;
        ui.key("enter").await;
        let account::Command::Apply { mutation, .. } = submitted
            .try_recv()
            .expect("Enter must select the destination reached with Tab")
        else {
            panic!("Expected the add-to-playlist command");
        };
        assert!(
            matches!(&*mutation, Mutation::AddToPlaylist { id, .. } if id == "PLkeyboard-15"),
            "Tab and Shift+Tab must reach the expected offscreen destination. Got {:?}",
            mutation.key(),
        );

        ui.update(|view, window, cx| {
            let tracks = view.page.tracks()[..2].to_vec();
            view.playlist_picker(tracks, window, cx);
        });
        ui.frame().await;
        ui.key("tab").await;
        ui.key("tab").await;
        ui.update(|view, window, cx| {
            let job = playlist_choices_job(view);
            let mut destinations = view.playlist_picker_choices().rows(0..40);
            destinations.rotate_left(1);
            view.playlist_choices_result(
                CatalogResult::fixture(
                    job,
                    Ok(crate::playlist_choices::Choices {
                        destinations,
                        ..Default::default()
                    }),
                ),
                Some(window),
                cx,
            );
        });
        ui.frame().await;
        ui.key("enter").await;
        let account::Command::Apply { mutation, .. } = submitted
            .try_recv()
            .expect("Enter must retain its destination after a reorder")
        else {
            panic!("Expected the add-to-playlist command");
        };
        assert!(
            matches!(&*mutation, Mutation::AddToPlaylist { id, .. } if id == "PLkeyboard-0"),
            "A refreshed list must not move focus to a different playlist"
        );

        ui.update(|view, window, cx| {
            view.recent_playlists = (0..8).map(|i| format!("PLkeyboard-{i}")).collect();
            let tracks = view.page.tracks()[..2].to_vec();
            view.playlist_picker(tracks, window, cx);
        });
        ui.frame().await;
        // Close, then the eight Recent cards.
        for _ in 0..9 {
            ui.key("tab").await;
        }
        ui.update(|_, window, _| window.resize(size(px(360.), px(480.))));
        ui.frame().await;
        ui.update(|view, _, _| {
            let strip = &view.overlay_scroll;
            let card = strip.bounds_for_item(7).expect("Last Recent playlist");
            let right = card.right() + strip.offset().x;
            assert!(
                right < strip.bounds().right(),
                "The focused playlist and its ring must fit after resize"
            );
        });
        ui.key("enter").await;
        let account::Command::Apply { mutation, .. } =
            submitted.try_recv().expect("Recent playlist save")
        else {
            panic!("Expected the add-to-playlist command");
        };
        assert!(matches!(&*mutation, Mutation::AddToPlaylist { id, .. } if id == "PLkeyboard-7"));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn refreshing_save_destinations_does_not_retarget_a_mouse_click() -> Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let submitted = ui.update(|view, window, cx| {
            let (commands, submitted) = async_channel::bounded(1);
            view.account_commands = commands;
            view.sidebar_playlists = ["First", "Second"]
                .into_iter()
                .map(|name| crate::catalog::Collection {
                    id: format!("VLPL{name}"),
                    title: name.into(),
                    subtitle: String::new(),
                    thumbnail: None,
                    details: crate::catalog::CollectionDetails {
                        editable: true,
                        ..Default::default()
                    },
                })
                .collect();
            view.playlist_picker(view.page.tracks()[..2].to_vec(), window, cx);
            submitted
        });
        ui.frame().await;
        let position = ui.update(|view, _, _| {
            let scroll = view.picker_scroll.0.borrow();
            let bounds = scroll.base_handle.bounds();
            let row_height = scroll.last_item_size.unwrap().item.height;
            point(bounds.center().x, bounds.top() + row_height / 2.)
        });
        let dispatch = |event, cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_event(event, cx)
            })
            .unwrap();
        };
        let down = || {
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            })
        };
        let up = || {
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
            })
        };
        dispatch(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Default::default(),
            }),
            ui.cx,
        );
        dispatch(down(), ui.cx);
        ui.frame().await;
        ui.update(|view, window, cx| {
            let job = playlist_choices_job(view);
            let mut destinations = view.playlist_picker_choices().rows(0..2);
            destinations.swap(0, 1);
            view.playlist_choices_result(
                CatalogResult::fixture(
                    job,
                    Ok(crate::playlist_choices::Choices {
                        destinations,
                        ..Default::default()
                    }),
                ),
                Some(window),
                cx,
            );
        });
        ui.frame().await;
        dispatch(up(), ui.cx);
        assert!(
            submitted.is_empty(),
            "Releasing on a different destination must not save"
        );
        ui.frame().await;
        dispatch(down(), ui.cx);
        dispatch(up(), ui.cx);
        let account::Command::Apply { mutation, .. } = submitted
            .try_recv()
            .expect("A new click must select the refreshed destination")
        else {
            panic!("Expected the add-to-playlist command");
        };
        assert!(matches!(&*mutation, Mutation::AddToPlaylist { id, .. } if id == "PLSecond"));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_picker_scrolls_its_full_width_without_moving_the_background() -> Result<()> {
    use gpui::{MouseButton, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate(Route::Library(Section::Songs), cx);
            reply(view, page("Songs", "songs-tail"), cx);
            view.sidebar_playlists = (0..40)
                .map(|index| crate::catalog::Collection {
                    id: format!("VLscroll{index}"),
                    title: format!("Playlist {index:02}"),
                    subtitle: "Synthetic account • 30 songs".into(),
                    thumbnail: None,
                    details: crate::catalog::CollectionDetails {
                        editable: true,
                        ..Default::default()
                    },
                })
                .collect();
            let track = view.page.tracks()[0].clone();
            view.playlist_picker(vec![track], window, cx);
        });
        ui.frame().await;
        let background = ui.update(|view, _, _| {
            assert!(view.detail_list.state.max_offset_for_scrollbar().y > px(0.));
            super::page_top(view)
        });
        let (before, scale) = ui.update(|_, window, _| {
            (
                super::render::capture(window, "playlist-scroll-before"),
                window.scale_factor(),
            )
        });
        let device = |n: u32| (n as f32 * scale).round() as u32;
        let mut offset = px(0.);
        for (name, position) in [
            ("list-right", point(px(800.), px(400.))),
            ("list-left", point(px(490.), px(400.))),
            ("backdrop", point(px(1000.), px(400.))),
        ] {
            ui.dispatch([PlatformInput::Scroll(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
                modifiers: Default::default(),
                touch_phase: TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            })]);
            ui.frame().await;
            let next = ui.update(|view, _, _| {
                assert_eq!(
                    super::page_top(view),
                    background,
                    "Scrolling {name} must not move the page behind Save to playlist"
                );
                view.picker_scroll.0.borrow().base_handle.offset().y
            });
            if name == "backdrop" {
                assert_eq!(
                    next, offset,
                    "Scrolling outside must leave the picker in place"
                );
                continue;
            }
            assert!(
                next < offset,
                "Scrolling {name} must move the playlist rows"
            );
            offset = next;
            if name == "list-right" {
                let image = ui.update(|_, window, _| {
                    super::render::capture(window, "playlist-scroll-list-right")
                });
                let changed = |left, top, right, bottom| {
                    (device(top)..device(bottom))
                        .map(|y| {
                            (device(left)..device(right))
                                .filter(|&x| before.get_pixel(x, y) != image.get_pixel(x, y))
                                .count()
                        })
                        .sum::<usize>()
                };
                assert!(
                    changed(470, 250, 780, 550) > 100,
                    "The playlist rows must repaint"
                );
                assert_eq!(
                    changed(458, 675, 822, 727),
                    0,
                    "Scrolling playlist rows must not paint into the New playlist footer"
                );
            }
        }
        ui.click(point(px(380.), px(400.)), MouseButton::Right);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                matches!(
                    view.overlay_kind(),
                    Some(crate::app::Overlay::PlaylistPicker { .. })
                ),
                "Right-clicking the dimmed page must not replace the dialog with a song menu"
            );
        });
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(560.)));
            view.catalog_requests.playlist_choices_error = Some(
                "Could not connect to YouTube Music. Check your connection and try again.".into(),
            );
            cx.notify();
        });
        ui.frame().await;
        let compact = ui
            .update(|_, window, _| super::render::capture(window, "playlist-scroll-retry-compact"));
        let x = device(450);
        let panel = compact.get_pixel(x, compact.height() / 2);
        assert_ne!(
            compact.get_pixel(x, 0),
            panel,
            "The dialog must fit above the top edge"
        );
        assert_ne!(
            compact.get_pixel(x, compact.height() - 1),
            panel,
            "Retry and New playlist must fit above the bottom edge"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts and artwork only"]
fn save_to_playlist_opens_from_loaded_playlists_and_confirms_with_a_toast() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.sidebar_playlists = picker_playlists("synthetic");
            let track = view.page.tracks()[0].clone();
            while view.catalog_requests.pending.try_recv().is_ok() {}
            view.playlist_picker(vec![track], window, cx);
            let requests = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .collect::<Vec<_>>();
            assert!(
                requests.len() == 1 && matches!(requests[0].query, Query::PlaylistChoices(_)),
                "Loaded rows must appear immediately while the selection's destinations are read"
            );
            assert_eq!(
                view.playlist_picker_choices().rows(1..2)[0].title,
                "Road trip"
            );
        });
        for attempt in 0..250 {
            ui.frame().await;
            let loaded = ui.update(|view, _, _| {
                COVERS
                    .iter()
                    .all(|(_, _, url)| view.artwork.get(url, size(px(44.), px(44.))).is_some())
            });
            if loaded {
                break;
            }
            assert!(attempt < 249, "Playlist covers must load");
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "playlist-picker");
        });
        let saved = |toast: Option<&'static str>| {
            move |view: &mut Music, window: &mut Window, cx: &mut Context<Music>| {
                let track = view.page.tracks()[0].clone();
                view.overlay = None;
                view.account_event(
                    account::Event::Applied {
                        session: view.account.as_ref().unwrap().session.clone(),
                        mutation: Box::new(Mutation::AddToPlaylist {
                            id: "synthetic0".into(),
                            tracks: crate::library::shared_tracks([track.clone()]),
                            duplicates: false,
                        }),
                        result: Ok(Effect::PlaylistAdded {
                            additions: vec![super::sync::with_occurrence(
                                track.clone(),
                                "occurrence",
                            )],
                            toast: toast.map(str::to_owned),
                        }),
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                );
                assert_eq!(view.notice, None, "The toast replaces the page notice");
                view.toast.as_ref().unwrap().text.to_string()
            }
        };
        let text = ui.update(saved(None));
        assert_eq!(text, "Saved to Road trip");
        let text = ui.update(saved(Some("Saved to Road trip (from YouTube)")));
        assert_eq!(
            text, "Saved to Road trip (from YouTube)",
            "YouTube's own text wins"
        );
        ui.update(|view, _, cx| {
            // A current song shows the player bar, which the toast sits above.
            let track = view.page.tracks()[0].clone();
            view.library.queue.replace(vec![track], 0);
            cx.notify();
        });
        ui.update(saved(None));
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(400))
            .await;
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "playlist-saved");
        });
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(3500))
            .await;
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                view.toast.is_none(),
                "The toast slides away after three seconds"
            )
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_choices_keep_fallback_rows_and_never_toggle_an_existing_like() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::bounded(1);
        ui.update(|view, window, cx| {
            view.account_commands = commands;
            view.sidebar_playlists = vec![crate::catalog::Collection {
                id: "VLfallback".into(),
                title: "Loaded playlist".into(),
                subtitle: "3 songs".into(),
                thumbnail: None,
                details: crate::catalog::CollectionDetails {
                    editable: true,
                    ..Default::default()
                },
            }];
            let track = view.page.tracks()[0].clone();
            view.ratings.insert(track.id.clone(), Rating::Like);
            view.playlist_picker(vec![track], window, cx);
            let choices = view.playlist_picker_choices();
            assert_eq!(choices.len(), 2);
            let rows = choices.rows(0..2);
            assert_eq!(rows[0].title, "Liked Music");
            assert!(rows[0].byline.is_empty());
            let job = playlist_choices_job(view);
            let mut destinations = rows;
            destinations[0].byline = "4 songs".into();
            destinations[0].pinned = true;
            destinations[1].title = "Road trip".into();
            destinations[1].byline = "8 songs".into();
            destinations[1].privacy = Some(crate::account::Privacy::Private);
            view.playlist_choices_result(
                CatalogResult::fixture(
                    job,
                    Ok(crate::playlist_choices::Choices {
                        destinations,
                        ..Default::default()
                    }),
                ),
                Some(window),
                cx,
            );
            assert_eq!(
                view.playlist_picker_choices().rows(1..2)[0].title,
                "Road trip"
            );
        });
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "playlist-destinations");
        });
        ui.update(|view, window, cx| {
            view.refresh_playlist_choices(cx);
            let job = playlist_choices_job(view);
            view.playlist_choices_result(
                CatalogResult::fixture(
                    job,
                    Err(
                        "Could not reach YouTube Music. Check your connection and try again."
                            .into(),
                    ),
                ),
                Some(window),
                cx,
            );
            assert!(view.catalog_requests.playlist_choices_error.is_some());
            assert_eq!(
                view.playlist_picker_choices().rows(1..2)[0].title,
                "Loaded playlist"
            );
        });
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "playlist-destinations-retry");
        });
        // Close is followed by Liked Music. Enter must save, even if it is already liked.
        ui.key("tab").await;
        ui.key("tab").await;
        ui.key("enter").await;
        let account::Command::Apply { mutation, .. } = submitted.try_recv().unwrap() else {
            panic!("Expected an explicit Like request")
        };
        assert!(
            matches!(*mutation, Mutation::RateSong { ref track, rating:Rating::Like } if track.id == "00000000000")
        );
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none());
            assert_eq!(view.ratings.get("00000000000"), Some(&Rating::Like));
            assert!(
                !view
                    .catalog_requests
                    .is_loading(CatalogTarget::PlaylistChoices)
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts and artwork only"]
fn promoting_a_playlist_does_not_redirect_a_held_sidebar_click() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (jobs, pending) = async_channel::unbounded();
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.sidebar_playlists = picker_playlists("recent");
            cx.notify();
        });
        ui.frame().await;
        let (play, title) = ui.update(|view, _, _| {
            let scroll = view.sidebar_scroll.0.borrow();
            let bounds = scroll.base_handle.bounds();
            let height = scroll.last_item_size.unwrap().contents.height
                / view.sidebar_playlists.len() as f32;
            let y = bounds.top() + height / 2.;
            (
                point(bounds.right() - px(28.), y),
                point(bounds.center().x, y),
            )
        });

        for (position, id) in [(play, "VLrecent2"), (title, "VLrecent0")] {
            ui.hover(position).await;
            ui.press(position).await;
            ui.update(|view, _, cx| {
                view.record_recent_playlist(id);
                assert_eq!(view.sidebar_playlists[0].id, id);
                cx.notify();
            });
            ui.frame().await;
            ui.release(position);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(
                    view.playback_jobs.captured().is_empty(),
                    "release played the replacement"
                );
                assert!(
                    view.pending_navigation.is_none() && view.route == Route::Explore,
                    "release opened the replacement"
                );
            });

            ui.click(position, gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                if position == play {
                    let job = view.playback_jobs.captured().try_recv().unwrap();
                    assert!(matches!(job.query, crate::app::PlaybackQuery::Collection(c) if c.id() == id));
                } else {
                    assert!(matches!(
                        &view.pending_navigation,
                        Some(PendingNavigation::Opening(Route::Browse(link))) if link.id == id
                    ));
                }
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts and artwork only"]
fn save_to_playlist_recent_shelf_promotes_saved_playlist_and_saves_on_click() -> Result<()> {
    use crate::playlist_choices::{Choice, Choices, Destination};

    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::unbounded();
        ui.update(|view, window, cx| {
            view.account_commands = commands;
            view.sidebar_playlists = picker_playlists("recent");
            let track = view.page.tracks()[0].clone();
            // Confirming a save to recent2 must promote it to #1 in sidebar and Recent.
            view.account_event(
                account::Event::Applied {
                    session: view.account.as_ref().unwrap().session.clone(),
                    mutation: Box::new(Mutation::AddToPlaylist {
                        id: "recent2".into(),
                        tracks: crate::library::shared_tracks([track.clone()]),
                        duplicates: false,
                    }),
                    result: Ok(Effect::PlaylistAdded {
                        additions: vec![super::sync::with_occurrence(track.clone(), "occ-1")],
                        toast: None,
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert_eq!(view.sidebar_playlists[0].id, "VLrecent2");

            // Opening Save to playlist for another song shows recent2 immediately in Recent.
            let next_track = view.page.tracks()[1].clone();
            view.playlist_picker(vec![next_track], window, cx);
            let provisional_recent = view.playlist_picker_choices().recent();
            assert_eq!(
                provisional_recent.first().map(|c| &c.target),
                Some(&Destination::Playlist("recent2".into())),
                "Provisional Recent must lead with the just-saved playlist"
            );

            // Even if YouTube's server replies with a stale Recent order, recent2 stays first.
            let job = playlist_choices_job(view);
            let destinations = view.playlist_picker_choices().rows(0..10);
            let stale_recent = vec![
                Choice {
                    target: Destination::Playlist("recent0".into()),
                    title: COVERS[0].0.into(),
                    byline: COVERS[0].1.into(),
                    thumbnail: Some(COVERS[0].2.into()),
                    privacy: None,
                    pinned: false,
                },
                Choice {
                    target: Destination::Playlist("recent1".into()),
                    title: COVERS[1].0.into(),
                    byline: COVERS[1].1.into(),
                    thumbnail: Some(COVERS[1].2.into()),
                    privacy: None,
                    pinned: false,
                },
            ];
            view.playlist_choices_result(
                CatalogResult::fixture(
                    job,
                    Ok(Choices {
                        recent_title: Some("Recent".into()),
                        recent: stale_recent,
                        playlists_title: Some("All playlists".into()),
                        destinations,
                        empty: None,
                    }),
                ),
                Some(window),
                cx,
            );
            let merged_recent = view.playlist_picker_choices().recent();
            assert_eq!(
                merged_recent
                    .iter()
                    .map(|choice| &choice.target)
                    .collect::<Vec<_>>(),
                vec![
                    &Destination::Playlist("recent2".into()),
                    &Destination::Playlist("recent0".into()),
                    &Destination::Playlist("recent1".into()),
                ],
                "Stale server topShelf must keep the just-saved playlist at the front of Recent"
            );
        });
        for attempt in 0..250 {
            ui.frame().await;
            let loaded = ui.update(|view, _, _| {
                COVERS.iter().all(|(_, _, url)| {
                    view.artwork.get(url, size(px(72.), px(72.))).is_some()
                        && view.artwork.get(url, size(px(44.), px(44.))).is_some()
                })
            });
            if loaded {
                break;
            }
            assert!(attempt < 249, "Recent and All playlists covers must load");
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "playlist-picker-recent");
        });
        // A failed refresh must leave the cached destinations usable in a small window.
        for inset in [0., 96.] {
            ui.update(|view, window, cx| {
                window.resize(size(px(360.), px(480.)));
                view.window_buttons = inset;
                view.catalog_requests.playlist_choices_error = Some(
                    "Could not connect to YouTube Music. Check your connection and try again."
                        .into(),
                );
                cx.notify();
            });
            ui.frame().await;
            ui.update(|view, window, _| {
                let count = view.playlist_picker_choices().len();
                let scroll = view.picker_scroll.0.borrow();
                let size = scroll.last_item_size.unwrap();
                let row_height = size.contents.height / count as f32;
                let bounds = scroll.base_handle.bounds();
                assert!(
                    size.item.height >= row_height
                        && bounds.left() >= px(0.)
                        && bounds.right() <= window.viewport_size().width,
                    "Retry must leave room for a full playlist row ({row_height:?}) inside the window, got {bounds:?}"
                );
            });
        }
        // Tab from Close lands on the first Recent card (recent2); Enter saves directly to it.
        ui.key("tab").await;
        ui.key("tab").await;
        ui.key("enter").await;
        let account::Command::Apply { mutation, .. } = submitted
            .try_recv()
            .expect("Activating the first Recent card must submit AddToPlaylist")
        else {
            panic!("Expected AddToPlaylist command");
        };
        assert!(
            matches!(&*mutation, Mutation::AddToPlaylist { id, .. } if id == "recent2"),
            "First Recent card must save to the promoted playlist"
        );
    })
}

fn playlist_choices_job(view: &Music) -> crate::app::Job {
    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
        .find(|job| job.query.target() == CatalogTarget::PlaylistChoices)
        .expect("Expected a selection-bound playlist read")
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_choices_ignore_closed_reopened_and_changed_account_responses() -> Result<()> {
    use crate::playlist_choices::{Choice, Choices, Destination};

    check_cache(|view, window, cx| {
        let response = |job, title: &str| {
            CatalogResult::fixture(
                job,
                Ok(Choices {
                    destinations: vec![Choice {
                        target: Destination::Playlist("PLsynthetic".into()),
                        title: title.into(),
                        byline: String::new(),
                        thumbnail: None,
                        privacy: None,
                        pinned: false,
                    }],
                    ..Default::default()
                }),
            )
        };
        let tracks = view.page.tracks()[..2].to_vec();
        view.playlist_picker(tracks.clone(), window, cx);
        let old = playlist_choices_job(view);
        view.close_overlay(window, cx);
        view.playlist_choices_result(response(old.clone(), "Closed"), Some(window), cx);
        assert!(view.catalog_requests.playlist_choices.is_none());

        view.playlist_picker(tracks.clone(), window, cx);
        let current = playlist_choices_job(view);
        view.playlist_choices_result(response(old, "Reopened"), Some(window), cx);
        assert!(view.catalog_requests.playlist_choices.is_none());
        assert!(
            view.catalog_requests
                .is_loading(CatalogTarget::PlaylistChoices)
        );

        let mut reversed = current.clone();
        reversed.query =
            Query::PlaylistChoices(crate::library::shared_tracks(tracks.iter().rev().cloned()));
        view.playlist_choices_result(response(reversed, "Wrong song order"), Some(window), cx);
        assert!(view.catalog_requests.playlist_choices.is_none());

        let mut wrong_session = current.clone();
        wrong_session.session = Some(Arc::new((**current.session.as_ref().unwrap()).clone()));
        view.playlist_choices_result(
            response(wrong_session, "Different session"),
            Some(window),
            cx,
        );
        assert!(view.catalog_requests.playlist_choices.is_none());

        view.account_generation = view.account_generation.wrapping_add(1);
        view.playlist_choices_result(response(current, "Before another edit"), Some(window), cx);
        assert!(view.catalog_requests.playlist_choices.is_none());
        let refreshed = playlist_choices_job(view);
        view.account.as_mut().unwrap().session =
            Arc::new((**refreshed.session.as_ref().unwrap()).clone());
        view.clear_account_state(cx);
        view.playlist_picker(tracks, window, cx);
        let new_account = playlist_choices_job(view);
        view.playlist_choices_result(
            response(refreshed, "Before account refresh"),
            Some(window),
            cx,
        );
        assert_eq!(view.playlist_picker_choices().len(), 0);
        view.playlist_choices_result(
            response(new_account, "Current destinations"),
            Some(window),
            cx,
        );
        assert_eq!(
            view.playlist_picker_choices().rows(0..1)[0].title,
            "Current destinations"
        );
        assert!(
            !view
                .catalog_requests
                .is_loading(CatalogTarget::PlaylistChoices)
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_picker_shows_a_rejected_save_inside_the_dialog() -> Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, _, cx| {
            view.request(
                Query::More {
                    token: view.page.continuation.clone().unwrap(),
                    search: None,
                },
                cx,
            );
            let job = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .filter(|job| matches!(job.query, Query::More { .. }))
                .last()
                .unwrap();
            deliver_page(view, job, Err("Could not load more songs".into()), cx);
        });
        ui.frame().await;
        let page_error_pixels = |cx: &mut gpui::AsyncApp, name| {
            window
                .update(cx, |_, window, _| {
                    super::render::capture(window, name)
                        .enumerate_pixels()
                        .filter(|(x, y, pixel)| {
                            (260..640).contains(x)
                                && (65..450).contains(y)
                                && pixel.0[0] > 140
                                && pixel.0[0].saturating_sub(pixel.0[1]) > 40
                        })
                        .count()
                })
                .unwrap()
        };
        let page_error_before = page_error_pixels(ui.cx, "page-error-before-picker");
        assert!(
            page_error_before > 100,
            "Show the continuation failure before saving"
        );

        ui.update(|view, window, cx| {
            let (commands, submitted) = async_channel::bounded(1);
            drop(submitted);
            view.account_commands = commands;
            view.sidebar_playlists.clear();
            let track = view.page.tracks()[0].clone();
            view.playlist_picker(vec![track], window, cx);
        });
        ui.key("tab").await;
        ui.key("tab").await;
        ui.frame().await;
        let before = ui.update(|_, window, _| {
            super::render::capture(window, "playlist-save-before-rejection")
        });
        ui.key("enter").await;
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(crate::app::Overlay::PlaylistPicker { .. })
            ));
            assert_eq!(
                view.submission_error(),
                Some("The account connection stopped. Restart the app to reconnect.")
            );
            assert!(
                view.error.is_none(),
                "A picker submission error must not move the background page"
            );
            assert!(view.pending_mutations.is_empty());
        });
        let after =
            ui.update(|_, window, _| super::render::capture(window, "playlist-save-rejected"));
        let x = after.width() / 2 - 190;
        let center = after.height() / 2;
        let footer = before.get_pixel(x, center + 90);
        let bottom = |frame: &image::RgbaImage| {
            (center..frame.height())
                .rfind(|&y| frame.get_pixel(x, y) == footer)
                .unwrap()
        };
        assert!(
            bottom(&after) > bottom(&before),
            "A rejected save must visibly expand the picker with its error"
        );
        assert!(
            (0..after.height())
                .all(|y| (0..440).all(|x| before.get_pixel(x, y) == after.get_pixel(x, y))),
            "Submission feedback must leave the page behind the picker unchanged"
        );
        ui.key("escape").await;
        assert!(
            page_error_pixels(ui.cx, "page-error-after-picker") >= page_error_before,
            "Closing Save to playlist must keep the continuation error visible"
        );

        ui.update(|view, _, cx| {
            assert!(view.overlay.is_none());
            view.error = Some("Could not start playback".into());
            cx.notify();
        });
        ui.frame().await;
        let dismiss = |cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                let position = point(px(1154.), px(84.));
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .unwrap();
        };
        dismiss(ui.cx);
        ui.frame().await;
        assert!(
            page_error_pixels(ui.cx, "page-error-after-dismiss") >= page_error_before,
            "Dismissing another warning must reveal the continuation failure"
        );
        dismiss(ui.cx);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.sync.page_error.is_none()));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn already_added_shows_action_toast_and_retries_duplicate_save() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let track = view.page.tracks()[0].clone();
            view.library.queue.replace(vec![track], 0);
            let (commands, submitted) = async_channel::bounded(1);
            drop(submitted);
            view.account_commands = commands;
            view.error = None;
            view.notice = None;
            view.account_event(
                account::Event::Applied {
                    session: view.account.as_ref().unwrap().session.clone(),
                    mutation: Box::new(Mutation::AddToPlaylist {
                        id: "PLduplicate".into(),
                        tracks: crate::library::shared_tracks([super::account::track(
                            "00000000000",
                        )]),
                        duplicates: false,
                    }),
                    result: Ok(Effect::AlreadyAdded),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert!(view.overlay.is_none());
            assert_eq!(
                view.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("This track is already in the playlist")
            );
            assert!(
                view.toast
                    .as_ref()
                    .is_some_and(|toast| toast.action.is_some())
            );
        });
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(400))
            .await;
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "duplicate-toast");
        });
        ui.update(|view, _, cx| {
            assert!(!view.run_toast_action(cx));
            assert_eq!(
                view.error.as_deref(),
                Some("The account connection stopped. Restart the app to reconnect.")
            );
            assert!(view.toast.is_some());
            assert!(view.pending_mutations.is_empty());
        });
        let (commands, submitted) = async_channel::bounded(1);
        ui.update(|view, _, cx| {
            view.account_commands = commands;
            view.account_operation = Some(crate::app::AccountOperation::RestoreFailed);
            assert!(!view.run_toast_action(cx));
            assert_eq!(
                view.error.as_deref(),
                Some("Finish the account change before saving edits.")
            );
            assert!(view.toast.is_some());
            assert!(submitted.is_empty());
            view.account_operation = None;
            assert!(view.run_toast_action(cx));
            assert!(view.toast.is_none());
            assert!(view.error.is_none());
            let account::Command::Apply { session, mutation } = submitted.try_recv().unwrap()
            else {
                panic!("Add anyway must submit the duplicate save")
            };
            assert!(Arc::ptr_eq(
                &session,
                &view.account.as_ref().unwrap().session
            ));
            assert!(
                matches!(*mutation, Mutation::AddToPlaylist { id, tracks, duplicates: true }
                if id == "PLduplicate" && matches!(tracks.as_slice(), [track] if track.id == "00000000000"))
            );
            assert!(view.pending_mutations.contains_key("PLduplicate"));
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_created_playlist_opens_even_when_youtube_does_not_show_it_yet() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            while view.catalog_requests.pending.try_recv().is_ok() {}
            view.account_event(
                account::Event::Applied {
                    session: view.account.as_ref().unwrap().session.clone(),
                    mutation: Box::new(Mutation::CreatePlaylist {
                        title: "Road trip".into(),
                        description: String::new(),
                        privacy: account::Privacy::Private,
                        initial_video_ids: Vec::new(),
                    }),
                    result: Ok(Effect::CreatedPlaylist {
                        id: "PLcreated".into(),
                        page: None,
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert!(view.error.is_none());
            let jobs: Vec<_> =
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect();
            assert!(
                jobs.iter().any(
                    |job| matches!(&job.query, Query::Browse(link) if link.id == "VLPLcreated")
                ),
                "The new playlist must open"
            );
            assert!(
                jobs.iter()
                    .any(|job| job.query.target() == CatalogTarget::Sidebar),
                "The guide must list the new playlist"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_queue_can_create_its_first_playlist_without_losing_songs() -> Result<()> {
    use super::render::key;
    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::unbounded();
        ui.update(|view, _, cx| {
            view.account_commands = commands;
            view.sidebar_playlists.clear();
            let tracks = view.page.tracks();
            view.library.queue.replace(
                vec![tracks[0].clone(), tracks[1].clone(), tracks[0].clone()],
                0,
            );
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        let save = ui.update(|view, _, _| {
            let queue = view.player_page.queue_bounds.get();
            // Save is above the 62px autoplay section, centered in its 64px header.
            point(queue.right() - px(45.), queue.top() - px(94.))
        });
        ui.press(save).await;
        ui.release(save);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(crate::app::Overlay::PlaylistPicker { tracks }) if tracks.len() == 3
            ));
        });
        // With no saved playlists, the dialog has Close and New playlist as its tab stops.
        for key_name in ["tab", "tab", "enter"] {
            key(ui.window, ui.cx, key_name).await;
        }
        ui.update(|view, _, _| {
            assert!(
                matches!(
                    view.overlay_kind(),
                    Some(crate::app::Overlay::PlaylistForm { .. })
                ),
                "New playlist must be available when saving a queue with no editable playlists"
            );
        });
        for key_name in ["q", "u", "e", "u", "e", "d", "enter"] {
            key(ui.window, ui.cx, key_name).await;
        }
        let account::Command::Apply { session, mutation } = submitted.try_recv().unwrap() else {
            panic!("Expected a playlist creation request");
        };
        let Mutation::CreatePlaylist {
            title,
            initial_video_ids,
            ..
        } = mutation.as_ref()
        else {
            panic!("Expected New playlist to create the selected queue");
        };
        let expected = ["00000000000", "00000000001", "00000000000"];
        assert_eq!(title, "queued");
        assert_eq!(initial_video_ids, &expected);
        assert!(submitted.try_recv().is_err(), "Save sends one write");

        ui.update(|view, window, cx| {
            assert!(
                view.overlay.is_none(),
                "Save closes the form before the reply"
            );
            let mut confirmed = page("queued", "unused");
            confirmed.continuation = None;
            confirmed.shelves[0].items = view
                .library
                .queue
                .iter()
                .cloned()
                .enumerate()
                .map(|(index, mut track)| {
                    track.details.set_video_id = Some(format!("created-occurrence-{index}"));
                    crate::catalog::Item::from(track)
                })
                .collect();
            view.account_event(
                account::Event::Applied {
                    session,
                    mutation,
                    result: Ok(Effect::CreatedPlaylist {
                        id: "PLcreated".into(),
                        page: Some(Box::new(confirmed)),
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLPLcreated"));
            assert_eq!(view.page.title, "queued");
            assert_eq!(
                view.page
                    .tracks()
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            let jobs: Vec<_> =
                std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok()).collect();
            assert!(
                jobs.iter()
                    .any(|job| job.query.target() == CatalogTarget::Sidebar)
            );
            assert!(
                !jobs
                    .iter()
                    .any(|job| matches!(&job.query, Query::Browse(link)
                    if link.id == "VLPLcreated")),
                "Opening the confirmed playlist must not issue another Browse"
            );
            assert!(
                submitted.try_recv().is_err(),
                "Acknowledgement sends no additional writes"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn background_play_next_cannot_retarget_an_open_queue_menu() -> Result<()> {
    use super::render::key;
    use gpui::MouseButton;

    check_cache_window(async |mut ui| {
        let (complete, pending) = async_channel::bounded(1);
        let (loaded, inserted) = ui.update(|view, _, cx| {
            view.account = None;
            let tracks = view.page.tracks();
            let [current, original, last, extra] = &tracks[..4] else {
                panic!("Expected four test tracks");
            };
            let mut duplicate = original.clone();
            duplicate.artist = "From Play next".into();
            view.library
                .queue
                .replace(vec![current.clone(), original.clone(), last.clone()], 0);
            view.player_open = true;
            cx.notify();
            let load = cx
                .background_executor()
                .spawn(async move { Ok(pending.recv().await?) });
            let loaded = view.apply_collection_tracks(load, cx, |view, tracks, _, cx| {
                view.add_to_queue(crate::library::QueuePlace::Next, tracks, cx);
            });
            (loaded, vec![Arc::new(duplicate), Arc::new(extra.clone())])
        });
        ui.frame().await;
        let position = ui.update(|view, _, _| {
            let queue = view.player_page.queue_bounds.get();
            point(queue.left() + px(80.), queue.top() + px(85.))
        });
        ui.click(position, MouseButton::Right);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(crate::app::Overlay::Track { track, .. }) if track.title == "Song 2"));
        });

        complete.send(inserted).await.unwrap();
        loaded.await;
        ui.frame().await;
        // If the old menu remains, try the same Remove from queue command.
        if ui.update(|view, _, _| view.overlay.is_some()) {
            key(ui.window, ui.cx, "home").await;
            for _ in 0..5 {
                key(ui.window, ui.cx, "down").await;
            }
            key(ui.window, ui.cx, "enter").await;
        }
        ui.update(|view, _, _| {
            assert_eq!(
                view.library
                    .queue
                    .tracks
                    .iter()
                    .map(|track| track.title.as_str())
                    .collect::<Vec<_>>(),
                ["Song 1", "Song 2", "Song 4", "Song 2", "Song 3"]
            );
            assert_eq!(view.library.queue.tracks[1].artist, "From Play next");
            assert_eq!(view.library.queue.tracks[3].artist, "Synthetic artist");
            assert!(view.overlay.is_none());
        });

        // Another Play next completes while More is held on the first copy of Song 2.
        let more = ui.update(|view, _, _| {
            let queue = view.player_page.queue_bounds.get();
            point(queue.right() - px(26.), queue.top() + px(85.))
        });
        for (copy, painted) in [(3, true), (2, false)] {
            ui.hover(more).await;
            ui.press(more).await;
            ui.update(|view, _, cx| {
                let song = view.library.queue.tracks[copy].clone();
                view.add_to_queue(crate::library::QueuePlace::Next, [song], cx);
            });
            if painted {
                ui.frame().await;
            }
            ui.release(more);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(
                    view.overlay.is_none(),
                    "More opened on the replacement row (painted={painted})"
                );
                assert!(view.player_page.reorder.is_none());
            });
        }
        ui.click(more, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(crate::app::Overlay::Track { track, .. }) if track.artist == "From Play next"));
        });
    })
}

fn finish_loading_playlist(
    view: &mut Music,
    songs: &[crate::catalog::Track],
    cx: &mut Context<Music>,
) -> Vec<String> {
    use crate::watch::Watch;

    let jobs = view.playback_jobs.captured();
    let job = std::iter::from_fn(|| jobs.try_recv().ok()).last().unwrap();
    let reply = job.watch_result(Ok(Watch {
        current: Some(songs[1].clone()),
        current_index: Some(0),
        queue: songs[1..3].to_vec(),
        ..Watch::default()
    }));
    view.playback_result(reply, cx);
    view.library
        .queue
        .iter()
        .map(|track| track.title.clone())
        .collect()
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn songs_added_during_a_mix_filter_survive_its_reply() -> Result<()> {
    use crate::{
        app::{ChipSection, PlaybackQuery, RadioRequest},
        library::QueuePlace,
        watch::{Watch, WatchMode},
    };

    check_cache(|view, _, cx| {
        super::isolate_playback(view);
        view.account = None;
        let songs = view.page.tracks();
        view.library.queue.replace(songs[..3].to_vec(), 0);
        view.playback_request(
            PlaybackQuery::Watch {
                track: Box::new(songs[0].clone()),
                mode: WatchMode::Details,
            },
            cx,
        );
        let details = view.playback_jobs.captured().try_recv().unwrap();
        let id = view.radio_generation.fetch_add(1, Ordering::Relaxed) + 1;
        view.radio_request = Some(RadioRequest::Chip(id, ChipSection::Queue));
        view.add_to_queue(QueuePlace::Next, [songs[2].clone()], cx);
        view.add_to_queue(QueuePlace::End, songs[4..6].iter().cloned(), cx);
        view.remove_queue_track(4, cx);
        view.queue_chip_loaded(0, id - 1, None, Err(anyhow::anyhow!("stale mix")), cx);
        let current = Some(songs[0].clone());
        view.playback_result(
            details.watch_result(Ok(Watch {
                current: current.clone(),
                ..Watch::default()
            })),
            cx,
        );
        view.queue_chip_loaded(
            0,
            id,
            None,
            Ok(Watch {
                current,
                current_index: Some(0),
                queue: vec![songs[0].clone(), songs[3].clone()],
                ..Watch::default()
            }),
            cx,
        );
        assert_eq!(
            view.library
                .queue
                .iter()
                .map(|song| song.title.as_str())
                .collect::<Vec<_>>(),
            ["Song 1", "Song 3", "Song 4", "Song 6"],
            "A mix filter must keep Play next and the additions still in the queue"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn songs_added_while_a_playlist_loads_join_its_queue() -> Result<()> {
    use crate::library::QueuePlace;

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let songs = view.page.tracks();
            view.library.queue.replace(vec![songs[0].clone()], 0);
            view.start_queue(super::playlist("PLsuperseded"), cx);
            view.add_to_queue(QueuePlace::End, vec![songs[5].clone()], cx);

            view.start_queue(super::playlist("PLloading"), cx);
            view.add_to_queue(QueuePlace::End, vec![songs[3].clone()], cx);
            view.add_to_queue(QueuePlace::Next, vec![songs[4].clone()], cx);
            // A later metadata update for the old queue must not change the pending additions.
            view.library.queue.track_mut(1).title = "Old queue title".into();
            let titles = finish_loading_playlist(view, &songs, cx);
            assert_eq!(titles, ["Song 2", "Song 5", "Song 3", "Song 4"]);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn removing_a_pending_addition_keeps_only_the_other_occurrences() -> Result<()> {
    use crate::library::QueuePlace;

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let songs = view.page.tracks();
            let repeated = Arc::new(songs[3].clone());
            for (removed, expected) in [
                (1, vec!["Song 2", "Song 3", "Song 4"]),
                (2, vec!["Song 2", "Song 4", "Song 3", "Song 4"]),
                (3, vec!["Song 2", "Song 4", "Song 3"]),
            ] {
                view.library.queue.replace(vec![songs[0].clone()], 0);
                view.add_to_queue(QueuePlace::End, [repeated.clone()], cx);
                view.start_queue(super::playlist("PLloading"), cx);
                view.add_to_queue(QueuePlace::End, [repeated.clone()], cx);
                view.add_to_queue(QueuePlace::Next, [repeated.clone()], cx);
                view.library.queue.track_mut(1).title = "Updated title".into();
                view.remove_queue_track(removed, cx);

                let titles = finish_loading_playlist(view, &songs, cx);
                assert_eq!(titles, expected, "removed occurrence at {removed}");
            }
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_page_arriving_closes_only_the_menu_of_its_own_rows() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let songs = view.page.tracks();
            view.library.queue.replace(songs[..2].to_vec(), 0);
            for (id, menu_row, stays) in [("VLfirst", None, true), ("VLsecond", Some(0), false)] {
                view.navigate(Route::Browse(BrowseLink::new(id, "Playlist")), cx);
                match menu_row {
                    None => view.open_queue_menu(1, window, cx),
                    row => view.open_track_menu(songs[0].clone(), row, window, cx),
                }
                reply(view, page("Playlist", "playlist-tail"), cx);
                assert_eq!(view.overlay.is_some(), stays, "{menu_row:?}");
                if stays {
                    // The playlist's own row edits would push the queue's under the pointer.
                    assert!(matches!(
                        view.overlay_kind(),
                        Some(Overlay::Track { index: None, .. })
                    ));
                }
                view.close_overlay(window, cx);
            }
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn an_autoplay_songs_menu_closes_once_the_song_leaves_autoplay() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let tracks = view.page.tracks();
            view.library.queue.replace(vec![tracks[0].clone()], 0);
            view.autoplay_tracks = tracks[1..3].to_vec().into();
            view.open_autoplay_menu(tracks[1].clone(), window, cx);
            view.notify_playback(cx);
            assert!(view.overlay.is_some());
            view.autoplay_tracks.remove(0);
            view.notify_playback(cx);
            assert!(view.overlay.is_none());
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic tracks only"]
fn removing_the_last_queued_song_leaves_back_available() -> Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            view.navigate(
                Route::Browse(BrowseLink::new("VLemptyQueue", "Playlist")),
                cx,
            );
            reply(view, page("Playlist", "playlist-tail"), cx);
            view.library
                .queue
                .replace(view.page.tracks()[..1].to_vec(), 0);
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.key("q").await;

        let position = ui.update(|view, _, _| {
            assert!(view.player_open);
            let queue = view.player_page.queue_bounds.get();
            point(queue.left() + px(80.), queue.top() + px(28.))
        });
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Right,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Right,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(crate::app::Overlay::Track {
                    queue_entry: Some(crate::app::dialogs::QueueMenuEntry::Queued { index: 0, .. }),
                    ..
                })
            ));
        });

        // The synthetic song has no library actions before Remove from queue.
        ui.key("home").await;
        for _ in 0..5 {
            ui.key("down").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(view.library.queue.tracks.is_empty());
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLemptyQueue"));
            assert!(
                view.toast.is_none(),
                "Queue removal should not show a toast"
            );
        });

        ui.key("alt-left").await;
        ui.update(|view, _, _| {
            assert!(
                matches!(view.route, Route::Explore),
                "The first Back must leave the playlist after removing the last queued song"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn scrolling_up_next_moves_the_drop_slot_under_a_stationary_pointer() -> Result<()> {
    check_cache_window(async |mut ui| {
        let expected = ui.update(|view, _, cx| {
            view.account = None;
            let tracks = view.page.tracks()[..15].to_vec();
            let expected = [5, 1, 6].map(|i| tracks[i].id.clone());
            view.library.queue.replace(tracks, 0);
            view.player_open = true;
            cx.notify();
            expected
        });
        ui.frame().await;
        let bounds = ui.update(|view, _, _| view.player_page.queue_bounds.get());
        let row = |index: usize| {
            point(
                bounds.left() + px(120.),
                bounds.top() + px(57. * index as f32 + 28.),
            )
        };
        ui.hover(row(1)).await;
        ui.press(row(1)).await;
        ui.drag_to(row(3)).await;
        ui.dispatch([gpui::PlatformInput::Scroll(gpui::ScrollEvent {
            position: row(3),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-114.))),
            modifiers: Default::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        })]);
        ui.frame().await;
        let preview = ui.update(|view, _, _| {
            let scroll = view.player_page.queue_scroll.0.borrow();
            assert_eq!(scroll.base_handle.offset().y, px(-114.));
            view.player_page.reorder.unwrap().to
        });
        ui.release(row(3));
        ui.update(|view, _, _| {
            let queue = &view.library.queue;
            assert_eq!(queue.index, Some(0));
            assert_eq!([4, 5, 6].map(|i| queue.tracks[i].id.clone()), expected);
            assert_eq!(preview, 5);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn choosing_another_copy_in_up_next_starts_that_row() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (player, requests) = crate::player::record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let mut song = view.page.tracks().remove(0);
            song.duration = Some(180);
            view.library.queue.replace(vec![song; 2], 0);
            view.library.autoplay = false;
            view.player_open = true;
            view.seek_current(60., cx);
            cx.notify();
        });
        ui.frame().await;
        let queue = ui.update(|view, _, _| view.player_page.queue_bounds.get());
        let second = point(queue.left() + px(80.), queue.top() + px(85.));
        ui.hover(second).await;
        ui.click(second, gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            assert_eq!(view.library.queue.index, Some(1));
            assert_eq!(
                requests(),
                [(0., false)],
                "a new row inherited the first copy's seek"
            );
            assert!(
                view.library.last_position.is_none(),
                "quitting during load must not restore the first row"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn clicking_a_queued_row_plays_it_and_dragging_reorders() -> Result<()> {
    use super::NativeWindow;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let ids = ui.update(|view, _, cx| {
            view.account = None;
            view.player = Some(
                crate::player::Player::new(crate::player::PlayerOptions {
                    volume: 0.,
                    audio_output: Some("null".into()),
                    ..Default::default()
                })
                .unwrap(),
            );
            view.library
                .queue
                .replace(view.page.tracks()[..6].to_vec(), 0);
            view.player_open = true;
            cx.notify();
            view.library
                .queue
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect::<Vec<_>>()
        });
        ui.frame().await;
        let queue = ui.update(|view, _, _| view.player_page.queue_bounds.get());
        // A 57 px row with its artwork at 8-40 px, then its title.
        let row = |index: usize, x: f32| {
            point(
                queue.left() + px(x),
                queue.top() + px(57. * index as f32 + 28.),
            )
        };
        let order = |view: &Music| {
            view.library
                .queue
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect::<Vec<_>>()
        };
        for (index, x) in [(2, 24.), (4, 80.)] {
            let position = row(index, x);

            ui.hover(position).await;
            ui.press(position).await;
            ui.release(position);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.library.queue.index,
                    Some(index),
                    "Clicking row {index} at x={x} must select it"
                );
                assert!(
                    view.active_id.is_some() && view.playback != crate::app::Playback::Stopped,
                    "Clicking row {index} at x={x} must start playing it"
                );
                assert_eq!(order(view), ids, "A click must not reorder the queue");
            });
        }
        ui.second_click(row(4, 80.));
        ui.update(|view, _, _| {
            assert!(
                !view.playback.is_paused(),
                "A double-click must play its row, not pause it again"
            );
        });
        // A row drags from anywhere on it, such as its title.
        let (start, end) = (row(1, 120.), row(3, 120.));

        ui.hover(start).await;
        ui.press(start).await;
        ui.drag_to(row(2, 120.)).await;
        ui.drag_to(end).await;
        ui.release(end);
        ui.frame().await;
        ui.update(|view, _, _| {
            let dropped = [0, 2, 3, 1, 4, 5].map(|index| ids[index].clone());
            assert_eq!(
                order(view),
                dropped,
                "Dragging row 1 onto row 3 must reorder the queue"
            );
            assert_eq!(
                view.library.queue.index,
                Some(4),
                "A drag must not change the playing song"
            );
        });
        // As on the web, a row also drags from its More button, which still opens its menu
        // on a click.
        let more = |index: usize| row(index, f32::from(queue.size.width) - 26.);
        ui.hover(more(3)).await;
        ui.press(more(3)).await;
        ui.drag_to(row(2, 120.)).await;
        ui.drag_to(more(1)).await;
        ui.release(more(1));
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                order(view),
                ids,
                "Dragging row 3 by its More button onto row 1 must reorder the queue"
            );
            assert!(view.overlay.is_none(), "A drag must not open the menu");
        });
        ui.hover(more(2)).await;
        ui.press(more(2)).await;
        ui.release(more(2));
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                matches!(view.overlay_kind(), Some(crate::app::Overlay::Track { track, .. }) if track.id == ids[2]),
                "Clicking More must open its row's menu"
            );
            assert_eq!(order(view), ids, "A click on More must not reorder the queue");
            assert!(
                view.player_page.reorder.is_none(),
                "A click on More must not leave its row following the pointer"
            );
            view.close_overlay(window, cx);
        });
        ui.frame().await;

        let start_drag = async |cx: &mut gpui::AsyncApp| {
            let mut ui = NativeWindow { window, cx };
            ui.hover(start).await;
            ui.press(start).await;
            ui.drag_to(end).await;
            window
                .update(cx, |view, _, _| {
                    let preview = view.player_page.reorder.unwrap();
                    assert_eq!((preview.from, preview.to), (1, 3));
                })
                .unwrap();
        };
        let release_drag = async |cx: &mut gpui::AsyncApp| {
            let mut ui = NativeWindow { window, cx };
            ui.release(end);
            ui.frame().await;
        };
        let original = ui.update(|view, _, _| order(view));
        for shortcut in ["escape", "q", "alt-left"] {
            start_drag(ui.cx).await;

            ui.key(shortcut).await;
            release_drag(ui.cx).await;
            ui.update(|view, _, _| {
                assert_eq!(
                    order(view),
                    original,
                    "{shortcut} must cancel the queue move before release"
                );
                assert_eq!(view.player_open, shortcut == "escape");
                assert!(view.player_page.reorder.is_none());
                assert_eq!(view.library.queue.index, Some(4));
            });
            if shortcut == "escape" {
                ui.key("escape").await;
                ui.update(|view, _, _| {
                    assert!(!view.player_open, "Second Escape closes the player");
                });
            }
            ui.key("q").await;
        }

        let reply = ui.update(|view, _, cx| {
            use crate::{app::PlaybackQuery, catalog::PlaylistTarget, watch::Watch};
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            let source = PlaylistTarget::from_navigation(&serde_json::json!({
                "watchPlaylistEndpoint":{"playlistId":"PLreplacement"}
            }))
            .unwrap();
            view.start_queue(PlaybackQuery::Playlist(source.into()), cx);
            let job = view.playback_jobs.captured().try_recv().unwrap();
            let replacement = crate::app::sync::tests::response(
                &[("Replacement", (20..26).collect())],
                None,
                true,
            )
            .tracks();
            job.watch_result(Ok(Watch {
                current: Some(replacement[0].clone()),
                current_index: Some(0),
                queue: replacement,
                source: Some("Replacement playlist".into()),
                ..Watch::default()
            }))
        });
        ui.frame().await;
        start_drag(ui.cx).await;
        let replacement = ui.update(|view, _, cx| {
            view.playback_result(reply, cx);
            order(view)
        });
        assert_eq!(
            replacement,
            (20..26).map(|i| format!("{i:011}")).collect::<Vec<_>>()
        );
        ui.frame().await;
        release_drag(ui.cx).await;
        ui.update(|view, _, _| {
            assert_eq!(
                order(view),
                replacement,
                "A drag from the old queue must not reorder the replacement"
            );
            assert_eq!(view.library.queue.index, Some(0));
            assert!(view.player_page.reorder.is_none());
        });

        start_drag(ui.cx).await;
        ui.key("s").await;
        let shuffled = ui.update(|view, _, _| {
            assert!(
                view.library.queue.shuffled,
                "S must shuffle the local queue"
            );
            order(view)
        });
        release_drag(ui.cx).await;
        ui.update(|view, _, _| {
            assert_eq!(
                order(view),
                shuffled,
                "Release must preserve the shuffled queue"
            );
            assert_eq!(view.library.queue.index, Some(0));
            assert!(view.player_page.reorder.is_none());
        });

        start_drag(ui.cx).await;
        ui.update(|view, _, cx| {
            let song = view.page.tracks()[26].clone();
            view.enqueue(song, cx);
        });
        ui.frame().await;
        release_drag(ui.cx).await;
        ui.update(|view, _, _| {
            let expected = [0, 2, 3, 1, 4, 5].map(|index| shuffled[index].as_str());
            let mut expected = expected.to_vec();
            expected.push("00000000026");
            assert_eq!(
                order(view),
                expected,
                "Appending a song must preserve the drag"
            );
            assert_eq!(view.library.queue.index, Some(0));
        });

        let before = ui.update(|view, _, _| order(view));
        start_drag(ui.cx).await;
        ui.key("f").await;
        release_drag(ui.cx).await;
        ui.update(|view, _, _| {
            assert_eq!(order(view), before, "Full screen hides the drop target");
        });
    })
}

#[test]
#[ignore = "requires a native window with an isolated test playlist"]
fn an_unavailable_songs_menu_stays_on_its_button_in_a_narrow_playlist() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(360.), px(750.)));
            view.route = Route::Browse(BrowseLink::new("VLtest", "Editable playlist"));
            view.page = super::sync::playlist(5, false, "5 songs");
            view.page.editable = true;
            let track = view.page.shelves[0].items[1]
                .track_mut()
                .expect("Expected a playlist song");
            track.details.unavailable = true;
            track.duration = Some(203);
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        let more = point(px(254.), px(525.));
        ui.hover(more).await;
        ui.click(more, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            let button = view
                .overlay
                .as_ref()
                .and_then(|menu| menu.button_bounds())
                .expect("More options on the unavailable song");
            assert!(
                button.contains(&more),
                "The menu moved away from its button at {more:?} to {button:?}"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_song_menu_moves_the_selected_occurrence_across_shelves() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::bounded(2);
        for (offset, destination) in [(5, "occurrence-0"), (6, "occurrence-3")] {
            ui.update(|view, window, cx| {
                view.account_commands = commands.clone();
                let id = format!("VLmenu-{offset}");
                view.route = Route::Browse(BrowseLink::new(id, "Editable playlist"));
                view.page = crate::app::sync::tests::response(
                    &[("Songs", vec![0, 1]), ("More songs", vec![2, 3])],
                    None,
                    true,
                );
                view.page.editable = true;
                // Two occurrences of the same video, each with its own playlist ID.
                let duplicate = view.page.shelves[0].items[1]
                    .track_mut()
                    .expect("The fixture must contain song rows");
                duplicate.id = "00000000000".into();
                view.rebuild_rows();
                view.open_item_menu(1, window, cx);
            });
            ui.frame().await;
            ui.key("home").await;
            for _ in 0..offset {
                ui.key("down").await;
            }
            ui.key("enter").await;
            let account::Command::Apply { mutation, .. } = submitted.try_recv().unwrap() else {
                panic!("Expected a playlist move");
            };
            assert!(matches!(*mutation, Mutation::MoveInPlaylist {
                id, set_video_id, before: Some(before)
            } if id == format!("VLmenu-{offset}") && set_video_id == "occurrence-1" && before == destination));
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn saving_a_queue_keeps_its_songs_after_playback_changes() -> Result<()> {
    use crate::app::sync::tests::page as playlist;

    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::bounded(1);
        let songs = ui.update(|view, window, cx| {
            view.account_commands = commands;
            view.sidebar_playlists = vec![crate::catalog::Collection {
                id: "VLPLtarget".into(),
                title: "Target".into(),
                subtitle: String::new(),
                thumbnail: None,
                details: crate::catalog::CollectionDetails {
                    editable: true,
                    ..Default::default()
                },
            }];
            let mut tracks = playlist(2, false).tracks();
            for (index, track) in tracks.iter_mut().enumerate() {
                track.id = format!("queueSong0{index}");
                track.title = format!("Queue song {index}");
            }
            view.library.queue.replace(tracks.clone(), 0);
            view.playlist_picker_for_snapshot(view.library.queue.tracks.clone(), window, cx);
            let _ = playlist_choices_job(view);
            view.library.queue.track_mut(0).title = "Edited during selection".into();
            view.library.queue.replace(playlist(1, false).tracks(), 0);
            tracks
        });

        ui.key("tab").await;
        ui.key("tab").await;
        ui.key("enter").await;
        let account::Command::Apply { session, mutation } = submitted.try_recv().unwrap() else {
            panic!("Expected the Save to playlist selection");
        };
        assert!(
            matches!(&*mutation, Mutation::AddToPlaylist { id, tracks, duplicates: false }
            if id == "PLtarget" && tracks.iter().map(Arc::as_ref).eq(&songs))
        );

        ui.update(|view, window, cx| {
                assert!(view.overlay.is_none());
                view.clear_queue(cx);
                view.library.queue.replace(playlist(500, false).tracks(), 0);
                let saved_queue = view.library.queue.tracks.clone();
                view.account_event(
                    account::Event::Applied {
                        session,
                        mutation,
                        result: Ok(Effect::PlaylistAdded {
                            additions: songs
                                .iter()
                                .cloned()
                                .enumerate()
                                .map(|(i, track)| super::sync::with_occurrence(track, format!("saved-occurrence-{i}")))
                                .collect(),
                            toast: None,
                        }),
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                );
                assert!(Arc::ptr_eq(&view.library.queue.tracks, &saved_queue));
                let details = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&details.query, Query::PlaylistMetadata(refresh) if refresh.id == "PLtarget"));
                view.navigate(Route::Browse(BrowseLink::new("VLPLtarget", "Target")), cx);
                let mut songs = songs;
                let mut duplicate = songs[0].clone();
                duplicate.title = "Another occurrence".into();
                assert!(view.mutate(Mutation::AddToPlaylist {
                    id: "PLtarget".into(), tracks: crate::library::shared_tracks([duplicate.clone()]), duplicates: true,
                }, cx));
                let account::Command::Apply { session, mutation } = submitted.try_recv().unwrap() else {
                    panic!("Expected the later duplicate save");
                };
                view.account_event(account::Event::Applied {
                    session, mutation,
                    result: Ok(Effect::PlaylistAdded {
                        additions: vec![super::sync::with_occurrence(duplicate.clone(), "saved-occurrence-2")],
                        toast: None,
                    }),
                    session_rejected: false,
                }, Some(window), cx);
                songs.push(duplicate);
                let mut stale = playlist(0, false);
                stale.editable = true;
                reply(view, stale, cx);
                let tracks = view.page.tracks();
                assert_eq!(
                    tracks.len(),
                    songs.len(),
                    "Confirmed songs must appear before readback"
                );
                for (index, (actual, source)) in tracks.iter().zip(&songs).enumerate() {
                    assert_eq!(actual.id, source.id);
                    assert_eq!(actual.title, source.title);
                    assert_eq!(actual.artist, source.artist);
                    assert_eq!(
                        actual.details.set_video_id,
                        Some(format!("saved-occurrence-{index}"))
                    );
                }
                assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
                assert!(
                    view.catalog_requests
                        .is_loading(CatalogTarget::PlaylistMetadata)
                );
            });
        ui.frame().await;
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn dragging_a_playlist_song_moves_its_occurrence_across_loaded_shelves() -> Result<()> {
    use serde_json::json;

    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::bounded(2);
        ui.update(|view, _, cx| {
            view.account_commands = commands;
            view.route = Route::Browse(BrowseLink::new("VLPLdrag", "Editable playlist"));
            view.page = crate::app::sync::tests::response(
                &[("", vec![0, 1]), ("", vec![2, 3])],
                None,
                true,
            );
            view.page.header = crate::catalog::parse_page(
                &json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Editable playlist"}
                    }},"contents":[]}),
                "Editable playlist",
            )
            .unwrap()
            .header;
            assert!(view.page.header.is_some());
            view.page.editable = true;
            let duplicate = view.page.shelves[0].items[1]
                .track_mut()
                .expect("Expected a song");
            duplicate.id = "00000000000".into();
            view.rebuild_rows();
            cx.notify();
        });
        enum Gesture {
            Drop,
            Escape,
            ToggleHelp,
            Resize,
            UnloadedTail,
        }
        use Gesture::*;
        for gesture in [Drop, Escape, ToggleHelp, Resize, UnloadedTail] {
            let partial = matches!(gesture, UnloadedTail);
            if partial {
                ui.update(|view, _, cx| {
                    view.page.continuation = Some(
                        crate::catalog::Continuation::from_response(
                            "playlist-drag-unloaded-tail",
                            &json!({}),
                            view.account.as_ref().map(|account| account.session.clone()),
                        )
                        .unwrap(),
                    );
                    cx.notify();
                });
            }
            ui.frame().await;
            let (start, target) = ui.update(|view, window, _| {
                let row =
                    |index| {
                        let ix = view.list_rows.iter().position(|row| {
                        matches!(row, crate::app::ListRow::Item(item) if *item == index)
                    }).unwrap() + usize::from(view.detail_list.inline_header);
                        view.detail_list.state.bounds_for_item(ix).unwrap()
                    };
                let source = row(1);
                let target = row(if partial { 3 } else { 2 });
                let inset = super::row_left(view, window);
                (
                    point(source.left() + inset + px(28.), source.top() + px(34.)),
                    point(target.left() + inset + px(180.), target.top() + px(53.)),
                )
            });

            ui.hover(start).await;
            ui.press(start).await;
            ui.drag_to(target).await;
            ui.update(|_, _, cx| {
                assert!(cx.has_active_drag(), "The grip must start a playlist drag");
            });
            match gesture {
                Escape => ui.key("escape").await,
                ToggleHelp => {
                    ui.key("?").await;
                    ui.update(|view, _, _| {
                        assert!(matches!(view.overlay_kind(), Some(Overlay::Help)))
                    });
                    ui.key("?").await;
                    ui.frame().await;
                    ui.update(|view, _, _| assert!(view.overlay.is_none()));
                    ui.drag_to(target).await;
                }
                Resize => {
                    ui.update(|_, window, _| window.resize(size(px(1240.), px(800.))));
                    ui.frame().await;
                    ui.drag_to(target).await;
                }
                Drop | UnloadedTail => {}
            }
            ui.release(target);
            if !matches!(gesture, Drop) {
                assert!(
                    submitted.is_empty(),
                    "An aborted drop must not submit a move"
                );
                ui.update(|view, _, cx| {
                    assert!(!cx.has_active_drag());
                    assert!(view.library.queue.tracks.is_empty());
                });
                continue;
            }

            let account::Command::Apply { session, mutation } = submitted
                .try_recv()
                .expect("Dragging the second occurrence after Song 3 must save a playlist move")
            else {
                panic!("Expected a playlist edit");
            };
            assert!(matches!(
                &*mutation,
                Mutation::MoveInPlaylist { id, set_video_id, before: Some(before) }
                    if id == "VLPLdrag" && set_video_id == "occurrence-1" && before == "occurrence-3"
            ));
            ui.update(|view, window, cx| {
                let order = |view: &Music| {
                    view.page
                        .tracks()
                        .into_iter()
                        .map(|song| song.details.set_video_id.unwrap())
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    order(view),
                    [
                        "occurrence-0",
                        "occurrence-1",
                        "occurrence-2",
                        "occurrence-3"
                    ]
                );
                assert!(
                    view.library.queue.tracks.is_empty(),
                    "Dragging a song must not play it"
                );
                view.account_event(
                    account::Event::Applied {
                        session,
                        mutation,
                        result: Ok(Effect::Changed),
                        session_rejected: false,
                    },
                    Some(window),
                    cx,
                );
                assert_eq!(
                    order(view),
                    [
                        "occurrence-0",
                        "occurrence-2",
                        "occurrence-1",
                        "occurrence-3"
                    ]
                );
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn playlist_drag_scrolls_to_songs_outside_the_original_viewport() -> Result<()> {
    use serde_json::json;

    check_cache_window(async |mut ui| {
        let (commands, submitted) = async_channel::bounded(1);
        ui.update(|view, _, cx| {
            view.account_commands = commands;
            view.route = Route::Browse(BrowseLink::new("VLPLdrag", "Long playlist"));
            view.page = crate::app::sync::tests::response(&[("", (0..100).collect())], None, true);
            view.page.header = crate::catalog::parse_page(
                &json!({"header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Long playlist"}
                }},"contents":[]}),
                "Long playlist",
            )
            .unwrap()
            .header;
            view.page.editable = true;
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;

        let (start, edge, initial_offset) = ui.update(|view, window, _| {
            let list = &view.detail_list.state;
            let source = list
                .bounds_for_item(1 + usize::from(view.detail_list.inline_header))
                .unwrap();
            let inset = super::row_left(view, window);
            let viewport = list.viewport_bounds();
            let edge = point(source.left() + inset + px(180.), viewport.bottom() - px(6.));
            (
                point(source.left() + inset + px(28.), source.top() + px(34.)),
                edge,
                list.scroll_px_offset_for_scrollbar().y,
            )
        });

        ui.hover(start).await;
        ui.press(start).await;
        ui.drag_to(edge).await;
        ui.update(|_, _, cx| assert!(cx.has_active_drag()));

        let deadline = Instant::now() + Duration::from_secs(4);
        let (drop_at, successor) = loop {
            let target = ui.update(|view, _, _| {
                let list = &view.detail_list.state;
                let removed = initial_offset - list.scroll_px_offset_for_scrollbar().y;
                if removed < px(800.) {
                    return None;
                }
                let ix = list.logical_scroll_top().item_ix + 2;
                let rect = list.bounds_for_item(ix).unwrap();
                let row = &view.list_rows[ix - usize::from(view.detail_list.inline_header)];
                let crate::app::ListRow::Item(index) = row else {
                    panic!("Expected a song row")
                };
                let crate::catalog::Row::Track(song) = view.row_at(*index) else {
                    panic!("Expected a song")
                };
                Some((
                    point(edge.x, rect.top() + px(14.)),
                    song.details.set_video_id.clone().unwrap(),
                ))
            });
            if let Some(target) = target {
                break target;
            }
            if Instant::now() >= deadline {
                let distance = ui.update(|view, _, _| {
                    initial_offset - view.detail_list.state.scroll_px_offset_for_scrollbar().y
                });
                panic!("Holding the dragged song near the bottom scrolled only {distance:?}");
            }
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(20))
                .await;
        };

        ui.drag_to(drop_at).await;
        ui.release(drop_at);
        ui.frame().await;
        let account::Command::Apply { mutation, .. } = submitted.try_recv().unwrap() else {
            panic!("Expected an edit after dropping the song");
        };
        assert!(matches!(
            &*mutation, Mutation::MoveInPlaylist { id, set_video_id, before:Some(before) }
                if id == "VLPLdrag" && set_video_id == "occurrence-1" && *before == successor
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_new_query_searches_every_category_again() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.navigate(
                Route::Search(Search {
                    filter: SearchFilter::Songs,
                    params: Some("songs-chip-params".into()),
                    ..Search::new("daft punk", SearchScope::Catalog)
                }),
                cx,
            );
            reply(view, page("Daft Punk songs", "songs-tail"), cx);
            view.search.update(cx, |_, cx| {
                cx.emit(crate::search_box::SearchBoxEvent::Submit("lofi".into()))
            });
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            reply(view, page("lofi", "lofi-tail"), cx);
            assert!(
                view.route == Route::Search(Search::new("lofi", SearchScope::Catalog)),
                "A new query must leave the previous category, as on the web"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn navigation_shares_page_arc_between_cache_and_back_without_cloning() -> Result<()> {
    check_cache(|view, _, cx| {
        let playlist = Route::Browse(BrowseLink::new("VLlarge", "Large playlist"));
        view.navigate(playlist.clone(), cx);
        let large = crate::app::sync::tests::response(
            &[("Songs", (0..1000).collect())],
            Some("large-tail"),
            true,
        );
        reply(view, large, cx);
        assert_eq!(view.rows.len(), 1000);

        view.navigate(Route::Explore, cx);

        let cached = view
            .page_cache
            .iter()
            .find(|entry| entry.route == playlist)
            .expect("leaving a loaded playlist must cache it");
        let back = view
            .back
            .last()
            .expect("leaving a loaded playlist must push Back history");
        let back_page = back.page.as_ref().expect("Back state must keep the page");
        assert!(
            Arc::ptr_eq(&cached.page, back_page),
            "page_cache and back must share the same Arc<Page> without deep-cloning"
        );
        assert_eq!(Arc::strong_count(&cached.page), 2);

        // Forward cache restore and Back restore both unpack cleanly.
        view.navigate(playlist, cx);
        assert_eq!(view.rows.len(), 1000);
        view.go_back(cx);
        assert!(view.route == Route::Explore);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn failed_page_reload_clears_reload_state_so_press_link_keeps_working() -> Result<()> {
    check_cache(|view, _, cx| {
        view.reload_current_page(cx);
        assert!(view.sync.page_reload.is_some());
        let reload_job = take_page_request(view);
        deliver_page(view, reload_job, Err("Synthetic reload failure".into()), cx);
        assert!(
            view.sync.page_reload.is_none(),
            "failed reload must clear sync.page_reload"
        );

        let target = Route::Browse(BrowseLink::new("VLafter-reload", "After reload"));
        view.press_link(target.clone(), cx);
        assert!(
            matches!(&view.pending_navigation, Some(PendingNavigation::Pressed { route, .. }) if *route == target),
            "press_link must keep working after a failed page reload"
        );

        // Reload while a link press is pending must not leave sync.page_reload stuck.
        view.reload_current_page(cx);
        assert!(view.sync.page_reload.is_none());
        view.drop_press();
        assert!(view.pending_navigation.is_none());
        assert!(view.sync.page_reload.is_none());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn an_artists_subscribed_button_asks_before_unsubscribing() -> Result<()> {
    check_cache_window(async move |mut ui| {
        let submitted = ui.update(|view, window, cx| {
            let (commands, submitted) = async_channel::unbounded();
            view.account_commands = commands;
            window.resize(gpui::size(px(1280.), px(800.)));
            view.navigate(Route::Browse(BrowseLink::new("UCasks", "Artist")), cx);
            let mut artist = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicImmersiveHeaderRenderer":{
                    "title":{"simpleText":"Artist"}
                }},"contents":[]}),
                "Artist",
            )
            .unwrap();
            artist.header.as_mut().unwrap().subscribed = Some(true);
            reply(view, artist, cx);
            submitted
        });
        ui.frame().await;
        for keys in [["tab", "enter"], ["shift-tab", "enter"]] {
            assert!(submitted.is_empty());
            let subscribed = point(px(410.), px(364.));
            ui.hover(subscribed).await;
            ui.click(subscribed, gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(matches!(
                    view.overlay_kind(),
                    Some(crate::app::Overlay::Unsubscribe(_))
                ));
            });
            for key in keys {
                ui.key(key).await;
            }
            ui.frame().await;
        }
        ui.update(|view, _, _| assert!(view.overlay.is_none()));
        let account::Command::Apply { mutation, .. } = submitted.try_recv().unwrap() else {
            panic!("Unsubscribe must submit the change");
        };
        assert!(matches!(
            *mutation,
            Mutation::CollectionLibrary { collection, save: false } if collection.id == "UCasks"
        ));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn delete_playlist_dialog_opens_without_an_earlier_error() -> Result<()> {
    use super::layout::DialogLayout;

    check_cache_window(async move |mut ui| {
        ui.update(|view, window, cx| {
            cx.set_global(DialogLayout::default());
            view.navigate(Route::Browse(BrowseLink::new("VLPLmine", "Mine")), cx);
            reply(view, page("Mine", "mine-tail"), cx);
            view.page.editable = true;
            view.page.privacy = None;
            // Edit refuses a playlist whose privacy hasn't loaded and says so on the page.
            view.playlist_form(true, Vec::new(), window, cx);
            assert!(view.overlay.is_none());
            assert!(view.error.is_some());
            view.reload_current_page(cx);
            view.delete_playlist_prompt(window, cx);
            assert!(matches!(
                view.overlay_kind(),
                Some(crate::app::Overlay::DeletePlaylist { .. })
            ));
            assert_eq!(
                view.error, None,
                "Delete must not open looking as if it had already failed"
            );
        });
        ui.frame().await;
        ui.frame().await;
        super::render::capture_frame(ui.window, ui.cx, "delete-playlist-dialog");
        let original = ui.update(|view, _, cx| {
            let bounds = cx.global::<DialogLayout>().0.unwrap();
            let job = take_page_request(view);
            deliver_page(view, job, Err("Could not refresh this playlist".into()), cx);
            bounds
        });
        ui.frame().await;
        ui.frame().await;
        super::render::capture_frame(ui.window, ui.cx, "delete-during-refresh");
        ui.update(|view, _, cx| {
            assert!(view.sync.page_error.is_some());
            assert_eq!(
                cx.global::<DialogLayout>().0,
                Some(original),
                "A failed page refresh must not insert an error into Delete and move its buttons"
            );
        });
    })
}

/// The platform's accessibility bus, switched on as a running screen reader switches it on.
#[cfg(target_os = "linux")]
struct ScreenReaderBus(std::process::Child);

#[cfg(target_os = "linux")]
impl ScreenReaderBus {
    fn start() -> Result<Self> {
        use anyhow::Context as _;
        let launcher = [
            "/usr/libexec/at-spi-bus-launcher",
            "/usr/lib/at-spi-bus-launcher",
            "/usr/lib/at-spi2-core/at-spi-bus-launcher",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).exists())
        .context("Install at-spi2-core for the accessibility bus")?;
        let bus = Self(
            std::process::Command::new(launcher)
                .arg("--launch-immediately")
                // The private session has no systemd user manager to start the AT-SPI registry.
                .env("ATSPI_DBUS_IMPLEMENTATION", "dbus-daemon")
                // The private session bus cannot start the dconf service.
                .env("GSETTINGS_BACKEND", "memory")
                .spawn()?,
        );
        for _ in 0..100 {
            if bus.set_enabled(false).is_ok() {
                return Ok(bus);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        anyhow::bail!("The accessibility bus never started")
    }

    /// Turns the bus on or off, as a screen reader does when it starts or quits.
    fn set_enabled(&self, enabled: bool) -> Result<()> {
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS")?;
        busctl(
            &session,
            &[
                "set-property",
                "org.a11y.Bus",
                "/org/a11y/bus",
                "org.a11y.Status",
                "IsEnabled",
                "b",
                if enabled { "true" } else { "false" },
            ],
        )
        .map(drop)
    }

    /// What the session and accessibility buses report, for a check that never activated.
    fn describe(&self) -> String {
        let Ok(session) = std::env::var("DBUS_SESSION_BUS_ADDRESS") else {
            return "no session bus".into();
        };
        let get =
            |args: &[&str]| busctl(&session, args).unwrap_or_else(|error| format!("{error:#}"));
        let enabled = get(&[
            "get-property",
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Status",
            "IsEnabled",
        ]);
        let address = get(&[
            "call",
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
        ]);
        let names = address
            .split('"')
            .nth(1)
            .map(|address| {
                busctl(address, &["list", "--no-legend"])
                    .unwrap_or_else(|error| format!("{error:#}"))
            })
            .unwrap_or_default();
        format!(
            "IsEnabled {enabled}; address {address}; names on it:\n{names}; this process {}",
            std::process::id()
        )
    }

    /// Presses a node as a screen reader does, through its AT-SPI Action interface.
    fn press(&self, node: u64) -> Result<()> {
        use anyhow::Context as _;
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS")?;
        let reply = busctl(
            &session,
            &[
                "call",
                "org.a11y.Bus",
                "/org/a11y/bus",
                "org.a11y.Bus",
                "GetAddress",
            ],
        )?;
        let address = reply
            .split('"')
            .nth(1)
            .context("GetAddress returned no address")?
            .to_owned();
        // This process's own connection to the accessibility bus.
        let pid = std::process::id().to_string();
        let names = busctl(&address, &["list", "--no-legend"])?;
        let name = names
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|columns| columns.len() > 1 && columns[0].starts_with(':') && columns[1] == pid)
            .map(|columns| columns[0].to_owned())
            .context("The app has no connection to the accessibility bus")?;
        // AccessKit's path for the first window's node in its root tree.
        let path = format!("/org/a11y/atspi/accessible/0/{}", u128::from(node) << 64);
        let pressed = busctl(
            &address,
            &[
                "call",
                &name,
                &path,
                "org.a11y.atspi.Action",
                "DoAction",
                "i",
                "0",
            ],
        )?;
        anyhow::ensure!(pressed.trim() == "b true", "DoAction replied {pressed}");
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for ScreenReaderBus {
    fn drop(&mut self) {
        // SIGTERM lets the launcher stop the bus daemon it started.
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn busctl(address: &str, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("busctl")
        .arg(format!("--address={address}"))
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "busctl {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// A screen reader's view of the window: each node's role, name and state by AccessKit id.
#[cfg(target_os = "linux")]
fn spoken_nodes(window: &Window) -> Vec<(u64, serde_json::Value)> {
    let Some(tree) = window.debug_a11y_tree_json() else {
        return Vec::new();
    };
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .map(|node| {
            (
                node["accesskit_id"].as_str().unwrap().parse().unwrap(),
                node["aria"].clone(),
            )
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_screen_reader_finds_and_presses_the_main_controls() -> Result<()> {
    super::run_window_test("Screen reader check", Some(Duration::from_secs(60)), |cx| {
        let bus = ScreenReaderBus::start().unwrap();
        let window = navigation_window(cx, |view, cx| {
            view.account = Some(connection(session("screen-reader")));
            view.clear_account_state(cx);
            view.library.volume = 31.;
            view.navigate(Route::Explore, cx);
            reply(view, page("Explore", "explore-tail"), cx);
            view.library
                .queue
                .replace(crate::app::sync::tests::page(3, false).tracks(), 0);
        });
        cx.spawn(async move |cx| {
            let mut ui = super::NativeWindow { window, cx };
            let find = |nodes: &[(u64, serde_json::Value)], role: &str, label: &str| {
                nodes
                    .iter()
                    .find(|(_, node)| node["role"] == role && node["label"] == label)
                    .cloned()
            };
            ui.frame().await;
            bus.set_enabled(true).unwrap();
            let mut nodes = Vec::new();
            for _ in 0..200 {
                ui.frame().await;
                nodes = ui.update(|_, window, _| {
                    window.refresh();
                    spoken_nodes(window)
                });
                if find(&nodes, "Tab", "Home").is_some() {
                    break;
                }
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
            let active = ui.update(|_, window, _| window.is_a11y_active());
            if !active {
                panic!("Accessibility never activated: {}", bus.describe());
            }
            let tab = |name: &str| {
                find(&nodes, "Tab", name).unwrap_or_else(|| {
                    panic!("No {name} tab (accessibility active: {active}) among {nodes:#?}")
                })
            };
            assert_eq!(tab("Explore").1["selected"], true);
            assert_eq!(tab("Home").1["selected"], false);
            tab("Library");
            for (role, name) in [
                ("Button", "Play"),
                ("Button", "Next"),
                ("Button", "More options"),
                ("Slider", "Seek"),
                ("Slider", "Volume"),
            ] {
                assert!(
                    find(&nodes, role, name).is_some(),
                    "The player bar's {name} is a {role}"
                );
            }
            let playing =
                ui.update(|view, _, _| view.library.queue.current().unwrap().title.clone());
            assert!(
                nodes
                    .iter()
                    .any(|(_, node)| node["role"] == "Label" && node["value"] == playing),
                "The playing song's title can be read"
            );
            let like = find(&nodes, "Button", "Like").expect("Like is a button");
            assert_eq!(like.1["toggled"], "False", "Like says it is off");

            ui.update(|view, _, cx| view.set_volume(54., cx));
            ui.frame().await;
            let volume = ui.update(|_, window, _| find(&spoken_nodes(window), "Slider", "Volume"));
            assert_eq!(volume.unwrap().1["numeric_value"], 54.);

            bus.press(tab("Home").0).unwrap();
            let opening_home = |view: &Music| {
                matches!(
                    &view.pending_navigation,
                    Some(PendingNavigation::Opening(Route::Home))
                )
            };
            for _ in 0..100 {
                ui.frame().await;
                if ui.update(|view, _, _| opening_home(view)) {
                    break;
                }
            }
            ui.update(|view, _, cx| {
                assert!(
                    opening_home(view),
                    "Pressing the Home tab through AT-SPI opens Home"
                );
                reply(view, page("Home", "home-tail"), cx);
                assert!(view.route == Route::Home);
            });
            drop(bus);
        })
    })
}
