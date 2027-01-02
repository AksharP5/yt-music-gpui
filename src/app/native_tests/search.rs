//! Search box input with the real window event path.
use super::account::{connection, session};
use super::keyboard::destination;
use super::navigation::check_cache_window;
use super::render::{capture, wait_for_presented_frame};
use crate::app::{CatalogTarget, Music, Route};
use crate::auth::RejectedSession;
use crate::library::Repeat;
use crate::search::{FilterChip, Search, SearchFilter, SearchScope, Suggestion};
use gpui::{
    AppContext, AsyncApp, Focusable, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollEvent, TouchPhase, WindowHandle, point, px, size,
};

async fn type_with_suggestions(window: WindowHandle<Music>, cx: &mut AsyncApp) {
    window
        .update(cx, |music, window, cx| {
            let focus = music.search.focus_handle(cx);
            window.focus(&focus, cx);
            music.search.update(cx, |search, cx| {
                search.set_query("typed query".into(), cx);
                search.show_suggestions(&["first suggestion", "second suggestion"], cx);
            });
        })
        .unwrap();
    wait_for_presented_frame(window, cx).await;
}

fn field(window: WindowHandle<Music>, cx: &mut AsyncApp) -> String {
    window
        .update(cx, |music, _, cx| {
            music.search.read(cx).value(cx).to_owned()
        })
        .unwrap()
}

fn search_focused(window: WindowHandle<Music>, cx: &mut AsyncApp) -> bool {
    window
        .update(cx, |music, window, cx| {
            music.search.focus_handle(cx).is_focused(window)
        })
        .unwrap()
}

fn mouse(window: WindowHandle<Music>, cx: &mut AsyncApp, x: f32, y: f32, down: bool) {
    cx.update_window(window.into(), |_, window, cx| {
        let position = point(px(x), px(y));
        window.dispatch_event(
            if down {
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                })
            } else {
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                })
            },
            cx,
        );
    })
    .unwrap();
}

/// Open search the way the narrow header's search button does.
async fn open_search(window: WindowHandle<Music>, cx: &mut AsyncApp) {
    window
        .update(cx, |music, window, cx| music.open_search(window, cx))
        .unwrap();
    wait_for_presented_frame(window, cx).await;
}

/// The query of the search the page shows or is about to show.
fn searched(window: WindowHandle<Music>, cx: &mut AsyncApp) -> String {
    window
        .update(cx, |music, _, _| match destination(music) {
            Route::Search(search) => search.query.clone(),
            _ => String::new(),
        })
        .unwrap()
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_song_row_plays_from_its_title_not_its_empty_space() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            view.route = Route::Search(Search::new("test", SearchScope::Catalog));
            view.page = crate::app::sync::tests::page(1, false);
            view.page.shelves[0].title.clear();
            view.rebuild_rows();
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        // Same row geometry as the episode test below: title at y 136, row center 148.
        let blank = point(px(800.), px(148.));
        ui.hover(blank).await;
        ui.click(blank, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                view.library.queue.current().is_none(),
                "A click beside the title must not play the song"
            );
        });
        let title = point(px(426.), px(136.));
        ui.hover(title).await;
        ui.click(title, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(
                view.library.queue.current().is_some(),
                "Clicking the title must play the song"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn an_album_songs_number_plays_it_like_its_title() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            let mut album = crate::app::sync::tests::page(3, false);
            album.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Album"}}},"contents":[]}),
                "Album",
            )
            .unwrap()
            .header;
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("MPREbnumber", "Album")),
                Some(album),
                cx,
            );
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        // The second song, since the first list item also holds the space above the
        // rows. Aim at the middle of the 48px number column after 16px of padding.
        let number = ui.update(|view, window, _| {
            let row = view
                .list_rows
                .iter()
                .position(|row| matches!(row, crate::app::ListRow::Item(1)))
                .unwrap()
                + usize::from(view.detail_list.inline_header);
            let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
            point(
                bounds.left() + super::row_left(view, window) + px(40.),
                bounds.center().y,
            )
        });
        ui.hover(number).await;
        ui.click(number, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.library
                    .queue
                    .current()
                    .map(|track| track.title.as_str()),
                Some("Song 2"),
                "The play button over an album song's number must play it"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn the_current_songs_number_or_art_pauses_and_resumes_in_place() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        for id in ["MPREbnumber", "VLPLcover"] {
            let requests = ui.update(|view, _, cx| {
                super::isolate_playback(view);
                view.account = None;
                let (player, requests) = crate::player::record_play_requests();
                view.player = Some(player);
                let mut page = crate::app::sync::tests::page(3, false);
                page.header = crate::catalog::parse_page(
                    &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Songs"}}},"contents":[]}),
                    "Songs",
                )
                .unwrap()
                .header;
                view.library.queue.replace(page.tracks(), 1);
                view.active_id = Some(42);
                view.playback = crate::app::Playback::Loaded {
                    paused: false,
                    buffering: false,
                };
                view.position = 23.;
                view.navigate_with_page(
                    Route::Browse(crate::catalog::BrowseLink::new(id, "Songs")),
                    Some(page),
                    cx,
                );
                requests
            });
            ui.frame().await;
            let button = ui.update(|view, window, _| {
                let row = view
                    .list_rows
                    .iter()
                    .position(|row| matches!(row, crate::app::ListRow::Item(1)))
                    .unwrap()
                    + usize::from(view.detail_list.inline_header);
                let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
                point(
                    bounds.left() + super::row_left(view, window) + px(40.),
                    bounds.center().y,
                )
            });
            ui.hover(button).await;
            for paused in [true, false] {
                ui.click(button, MouseButton::Left);
                ui.frame().await;
                ui.update(|view, _, _| {
                    assert_eq!(view.playback.is_paused(), paused, "{id}");
                    assert_eq!(view.position, 23.);
                    assert!(!view.player_open);
                    assert!(requests().is_empty(), "The song must not restart");
                });
            }
            ui.second_click(button);
            ui.update(|view, _, _| {
                assert!(
                    !view.playback.is_paused(),
                    "A double-click must not pause the song its first click played"
                );
            });
        }
    })
}

fn repeated_songs(with_ids: bool) -> crate::catalog::Page {
    use serde_json::json;
    let row = |video, title, set| {
        json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":video,"playlistSetVideoId":with_ids.then_some(set)},
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{
                "text":title,"navigationEndpoint":{"watchEndpoint":{"videoId":video,"playlistId":"PLrepeat"}}
            }]}}}]
        }})
    };
    crate::catalog::parse_page(
        &json!({
            "header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Songs"}}},
            "contents":{"musicPlaylistShelfRenderer":{"playlistId":"PLrepeat","contents":[
                row("abcdefghijk", "Another song", "first"),
                row("wKoHR305w_c", "You Belong With Me", "second"),
                row("wKoHR305w_c", "You Belong With Me", "third")
            ]}}
        }),
        "Songs",
    )
    .unwrap()
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_playlist_title_stays_clickable_beside_the_controls_at_minimum_width() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            window.resize(size(px(360.), px(800.)));
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("VLPLrepeat", "Songs")),
                Some(repeated_songs(true)),
                cx,
            );
        });
        ui.frame().await;
        let title = ui.update(|view, window, _| {
            let row = view
                .list_rows
                .iter()
                .position(|row| matches!(row, crate::app::ListRow::Item(1)))
                .unwrap()
                + usize::from(view.detail_list.inline_header);
            let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
            // Stay on the title when hovering reveals the rating buttons and checkbox.
            point(
                bounds.left() + super::row_left(view, window) + px(120.),
                bounds.center().y - px(16.),
            )
        });
        ui.hover(title).await;
        ui.click(title, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert_eq!(view.library.queue.index, Some(1)));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn the_last_song_scrolls_clear_of_the_selection_bar() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            window.resize(size(px(360.), px(480.)));
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("VLPLrepeat", "Songs")),
                Some(repeated_songs(true)),
                cx,
            );
            let first = view.row_at(0).track().unwrap().clone();
            view.toggle_selected(&first, cx);
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            let list = &view.detail_list.state;
            list.scroll_to(gpui::ListOffset {
                item_ix: list.item_count() - 1,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        ui.frame().await;
        let last_box = |view: &Music| {
            let list = &view.detail_list.state;
            let row = list.bounds_for_item(list.item_count() - 1).unwrap();
            point(px(316.), row.top() + px(34.))
        };
        let checkbox = ui.update(|view, _, _| last_box(view));
        ui.click(checkbox, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.is_selected(view.row_at(2).track().unwrap()));
            assert_eq!(view.selected_songs.len(), 2);
        });

        // Start a selection at the bottom, then click the same song to undo it.
        ui.key("escape").await;
        for selected in [true, false] {
            let checkbox = ui.update(|view, _, _| last_box(view));
            ui.hover(checkbox).await;
            ui.click(checkbox, MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(view.is_selected(view.row_at(2).track().unwrap()), selected);
                assert!(view.overlay.is_none());
            });
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn escape_closes_the_selection_menu_before_clearing_the_songs() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("VLPLrepeat", "Songs")),
                Some(repeated_songs(true)),
                cx,
            );
            let song = view.row_at(0).track().unwrap().clone();
            view.toggle_selected(&song, cx);
            view.open_overlay(crate::app::Overlay::Selection, window, cx);
        });
        ui.frame().await;
        ui.key("escape").await;
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none());
            assert_eq!(view.selected_songs.len(), 1);
        });
        ui.key("escape").await;
        ui.update(|view, _, _| assert!(view.selected_songs.is_empty()));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn repeated_playlist_songs_select_and_play_independently() -> anyhow::Result<()> {
    check_repeated_songs(true)
}

#[test]
#[ignore = "requires an isolated native window"]
fn repeated_playlist_songs_without_occurrence_ids_select_and_play_independently()
-> anyhow::Result<()> {
    check_repeated_songs(false)
}

fn check_repeated_song_switch(
    view: &mut Music,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Music>,
) {
    let song = super::account::track(&view.library.queue.current().unwrap().id);
    let video = super::account::track("video000001");
    view.load_current_details(cx);
    let job = view.playback_jobs.captured().try_recv().unwrap();
    view.playback_result(
        job.watch_result(Ok(crate::watch::Watch {
            current: Some(song.clone()),
            alternatives: Some(Box::new(crate::watch::MediaPair { song, video })),
            ..Default::default()
        })),
        cx,
    );
    assert!(!view.item_active(&view.row_at(2).into_item()));

    view.open_player_menu(window, cx);
    assert!(view.overlay.is_some());
    view.set_video_preference(true, cx);
    assert!(view.overlay.is_none(), "The menu still targets the song");
    assert!(!view.item_active(&view.row_at(1).into_item()));
    assert_eq!(view.library.queue.current().unwrap().id, "video000001");
    view.set_video_preference(false, cx);
    assert!(view.item_active(&view.row_at(1).into_item()));
    assert!(!view.item_active(&view.row_at(2).into_item()));
}

fn check_repeated_songs(with_ids: bool) -> anyhow::Result<()> {
    check_cache_window(async move |mut ui| {
        let requests = ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("VLPLrepeat", "Songs")),
                Some(repeated_songs(with_ids)),
                cx,
            );
            view.library.queue.replace(view.page.tracks(), 1);
            view.active_id = Some(42);
            view.playback = crate::app::Playback::Loaded {
                paused: false,
                buffering: false,
            };
            check_repeated_song_switch(view, window, cx);
            assert_eq!(requests().len(), 2);
            requests
        });
        ui.frame().await;
        for (i, y) in [238., 314.].into_iter().enumerate() {
            let check = point(px(1171.), px(y));
            ui.hover(check).await;
            ui.click(check, MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(view.selected_songs.len(), i + 1);
                assert_eq!(view.is_selected(&view.page.tracks()[2]), i == 1);
            });
        }
        if !with_ids {
            ui.update(|view, _, cx| {
                view.revalidate_page(cx);
                let job = super::navigation::take_page_request(view);
                super::navigation::deliver_page(view, job, Ok(repeated_songs(true)), cx);
                assert!(view.is_selected(view.row_at(1).track().unwrap()));
                assert!(view.is_selected(view.row_at(2).track().unwrap()));
            });
            ui.frame().await;
        }
        ui.click(point(px(730.), px(660.)), MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.selected_songs.is_empty());
            assert_eq!(view.library.queue.tracks.len(), 5);
            assert_eq!(
                [2, 3].map(|i| view.library.queue.tracks[i].details.set_video_id.as_deref()),
                [Some("second"), Some("third")]
            );
        });
        let art = point(px(695.), px(314.));
        ui.hover(art).await;
        ui.click(art, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.library.queue.index, Some(2));
            assert_eq!(
                view.library
                    .queue
                    .current()
                    .unwrap()
                    .details
                    .set_video_id
                    .as_deref(),
                Some("third")
            );
            assert_eq!(requests(), [(0., false)]);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn resuming_a_playlist_marks_only_the_saved_copy_as_playing() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let requests = ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let mut page = repeated_songs(false);
            let first = page.shelves[0].items[0]
                .track_mut()
                .expect("Expected a song");
            first.details.unavailable = true;
            view.library.queue.replace(page.tracks(), 0);
            view.library.queue.playing_from = Some(page.title.clone());
            let saved = serde_json::to_vec(&view.library.queue).unwrap();
            view.library.queue = serde_json::from_slice(&saved).unwrap();
            view.active_id = Some(42);
            view.playback = crate::app::Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.navigate_with_page(
                Route::Browse(crate::catalog::BrowseLink::new("VLPLrepeat", "Songs")),
                Some(page),
                cx,
            );
            assert!(view.item_active(&view.row_at(1).into_item()));
            check_repeated_song_switch(view, window, cx);
            assert_eq!(requests().len(), 2);
            requests
        });
        ui.frame().await;
        let art = point(px(695.), px(314.));
        ui.hover(art).await;
        ui.click(art, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.library.queue.index, Some(1));
            assert_eq!(requests(), [(0., false)]);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_guest_liked_copy_pauses_the_other_playing_copy_from_liked_music() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let requests = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let tracks = repeated_songs(true).tracks();
            view.toggle_like(&tracks[1], cx);
            view.library.queue.replace(tracks, 2);
            view.active_id = Some(42);
            view.playback = crate::app::Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.position = 23.;
            view.navigate(Route::Liked, cx);
            requests
        });
        ui.frame().await;
        let art = ui.update(|view, window, _| {
            assert_eq!(view.rows.len(), 1);
            let bounds = view.detail_list.state.bounds_for_item(0).unwrap();
            // The local list starts at the page inset; the artwork is 48 px, 8 px in.
            point(
                bounds.left() + px(view.page_layout(window).inset + 32.),
                bounds.center().y,
            )
        });
        ui.hover(art).await;
        ui.click(art, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(view.playback.is_paused());
            assert_eq!(view.position, 23.);
            assert_eq!(view.library.queue.tracks.len(), 3);
            assert_eq!(view.library.queue.index, Some(2));
            assert!(requests().is_empty(), "The song must not restart");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn episode_title_opens_notes_and_its_thumbnail_plays() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let show_search =
            |view: &mut Music, _: &mut gpui::Window, cx: &mut gpui::Context<Music>| {
                view.account = None;
                view.route = Route::Search(Search::new("test", SearchScope::Catalog));
                view.page = crate::app::sync::tests::page(1, false);
                view.page.shelves[0].title.clear();
                view.page.shelves[0].items[0] =
                    crate::catalog::parse_item(&crate::catalog::tests::episode_row()).unwrap();
                view.rebuild_rows();
                cx.notify();
            };
        ui.update(show_search);
        ui.frame().await;
        let title = point(px(426.), px(136.));
        ui.hover(title).await;
        ui.click(title, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(
                matches!(destination(view), Route::Browse(link) if link.id == "MPEDabcdefghijk")
            );
            assert!(view.library.queue.current().is_none());
        });

        ui.update(show_search);
        ui.frame().await;
        let thumbnail = point(px(360.), px(148.));
        ui.hover(thumbnail).await;
        ui.click(thumbnail, MouseButton::Left);
        ui.update(|view, _, _| {
            assert_eq!(view.library.queue.current().unwrap().id, "abcdefghijk");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_disliked_song_row_fills_its_dislike_button() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            // Like the web, only signed-in search rows show Like and Dislike.
            view.account = Some(connection(session("dislike")));
            view.route = Route::Search(Search::new("test", SearchScope::Catalog));
            view.page = crate::app::sync::tests::page(1, false);
            // Without a shelf title the first row starts at the top, under the hover point.
            view.page.shelves[0].title.clear();
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        // Hovering the row shows its Like and Dislike buttons (shifted down by
        // the signed-in YT Music / Library scope tabs above the filter chips).
        ui.hover(point(px(426.), px(198.))).await;
        ui.frame().await;
        let neutral = ui.update(|_, window, _| capture(window, "row-not-disliked"));
        ui.update(|view, _, cx| {
            let track = view.page.tracks()[0].clone();
            view.ratings
                .insert(track.id, crate::catalog::Rating::Dislike);
            cx.notify();
        });
        ui.frame().await;
        let disliked = ui.update(|_, window, _| capture(window, "row-disliked"));
        assert!(
            neutral != disliked,
            "Disliking a song must fill the Dislike button on its hovered row"
        );
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn the_guide_is_reachable_from_search_results_without_a_sidebar() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let guide = ui.update(|view, window, cx| {
            window.resize(size(px(360.), px(520.)));
            view.navigate_with_page(
                Route::Search(Search::new("piano", SearchScope::Catalog)),
                Some(crate::catalog::Page::default()),
                cx,
            );
            point(px(view.window_buttons + 36.), px(32.))
        });
        ui.frame().await;
        ui.click(guide, MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.guide_drawer, "Search covered the guide button"));
    })
}

#[test]
#[ignore = "requires an isolated X11 window"]
fn empty_search_message_starts_below_the_header() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.navigate_with_page(
                Route::Search(Search::new("nothing", SearchScope::Catalog)),
                Some(crate::catalog::Page::default()),
                cx,
            );
        });
        for height in [600., 800.] {
            ui.update(|_, window, _| window.resize(size(px(900.), px(height))));
            ui.frame().await;
            let image = ui.logical_frame("empty-search");
            let center = (image.width() + 72) / 2;
            let mut icon = image.enumerate_pixels().filter_map(|(x, y, p)| {
                ((center - 48..center + 48).contains(&x)
                    && (64..160).contains(&y)
                    && p.0[..3].iter().all(|channel| (92..=100).contains(channel)))
                .then_some(y)
            });
            assert!(matches!(icon.next(), Some(72..=74)), "height {height}");
            assert!(icon.count() > 100, "height {height}");
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn mouse_reaches_the_last_filter_in_a_clipped_search_row() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            win.resize(size(px(900.), px(800.)));
            view.account = None;
            view.route = Route::Search(Search::new("test", SearchScope::Catalog));
            view.page = crate::app::sync::tests::page(1, false);
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        let (left, right) = ui.update(|view, win, _| {
            let layout = view.page_layout(win);
            let left = px(view.sidebar_width(layout.window) + layout.search_inset());
            (left, left + px(layout.search_width()))
        });
        let row = point(right - px(120.), px(86.));
        ui.hover(row).await;
        ui.dispatch([PlatformInput::Scroll(ScrollEvent {
            position: row,
            delta: ScrollDelta::Pixels(point(px(-2000.), px(0.))),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        })]);
        ui.frame().await;
        // Scrolled to its end, the row's last filter ends at its right edge.
        let podcasts = point(right - px(40.), px(86.));
        ui.hover(podcasts).await;
        ui.click(podcasts, MouseButton::Left);
        ui.update(|view, _, cx| {
            let route = destination(view).clone();
            assert!(matches!(
                &route,
                Route::Search(search) if search.filter == SearchFilter::Podcasts
            ));
            view.navigate_with_page(route, Some(crate::app::sync::tests::page(1, false)), cx);
        });
        ui.frame().await;
        let clear = point(left + px(16.), px(86.));
        ui.click(clear, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(
                destination(view),
                Route::Search(search) if search.filter == SearchFilter::All
            ));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn clicking_the_selected_search_filter_keeps_it_until_clear() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let left = ui.update(|view, window, cx| {
            view.account = None;
            view.route = Route::Search(Search {
                filter: SearchFilter::Songs,
                ..Search::new("test", SearchScope::Catalog)
            });
            view.page = crate::app::sync::tests::page(1, false);
            view.page.search_filters = vec![FilterChip {
                filter: SearchFilter::Songs,
                params: None,
            }];
            view.rebuild_rows();
            cx.notify();
            let layout = view.page_layout(window);
            px(view.sidebar_width(layout.window) + layout.search_inset())
        });
        ui.frame().await;
        ui.click(point(left + px(70.), px(86.)), MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(
                destination(view),
                Route::Search(search) if search.filter == SearchFilter::Songs
            ));
        });
        ui.click(point(left + px(16.), px(86.)), MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(
                destination(view),
                Route::Search(search) if search.filter == SearchFilter::All
            ));
        });
    })
}

/// As on the web, a filter or Back chosen from the keyboard leaves the next Tab on the first
/// result, instead of starting again at the guide button, while the results of a typed search
/// leave focus on the window.
#[test]
#[ignore = "requires an isolated native window"]
fn keyboard_filter_and_back_tab_to_the_first_result() -> anyhow::Result<()> {
    use super::navigation::reply;
    use crate::app::ListRow;
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            music.clear_account_state(cx);
            window.focus(&music.search.focus_handle(cx), cx);
            music
                .search
                .update(cx, |search, cx| search.set_query("tes".into(), cx));
        });
        ui.key("t").await;
        ui.key("enter").await;
        ui.update(|music, _, cx| {
            reply(music, page(2, false), cx);
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            assert!(
                music.focus.is_focused(window),
                "a typed search leaves focus on the window"
            );
            assert!(matches!(
                music.list_rows[..2],
                [ListRow::Heading(_), ListRow::Item(0)]
            ));
        });
        // The list holds the chips, the results' heading, then the first result.
        let first_result = 2;

        ui.update(|music, window, cx| window.focus(&music.page_start, cx));
        ui.key("tab").await;
        ui.update(|music, window, cx| {
            assert_eq!(
                music.detail_list.focused_item(window, cx),
                Some(0),
                "a filter chip"
            );
        });
        ui.key("enter").await;
        ui.update(|music, _, cx| {
            assert!(matches!(destination(music), Route::Search(search) if search.filter != SearchFilter::All));
            reply(music, page(2, false), cx);
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert_eq!(
                music.detail_list.focused_item(window, cx),
                Some(first_result - 1),
                "the filter focuses the heading over its results"
            );
        });
        ui.key("tab").await;
        ui.update(|music, window, cx| {
            assert_eq!(
                music.detail_list.focused_item(window, cx),
                Some(first_result)
            );
        });

        ui.key("alt-left").await;
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(matches!(destination(music), Route::Search(search) if search.filter == SearchFilter::All));
        });
        ui.key("tab").await;
        ui.update(|music, window, cx| {
            assert!(!music.guide_toggle.is_focused(window));
            assert_eq!(
                music.detail_list.focused_item(window, cx),
                Some(first_result)
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn arrows_and_deletion_keep_combined_characters_together() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("aक्षe\u{301}z".into(), cx);
            });
        });
        for key in ["left", "left", "backspace"] {
            ui.key(key).await;
        }
        assert_eq!(field(ui.window, ui.cx), "ae\u{301}z");
        for key in ["right", "delete", "left", "delete"] {
            ui.key(key).await;
        }
        assert_eq!(field(ui.window, ui.cx), "a");
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn composition_selects_within_the_marked_text() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|_, window, cx| crate::input::check_composition(window, cx));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn typing_after_composing_the_same_selection_has_its_own_undo_step() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        for key in ["a", "b", "shift-left"] {
            ui.key(key).await;
        }
        ui.update(|music, window, cx| {
            music
                .search
                .update(cx, |search, cx| search.compose("b", window, cx));
        });
        ui.key("b").await;
        ui.key("c").await;
        assert_eq!(field(ui.window, ui.cx), "abc");
        ui.key(crate::input::secondary!("z")).await;
        assert_eq!(field(ui.window, ui.cx), "ab");
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn cancelling_composition_at_the_caret_keeps_undo_and_redo() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        for key in ["j", "a", "z", "z"] {
            ui.key(key).await;
        }
        for (key, expected) in [
            (crate::input::secondary!("z"), ""),
            (crate::input::secondary!("shift-z"), "jazz"),
        ] {
            for text in ["き", "きょ", ""] {
                ui.update(|music, window, cx| {
                    music
                        .search
                        .update(cx, |search, cx| search.compose(text, window, cx));
                });
            }
            ui.key(key).await;
            assert_eq!(field(ui.window, ui.cx), expected, "after {key}");
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_multi_line_field_wraps_and_moves_by_row() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|_, window, cx| crate::input::check_multiline(window, cx));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_description_with_a_hidden_direction_character_can_be_edited() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.route = Route::Browse(crate::catalog::BrowseLink::new("VLhidden", "Hidden"));
            view.page = crate::app::sync::tests::page(0, false);
            view.page.title = "Hidden".into();
            view.page.description = format!("Songs \u{202e}{}", "pasted words ".repeat(20));
            view.page.editable = true;
            view.page.privacy = Some("PRIVATE".into());
            view.rebuild_rows();
            view.playlist_form(true, Vec::new(), window, cx);
        });
        ui.frame().await;
        for keystroke in ["tab", crate::input::secondary!("a"), "up", "home"] {
            ui.key(keystroke).await;
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_playlist_description_keeps_its_lines_through_an_edit() -> anyhow::Result<()> {
    use crate::account::{Command, Mutation};
    use crate::catalog::BrowseLink;
    const REST: &str = "\nSecond line, long enough to wrap in the dialog's description box in a café\r\n\nLast line";

    check_cache_window(async |mut ui| {
        let first = "יום חדש על חוף הים.  הדרך עוברת לצד הגבעות. ".repeat(12);
        let (sender, commands) = async_channel::unbounded();
        ui.update(|view, window, cx| {
            view.account_commands = sender;
            view.route = Route::Browse(BrowseLink::new("VLlines", "Lines"));
            view.page = crate::app::sync::tests::page(0, false);
            view.page.title = "Lines".into();
            view.page.description = format!("{first}{REST}");
            view.page.editable = true;
            view.page.privacy = Some("PRIVATE".into());
            view.rebuild_rows();
            view.playlist_form(true, Vec::new(), window, cx);
        });
        ui.frame().await;
        // Insert at the end of the CRLF line, then append with Enter without saving.
        for keystroke in [
            "tab", "home", "up", "up", "end", "x", "down", "down", "end", "enter", "o", "k",
            "enter",
        ] {
            ui.key(keystroke).await;
        }
        // Move to the start of the third wrapped row of the Hebrew paragraph.
        for keystroke in [
            crate::input::secondary!("a"),
            "left",
            "down",
            "down",
            "home",
            "y",
        ] {
            ui.key(keystroke).await;
        }
        assert!(
            commands.is_empty(),
            "Enter in the description must not save"
        );
        ui.key(crate::input::secondary!("enter")).await;
        let Ok(Command::Apply { mutation, .. }) = commands.try_recv() else {
            panic!("Cmd/Ctrl+Enter saves the form")
        };
        let Mutation::EditPlaylist { description, .. } = *mutation else {
            panic!("Expected a playlist edit")
        };
        assert!(
            description.find('y').is_some_and(|at| at > 0
                && at < first.len()
                && description.as_bytes()[at - 1] == b' '),
            "The third row must start inside the Hebrew paragraph, at a word boundary"
        );
        assert_eq!(
            description.replacen('y', "", 1),
            format!("{first}{}\nok\n", REST.replace("\r\n", "x\r\n")),
            "End and insertion must keep the existing CRLF break intact"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn enter_on_save_saves_once_when_the_form_stays_open() -> anyhow::Result<()> {
    use crate::app::{AccountOperation, Overlay};
    use crate::catalog::BrowseLink;
    use crate::playlist_form::PlaylistFormEvent;
    use std::{cell::Cell, rc::Rc};

    check_cache_window(async |mut ui| {
        let saves = Rc::new(Cell::new(0));
        let counted = saves.clone();
        let _subscription = ui.update(|view, window, cx| {
            let (sender, _commands) = async_channel::unbounded();
            view.account_commands = sender;
            // A failed reconnect keeps the form open after Save.
            view.account_operation = Some(AccountOperation::RefreshFailed { resume: None });
            view.route = Route::Browse(BrowseLink::new("VLonce", "Once"));
            view.page = crate::app::sync::tests::page(0, false);
            view.page.title = "Once".into();
            view.page.editable = true;
            view.page.privacy = Some("PRIVATE".into());
            view.rebuild_rows();
            view.playlist_form(true, Vec::new(), window, cx);
            let Some(Overlay::PlaylistForm { form }) = view.overlay_kind() else {
                panic!("The edit form must open");
            };
            cx.subscribe(form, move |_, _, event, _| {
                if matches!(event, PlaylistFormEvent::Save { .. }) {
                    counted.set(counted.get() + 1);
                }
            })
        });
        ui.frame().await;
        // Title, description, three privacy choices and Cancel come before Save.
        for _ in 0..6 {
            ui.key("tab").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::PlaylistForm { .. })
            ));
        });
        assert_eq!(saves.get(), 1, "Enter on Save must save exactly once");
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_playlist_rename_is_applied_after_the_form_closes() -> anyhow::Result<()> {
    use super::navigation::{confirm, deliver_page, reply, take_page_request};
    use crate::account::{Command, Mutation, Privacy};
    use crate::app::{Query, sync::tests::page};
    use crate::catalog::{BrowseLink, Collection, Item};
    use std::sync::Arc;

    const ID: &str = "VLPLlines";
    const OLD_TITLE: &str = "Line";
    const NEW_TITLE: &str = "Lines";
    const DESCRIPTION: &str = "First line\nSecond line\r\n\nLast line";
    let check_playlist = |view: &Music, title: &str| {
        assert!(matches!(&view.route, Route::Browse(link) if link.id == ID));
        assert_eq!(view.page.title, title, "Playlist title");
        assert_eq!(view.page.description, DESCRIPTION);
        assert_eq!(view.page.privacy.as_deref(), Some("PRIVATE"));
        let [crate::catalog::Row::Track(track)] = view.row_items().collect::<Vec<_>>()[..] else {
            panic!("The playlist must still show one track");
        };
        assert_eq!(track.details.set_video_id.as_deref(), Some("occurrence-0"));
        let [entry] = view.sidebar_playlists.as_slice() else {
            panic!("The guide must still show one playlist");
        };
        assert_eq!((entry.id.as_str(), entry.title.as_str()), (ID, title));
    };

    check_cache_window(async move |mut ui| {
        let (sender, commands) = async_channel::unbounded();
        let (initial, stale_read, guide, stale_guide) = ui.update(|view, _, cx| {
            view.account_commands = sender;
            view.navigate(Route::Browse(BrowseLink::new(ID, OLD_TITLE)), cx);
            let mut initial = page(1, false);
            initial.title = OLD_TITLE.into();
            initial.description = DESCRIPTION.into();
            initial.editable = true;
            initial.privacy = Some("PRIVATE".into());
            reply(view, initial.clone(), cx);
            view.sidebar_playlists = vec![Collection {
                id: ID.into(),
                title: OLD_TITLE.into(),
                subtitle: "1 track".into(),
                thumbnail: None,
                details: Default::default(),
            }];
            view.revalidate_page(cx);
            let stale_read = take_page_request(view);
            let mut guide = page(0, false);
            guide.shelves[0]
                .items
                .push(Item::from(view.sidebar_playlists[0].clone()));
            view.request(Query::SidebarPlaylists, cx);
            let stale_guide = view.catalog_requests.pending.try_recv().unwrap();
            (initial, stale_read, guide, stale_guide)
        });
        ui.frame().await;
        ui.update(|view, window, cx| view.playlist_form(true, Vec::new(), window, cx));
        // Enter in the one-line title saves the form.
        ui.frame().await;
        for keystroke in ["s", "enter"] {
            ui.key(keystroke).await;
        }
        let Ok(Command::Apply { session, mutation }) = commands.try_recv() else {
            panic!("Saving the form must send the edit")
        };
        assert!(
            matches!(&*mutation, Mutation::EditPlaylist { id, title, description, privacy }
            if id == ID && title == NEW_TITLE && description == DESCRIPTION && *privacy == Privacy::Private),
            "Expected the submitted title with the untouched description and privacy"
        );
        ui.update(|view, window, cx| {
            assert!(Arc::ptr_eq(
                &session,
                &view.account.as_ref().unwrap().session
            ));
            assert!(
                view.overlay.is_none(),
                "Saving closes the form before acknowledgement"
            );
            check_playlist(view, OLD_TITLE);
            view.playlist_form(true, Vec::new(), window, cx);
            let Some(crate::app::Overlay::PlaylistForm { form }) = view.overlay_kind() else {
                panic!("Edit playlist opens the form again")
            };
            assert_eq!(
                form.read(cx).title(cx),
                NEW_TITLE,
                "Saving again before the reply must not bring the old title back"
            );
            view.close_overlay(window, cx);
            confirm(view, window, *mutation, cx);
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(
                view.overlay.is_none(),
                "Acknowledgement must leave the form closed"
            );
            check_playlist(view, NEW_TITLE);
            deliver_page(view, stale_read, Ok(initial), cx);
            check_playlist(view, NEW_TITLE);
            deliver_page(view, stale_guide, Ok(guide), cx);
            check_playlist(view, NEW_TITLE);

            view.navigate(Route::Explore, cx);
            // The playlist stays up until Explore arrives, and only then is Back's to return to.
            reply(view, page(0, false), cx);
        });
        ui.key("alt-left").await;
        ui.update(|view, _, _| check_playlist(view, NEW_TITLE));
        assert!(
            matches!(commands.try_recv(), Err(async_channel::TryRecvError::Empty)),
            "The form submits exactly one edit"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn an_edited_playlist_shows_its_new_privacy_and_links() -> anyhow::Result<()> {
    use super::navigation::{deliver_page, take_page_request};
    use crate::account::{Effect, Event, Mutation, Privacy};
    use crate::catalog::{BrowseLink, parse_page};
    use serde_json::json;

    let playlist = |privacy: &str, before: &str, url: &str| {
        parse_page(
            &json!({"contents":[],"header":{"musicEditablePlaylistDetailHeaderRenderer":{
                "editHeader":{"musicPlaylistEditHeaderRenderer":{"privacy":privacy}},
                "header":{"musicResponsiveHeaderRenderer":{
                    "title":{"runs":[{"text":"Mix"}]},
                    "subtitle":{"runs":[{"text":format!("Playlist • {privacy}")}]},
                    "description":{"musicDescriptionShelfRenderer":{"description":{"runs":[
                        {"text":before},
                        {"text":url,"navigationEndpoint":{"urlEndpoint":{"url":url}}}
                    ]}}}
                }}
            }}}),
            "Playlist",
        )
        .unwrap()
    };
    check_cache_window(async move |mut ui| {
        ui.update(|view, window, cx| {
            view.route = Route::Browse(BrowseLink::new("VLPLmix", "Mix"));
            let original = playlist("PRIVATE", "Songs from ", "https://old.example/");
            view.page = original.clone();
            view.rebuild_rows();
            view.revalidate_page(cx);
            let older_read = take_page_request(view);
            let edited = playlist("PUBLIC", "More at ", "https://new.example/");
            view.account_event(
                Event::Applied {
                    session: view.account.as_ref().unwrap().session.clone(),
                    mutation: Box::new(Mutation::EditPlaylist {
                        id: "PLmix".into(),
                        title: "Mix".into(),
                        // YouTube drops the space the form sent first.
                        description: " More at https://new.example/".into(),
                        privacy: Privacy::Public,
                    }),
                    result: Ok(Effect::EditedPlaylist(Box::new(edited))),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            let check = |page: &crate::catalog::Page| {
                let header = page.header.as_ref().unwrap();
                assert_eq!(header.subtitle, "Playlist • PUBLIC");
                let [(range, url)] = &header.description_links[..] else {
                    panic!("expected only the new link");
                };
                assert_eq!(url.as_str(), "https://new.example/");
                assert_eq!(page.description.get(range.clone()), Some(url.as_str()));
            };
            check(&view.page);
            // A read sent before the edit must not bring the old details back.
            deliver_page(view, older_read, Ok(original), cx);
            check(&view.page);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn undo_restores_a_held_delete_in_one_step_and_keeps_taps_separate() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        for (key, after_hold, after_tap) in [("backspace", "ab", "a"), ("delete", "de", "e")] {
            ui.key(crate::input::secondary!("a")).await;
            for ch in ["a", "b", "c", "d", "e"] {
                ui.key(ch).await;
            }
            if key == "delete" {
                ui.key("home").await;
            }
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            let press = |is_held| {
                PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held,
                    prefer_character_input: false,
                })
            };
            ui.dispatch([press(false), press(true), press(true)]);
            if key == "backspace" {
                ui.dispatch([PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke })]);
            } else {
                // Release Delete outside the field, then return without moving the caret.
                ui.update(|music, window, cx| window.focus(&music.focus, cx));
                ui.frame().await;
                ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
            }
            assert_eq!(field(window, ui.cx), after_hold);
            ui.key(key).await;
            assert_eq!(field(window, ui.cx), after_tap);
            ui.key(crate::input::secondary!("z")).await;
            assert_eq!(field(window, ui.cx), after_hold);
            ui.key(crate::input::secondary!("z")).await;
            assert_eq!(field(window, ui.cx), "abcde");
            ui.key(crate::input::secondary!("shift-z")).await;
            assert_eq!(field(window, ui.cx), after_hold);
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn undo_and_redo_step_through_typed_runs_in_the_search_box() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        for keystroke in [
            "l",
            "o",
            "f",
            "i",
            crate::input::secondary!("a"),
            "j",
            "a",
            "z",
            "z",
        ] {
            ui.key(keystroke).await;
        }
        assert_eq!(field(window, ui.cx), "jazz");
        // Replacing the selection and the typing after it undo together.
        ui.key(crate::input::secondary!("z")).await;
        assert_eq!(field(window, ui.cx), "lofi");
        ui.key(crate::input::secondary!("z")).await;
        assert_eq!(field(window, ui.cx), "");
        ui.key(crate::input::secondary!("z")).await;
        assert_eq!(field(window, ui.cx), "");
        // Deleting back from the start removes nothing, so there is still a step to redo.
        ui.key(crate::input::secondary!("backspace")).await;
        ui.key(crate::input::secondary!("shift-z")).await;
        assert_eq!(field(window, ui.cx), "lofi");
        ui.key(crate::input::secondary!("shift-z")).await;
        assert_eq!(field(window, ui.cx), "jazz");
        // Undo brings back the selection too, so typing replaces "lofi", and that
        // new edit drops the step Redo would bring back.
        ui.key(crate::input::secondary!("z")).await;
        ui.key("s").await;
        ui.key(crate::input::secondary!("shift-z")).await;
        assert_eq!(field(window, ui.cx), "s");
        assert!(search_focused(window, ui.cx));
        ui.key("backspace").await;
        assert_eq!(field(window, ui.cx), "");
        ui.key(crate::input::secondary!("z")).await;
        ui.key("o").await;
        assert_eq!(field(window, ui.cx), "so");
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn undo_restores_the_latest_selection_and_its_direction() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        for _ in 0..2 {
            ui.key(crate::input::secondary!("a")).await;
            for key in ["r", "i", "v", "e", "r"] {
                ui.key(key).await;
            }
        }
        for key in ["left", "left", "shift-left", "x"] {
            ui.key(key).await;
        }
        assert_eq!(field(ui.window, ui.cx), "rixer");
        ui.key(crate::input::secondary!("z")).await;
        // Undo selects the v from right to left. Extend it to include the i.
        ui.key("shift-left").await;
        ui.key("q").await;
        assert_eq!(field(ui.window, ui.cx), "rqer");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn letter_shortcuts_work_outside_search_and_type_inside_it() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let repeat = |cx: &mut AsyncApp| window.update(cx, |music, _, _| music.library.repeat);
        ui.update(|music, window, cx| window.focus(&music.focus, cx));
        assert_eq!(repeat(ui.cx).unwrap(), Repeat::Off);
        ui.key("r").await;
        assert_eq!(repeat(ui.cx).unwrap(), Repeat::All);
        ui.key("r").await;
        assert_eq!(repeat(ui.cx).unwrap(), Repeat::One);

        ui.update(|music, window, cx| window.focus(&music.search.focus_handle(cx), cx));
        ui.key("r").await;
        ui.key("enter").await;
        assert_eq!(searched(window, ui.cx), "r");
        assert_eq!(repeat(ui.cx).unwrap(), Repeat::One);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn enter_searches_the_typed_text_unless_a_suggestion_was_chosen_with_the_keyboard()
-> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        type_with_suggestions(window, ui.cx).await;
        // At 1280px the 480px box starts at 340px and its first suggestion row is centered 83px down.
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position: point(px(580.), px(83.)),
                        pressed_button: None,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        ui.key("enter").await;
        assert_eq!(
            searched(window, ui.cx),
            "typed query",
            "A suggestion under the pointer must not replace the typed text"
        );

        type_with_suggestions(window, ui.cx).await;
        ui.key("down").await;
        ui.key("down").await;
        ui.key("enter").await;
        assert_eq!(searched(window, ui.cx), "second suggestion");
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic suggestions only"]
fn a_reply_keeps_the_controls_of_the_suggestion_under_the_pointer() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        type_with_suggestions(ui.window, ui.cx).await;
        let pointed = |ui: &mut super::NativeWindow<'_>| {
            ui.update(|music, _, cx| match music.search.read(cx).pointed() {
                Some(Suggestion::Query { query, .. }) => Some(query.clone()),
                _ => None,
            })
        };
        ui.hover(point(px(450.), px(80.))).await;
        let first = pointed(&mut ui);
        assert_eq!(first.as_deref(), Some("first suggestion"));

        for (reply, under_pointer) in [
            (["first suggestion", "another"], "first suggestion"),
            (["a better match", "first suggestion"], "a better match"),
        ] {
            ui.update(|music, _, cx| {
                music
                    .search
                    .update(cx, |search, cx| search.show_suggestions(&reply, cx));
            });
            ui.frame().await;
            ui.frame().await;
            assert_eq!(pointed(&mut ui).as_deref(), Some(under_pointer));
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn an_unchanged_reply_keeps_the_suggestion_selected_before_enter() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let requests = ui.update(|music, window, cx| {
            music.account = None;
            music.clear_account_state(cx);
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("rad".into(), cx);
                search.show_suggestions(&["radiohead"], cx);
                search.intercept_requests()
            })
        });
        ui.frame().await;
        ui.key("i").await;
        let request = requests().unwrap();
        assert_eq!(request.0, "radi");
        ui.key("down").await;
        assert_eq!(field(window, ui.cx), "radiohead");
        ui.update(|music, window, cx| {
            music.search.update(cx, |search, cx| {
                search.repeat_suggestions(request, window, cx)
            });
        });
        ui.frame().await;
        assert_eq!(field(window, ui.cx), "radiohead");
        ui.key("enter").await;
        assert_eq!(searched(window, ui.cx), "radiohead");
        assert!(ui.update(|music, window, _| music.focus.is_focused(window)));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_reply_or_leaving_the_field_keeps_text_an_ime_is_composing() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let requests = ui.update(|music, window, cx| {
            music.account = None;
            music.clear_account_state(cx);
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("か".into(), cx);
                search.show_suggestions(&["かき"], cx);
                search.intercept_requests()
            })
        });
        ui.frame().await;
        ui.key("a").await;
        let request = requests().unwrap();
        ui.update(|music, window, cx| {
            music.search.update(cx, |search, cx| {
                search.compose("き", window, cx);
                search.repeat_suggestions(request, window, cx);
            });
        });
        ui.frame().await;
        assert_eq!(
            field(window, ui.cx),
            "かaき",
            "A suggestion reply must not erase the text being composed"
        );

        ui.update(|music, window, cx| {
            music
                .search
                .update(cx, |search, cx| search.compose("く", window, cx));
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        assert_eq!(field(window, ui.cx), "かaく", "Leaving the field keeps it");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn cancelling_composition_over_a_selected_query_clears_its_suggestions() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        type_with_suggestions(window, ui.cx).await;
        let requests = ui.update(|music, _, cx| {
            music
                .search
                .update(cx, |search, _| search.intercept_requests())
        });
        ui.key(crate::input::secondary!("a")).await;
        for text in ["き", ""] {
            ui.update(|music, window, cx| {
                music
                    .search
                    .update(cx, |search, cx| search.compose(text, window, cx));
            });
            ui.frame().await;
        }
        assert_eq!(field(window, ui.cx), "");
        assert_eq!(requests().unwrap().0, "", "Ask for recent searches");
        ui.key("down").await;
        assert_eq!(
            field(window, ui.cx),
            "",
            "Down restored the old query's suggestion"
        );
        ui.key(crate::input::secondary!("z")).await;
        assert_eq!(field(window, ui.cx), "typed query");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn arrows_preview_suggestions_and_escape_closes_in_one_press() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        type_with_suggestions(window, ui.cx).await;
        // The web cycles through the rows and the typed text, previewing each row's query.
        for (pressed, shown) in [
            ("down", "first suggestion"),
            ("down", "second suggestion"),
            ("down", "typed query"),
            ("up", "second suggestion"),
            ("up", "first suggestion"),
            ("up", "typed query"),
            ("down", "first suggestion"),
        ] {
            ui.key(pressed).await;
            assert_eq!(field(window, ui.cx), shown, "after {pressed}");
        }

        ui.key("escape").await;
        assert_eq!(field(window, ui.cx), "typed query");
        assert!(
            !search_focused(window, ui.cx),
            "One Escape must leave the field"
        );

        // Clicking back into the field reopens the same suggestions. At 1280px the box spans
        // 340-820px and its first suggestion row is centered 83px down.
        mouse(window, ui.cx, 580., 32., true);
        mouse(window, ui.cx, 580., 32., false);
        ui.frame().await;
        assert!(search_focused(window, ui.cx));
        mouse(window, ui.cx, 580., 83., true);
        ui.frame().await;
        assert!(
            searched(window, ui.cx).is_empty(),
            "A suggestion must open on release, not on press"
        );
        mouse(window, ui.cx, 580., 83., false);
        ui.frame().await;
        assert_eq!(searched(window, ui.cx), "first suggestion");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn typing_requests_at_once_then_throttles_to_the_newest_text() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let requests = ui.update(|music, window, cx| {
            window.focus(&music.search.focus_handle(cx), cx);
            music
                .search
                .update(cx, |search, _| search.intercept_requests())
        });
        ui.frame().await;
        // Each key is its own event, without waiting for a frame in between.
        let typed = |cx: &mut AsyncApp, keys: &[&'static str]| {
            for key in keys {
                cx.update_window(window.into(), |_, window, cx| {
                    window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                })
                .unwrap();
            }
        };
        let interval = Duration::from_millis(100);
        let start = Instant::now();
        typed(ui.cx, &["l", "o", "f", "i"]);
        let first = requests().map(|(query, _)| query);
        assert_eq!(
            first.as_deref(),
            Some("l"),
            "The first keystroke must be requested without a pause"
        );
        let latest = loop {
            if let Some((query, _)) = requests() {
                break query;
            }
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "Missing trailing request"
            );
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(5))
                .await;
        };
        assert_eq!(latest, "lofi");
        assert!(
            start.elapsed() >= interval,
            "The next request went out too early"
        );

        // The throttle starts when the request leaves, even on a busy event loop.
        ui.cx.background_executor().timer(interval * 2).await;
        assert!(
            requests().is_none(),
            "Only the latest query should follow the first"
        );

        // Escape cancels the waiting query, leaving the immediate request intact.
        typed(ui.cx, &["x", "y", "escape"]);
        assert_eq!(requests().map(|(query, _)| query).as_deref(), Some("lofix"));
        ui.cx.background_executor().timer(interval * 2).await;
        assert!(requests().is_none(), "Sent another request after Escape");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn song_suggestion_actions_never_open_sign_in_for_a_guest() -> anyhow::Result<()> {
    use crate::app::Overlay;
    use crate::catalog::{Item, Track};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let track: Track = serde_json::from_value(
            serde_json::json!({"id":"song","title":"Song","artist":"Synthetic"}),
        )
        .unwrap();
        ui.update(|music, window, cx| {
            music.account = None;
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("song".into(), cx);
                search.show_items(vec![Item::from(track)], cx);
            });
        });
        ui.frame().await;
        // At 1280px the only row spans 59-115px, and its actions end 12px inside the 820px edge,
        // where the web puts Like at 682, Dislike at 720 and the menu at 772.
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position: point(px(580.), px(87.)),
                        pressed_button: None,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        let click = async |cx: &mut AsyncApp, x: f32| {
            mouse(window, cx, x, 87., true);
            mouse(window, cx, x, 87., false);
            wait_for_presented_frame(window, cx).await;
        };

        click(ui.cx, 699.).await;
        ui.update(|music, _, _| {
            assert!(music.library.liked.iter().any(|liked| liked.id == "song"));
            assert!(music.overlay.is_none());
        });

        click(ui.cx, 737.).await;
        ui.update(|music, _, _| {
            assert_eq!(music.notice.as_deref(), Some("Sign in to dislike songs"));
            assert!(music.overlay.is_none() && music.account_operation.is_none());
        });
        assert!(
            searched(window, ui.cx).is_empty(),
            "An action must not open the row"
        );

        click(ui.cx, 789.).await;
        ui.update(|music, _, _| {
            assert!(matches!(music.overlay_kind(), Some(Overlay::Track { .. })));
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn focusing_the_empty_field_shows_only_an_accounts_recent_searches() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let dropdown = |cx: &mut AsyncApp| {
            window
                .update(cx, |music, window, cx| {
                    music.search.read(cx).dropdown_open(window, cx)
                })
                .unwrap()
        };
        let requests = ui.update(|music, window, cx| {
            window.focus(&music.focus, cx);
            music
                .search
                .update(cx, |search, _| search.intercept_requests())
        });
        ui.key("/").await;
        assert!(search_focused(window, ui.cx));
        let (query, session) =
            requests().expect("An account must be asked for its recent searches");
        assert_eq!(query, "");
        assert!(session.is_some());
        assert!(
            !dropdown(ui.cx),
            "The box must wait for the recent searches to arrive"
        );
        ui.update(|music, _, cx| {
            music.search.update(cx, |search, cx| {
                search.show_suggestions(&["recent search"], cx)
            });
        });
        ui.frame().await;
        assert!(dropdown(ui.cx), "Recent searches must open the box");

        ui.update(|music, window, cx| {
            music.account = None;
            music.clear_account_state(cx);
            window.focus(&music.focus, cx);
        });
        ui.key("/").await;
        assert!(search_focused(window, ui.cx));
        assert!(
            requests().is_none(),
            "A guest has no recent searches to ask for"
        );
        assert!(
            dropdown(ui.cx),
            "The empty guest field should still open the suggestions tray"
        );
        ui.key("escape").await;
        assert!(!dropdown(ui.cx), "Escape must close the empty tray");
        type_with_suggestions(window, ui.cx).await;
        assert!(dropdown(ui.cx), "Suggestions must still open the dropdown");
        ui.key("tab").await;
        ui.key("enter").await;
        assert_eq!(field(window, ui.cx), "");
        assert!(dropdown(ui.cx), "Clear must return to the empty tray");
        assert!(
            requests().is_none(),
            "Clearing must not request guest history"
        );

        type_with_suggestions(window, ui.cx).await;
        ui.key(crate::input::secondary!("a")).await;
        ui.key("r").await;
        ui.key("down").await;
        assert_eq!(field(window, ui.cx), "first suggestion");
        ui.update(|music, window, cx| {
            music.search.update(cx, |search, cx| {
                search.fail_suggestions(None, anyhow::anyhow!("dns error"), window, cx);
            });
        });
        ui.frame().await;
        assert_eq!(field(window, ui.cx), "r");
        assert!(
            !dropdown(ui.cx),
            "A failed query must clear older suggestions"
        );
        ui.key("down").await;
        ui.key("enter").await;
        assert_eq!(searched(window, ui.cx), "r");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn tab_reaches_the_search_button_then_the_field_after_the_logo() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| window.focus(&music.focus, cx));
        ui.frame().await;
        // The guide button, the logo, the search button, then the field, as on the web.
        for _ in 0..3 {
            ui.key("tab").await;
        }
        assert!(
            !search_focused(window, ui.cx),
            "the search button comes first"
        );
        ui.key("tab").await;
        assert!(search_focused(window, ui.cx));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn tab_reaches_the_clear_button() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        type_with_suggestions(window, ui.cx).await;
        ui.key("tab").await;
        assert!(!search_focused(window, ui.cx));
        assert_eq!(field(window, ui.cx), "typed query");
        ui.key("enter").await;
        assert_eq!(field(window, ui.cx), "");
        assert!(
            search_focused(window, ui.cx),
            "Clearing must return to the field"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn typing_continues_in_search_when_the_window_narrows() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        open_search(window, ui.cx).await;
        ui.key("a").await;
        ui.key("shift-left").await;
        ui.update(|_, window, _| window.resize(size(px(640.), px(600.))));
        ui.frame().await;
        ui.key("j").await;
        assert_eq!(field(window, ui.cx), "j");
        ui.update(|_, window, _| window.resize(size(px(1280.), px(600.))));
        ui.frame().await;
        ui.key("a").await;
        assert_eq!(field(window, ui.cx), "ja");
        assert!(search_focused(window, ui.cx));
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn shift_tab_keeps_the_narrow_search_back_button_mounted() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|_, window, _| window.resize(size(px(850.), px(600.))));
        ui.frame().await;
        open_search(ui.window, ui.cx).await;
        ui.key("shift-tab").await;
        ui.update(|music, window, cx| {
            assert!(music.search_open);
            assert!(music.search.read(cx).has_focus(window, cx));
            assert!(!music.search.focus_handle(cx).is_focused(window));
        });
        ui.key("enter").await;
        ui.update(|music, _, _| assert!(!music.search_open, "Back must still respond"));

        open_search(ui.window, ui.cx).await;
        ui.key("shift-tab").await;
        ui.key("shift-tab").await;
        ui.update(|music, window, cx| {
            assert!(!music.search.read(cx).has_focus(window, cx));
            assert!(!music.search_open, "Leaving Back must fold search");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn escape_or_tabbing_out_folds_the_narrow_search_field() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let open = |cx: &mut AsyncApp| window.update(cx, |music, _, _| music.search_open).unwrap();
        ui.update(|_, window, _| window.resize(size(px(850.), px(600.))));
        ui.frame().await;

        open_search(window, ui.cx).await;
        assert!(open(ui.cx));
        ui.key("escape").await;
        assert!(!open(ui.cx), "Escape must fold the field into its button");

        open_search(window, ui.cx).await;
        type_with_suggestions(window, ui.cx).await;
        ui.key("tab").await;
        assert!(open(ui.cx), "The clear button is part of the field");
        ui.key("tab").await;
        assert!(!open(ui.cx), "Leaving the clear button must fold the field");

        open_search(window, ui.cx).await;
        type_with_suggestions(window, ui.cx).await;
        ui.key("tab").await;
        assert!(open(ui.cx));
        ui.key("escape").await;
        assert!(
            !open(ui.cx),
            "Escape on the clear button must fold the narrow field"
        );

        open_search(window, ui.cx).await;
        type_with_suggestions(window, ui.cx).await;
        ui.key("tab").await;
        assert!(open(ui.cx));
        mouse(window, ui.cx, 740., 300., true);
        mouse(window, ui.cx, 740., 300., false);
        ui.frame().await;
        assert!(
            !open(ui.cx),
            "Clicking outside while the clear button is focused must fold the field"
        );
    })
}

#[test]
#[ignore = "requires X11, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn search_suggestions_fit_the_narrow_field() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.sidebar_collapsed = false;
            window.resize(size(px(850.), px(560.)));
            cx.notify();
        });
        ui.frame().await;
        // A narrow window shows the field once its search button opens it.
        open_search(window, ui.cx).await;
        type_with_suggestions(window, ui.cx).await;

        let click = |cx: &mut AsyncApp, x: f32| {
            mouse(window, cx, x, 83., true);
            mouse(window, cx, x, 83., false);
        };
        ui.update(|_, window, _| capture(window, "narrow-search-suggestions"));

        // This point is under the account controls, past the signed-in search field.
        click(ui.cx, 740.);
        ui.frame().await;
        assert!(
            searched(window, ui.cx).is_empty(),
            "Clicking outside must not select a suggestion"
        );

        // Clicking outside folds the field, but only once the window has focus, which
        // a test window never takes. Open it again as a user would.
        open_search(window, ui.cx).await;
        type_with_suggestions(window, ui.cx).await;
        click(ui.cx, 400.);
        ui.frame().await;
        assert_eq!(searched(window, ui.cx), "first suggestion");
    })
}

#[test]
#[ignore = "requires X11, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn last_search_suggestion_is_clickable_in_a_short_window() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.sidebar_collapsed = false;
            window.resize(size(px(850.), px(800.)));
            cx.notify();
        });
        ui.frame().await;
        let suggestions = (1..=12)
            .map(|i| format!("suggestion {i}"))
            .collect::<Vec<_>>();
        let suggestions = suggestions.iter().map(String::as_str).collect::<Vec<_>>();
        for by_keyboard in [true, false] {
            // Each pass opens the field again, since leaving for a result folds it.
            open_search(window, ui.cx).await;
            ui.update(|music, _, cx| {
                music.search.update(cx, |search, cx| {
                    search.set_query("typed query".into(), cx);
                    search.show_suggestions(&suggestions, cx);
                });
            });
            ui.frame().await;

            if by_keyboard {
                ui.key("up").await;
                ui.update(|_, window, _| window.resize(size(px(850.), px(560.))));
                ui.frame().await;
            } else {
                ui.cx
                    .update_window(window.into(), |_, window, cx| {
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position: point(px(400.), px(200.)),
                                delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
                                modifiers: Default::default(),
                                touch_phase: TouchPhase::Moved,
                                source: gpui::ScrollSource::Pointer,
                            }),
                            cx,
                        );
                    })
                    .unwrap();
                ui.frame().await;
            }

            let tail = ui
                .cx
                .update_window(window.into(), |_, window, _| {
                    if by_keyboard {
                        capture(window, "compact-suggestion-tail");
                    }
                    f32::from(window.viewport_size().height) - 28.
                })
                .unwrap();
            mouse(window, ui.cx, 400., tail, true);
            mouse(window, ui.cx, 400., tail, false);
            ui.frame().await;
            assert_eq!(searched(window, ui.cx), "suggestion 12");
            // Use a distinct route so the next click cannot pass by keeping this result.
            ui.update(|music, _, cx| music.navigate(Route::Home, cx));
            ui.frame().await;
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn denied_autocomplete_retries_the_focused_query_after_renewal() -> anyhow::Result<()> {
    use crate::account::{Command, Event};
    use crate::player::{Player, PlayerOptions};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    check_cache_window(async |mut ui| {
        let next = super::account::session("autocomplete-renewed");
        let (sender, commands) = async_channel::bounded(2);
        let (old, requests) = ui.update(|view, window, cx| {
            let old = view.account.as_ref().unwrap().session.clone();
            *view.session.write().unwrap() = Some(old.clone());
            view.account_commands = sender;
            view.player = Some(
                Player::new(PlayerOptions {
                    audio_output: Some("null".into()),
                    volume: 0.,
                    ..Default::default()
                })
                .unwrap(),
            );
            window.focus(&view.search.focus_handle(cx), cx);
            let requests = view.search.update(cx, |search, cx| {
                search.set_query("unfinished quer".into(), cx);
                search.intercept_requests()
            });
            (old, requests)
        });
        ui.key("y").await;
        let deadline = Instant::now() + Duration::from_secs(5);
        let (query, session) = loop {
            if let Some(request) = requests() {
                break request;
            }
            assert!(Instant::now() < deadline, "Typing must request suggestions");
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(15))
                .await;
        };
        assert_eq!(query, "unfinished query");
        assert!(Arc::ptr_eq(&session.unwrap(), &old));
        ui.update(|view, window, cx| {
            view.search.update(cx, |search, cx| {
                let unrelated = super::account::session("stale-suggestion");
                search.fail_suggestions(Some(unrelated), RejectedSession, window, cx);
                search.fail_suggestions(Some(old), RejectedSession, window, cx);
            });
        });
        ui.frame().await;
        let Command::Refresh {
            operation,
            expected,
        } = commands
            .try_recv()
            .expect("Autocomplete must request a reconnect")
        else {
            panic!("Expected an account refresh");
        };
        ui.key("x").await;
        ui.update(|view, window, cx| {
            assert!(Arc::ptr_eq(
                &expected,
                &view.account.as_ref().unwrap().session
            ));
            view.account_event(
                Event::Connected {
                    operation,
                    result: Ok(Some(super::account::connection(next.clone()))),
                    save_session: false,
                },
                Some(window),
                cx,
            );
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let query = loop {
            if let Some((query, session)) = requests() {
                let session = session.expect("Autocomplete must remain authenticated");
                if Arc::ptr_eq(&session, &next) {
                    break query;
                }
                assert!(Arc::ptr_eq(&session, &expected));
            }
            assert!(
                Instant::now() < deadline,
                "Reconnection must reissue the focused query"
            );
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(15))
                .await;
        };
        assert_eq!(query, "unfinished queryx");
        assert!(
            commands.is_empty(),
            "Reconnection must issue one refresh and no mutations"
        );
        ui.update(|view, window, cx| {
            assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &next));
            view.search.update(cx, |search, cx| {
                search.fail_suggestions(Some(expected), RejectedSession, window, cx)
            });
        });
        ui.frame().await;
        assert!(
            commands.is_empty(),
            "A stale rejection must not trigger another renewal"
        );
        let recent = super::account::session("recent-searches-renewed");
        ui.update(|view, window, cx| {
            view.search.update(cx, |search, cx| {
                search.set_query(String::new(), cx);
                search.activate(window, cx);
                search.renew_session(Some(&next), recent.clone(), Some(window), cx);
            });
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((query, session)) = requests()
                && Arc::ptr_eq(&session.unwrap(), &recent)
            {
                assert_eq!(query, "");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "An empty box must ask again for the account's recent searches"
            );
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(15))
                .await;
        }
        ui.update(|view, window, cx| {
            window.focus(&view.focus, cx);
            let later = super::account::session("autocomplete-background-renewal");
            view.search.update(cx, |search, cx| {
                search.renew_session(Some(&recent), later, Some(window), cx);
            });
        });
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(300))
            .await;
        assert!(
            requests().is_none(),
            "A blurred query must not be sent again"
        );
    })
}

#[test]
#[ignore = "requires an isolated desktop; synthetic account and intercepted catalog reads"]
fn back_to_search_after_deleting_the_featured_playlist() -> anyhow::Result<()> {
    use super::navigation::{confirm, reply};
    use crate::account::{Command, Mutation};
    use crate::app::{ListRow, Search};
    use crate::catalog::parse_page;
    use crate::search::SearchScope;
    use serde_json::json;

    check_cache_window(async |mut ui| {
        for card_first in [true, false] {
            ui.update(|music, window, cx| {
                // Each row order uses its own playlist because deletion survives later reads.
                let id = if card_first {
                    "PLdeleteFirst"
                } else {
                    "PLdeleteLast"
                };
                let browse_id = format!("VL{id}");
                let mut results = crate::app::sync::tests::page(1, false);
                let mut card = parse_page(
                    &json!({"contents": [{"musicCardShelfRenderer": {
                        "title": {"runs": [{"text": "My playlist", "navigationEndpoint": {
                            "browseEndpoint": {"browseId": browse_id}
                        }}]},
                        "subtitle": {"simpleText": "Playlist"}
                    }}]}),
                    "Search",
                )
                .unwrap();
                results
                    .shelves
                    .insert(usize::from(!card_first), card.shelves.remove(0));
                // The prior Back visit can have an outstanding revalidation.
                music.catalog_requests = crate::app::CatalogRequests::new();
                music.navigate(
                    Route::Search(Search::new(
                        format!("playlist {card_first}"),
                        SearchScope::Catalog,
                    )),
                    cx,
                );
                reply(music, results, cx);
                music.play_item(usize::from(!card_first), cx);
                reply(music, crate::app::sync::tests::page(1, false), cx);
                assert!(matches!(&music.route, Route::Browse(link) if link.id == browse_id));

                let (sender, commands) = async_channel::bounded(1);
                music.account_commands = sender;
                assert!(music.mutate(Mutation::DeletePlaylist { id: id.into() }, cx));
                let Command::Apply { mutation, .. } = commands.try_recv().unwrap() else {
                    panic!("Expected playlist deletion");
                };
                confirm(music, window, *mutation, cx);
                // The playlist stays up until Library arrives.
                reply(music, crate::app::sync::tests::page(0, false), cx);
                // Deleting sends us to Library. Back skips the playlist, which is gone.
                music.go_back(cx);
                assert!(matches!(music.route, Route::Search(_)));
            });
            ui.frame().await;
            ui.update(|music, _, _| {
                assert!(matches!(
                    music.list_rows[..],
                    [ListRow::Heading(_), ListRow::Item(0)]
                ));
                assert_eq!(music.row_at(0).title(), "Song 1");
            });
        }
    })
}

/// As on the web, an album's picture plays it in the top result and in a row. The top result
/// opens only from its title, while a row opens from anywhere else on it.
#[test]
#[ignore = "requires an isolated desktop; synthetic shelves only"]
fn an_albums_picture_plays_it_and_its_title_opens_it() -> anyhow::Result<()> {
    use crate::app::{ListRow, PlaybackJobs};
    use crate::catalog::{Collection, CollectionDetails, Item, PlaylistTarget, ShelfLayout};
    use std::sync::Arc;

    check_cache_window(async |mut ui| {
        let search = Route::Search(Search::new("albums", SearchScope::Catalog));
        let (jobs, pending) = async_channel::unbounded();
        let open = async |ui: &mut super::NativeWindow<'_>, featured: bool, x: f32| {
            ui.update(|music, window, cx| {
                window.resize(size(px(1280.), px(800.)));
                music.account = None;
                music.route = search.clone();
                music.page = crate::app::sync::tests::page(0, false);
                let shelf = &mut music.page.shelves[0];
                shelf.title = String::new();
                shelf.layout = if featured {
                    ShelfLayout::Featured
                } else {
                    ShelfLayout::Songs
                };
                shelf.items.push(Item::from(Collection {
                    id: "MPREb_album".into(),
                    title: "Album".into(),
                    subtitle: "Album".into(),
                    thumbnail: None,
                    details: CollectionDetails {
                        play: PlaylistTarget::from_navigation(&serde_json::json!({
                            "watchPlaylistEndpoint": {"playlistId": "OLAKalbum"}
                        }))
                        .map(Arc::new),
                        ..Default::default()
                    },
                }));
                music.rebuild_rows();
                music.playback_jobs = PlaybackJobs::capture(jobs.clone(), pending.clone());
                cx.notify();
            });
            ui.frame().await;
            let target = ui.update(|music, window, _| {
                let row = music
                    .list_rows
                    .iter()
                    .position(|row| matches!(row, ListRow::Item(_) | ListRow::Featured { .. }))
                    .unwrap();
                let bounds = music.detail_list.state.bounds_for_item(row + 1).unwrap();
                let column = music.page_layout(window).search_width();
                let left = bounds.left() + (bounds.size.width - px(column)) / 2.;
                let y = if featured { 66. } else { 28. };
                point(left + px(x), bounds.top() + px(y))
            });
            ui.click(target, MouseButton::Left);
            ui.frame().await;
            let opened = ui.update(|music, _, _| destination(music) != &search);
            (pending.try_recv().is_ok(), opened)
        };
        assert_eq!(open(&mut ui, true, 66.).await, (true, false), "top picture");
        assert_eq!(open(&mut ui, true, 400.).await, (false, false), "top blank");
        assert_eq!(
            open(&mut ui, false, 36.).await,
            (true, false),
            "row picture"
        );
        assert_eq!(open(&mut ui, false, 400.).await, (false, true), "row blank");
    })
}

#[test]
#[ignore = "requires an isolated desktop; synthetic shelves only"]
fn search_cards_and_following_rows_stay_in_their_own_shelves() -> anyhow::Result<()> {
    use crate::app::{ListRow, Search};
    use crate::catalog::ShelfLayout;
    use crate::search::SearchScope;

    check_cache_window(async |mut ui| {
        ui.update(|music, _, _| {
            music.route = Route::Search(Search::new("cards", SearchScope::Catalog));
            let songs = crate::app::sync::tests::page(5, false).shelves.remove(0);
            // Each digit chooses Songs or Featured and a length from zero through five.
            for case in 0..12usize.pow(3) {
                let mut digits = case;
                let mut shelves = Vec::new();
                let mut expected = Vec::new();
                for shelf in 0..3 {
                    let shape = digits % 12;
                    digits /= 12;
                    let mut section = songs.clone();
                    section.title = format!("Shelf {shelf}");
                    section.items.truncate(shape % 6);
                    // Keep IDs repeated across shelves, but distinguish each occurrence.
                    for item in &mut section.items {
                        let track = item.track_mut().expect("Expected song");
                        track.title = format!("{shelf}/{}", track.title);
                    }
                    let mut titles = section.items.iter().map(|item| item.title().to_owned());
                    if shape < 6 {
                        expected.push(vec![section.title.clone()]);
                    } else {
                        section.layout = ShelfLayout::Featured;
                        let card: Vec<_> = titles.by_ref().take(4).collect();
                        if !card.is_empty() {
                            expected.push([vec![section.title.clone()], card].concat());
                        }
                    }
                    expected.extend(titles.map(|title| vec![title]));
                    shelves.push(section);
                }

                // Exercise both rebuild and continuation, including repeated or empty shelves.
                for split in 0..=shelves.len() {
                    music.page.shelves = shelves[..split].to_vec();
                    music.rebuild_rows();
                    music.page.shelves.extend_from_slice(&shelves[split..]);
                    music.append_rows(split);
                    let actual: Vec<Vec<_>> = music
                        .list_rows
                        .iter()
                        .map(|row| match *row {
                            ListRow::Heading(shelf) => vec![shelves[shelf].title.as_str()],
                            ListRow::Item(index) => vec![music.row_at(index).title()],
                            ListRow::Featured { shelf, first } => {
                                let section = &shelves[shelf];
                                let end = first + section.items.len().min(4);
                                std::iter::once(section.title.as_str())
                                    .chain((first..end).map(|row| music.row_at(row).title()))
                                    .collect()
                            }
                            _ => panic!("Unexpected search row"),
                        })
                        .collect();
                    assert_eq!(actual, expected, "case {case}, split {split}");
                }
            }
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn removing_a_recent_search_hides_it_at_once_and_restores_it_if_youtube_refuses()
-> anyhow::Result<()> {
    use crate::account::{Command, Effect, Event, Mutation};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let (commands, sent) = async_channel::unbounded();
        let shown = |cx: &mut AsyncApp| {
            window
                .update(cx, |music, _, cx| {
                    music
                        .search
                        .read(cx)
                        .shown_queries()
                        .into_iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap()
        };
        ui.update(|music, window, cx| {
            music.account_commands = commands;
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.show_history(
                    &[
                        ("first recent", "remove-first"),
                        ("second recent", "remove-second"),
                    ],
                    cx,
                )
            });
        });
        ui.frame().await;
        // At 1280px the 480px box ends at 820px; each row's X is centered 30px inside it,
        // and the rows are 48px tall from 59px down.
        let remove = async |cx: &mut AsyncApp, row: f32| {
            let y = 83. + 48. * row;
            mouse(window, cx, 790., y, true);
            mouse(window, cx, 790., y, false);
            wait_for_presented_frame(window, cx).await;
        };
        let reply = |cx: &mut AsyncApp, token: &str, result: Result<Effect, String>| {
            let Ok(Command::Apply { session, mutation }) = sent.try_recv() else {
                panic!("The X must send the removal to the account");
            };
            assert!(matches!(
                &*mutation,
                Mutation::RemoveSearchHistory { token: sent } if sent == token
            ));
            window
                .update(cx, |music, window, cx| {
                    music.account_event(
                        Event::Applied {
                            session,
                            mutation,
                            result,
                            session_rejected: false,
                        },
                        Some(window),
                        cx,
                    )
                })
                .unwrap();
        };

        let replace = |cx: &mut AsyncApp, entries: &'static [(&str, &str)]| {
            window
                .update(cx, |music, _, cx| {
                    music
                        .search
                        .update(cx, |search, cx| search.show_history(entries, cx));
                })
                .unwrap();
        };
        let updated = &[
            ("second recent", "second-new"),
            ("first recent", "first-new"),
        ][..];
        remove(ui.cx, 1.).await;
        assert_eq!(shown(ui.cx), ["first recent"], "The row leaves at once");
        assert!(
            search_focused(window, ui.cx),
            "The X leaves the search open"
        );
        replace(ui.cx, updated);
        ui.frame().await;
        assert_eq!(
            shown(ui.cx),
            ["first recent"],
            "A refresh cannot undo a pending removal"
        );
        reply(
            ui.cx,
            "remove-second",
            Err("YouTube rejected the change".into()),
        );
        ui.frame().await;
        assert_eq!(shown(ui.cx), ["second recent", "first recent"]);
        ui.update(|music, _, _| {
            assert_eq!(
                music.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("Couldn't remove from search history")
            );
            assert!(music.error.is_none(), "A toast replaces the page error");
        });

        remove(ui.cx, 0.).await;
        reply(ui.cx, "second-new", Ok(Effect::Changed));
        // A refresh requested before confirmation can finish after it.
        replace(ui.cx, updated);
        ui.frame().await;
        assert_eq!(
            shown(ui.cx),
            ["first recent"],
            "A confirmed removal stays removed"
        );

        // The user can search for the same thing again after removing it.
        let requests = ui.update(|music, _, cx| {
            music
                .search
                .update(cx, |search, _| search.intercept_requests())
        });
        ui.key("escape").await;
        ui.key("/").await;
        assert!(requests().is_some_and(|(query, _)| query.is_empty()));
        replace(ui.cx, updated);
        assert_eq!(shown(ui.cx), ["second recent", "first recent"]);

        replace(ui.cx, &[("Alpha", "a"), ("Beta", "b"), ("Gamma", "c")]);
        ui.frame().await;
        remove(ui.cx, 0.).await;
        remove(ui.cx, 0.).await;
        reply(ui.cx, "a", Err("Rejected".into()));
        reply(ui.cx, "b", Err("Rejected".into()));
        ui.frame().await;
        assert_eq!(
            shown(ui.cx),
            ["Alpha", "Beta", "Gamma"],
            "Two rejected removals keep their original order"
        );

        // New rows can arrive while the X is held down. Its release must not remove another
        // search, or one that is no longer there.
        let newer = &[("newer", "remove-newer"), ("older", "remove-older")][..];
        for (arrived, painted) in [(newer, false), (newer, true), (&[], false)] {
            replace(ui.cx, &[("held", "remove-held")]);
            ui.frame().await;
            mouse(window, ui.cx, 790., 83., true);
            replace(ui.cx, arrived);
            if painted {
                ui.frame().await;
            }
            mouse(window, ui.cx, 790., 83., false);
            ui.frame().await;
            assert_eq!(shown(ui.cx).len(), arrived.len(), "Every new row stays");
            assert!(sent.try_recv().is_err(), "Nothing is removed");
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn an_explicit_suggestion_shows_its_explicit_badge() -> anyhow::Result<()> {
    use crate::catalog::{Item, Track};

    check_cache_window(async |mut ui| {
        let mut track: Track = serde_json::from_value(
            serde_json::json!({"id":"song","title":"Song","artist":"Synthetic"}),
        )
        .unwrap();
        ui.update(|music, window, cx| {
            music.account = None;
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("song".into(), cx);
                search.show_items(vec![Item::from(track.clone())], cx);
            });
        });
        ui.frame().await;
        let clean = ui.update(|_, window, _| capture(window, "suggestion-clean"));
        track.details.explicit = true;
        ui.update(|music, _, cx| {
            music.search.update(cx, |search, cx| {
                search.show_items(vec![Item::from(track)], cx);
            });
        });
        ui.frame().await;
        let explicit = ui.update(|_, window, _| capture(window, "suggestion-explicit"));
        assert!(
            clean != explicit,
            "An explicit suggestion row must draw its explicit badge"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_song_suggestions_byline_link_opens_its_page() -> anyhow::Result<()> {
    use crate::catalog::{BrowseLink, CreditRun, Item, Track};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let mut track: Track = serde_json::from_value(
            serde_json::json!({"id":"song","title":"Song","artist":"Synthetic"}),
        )
        .unwrap();
        let artist = BrowseLink::new("UCsynthetic", "Synthetic Artist With A Long Name");
        track.details.byline_columns = Some(Box::new([
            vec![CreditRun::Link(artist)],
            vec![CreditRun::Plain("1M plays".into())],
        ]));
        ui.update(|music, window, cx| {
            music.account = None;
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("song".into(), cx);
                search.show_items(vec![Item::from(track)], cx);
            });
        });
        ui.frame().await;
        // The byline's first column starts at x=401, under the title.
        mouse(window, ui.cx, 420., 97., true);
        mouse(window, ui.cx, 420., 97., false);
        wait_for_presented_frame(window, ui.cx).await;
        assert_eq!(field(window, ui.cx), "");
        ui.update(|music, _, _| {
            assert!(matches!(destination(music), Route::Browse(link) if link.id == "UCsynthetic"));
            assert!(music.library.queue.current().is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_late_reply_does_not_open_a_different_suggestion_on_release() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let shown = ui.update(|music, _, _| destination(music).clone());
        for repaint in [false, true] {
            type_with_suggestions(window, ui.cx).await;
            mouse(window, ui.cx, 420., 90., true);
            ui.update(|music, _, cx| {
                music.search.update(cx, |search, cx| {
                    search.show_suggestions(&["replacement"], cx)
                });
            });
            if repaint {
                ui.frame().await;
            }
            mouse(window, ui.cx, 420., 90., false);
            ui.frame().await;
            assert_eq!(field(window, ui.cx), "typed query");
            ui.update(|music, _, _| {
                assert!(*destination(music) == shown);
                assert!(music.pending_navigation.is_none());
            });
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn pressing_a_suggestion_loads_its_results_and_only_its_click_opens_them() -> anyhow::Result<()> {
    use super::navigation::take_page_request;
    use crate::app::Query;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, _, _| {
            music.page.continuation = None;
            while music.catalog_requests.pending.try_recv().is_ok() {}
            music.catalog_requests.cancel(CatalogTarget::Page);
        });
        type_with_suggestions(window, ui.cx).await;
        let shown = ui.update(|music, _, _| destination(music).clone());

        mouse(window, ui.cx, 420., 90., true);
        ui.update(|music, _, _| {
            let job = take_page_request(music);
            let Query::Search(search) = &job.query else {
                panic!("The press read another page")
            };
            assert_eq!(search.query, "first suggestion");
            assert!(*destination(music) == shown);
        });
        // A change to another row leaves this press intact.
        ui.update(|music, _, cx| {
            music.search.update(cx, |search, cx| {
                search.show_suggestions(&["first suggestion", "replacement"], cx)
            });
        });
        ui.frame().await;
        mouse(window, ui.cx, 420., 90., false);
        ui.frame().await;
        assert_eq!(searched(window, ui.cx), "first suggestion");
        ui.update(|music, _, _| {
            assert!(
                std::iter::from_fn(|| music.catalog_requests.pending.try_recv().ok())
                    .all(|job| job.query.target() != CatalogTarget::Page)
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn playing_a_song_suggestion_keeps_the_search_query() -> anyhow::Result<()> {
    use crate::catalog::{Item, Track};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let track: Track = serde_json::from_value(
            serde_json::json!({"id":"song","title":"Song","artist":"Synthetic"}),
        )
        .unwrap();
        ui.update(|music, window, cx| {
            music.account = None;
            window.focus(&music.search.focus_handle(cx), cx);
            music.search.update(cx, |search, cx| {
                search.set_query("kendrick lamar".into(), cx);
                search.show_items(vec![Item::from(track)], cx);
            });
        });
        ui.frame().await;
        mouse(window, ui.cx, 500., 87., true);
        mouse(window, ui.cx, 500., 87., false);
        wait_for_presented_frame(window, ui.cx).await;
        assert_eq!(field(window, ui.cx), "kendrick lamar");
        ui.update(|music, window, cx| {
            assert!(!music.search.read(cx).dropdown_open(window, cx));
            assert_eq!(
                music.library.queue.current().map(|track| track.id.as_str()),
                Some("song")
            );
        });
    })
}
