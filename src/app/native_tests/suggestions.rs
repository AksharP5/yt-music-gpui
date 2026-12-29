//! Synthetic Suggestions reads and Add acknowledgments. No account writes leave the test.

use super::navigation::{check_cache_window, reply};
use crate::{
    account::{self, Effect, Mutation},
    app::{CatalogResult, CatalogTarget, Job, ListRow, Music, Overlay, Query, Route},
    catalog::{
        BrowseLink, Collection, Continuation, Item, Page, PlaylistSuggestion, PlaylistSuggestions,
        Shelf, ShelfLayout,
    },
};
use anyhow::Result;
use gpui::{
    AppContext, Context, ListOffset, MouseButton, MouseDownEvent, PlatformInput, Window, point, px,
    size,
};
use serde_json::json;
use std::time::Instant;

fn guest_playlist(cursor: &str) -> Page {
    let mut page = crate::app::sync::tests::page(100, false);
    page.header = crate::catalog::parse_page(
        &json!({"header":{"musicResponsiveHeaderRenderer":{}},"contents":[]}),
        "Playlist",
    )
    .unwrap()
    .header;
    page.header.as_mut().unwrap().related_playlists =
        Some(Continuation::from_response(cursor, &json!({}), None).unwrap());
    page
}

fn open_guest_playlist(view: &mut Music, cx: &mut Context<Music>) -> Job {
    view.account = None;
    view.navigate_with_page(
        Route::Browse(BrowseLink::new("VLpublic", "Playlist")),
        Some(guest_playlist("original")),
        cx,
    );
    view.prefetch_related(cx);
    std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
        .find(|job| job.query.target() == CatalogTarget::Suggestions)
        .unwrap()
}

fn guest_related() -> PlaylistSuggestions {
    let response =
        serde_json::from_str(include_str!("../../fixtures/playlists/related-shelf.json")).unwrap();
    PlaylistSuggestions {
        tracks: Vec::new(),
        reload: None,
        related: Some(
            crate::catalog::parse_page(&response, "Related")
                .unwrap()
                .shelves,
        ),
        auto_reload_when_empty: false,
    }
}

#[test]
#[ignore = "requires an isolated native window"]
fn playlist_find_filters_the_loaded_rows_without_rebuilding_them() -> Result<()> {
    check_cache_window(async |mut ui| {
        let related = ui.update(|view, _, cx| open_guest_playlist(view, cx));
        ui.frame().await;
        ui.update(|view, window, cx| view.open_playlist_find(window, cx));
        ui.frame().await;
        let before = ui.update(|view, _, _| view.row_rebuilds);
        for key in ["s", "o", "n", "g", "space", "9", "9"] {
            ui.key(key).await;
        }
        ui.update(|view, _, cx| {
            assert_eq!(view.playlist_find.as_ref().unwrap().text(cx), "song 99");
            assert!(matches!(view.list_rows.as_slice(), [ListRow::Item(98)]));
            assert_eq!(view.row_rebuilds, before);
        });
        ui.key("z").await;
        ui.update(|view, window, cx| deliver(view, related, Ok(guest_related()), window, cx));
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.list_rows.as_slice(),
                [ListRow::EmptyPlaylist]
            ))
        });
        ui.key("backspace").await;
        ui.update(|view, _, _| assert!(matches!(view.list_rows.as_slice(), [ListRow::Item(98)])));
        ui.key(crate::input::secondary!("a")).await;
        ui.key("backspace").await;
        ui.update(|view, _, _| {
            assert!(matches!(view.list_rows.first(), Some(ListRow::Heading(0))));
            assert_eq!(view.playlist_rows_end(), 101);
            assert!(matches!(view.list_rows.last(), Some(ListRow::Related(0))));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn sorting_a_public_playlist_replaces_its_related_read() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            open_guest_playlist(view, cx);
            let sort = Continuation::from_response("title", &json!({}), None).unwrap();
            view.request(Query::Reload(sort), cx);
            reply(view, guest_playlist("sorted"), cx);
            view.prefetch_related(cx);
            let next = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(
                next.query,
                Query::PlaylistSuggestions { token: Some(token), .. } if token.token() == "sorted"
            ));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn back_keeps_the_guest_playlist_at_its_related_shelf() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let job = open_guest_playlist(view, cx);
            deliver(view, job, Ok(guest_related()), window, cx);
            window.focus(&view.focus, cx);
        });
        ui.frame().await;
        ui.key("end").await;
        let top = ui.update(|view, _, cx| {
            let top = super::page_top(view);
            view.navigate(Route::Recent, cx);
            top
        });
        ui.frame().await;
        ui.key("alt-left").await;
        ui.update(|view, _, _| {
            assert_eq!(super::page_top(view), top);
            assert!(matches!(view.list_rows.last(), Some(ListRow::Related(0))));
            assert!(!view.catalog_requests.is_loading(CatalogTarget::Suggestions));
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn reloading_a_public_playlist_retries_related_with_the_new_cursor() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
                let public_page = |view: &Music, cursor| {
                    let mut page = playlist(view, 1);
                    page.editable = false;
                    let header = page.header.as_mut().unwrap();
                    header.suggestions = None;
                    header.related_playlists = Some(super::session_cursor(view, cursor));
                    page
                };
                view.navigate(Route::Browse(BrowseLink::new("VLpublic", "Public")), cx);
                reply(view, public_page(view, "old-related"), cx);
                view.prefetch_related(cx);
                let read = view.catalog_requests.pending.try_recv().unwrap();
                assert!(matches!(&read.query, Query::PlaylistSuggestions { token: Some(token), .. } if token.token() == "old-related"));
                deliver(view, read, Err("Recommendations unavailable".into()), window, cx);
                view.prefetch_related(cx);
                assert!(view.catalog_requests.pending.try_recv().is_err());

                view.reload_current_page(cx);
                reply(view, public_page(view, "fresh-related"), cx);
                view.prefetch_related(cx);
                let retry = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                    .find(|job| job.query.target() == CatalogTarget::Suggestions)
                    .expect("Reload should allow a new recommendations request");
                assert!(matches!(retry.query, Query::PlaylistSuggestions { token: Some(token), .. } if token.token() == "fresh-related"));
            });
    })
}

fn playlist(view: &Music, rows: usize) -> Page {
    let mut page = crate::app::sync::tests::page(rows, false);
    page.title = "Suggestions fixture".into();
    page.header = crate::catalog::parse_page(
        &json!({
            "header":{"musicResponsiveHeaderRenderer":{
                "title":{"simpleText":"Suggestions fixture"},
                "secondSubtitle":{"simpleText":format!("{rows} tracks")}
            }},"contents":[]
        }),
        "Playlist",
    )
    .unwrap()
    .header;
    page.editable = true;
    page.header.as_mut().unwrap().suggestions =
        Some(super::session_cursor(view, "suggestions-seed"));
    page
}

fn batch(view: &Music, title: &str) -> PlaylistSuggestions {
    PlaylistSuggestions {
        tracks: crate::app::sync::tests::page(7, false)
            .tracks()
            .into_iter()
            .map(|mut track| {
                track.title = format!("{title} {}", track.id);
                track.details.set_video_id = None;
                PlaylistSuggestion {
                    track,
                    addable: true,
                }
            })
            .collect(),
        reload: Some(super::session_cursor(view, "suggestions-reload")),
        related: Some(Vec::new()),
        auto_reload_when_empty: true,
    }
}

fn deliver(
    view: &mut Music,
    job: Job,
    result: Result<PlaylistSuggestions, String>,
    window: &Window,
    cx: &mut Context<Music>,
) {
    assert!(matches!(job.query, Query::PlaylistSuggestions { .. }));
    view.suggestions_result(CatalogResult::fixture(job, result), Some(window), cx);
}

fn load_suggestions_for_add(
    view: &mut Music,
    window: &Window,
    cx: &mut Context<Music>,
    capacity: usize,
    title: &str,
) -> async_channel::Receiver<account::Command> {
    let (commands, pending) = async_channel::bounded(capacity);
    view.account_commands = commands;
    view.navigate(
        Route::Browse(BrowseLink::new("VLsuggestions", "Suggestions fixture")),
        cx,
    );
    reply(view, playlist(view, 0), cx);
    let read = view.catalog_requests.pending.try_recv().unwrap();
    deliver(view, read, Ok(batch(view, title)), window, cx);
    pending
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn suggestions_refresh_keeps_playlist_rows_and_discards_late_visits() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            view.navigate(
                Route::Browse(BrowseLink::new("VLsuggestions", "Suggestions fixture")),
                cx,
            );
            reply(view, playlist(view, 0), cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            assert_eq!(
                job.query.target() as usize,
                CatalogTarget::Suggestions as usize
            );
            deliver(
                view,
                job,
                Ok(batch(view, "Original suggestion")),
                window,
                cx,
            );
            assert!(view.rows.is_empty());
            assert!(view.page.tracks().is_empty());
            assert_eq!(
                view.list_rows
                    .iter()
                    .filter(|row| matches!(row, ListRow::Suggestion(_)))
                    .count(),
                7
            );
            assert!(
                view.list_rows
                    .iter()
                    .any(|row| matches!(row, ListRow::EmptyPlaylist))
            );

            view.refresh_suggestions(cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            deliver(view, job, Err("Suggestions read failed".into()), window, cx);
            assert_eq!(view.suggestions.as_ref().unwrap().tracks.len(), 7);
            assert_eq!(
                view.suggestions.as_ref().unwrap().error.as_deref(),
                Some("Suggestions read failed")
            );
            assert!(view.error.is_none());
            view.refresh_suggestions(cx);
            let job = view.catalog_requests.pending.try_recv().unwrap();
            deliver(
                view,
                job,
                Ok(batch(view, "Replacement suggestion")),
                window,
                cx,
            );
            assert!(
                view.suggestions.as_ref().unwrap().tracks[0]
                    .track
                    .title
                    .starts_with("Replacement")
            );
            assert!(view.suggestions.as_ref().unwrap().error.is_none());
            assert!(view.page.tracks().is_empty());
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "suggestions-empty-wide");
        ui.update(|view, window, _| {
            window.resize(size(px(850.), px(700.)));
            view.detail_list.state.scroll_to(ListOffset {
                item_ix: 2,
                offset_in_item: px(0.),
            });
        });
        ui.frame().await;
        super::render::capture_frame(window, ui.cx, "suggestions-empty-narrow");
        ui.update(|view, window, cx| {
            let focus = view.suggestions.as_ref().unwrap().tracks[0].controls[1].clone();
            window.focus(&focus, cx);
        });
        for _ in 0..13 {
            ui.key("tab").await;
        }
        ui.update(|view, window, _| {
                assert!(view.suggestions.as_ref().unwrap().refresh_focus.is_focused(window));
                let row = view.list_rows.iter().position(|row| matches!(row, ListRow::SuggestionsFooter)).unwrap()
                    + usize::from(view.detail_list.inline_header);
                let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
                assert!(bounds.size.height > px(0.) && bounds.bottom() <= window.viewport_size().height,
                    "Tab must reveal the complete Refresh row, including the inline-header offset: {bounds:?}");
            });
        ui.key("enter").await;
        let refresh = ui.update(|view, _, _| {
            let refresh = view.catalog_requests.pending.try_recv().unwrap();
            assert!(matches!(&refresh.query, Query::PlaylistSuggestions { token: Some(token), .. } if token.token() == "suggestions-reload"));
            refresh
        });
        ui.key("shift-tab").await;
        ui.key("tab").await;
        ui.update(|view, window, cx| {
            assert!(
                !view
                    .suggestions
                    .as_ref()
                    .unwrap()
                    .refresh_focus
                    .is_focused(window),
                "Loading Refresh must not be a Tab stop"
            );
            let mut smaller = batch(view, "Smaller batch");
            smaller.tracks.pop();
            deliver(view, refresh, Ok(smaller), window, cx);
            let focus = view.suggestions.as_ref().unwrap().refresh_focus.clone();
            window.focus(&focus, cx);
        });
        ui.frame().await;
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            let refresh = view.catalog_requests.pending.try_recv().unwrap();
            deliver(view, refresh, Ok(batch(view, "Larger batch")), window, cx);
        });
        ui.frame().await;
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            let old = view
                .catalog_requests
                .pending
                .try_recv()
                .expect("Enter after Refresh grows the batch must refresh again");
            assert!(matches!(&old.query, Query::PlaylistSuggestions { .. }));
            assert!(view.library.queue.tracks.is_empty());
            view.navigate(Route::Explore, cx);
            deliver(view, old, Ok(batch(view, "Late suggestion")), window, cx);
            assert!(view.suggestions.is_none());
            assert!(
                !view
                    .list_rows
                    .iter()
                    .any(|row| matches!(row, ListRow::Suggestion(_)))
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn related_playlist_cards_open_the_rendered_collection() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        for keyboard in [false, true] {
            ui.update(|view, window, cx| {
                view.navigate(
                    Route::Browse(BrowseLink::new(
                        if keyboard {
                            "VLrelated-keyboard"
                        } else {
                            "VLrelated-pointer"
                        },
                        "Suggestions fixture",
                    )),
                    cx,
                );
                reply(view, playlist(view, 3), cx);
                let read = view.catalog_requests.pending.try_recv().unwrap();
                let mut suggestions = batch(view, "Suggestion");
                suggestions.related = Some(vec![Shelf {
                    rows_per_column: None,
                    strapline: String::new(),
                    link: None,
                    title: "Related playlists".into(),
                    thumbnail: None,
                    layout: ShelfLayout::Cards,
                    more: None,
                    items: (0..if keyboard { 1 } else { 6 })
                        .map(|index| {
                            Item::from(Collection {
                                id: if index == 0 {
                                    "VLPLrelated".into()
                                } else {
                                    format!("VLPLrelated-{index}")
                                },
                                title: format!("Related fixture {index}"),
                                subtitle: "Fixture owner".into(),
                                thumbnail: None,
                                details: Default::default(),
                            })
                        })
                        .collect(),
                }]);
                deliver(view, read, Ok(suggestions), window, cx);
                assert_eq!(view.rows.len(), 3);
                assert_eq!(view.page.tracks().len(), 3);
                let row = view
                    .list_rows
                    .iter()
                    .position(|row| matches!(row, ListRow::Related(0)))
                    .unwrap();
                view.detail_list.state.scroll_to(ListOffset {
                    item_ix: row + usize::from(view.detail_list.inline_header),
                    offset_in_item: px(0.),
                });
            });
            ui.frame().await;
            if !keyboard {
                ui.update(|view, window, cx| {
                    let carousel = &view.suggestions.as_ref().unwrap().related_scroll[&0];
                    let row =
                        view.list_rows.len() - 1 + usize::from(view.detail_list.inline_header);
                    let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
                    let width = bounds.size.width - super::row_left(view, window);
                    assert!(carousel.bounds().size.width <= width + px(8.));
                    assert!(carousel.max_offset().x > px(40.));
                    carousel.set_offset(point(px(-40.), px(0.)));
                    view.refresh_suggestions(cx);
                    let read = view.catalog_requests.pending.try_recv().unwrap();
                    let mut refreshed = batch(view, "Refreshed suggestion");
                    refreshed.related = None;
                    deliver(view, read, Ok(refreshed), window, cx);
                });
                ui.frame().await;
                ui.update(|view, _, cx| {
                    let carousel = &view.suggestions.as_ref().unwrap().related_scroll[&0];
                    assert_eq!(carousel.offset().x, px(-40.));
                    view.request(
                        Query::More {
                            token: super::session_cursor(view, "songs-continuation"),
                            search: None,
                        },
                        cx,
                    );
                    reply(
                        view,
                        crate::app::sync::tests::response(&[("", vec![3])], None, true),
                        cx,
                    );
                    assert_eq!(view.page.tracks().len(), 4);
                });
                ui.frame().await;
                ui.update(|view, _, cx| {
                    let carousel = &view.suggestions.as_ref().unwrap().related_scroll[&0];
                    assert_eq!(carousel.offset().x, px(-40.));
                    carousel.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                });
                ui.frame().await;
            }
            let target = ui.update(|view, window, _| {
                let row = view
                    .list_rows
                    .iter()
                    .position(|row| matches!(row, ListRow::Related(0)))
                    .unwrap()
                    + usize::from(view.detail_list.inline_header);
                let bounds = view.detail_list.state.bounds_for_item(row).unwrap();
                let left = bounds.left() + super::row_left(view, window);
                point(left + px(24.), bounds.top() + px(110.))
            });
            ui.cx
                .update_window(window.into(), |_, window, cx| {
                    window.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            button: MouseButton::Right,
                            position: target,
                            modifiers: Default::default(),
                            click_count: 1,
                            first_mouse: false,
                        }),
                        cx,
                    )
                })
                .unwrap();
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(matches!(view.overlay_kind(), Some(Overlay::Collection(collection)) if collection.id == "VLPLrelated"));
                assert_eq!(view.page.tracks().len(), if keyboard { 3 } else { 4 });
            });
            ui.key("escape").await;
            if keyboard {
                ui.update(|view, window, cx| {
                    let focus = view.suggestions.as_ref().unwrap().refresh_focus.clone();
                    window.focus(&focus, cx);
                });
                ui.key("tab").await;
                ui.key("enter").await;
            } else {
                for event in super::left_click(target) {
                    ui.cx
                        .update_window(window.into(), |_, window, cx| {
                            window.dispatch_event(event, cx)
                        })
                        .unwrap();
                }
                ui.frame().await;
            }
            ui.update(|view, _, cx| {
                assert!(
                    matches!(super::keyboard::destination(view), Route::Browse(link) if link.id == "VLPLrelated"),
                    "Related card must open on {}",
                    if keyboard { "Enter" } else { "click" }
                );
                // The pointer pass leaves this playlist in the page cache, so it may open at once.
                if view.pending_navigation.is_some() {
                    reply(view, playlist(view, 0), cx);
                }
                assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLPLrelated"));
                let original = view.back.last().unwrap().page.as_ref().unwrap();
                assert_eq!(original.tracks().len(), if keyboard { 3 } else { 4 });
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; run in release mode for timings"]
fn suggestions_refresh_cost_with_loaded_playlist() -> Result<()> {
    check_cache_window(async |mut ui| {
        for rows in [500, 5000] {
            ui.update(|view, window, cx| {
                view.navigate(
                    Route::Browse(BrowseLink::new(
                        format!("VLmeasure-{rows}"),
                        "Suggestions fixture",
                    )),
                    cx,
                );
                reply(view, playlist(view, rows), cx);
                let read = view.catalog_requests.pending.try_recv().unwrap();
                deliver(
                    view,
                    read,
                    Ok(batch(view, "Measured suggestion")),
                    window,
                    cx,
                );
                view.detail_list.state.scroll_to(ListOffset {
                    item_ix: rows / 2,
                    offset_in_item: px(0.),
                });
            });
            ui.frame().await;
            for sample in 0..9 {
                let started = Instant::now();
                let (job, request_us) = ui.update(|view, _, cx| {
                    let cpu = Instant::now();
                    view.refresh_suggestions(cx);
                    let elapsed = cpu.elapsed().as_micros();
                    (view.catalog_requests.pending.try_recv().unwrap(), elapsed)
                });
                ui.frame().await;
                let response_us = ui.update(|view, window, cx| {
                    let response = batch(view, "Measured suggestion");
                    let cpu = Instant::now();
                    deliver(view, job, Ok(response), window, cx);
                    let elapsed = cpu.elapsed().as_micros();
                    assert_eq!(view.rows.len(), rows);
                    assert_eq!(
                        view.page
                            .shelves
                            .iter()
                            .map(|shelf| shelf.items.len())
                            .sum::<usize>(),
                        rows
                    );
                    elapsed
                });
                ui.frame().await;
                if sample > 0 {
                    println!(
                        "SUGGESTIONS_REFRESH_PERF {}",
                        json!({"rows":rows,"sample":sample,"request_us":request_us,"response_us":response_us,"two_frames_us":started.elapsed().as_micros()})
                    );
                }
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn suggestions_add_keeps_clicked_metadata_after_refresh_and_navigation() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (pending, selected) = ui.update(|view, window, cx| {
            let pending = load_suggestions_for_add(view, window, cx, 8, "Clicked suggestion");
            let selected = view.suggestions.as_ref().unwrap().tracks[0].track.clone();
            (pending, selected)
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            let focus = view.suggestions.as_ref().unwrap().tracks[0].controls[1].clone();
            window.focus(&focus, cx);
        });
        ui.key("enter").await;
        ui.key("tab").await;
        ui.key("tab").await;
        ui.update(|view, window, _| {
            assert_eq!(
                view.suggestions.as_ref().unwrap().focused_control(window),
                Some(4),
                "Tab skips Add controls while an edit is pending"
            );
        });
        ui.update(|view, window, cx| {
            let account::Command::Apply { session, mutation } = pending.try_recv().unwrap() else { panic!("Expected Add") };
            assert!(matches!(&*mutation, Mutation::AddToPlaylist { id, tracks, .. } if id == "suggestions" && matches!(tracks.as_slice(), [track] if **track == selected)));
            view.refresh_suggestions(cx);
            let read = view.catalog_requests.pending.try_recv().unwrap();
            deliver(view, read, Ok(batch(view, "New batch")), window, cx);
            view.navigate(Route::Explore, cx);
            view.account_event(account::Event::Applied {
                session,
                mutation,
                result: Ok(Effect::PlaylistAdded { additions: vec![super::sync::with_occurrence(selected.clone(), "added-occurrence")], toast: None }),
                session_rejected: false,
            }, Some(window), cx);
            let saved = view.back.iter().find_map(|state| {
                matches!(&state.route, Route::Browse(link) if link.id == "VLsuggestions").then_some(state.page.as_ref()).flatten()
            }).unwrap();
            let tracks = saved.tracks();
            assert_eq!(tracks.len(), 1);
            assert_eq!(tracks[0].title, selected.title);
            assert_eq!(tracks[0].artist, selected.artist);
            assert_eq!(tracks[0].details.set_video_id.as_deref(), Some("added-occurrence"));
            assert!(view.pending_mutations.is_empty());
            view.go_back(cx);
            assert_eq!(view.rows.len(), 1);
            view.detail_list.state.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn confirming_suggestion_add_does_not_focus_a_different_song() -> Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let (pending, selected) = ui.update(|view, window, cx| {
            let pending = load_suggestions_for_add(view, window, cx, 8, "Suggestion");
            let selected = view.suggestions.as_ref().unwrap().tracks[0]
                .track
                .id
                .clone();
            (pending, selected)
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            let focus = view.suggestions.as_ref().unwrap().tracks[0].controls[1].clone();
            window.focus(&focus, cx);
        });
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            let account::Command::Apply { session, mutation } = pending
                .try_recv()
                .expect("Enter should add the focused suggestion")
            else {
                panic!("Expected Add to playlist");
            };
            let Mutation::AddToPlaylist { tracks, .. } = &*mutation else {
                panic!("Expected Add to playlist");
            };
            assert!(matches!(tracks.as_slice(), [track] if track.id == selected));
            let added = super::sync::with_occurrence((*tracks[0]).clone(), "added-occurrence");
            view.account_event(
                account::Event::Applied {
                    session,
                    mutation,
                    result: Ok(Effect::PlaylistAdded {
                        additions: vec![added],
                        toast: None,
                    }),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert_ne!(
                view.suggestions.as_ref().unwrap().tracks[0].track.id,
                selected
            );
        });
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                let keystroke = gpui::Keystroke::parse("enter").unwrap();
                window.dispatch_keystroke(keystroke.clone(), cx);
                window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
            })
            .unwrap();
        assert!(
            pending.is_empty(),
            "Enter on the previous frame must not add again"
        );
        ui.frame().await;
        ui.key("enter").await;
        assert!(
            pending.is_empty(),
            "Enter must not add the next song without moving focus"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn duplicate_toast_offers_add_anyway_without_opening_a_blocking_dialog() -> Result<()> {
    check_cache_window(async |mut ui| {
        let (pending, focus) = ui.update(|view, window, cx| {
            let pending = load_suggestions_for_add(view, window, cx, 4, "Suggestion");
            let focus = view.suggestions.as_ref().unwrap().tracks[0].controls[1].clone();
            (pending, focus)
        });

        ui.frame().await;
        ui.update(|_, window, cx| window.focus(&focus, cx));
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            let account::Command::Apply { session, mutation } = pending.try_recv().unwrap() else {
                panic!("Expected Add to playlist");
            };
            assert!(matches!(
                *mutation,
                Mutation::AddToPlaylist {
                    duplicates: false,
                    ..
                }
            ));
            view.account_event(
                account::Event::Applied {
                    session,
                    mutation,
                    result: Ok(Effect::AlreadyAdded),
                    session_rejected: false,
                },
                Some(window),
                cx,
            );
            assert!(
                view.overlay.is_none(),
                "Duplicate feedback must use YouTube Music's toast instead of a modal dialog"
            );
            assert_eq!(
                view.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("This track is already in the playlist")
            );
            assert!(focus.is_focused(window));
        });
        ui.frame().await;
        ui.key("tab").await; // Add anyway stays available as focus moves.
        ui.update(|view, _, cx| {
            assert!(view.run_toast_action(cx));
            assert!(view.toast.is_none());
        });
        let account::Command::Apply { mutation, .. } = pending.try_recv().unwrap() else {
            panic!("Expected Add anyway");
        };
        assert!(matches!(
            *mutation,
            Mutation::AddToPlaylist {
                duplicates: true,
                ..
            }
        ));
        assert!(pending.is_empty());
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn a_rejected_suggestions_read_asks_again_after_the_reconnect() -> Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let (commands, pending) = async_channel::unbounded();
            view.account_commands = commands;
            view.navigate(
                Route::Browse(BrowseLink::new("VLsuggestions", "Suggestions fixture")),
                cx,
            );
            reply(view, playlist(view, 0), cx);
            let read = view.catalog_requests.pending.try_recv().unwrap();
            let mut rejected = CatalogResult::fixture(read, Err("Synthetic rejection".into()));
            rejected.session_rejected = true;
            view.suggestions_result(rejected, Some(window), cx);
            let account::Command::Refresh { operation, .. } = pending.try_recv().unwrap() else {
                panic!("A rejected read must reconnect");
            };
            // YouTube accepts the same session again.
            let session = view.account.as_ref().unwrap().session.clone();
            view.account_event(
                account::Event::Connected {
                    operation,
                    result: Ok(Some(super::account::connection(session))),
                    save_session: false,
                },
                Some(window),
                cx,
            );
            assert!(view.account_operation.is_none());
            reply(view, playlist(view, 0), cx);
            let retry = std::iter::from_fn(|| view.catalog_requests.pending.try_recv().ok())
                .find(|job| job.query.target() == CatalogTarget::Suggestions)
                .expect("The page read after the reconnect must ask for suggestions again");
            deliver(
                view,
                retry,
                Ok(batch(view, "Retried suggestion")),
                window,
                cx,
            );
            assert_eq!(view.suggestions.as_ref().unwrap().tracks.len(), 7);
        });
    })
}
