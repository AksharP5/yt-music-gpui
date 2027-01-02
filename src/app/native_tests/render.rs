use super::NativeWindow;
use crate::app::{
    CatalogTarget, Music, Overlay, PageSort, Playback, Route, Startup, player_page::PlayerTab,
};
use crate::player::PlayerEvent;
use crate::watch::Watch;
use anyhow::Result;
use gpui::{App, AppContext, AsyncApp, Context, Focusable, Window, WindowHandle, point, px, size};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

pub(in crate::app) async fn wait_for_presented_frame<V: 'static>(
    window: WindowHandle<V>,
    cx: &mut AsyncApp,
) {
    let (sender, received) = async_channel::bounded(1);
    cx.update_window(window.into(), |_, window, _| {
        // GPUI invokes next-frame callbacks before drawing. The second callback
        // runs after the first frame has finished drawing and presenting.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| {
                let _ = sender.try_send(());
            });
        });
    })
    .unwrap();
    received.recv().await.unwrap();
}

fn render_counts(music: &Music, cx: &App) -> (usize, usize, usize) {
    (
        music.content_view.read(cx).renders,
        music.player_bar.read(cx).renders,
        music.renders,
    )
}

pub(super) async fn wait_for_quiescence(
    window: WindowHandle<Music>,
    cx: &mut AsyncApp,
) -> (usize, usize, usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut previous = None;
    loop {
        wait_for_presented_frame(window, cx).await;
        let (counts, idle) = window
            .update(cx, |music, _, cx| {
                let idle = music.artwork.is_idle()
                    && CatalogTarget::ALL
                        .into_iter()
                        .all(|target| !music.catalog_requests.is_loading(target))
                    && music.watch_pending.is_none()
                    && music.radio_request.is_none()
                    && !music.queue_source.can_continue();
                (render_counts(music, cx), idle)
            })
            .unwrap();
        if idle && previous == Some(counts) {
            return counts;
        }
        assert!(
            Instant::now() < deadline,
            "Render measurement did not settle: counts={counts:?}, workers_idle={idle}"
        );
        previous = idle.then_some(counts);
    }
}

pub(in crate::app) async fn key<V: 'static>(
    window: WindowHandle<V>,
    cx: &mut AsyncApp,
    key: &'static str,
) {
    cx.update_window(window.into(), |_, window, cx| {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        window.dispatch_keystroke(keystroke.clone(), cx);
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    })
    .unwrap();
    wait_for_presented_frame(window, cx).await;
}

fn send_position(ui: &mut NativeWindow<'_>, seconds: i32) {
    ui.update(|music, _, cx| {
        music.player_event(
            PlayerEvent::Position {
                track_id: 42,
                seconds: f64::from(seconds),
            },
            cx,
        );
    });
}

async fn scroll_wheel(
    ui: &mut NativeWindow<'_>,
    ticks: usize,
    x_fraction: f32,
    y: gpui::Pixels,
    delta: gpui::Point<gpui::Pixels>,
) {
    for _ in 0..ticks {
        ui.cx
            .update_window(ui.window.into(), |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                        position: point(window.viewport_size().width * x_fraction, y),
                        delta: gpui::ScrollDelta::Pixels(delta),
                        modifiers: Default::default(),
                        touch_phase: gpui::TouchPhase::Moved,
                        source: gpui::ScrollSource::Pointer,
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(40))
            .await;
    }
}

fn assert_row_visible(scroll: &gpui::UniformListScrollHandle, row: usize, count: usize) {
    let state = scroll.0.borrow();
    let size = state.last_item_size.unwrap();
    let height = size.contents.height / count as f32;
    let top = -state.base_handle.offset().y;
    assert!(
        height * row as f32 >= top - px(1.),
        "Focused row {row} is clipped above"
    );
    assert!(
        height * (row + 1) as f32 <= top + size.item.height + px(1.),
        "Focused row {row} is clipped below"
    );
}

/// Each of the 30 queued tracks has two tab stops, its row and menu, and each
/// of the 3 autoplay tracks one. The autoplay heading adds a visible row but
/// no tab stop.
fn assert_queue_slot(ui: &mut NativeWindow<'_>, slot: usize) {
    ui.update(|music, window, cx| {
        let scroll = &music.player_page.queue_scroll;
        assert_eq!(
            music.queue_focus.focused(window),
            Some(slot),
            "width={:?} queued={} autoplay={} root={} restores={} raw={:?} scroll={:?}",
            window.viewport_size().width,
            music.library.queue.tracks.len(),
            music.autoplay_tracks.len(),
            music.focus.is_focused(window),
            music.focus_restores,
            window.focused(cx),
            scroll.0.borrow().base_handle.offset()
        );
        let row = if slot < 60 { slot / 2 } else { slot - 30 };
        assert_row_visible(scroll, row + usize::from(row >= 30), 34);
    });
}

async fn keyboard_survives_replacement_and_scrolls_lists(ui: &mut NativeWindow<'_>) {
    use crate::app::{CatalogResult, Query, Route, sync::tests::page};
    use crate::catalog::ShelfLayout;
    ui.update(|music, window, cx| {
        music.player_open = false;
        music.route = Route::Home;
        music.page = page(1, false);
        music.page.shelves[0].layout = ShelfLayout::Cards;
        music.page.shelves[0].title = "Removed Home shelf".into();
        music.rebuild_rows();
        music
            .detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        music.shelf_scroll.clear();
        music.error = None;
        music.notice = None;
        music.player = Some(
            crate::player::Player::new(crate::player::PlayerOptions {
                volume: 0.,
                audio_output: Some("null".into()),
                ..Default::default()
            })
            .unwrap(),
        );
        window.focus(&music.focus, cx);
        cx.notify();
    });
    ui.frame().await;
    // At this narrow width: five header tab stops, three primary navigation
    // controls, the guest's Sign in, then the card. Both carousel arrows are
    // disabled for one card.
    for _ in 0..10 {
        ui.key("tab").await;
    }
    ui.update(|music, window, _| {
        assert!(!music.focus.is_focused(window));
        capture(window, "focused-home-card");
    });
    ui.key(crate::input::secondary!("r")).await;
    ui.update(|music, _, cx| {
        let job = super::navigation::take_page_request(music);
        assert!(
            matches!(&job.query, Query::Revalidate(query) if matches!(query.as_ref(), Query::Home))
        );
        music.catalog_result(CatalogResult::fixture(job, Ok(page(0, false))), cx);
    });
    ui.frame().await;
    ui.update(|music, window, _| {
        assert!(
            music.focus.is_focused(window),
            "Removing a focused card must restore root shortcuts"
        );
    });
    ui.key("space").await;
    ui.update(|music, _, _| {
        assert!(
            music.playback.is_paused(),
            "Space must pause after the focused card disappears"
        )
    });
    ui.key("tab").await;
    ui.update(|music, window, _| {
        assert!(
            !music.focus.is_focused(window),
            "Tab must still traverse after replacement"
        )
    });
    ui.key("/").await;
    ui.update(|music, window, cx| {
        assert!(
            music.search.focus_handle(cx).is_focused(window),
            "Search must survive replacement"
        );
        window.focus(&music.focus, cx);
        window.resize(size(px(1280.), px(700.)));
        music.library.queue.replace(page(30, false).tracks(), 0);
        music.autoplay_tracks = page(3, false).tracks().into();
        music.player_open = true;
        music.select_player_tab(PlayerTab::UpNext, cx);
        music
            .player_page
            .queue_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    ui.frame().await;
    // Enter by Tab, then pass through every row and menu, including the unrendered
    // queue tail and the autoplay separator. Shift Tab takes the same path back.
    for _ in 0..30 {
        if ui.update(|music, window, _| music.queue_focus.focused(window) == Some(0)) {
            break;
        }
        ui.key("tab").await;
    }
    let restores_before_queue = ui.update(|music, _, _| music.focus_restores);
    for slot in 0..63 {
        assert_queue_slot(ui, slot);
        if slot == 49 {
            // Force a frame between focusing an undrawn row and revealing it. This
            // reproduced the app's focus-lost fallback stealing the queue target.
            ui.update(|music, window, cx| {
                music.queue_focus.focus(50, window, cx);
                cx.notify();
            });
            ui.frame().await;
            ui.update(|music, window, cx| {
                assert_eq!(music.queue_focus.focused(window), Some(50));
                assert_eq!(music.focus_restores, restores_before_queue);
                music
                    .player_page
                    .queue_scroll
                    .scroll_to_item(25, gpui::ScrollStrategy::Nearest);
                cx.notify();
            });
            ui.frame().await;
        } else if slot < 62 {
            ui.key("tab").await;
        }
    }
    capture_frame(ui.window, ui.cx, "queue-keyboard-tail");
    ui.key("tab").await;
    ui.update(|music, window, _| {
        assert_eq!(
            music.queue_focus.focused(window),
            None,
            "The final autoplay row exits to the player bar"
        )
    });
    ui.update(|music, _, cx| {
        music
            .player_page
            .queue_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    ui.frame().await;
    ui.key("shift-tab").await;
    for slot in (0..63).rev() {
        assert_queue_slot(ui, slot);
        if slot > 0 {
            ui.key("shift-tab").await;
        }
    }
    ui.update(|music, _, _| {
        assert_eq!(
            music.focus_restores, restores_before_queue,
            "Queue traversal must never restore root focus"
        );
        println!("QUEUE_FOCUS_RESTORES forward_reverse=0 forced_undrawn_target=passed");
    });
    // Scrolling a focused virtual row away must recover the same root shortcuts.
    ui.update(|music, _, cx| {
        music
            .player_page
            .queue_scroll
            .scroll_to_item_strict(29, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    ui.frame().await;
    ui.update(|music, window, cx| {
        assert!(music.focus.is_focused(window), "Virtualizing the focused row must restore root focus");
        music.player_open = false;
        music.library.saved = (0..30).map(|index| serde_json::from_value(serde_json::json!({
            "id": format!("VLsynthetic-{index}"), "title": format!("Playlist {index}"), "subtitle": "Synthetic playlist"
        })).unwrap()).collect::<Vec<_>>().into();
        window.resize(size(px(1280.), px(700.)));
        window.focus(&music.focus, cx);
        cx.notify();
    });
    ui.frame().await;
    for _ in 0..30 {
        if ui.update(|music, window, _| music.sidebar_focus.focused(window) == Some(0)) {
            break;
        }
        ui.key("tab").await;
    }
    for index in 0..30 {
        ui.update(|music, window, _| {
            assert_eq!(music.sidebar_focus.focused(window), Some(index));
            assert_row_visible(&music.sidebar_scroll, index, 30);
        });
        if index < 29 {
            ui.key("tab").await;
        }
    }
    capture_frame(ui.window, ui.cx, "sidebar-keyboard-tail");
    ui.key("tab").await;
    ui.update(|music, window, cx| {
        assert_eq!(music.sidebar_focus.focused(window), None);
        music
            .sidebar_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    ui.frame().await;
    ui.key("shift-tab").await;
    ui.update(|music, window, _| {
        assert_eq!(
            music.sidebar_focus.focused(window),
            Some(29),
            "Shift Tab enters the final item even when it is not rendered"
        );
        assert_row_visible(&music.sidebar_scroll, 29, 30);
    });
    for index in (0..29).rev() {
        ui.key("shift-tab").await;
        ui.update(|music, window, _| {
            assert_eq!(music.sidebar_focus.focused(window), Some(index));
            assert_row_visible(&music.sidebar_scroll, index, 30);
        });
    }
    println!("KEYBOARD_RECOVERY card=passed virtual_row=passed queue_slots=63 sidebar_rows=30");
}

async fn library_sort_and_compact_layouts(ui: &mut NativeWindow<'_>) {
    use crate::app::{CatalogRequests, Query, Route};
    use serde_json::json;
    let option = |label: &str, token: &str| {
        json!({"musicMultiSelectMenuItemRenderer":{
            "title":{"runs":[{"text":label}]},
            "selectedCommand":{"commandExecutorCommand":{"commands":[{"browseSectionListReloadEndpoint":{"continuation":{"reloadContinuationData":{"continuation":token}}}}]}}
        }})
    };
    let response = json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{
        "header":{"musicSideAlignedItemRenderer":{
            "startItems":[{"chipCloudRenderer":{"chips":[]}}],
            "endItems":[{"musicSortFilterButtonRenderer":{
            "title":{"runs":[{"text":"Recent activity"}]},
            "menu":{"musicMultiSelectMenuRenderer":{"options":[option("Recent activity","activity"),option("Recently saved","saved")]}}
        }}]}},
        "contents":[{"gridRenderer":{"items":(0..10).map(|index| json!({"musicTwoRowItemRenderer":{
            "title":{"runs":[{"text":format!("Playlist {}",index+1)}]},
            "subtitle":{"runs":[{"text":"Synthetic playlist"}]},
            "navigationEndpoint":{"browseEndpoint":{"browseId":format!("VLsynthetic-{index}")}}
        }})).collect::<Vec<_>>(),"itemSize":"COLLECTION_STYLE_ITEM_SIZE_SMALL"}}]
    }}}}]}}});
    ui.update(|music, window, cx| {
        music.player_open = false;
        music.account = Some(super::account::connection(super::account::session(
            "keyboard-test",
        )));
        music.library.saved = Default::default();
        music.catalog_requests = CatalogRequests::new();
        music.route = Route::Saved;
        music.page = crate::catalog::parse_page(&response, "Library").unwrap();
        assert_eq!(music.page.library.as_ref().unwrap().sort.len(), 2);
        music.rebuild_rows();
        music
            .detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        music.library.volume = 0.;
        music.error = None;
        window.resize(size(px(850.), px(560.)));
        window.focus(&music.focus, cx);
        cx.notify();
    });
    ui.frame().await;
    ui.update(|music, window, cx| window.focus(&music.sort_focus, cx));
    ui.frame().await;
    ui.key("enter").await;
    let first = ui.update(|music, window, cx| {
        assert!(matches!(
            music.overlay_kind(),
            Some(Overlay::PageSort(PageSort::Library))
        ));
        assert!(music.overlay_focus.contains_focused(window, cx));
        window.focused(cx).unwrap()
    });
    ui.key("down").await;
    let second = ui.update(|music, window, cx| {
        assert_eq!(music.library.volume, 0.);
        let focused = window.focused(cx).unwrap();
        assert_ne!(focused, first);
        assert!(music.overlay_focus.contains_focused(window, cx));
        focused
    });
    ui.key("up").await;
    ui.update(|music, window, cx| {
        assert_eq!(
            music.library.volume, 0.,
            "Sort arrows must never change volume"
        );
        assert_eq!(window.focused(cx), Some(first.clone()));
        capture(window, "library-sort-focused");
    });
    for (key_name, expected) in [
        ("end", second.clone()),
        ("home", first.clone()),
        ("shift-tab", second.clone()),
        ("tab", first),
    ] {
        ui.key(key_name).await;
        ui.update(|_, window, cx| assert_eq!(window.focused(cx), Some(expected)));
    }
    ui.key("escape").await;
    ui.update(|music, window, _| {
        assert!(music.overlay.is_none());
        assert!(music.sort_focus.is_focused(window));
    });
    ui.key("enter").await;
    ui.key("down").await;
    ui.key("enter").await;
    ui.update(|music,window,_| {
        assert!(music.overlay.is_none());
        assert!(music.sort_focus.is_focused(window));
        assert!(matches!(music.catalog_requests.pending.try_recv().unwrap().query,Query::Reload(ref reload) if reload.token()=="saved"));
    });
    for width in [850., 1000.] {
        ui.update(|music, window, cx| {
            window.resize(size(px(width), px(560.)));
            music.catalog_requests = CatalogRequests::new();
            music
                .detail_list
                .state
                .scroll_to(gpui::ListOffset::default());
            window.focus(&music.sort_focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("tab").await;
        capture_frame(ui.window, ui.cx, &format!("library-card-{width}"));
        ui.update(|music, window, cx| {
            music.account = None;
            music.autoplay_tracks = crate::app::sync::tests::page(3, false).tracks().into();
            music.player_open = true;
            music.library.queue.playing_from = Some("Synthetic playlist".into());
            music.select_player_tab(PlayerTab::UpNext, cx);
            music
                .player_page
                .queue_scroll
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
            music.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let queue = ui.update(|music, window, _| {
            capture(window, &format!("queue-paused-{width}"));
            music.player_page.queue_bounds.get()
        });
        ui.hover(queue.origin + point(px(120.), px(28.))).await;
        capture_frame(ui.window, ui.cx, &format!("queue-hover-{width}"));
        // Reach the filled Save pill with actual Tab input and capture its ring.
        for _ in 0..30 {
            ui.key("tab").await;
            if ui.update(|music, window, _| music.queue_focus.focused(window) == Some(0)) {
                break;
            }
        }
        ui.update(|music, window, _| assert_eq!(music.queue_focus.focused(window), Some(0)));
        ui.key("shift-tab").await;
        ui.key("shift-tab").await;
        capture_frame(ui.window, ui.cx, &format!("queue-save-focused-{width}"));
        ui.key("tab").await;
        ui.key("tab").await;
        for slot in 0..63 {
            assert_queue_slot(ui, slot);
            if slot < 62 {
                ui.key("tab").await;
            }
        }
        capture_frame(ui.window, ui.cx, &format!("queue-tail-{width}"));
        ui.key("tab").await;
        ui.update(|music, window, _| assert_eq!(music.queue_focus.focused(window), None));
        ui.update(|music, _, cx| {
            music
                .player_page
                .queue_scroll
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, window, cx| music.queue_focus.focus(0, window, cx));
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|music, _, cx| {
            assert!(
                !music.library.autoplay,
                "The autoplay control must remain reachable at compact widths"
            );
            music.library.autoplay = true;
            music.autoplay_notice_open = false;
            music.player_open = false;
            cx.notify();
        });
    }
    println!(
        "LIBRARY_SORT arrows=passed volume_unchanged=passed enter_reload=passed escape_restore=passed tab_trap=passed compact_widths=850,1000"
    );
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick"]
fn playlist_links_activate_in_order_without_playing_the_row() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, _| {
            super::isolate_playback(music);
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(2, false).tracks(), 1);
            music.active_id = Some(1);
        });
        inline_links_follow_row_order(&mut ui).await;
    })
}

async fn inline_links_follow_row_order(ui: &mut NativeWindow<'_>) {
    use crate::app::{CatalogRequests, Route};
    use crate::catalog::BrowseLink;
    let links = [
        BrowseLink::new("UCfirst", "First artist"),
        BrowseLink::new("UCsecond", "Second artist"),
        BrowseLink::new("MPREalbum", "Album"),
    ];
    let scale = ui.update(|_, window, _| window.scale_factor());
    let device = |n: f32| (n * scale).round() as u32;
    for reverse in [false, true] {
        for (index, expected) in links.iter().enumerate() {
            let queue = ui.update(|music, window, cx| {
                music.account = None;
                music.library.saved = Default::default();
                music.player_open = false;
                music.overlay = None;
                music.back.clear();
                music.catalog_requests = CatalogRequests::new();
                music.pending_navigation = None;
                music.route = Route::Browse(BrowseLink::new("VLkeyboard", "Keyboard playlist"));
                music.page = crate::app::sync::tests::page(2, false);
                music.page.header = crate::catalog::parse_page(&serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Keyboard playlist"}}},"contents":[]}), "Keyboard playlist").unwrap().header;
                for item in &mut music.page.shelves[0].items {
                    let track = item.track_mut().unwrap();
                    track.artist = "First artist & Second artist".into();
                    track.album = Some("Album".into());
                    let run = |link: &BrowseLink| serde_json::json!({"text":link.title,"navigationEndpoint":{"browseEndpoint":{"browseId":link.id}}});
                    let row = crate::app::playback::queue::artist_links::search(&[run(&links[0]),serde_json::json!({"text":" & "}),run(&links[1])]);
                    track.details.credits = row.details.credits;
                    track.details.links = Box::new(links.clone());
                    track.duration = Some(719);
                }
                music.error = None;
                music.notice = None;
                music.rebuild_rows();
                music.detail_list = crate::app::DetailList::new();
                music.detail_list.reset_rows(music.list_rows.len());
                window.resize(size(px(850.), px(560.)));
                window.focus(&music.focus, cx);
                cx.notify();
                (music.library.queue.current().unwrap().id.clone(), music.active_id)
            });
            ui.frame().await;
            let idle = (!reverse && index == 0)
                .then(|| capture_frame(ui.window, ui.cx, "track-controls-idle"));
            if idle.is_some() {
                for (name, position) in [
                    ("track-controls-hover", point(px(500.), px(330.))),
                    ("track-controls-away", point(px(1.), px(70.))),
                ] {
                    ui.hover(position).await;
                    capture_frame(ui.window, ui.cx, name);
                }
            }
            // Five header controls, three sidebar controls, the guest's Sign in,
            // three playlist actions, then the row, its two artists, its album
            // and row actions.
            let mut row_focused = None;
            for step in 0..if reverse { 16 } else { 14 + index } {
                ui.key("tab").await;
                if idle.is_some() && step == 4 {
                    capture_frame(ui.window, ui.cx, "focus-white-button");
                }
                if let Some(idle) = &idle
                    && step == 12
                {
                    let focused = capture_frame(ui.window, ui.cx, "track-controls-focused");
                    let changed = |region: [f32; 4]| {
                        let [x, y, width, height] = region.map(device);
                        let crop = |frame: &image::RgbaImage| {
                            image::imageops::crop_imm(frame, x, y, width, height).to_image()
                        };
                        crop(idle) != crop(&focused)
                    };
                    assert!(
                        !changed([210., 308., 300., 20.]),
                        "Revealing row controls must not move the title"
                    );
                    assert!(
                        changed([675., 310., 110., 40.]),
                        "Keyboard row focus must reveal the action overlay"
                    );
                    row_focused = Some(focused);
                }
            }
            if reverse {
                for _ in index..2 {
                    ui.key("shift-tab").await;
                }
            }
            if !reverse {
                let link = capture_frame(ui.window, ui.cx, &format!("inline-link-{index}"));
                if let Some(row) = &row_focused {
                    // The byline's text is the same in both frames, so a line
                    // that gains many lit pixels is the focused link's underline.
                    let lit = |image: &image::RgbaImage, y: u32| {
                        (device(150.)..device(600.))
                            .filter(|&x| image.get_pixel(x, y)[0] > 120)
                            .count()
                    };
                    assert!(
                        (device(326.)..device(362.))
                            .any(|y| lit(&link, y) >= lit(row, y) + device(30.) as usize),
                        "A focused byline link must be underlined across its text"
                    );
                }
            }
            if !reverse && index == 0 {
                for _ in 0..5 {
                    ui.key("tab").await;
                }
                ui.key("enter").await;
                ui.update(|music, window, _| {
                    assert!(
                        matches!(
                            music.overlay_kind(),
                            Some(crate::app::Overlay::Track { .. })
                        ),
                        "The overlay menu must remain keyboard reachable"
                    );
                    capture(window, "track-controls-menu");
                });
                ui.key("escape").await;
                for _ in 0..5 {
                    ui.key("shift-tab").await;
                }
            }
            ui.key("enter").await;
            ui.update(|music, _, _| {
                assert!(
                    *super::keyboard::destination(music) == Route::Browse(expected.clone()),
                    "Enter must open the inline link in text order, reverse={reverse} index={index}"
                );
                assert_eq!(
                    (
                        music.library.queue.current().unwrap().id.clone(),
                        music.active_id
                    ),
                    queue,
                    "Activating an inline link must not play its row"
                );
                assert!(
                    music.overlay.is_none(),
                    "Inline activation must not open the row menu"
                );
            });
        }
    }
    println!("INLINE_LINKS forward=passed reverse=passed enter=passed row_playback=unchanged");
}

#[cfg(not(target_os = "linux"))]
fn prepare_x11_capture(_: u64) -> (u32, u32) {
    panic!("Pixel captures need X11, so they run only on Linux")
}

#[cfg(target_os = "linux")]
fn prepare_x11_capture(id: u64) -> (u32, u32) {
    unsafe extern "C" {
        fn XOpenDisplay(name: *const libc::c_char) -> *mut libc::c_void;
        fn XGetGeometry(
            display: *mut libc::c_void,
            window: libc::c_ulong,
            root: *mut libc::c_ulong,
            x: *mut libc::c_int,
            y: *mut libc::c_int,
            width: *mut libc::c_uint,
            height: *mut libc::c_uint,
            border: *mut libc::c_uint,
            depth: *mut libc::c_uint,
        ) -> libc::c_int;
        fn XTranslateCoordinates(
            display: *mut libc::c_void,
            source: libc::c_ulong,
            destination: libc::c_ulong,
            source_x: libc::c_int,
            source_y: libc::c_int,
            x: *mut libc::c_int,
            y: *mut libc::c_int,
            child: *mut libc::c_ulong,
        ) -> libc::c_int;
        fn XMoveWindow(
            display: *mut libc::c_void,
            window: libc::c_ulong,
            x: libc::c_int,
            y: libc::c_int,
        ) -> libc::c_int;
        fn XSync(display: *mut libc::c_void, discard: libc::c_int) -> libc::c_int;
        fn XCloseDisplay(display: *mut libc::c_void) -> libc::c_int;
    }
    // The private connection touches only this app's live window and root geometry.
    // Every output pointer refers to a local, and we close the connection on error.
    unsafe {
        let display = XOpenDisplay(std::ptr::null());
        assert!(!display.is_null(), "Connect to X11 for native pixel checks");
        let geometry = |window| {
            let (mut root, mut x, mut y, mut width, mut height, mut border, mut depth) =
                (0, 0, 0, 0, 0, 0, 0);
            let status = XGetGeometry(
                display,
                window,
                &mut root,
                &mut x,
                &mut y,
                &mut width,
                &mut height,
                &mut border,
                &mut depth,
            );
            if status == 0 {
                XCloseDisplay(display);
                panic!("Read X11 geometry for window {window}");
            }
            (root, width, height)
        };
        let (root, width, height) = geometry(id);
        let (_, desktop_width, desktop_height) = geometry(root);
        let (mut x, mut y, mut child) = (0, 0, 0);
        let translated = XTranslateCoordinates(display, id, root, 0, 0, &mut x, &mut y, &mut child);
        if translated == 0 || width > desktop_width || height > desktop_height {
            XCloseDisplay(display);
            panic!(
                "App window {id} ({width}x{height}) must fit the X11 desktop ({desktop_width}x{desktop_height})"
            );
        }
        // ImageMagick clips to the root even for an override-redirect popup.
        // Keep the entire test drawable onscreen without changing its size.
        let left = x.clamp(0, (desktop_width - width) as i32);
        let top = y.clamp(0, (desktop_height - height) as i32);
        if (x, y) != (left, top) {
            XMoveWindow(display, id, left, top);
            XSync(display, 0);
            println!(
                "CAPTURE_X11_POSITION from=({x},{y}) to=({left},{top}) size=({width},{height}) desktop=({desktop_width},{desktop_height})"
            );
        }
        XCloseDisplay(display);
        (width, height)
    }
}

pub(in crate::app) fn capture(window: &gpui::Window, name: &str) -> image::RgbaImage {
    let id = match HasWindowHandle::window_handle(window).unwrap().as_raw() {
        RawWindowHandle::Xcb(handle) => u64::from(handle.window.get()),
        RawWindowHandle::Xlib(handle) => handle.window,
        _ => panic!("Run the pixel regression check on X11, with WAYLAND_DISPLAY unset"),
    };
    let path = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(format!("{name}.png"));
    // The renderer's own thread delivers a presented frame to the X server a little later.
    std::thread::sleep(Duration::from_millis(50));
    let actual = prepare_x11_capture(id);
    let output = std::process::Command::new("import")
        .args(["-window", &id.to_string()])
        .arg(&path)
        .output()
        .expect("Install ImageMagick for native pixel checks");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let image = image::open(&path).unwrap().to_rgba8();
    let viewport = window.viewport_size();
    let scale = window.scale_factor();
    assert_eq!(
        image.dimensions(),
        actual,
        "Capture must contain the app window at its actual X11 dimensions"
    );
    let gpui_size = (
        (f32::from(viewport.width) * scale).round() as u32,
        (f32::from(viewport.height) * scale).round() as u32,
    );
    if actual != gpui_size {
        println!("CAPTURE_X11_GEOMETRY name={name} gpui={gpui_size:?} x11={actual:?}");
    }
    // Comparison loops use the pixels immediately. Keep representative states,
    // rather than dozens of nearly identical PNGs in a quota-limited runtime.
    if (name.starts_with("Lyrics-") || name.starts_with("Related-") || name.starts_with("artist-"))
        && (name.contains("-tab-") || name.contains("-focus-") || name.contains("-tick-"))
        && !(name.starts_with("artist-") && name.ends_with("-focus-0"))
    {
        std::fs::remove_file(path).unwrap();
    }
    image
}

/// Sample in layout coordinates. For single-pixel lines use the full-resolution capture.
fn logical_capture(window: &Window, name: &str) -> image::RgbaImage {
    let frame = capture(window, name);
    if window.scale_factor() == 1. {
        return frame;
    }
    let size = window.viewport_size();
    image::imageops::resize(
        &frame,
        f32::from(size.width).round() as u32,
        f32::from(size.height).round() as u32,
        image::imageops::FilterType::Nearest,
    )
}

impl NativeWindow<'_> {
    pub(super) fn logical_frame(&mut self, name: &str) -> image::RgbaImage {
        self.update(|_, window, _| logical_capture(window, name))
    }
}

pub(super) fn capture_frame(
    window: WindowHandle<Music>,
    cx: &mut AsyncApp,
    name: &str,
) -> image::RgbaImage {
    window
        .update(cx, |_, window, _| capture(window, name))
        .unwrap()
}

fn assert_page_retained(baseline: &image::RgbaImage, image: &image::RgbaImage) {
    assert_eq!(image.dimensions(), baseline.dimensions());
    let body_height = baseline.height().saturating_sub(100);
    let changed = baseline
        .enumerate_pixels()
        .filter(|(x, y, pixel)| *y >= 65 && *y < body_height && image.get_pixel(*x, *y) != *pixel)
        .count();
    let fraction = changed as f64 / f64::from(baseline.width() * (body_height - 65));
    let mut visible = 0;
    let mut missing = 0;
    // Scrollbar thumbs are drawn in solid #aaaaaa and legitimately narrow, move or
    // fade between frames, so their pixels don't count as page content.
    const THUMB: [u8; 3] = [0xaa, 0xaa, 0xaa];
    for (x, y, pixel) in baseline.enumerate_pixels() {
        if y < 65
            || y >= body_height
            || pixel.0[..3] == THUMB
            || pixel.0[..3].iter().all(|channel| *channel < 100)
        {
            continue;
        }
        visible += 1;
        if image.get_pixel(x, y).0[..3]
            .iter()
            .all(|channel| *channel < 50)
        {
            missing += 1;
        }
    }
    assert!(
        visible > 100,
        "The baseline must contain visible page content"
    );
    let missing = missing as f64 / f64::from(visible);
    println!("TAB_PIXELS changed={fraction:.4} missing_content={missing:.4}");
    assert!(
        missing < 0.02,
        "Tab must retain the sidebar, artwork and tab content, missing {missing:.4}"
    );
    assert!(
        fraction < 0.02,
        "Tab must preserve the painted page body, changed {fraction:.4}"
    );
}

async fn scrolled_artist_survives_tab(ui: &mut NativeWindow<'_>, bounds_changes: &Cell<u64>) {
    use crate::app::{ListRow, Route};
    use crate::catalog::{BrowseLink, Collection, Item, PageHeader, Shelf, ShelfLayout};

    let urls = (0..6)
        .map(|index| {
            let url = format!("https://i.ytimg.com/vi/native-tab-{index}/cover.png");
            let image = image::RgbaImage::from_fn(96, 96, |x, y| {
                image::Rgba([80 + index * 25, (x * 2) as u8, (y * 2) as u8, 255])
            });
            super::cache_artwork(&url, image);
            url
        })
        .collect::<Vec<_>>();
    let covers = urls.clone();
    let albums_row = ui.update(|music, window, cx| {
        music.player_open = false;
        music.route = Route::Browse(BrowseLink::new("UCnative-artist", "Synthetic artist"));
        music.page = crate::app::sync::tests::page(5, false);
        music.page.title = "Synthetic artist".into();
        music.page.header = Some(PageHeader {
            collection: Default::default(),
            thumbnail: Some(covers[0].clone()),
            wide_thumbnail: false,
            profile: false,
            banner: None,
            artist: Vec::new(),
            artist_thumbnail: None,
            owner: String::new(),
            owner_link: None,
            owner_thumbnail: None,
            subtitle: "Artist".into(),
            stats: String::new(),
            shuffle: None,
            mix: None,
            suggestions: None,
            related_playlists: None,
            subscribed: None,
            subscription_label: String::new(),
            subscriber_count: String::new(),
            about_views: String::new(),
            recommendations: None,
            description_links: Vec::new(),
        });
        for title in ["Albums", "Singles & EPs", "Videos"] {
            music.page.shelves.push(Shelf {
                rows_per_column: None,
                strapline: String::new(),
                link: None,
                title: title.into(),
                thumbnail: None,
                layout: ShelfLayout::Cards,
                more: None,
                items: covers
                    .iter()
                    .enumerate()
                    .map(|(index, url)| {
                        Item::from(Collection {
                            id: format!("MPREnative-{index}"),
                            title: format!("Album {}", index + 1),
                            subtitle: "2026".into(),
                            thumbnail: Some(url.clone()),
                            details: Default::default(),
                        })
                    })
                    .collect(),
            });
        }
        music.error = None;
        music.notice = None;
        music.rebuild_rows();
        music.detail_list = crate::app::DetailList::new();
        music.detail_list.reset_rows(music.list_rows.len());
        music.shelf_scroll.clear();
        window.resize(size(px(1916.), px(1050.)));
        window.focus(&music.focus, cx);
        cx.notify();
        music
            .list_rows
            .iter()
            .position(|row| matches!(row, ListRow::Shelf(1)))
            .unwrap()
            + 1
    });
    ui.frame().await;
    ui.update(|music, _, cx| {
        music.detail_list.state.scroll_to(gpui::ListOffset {
            item_ix: albums_row,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    ui.frame().await;
    for attempt in 0..100 {
        let loaded = ui.update(|music, _, _| {
            music.artwork.is_idle()
                && urls
                    .iter()
                    .all(|url| music.artwork.get(url, size(px(96.), px(96.))).is_some())
        });
        if loaded {
            break;
        }
        assert!(
            attempt < 99,
            "Synthetic covers must finish loading before pixel comparisons"
        );
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    ui.frame().await;
    for paused in [false, true] {
        ui.update(|music, window, cx| {
            music.playback = Playback::Loaded {
                paused,
                buffering: false,
            };
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let baseline = ui.update(|music, window, _| {
            assert_eq!(
                music.detail_list.state.logical_scroll_top().item_ix,
                albums_row
            );
            logical_capture(window, &format!("artist-{paused}-before"))
        });
        if !paused {
            let deadline = Instant::now() + Duration::from_secs(10);
            let (before, after) = loop {
                let before = wait_for_quiescence(ui.window, ui.cx).await;
                let bounds_before = bounds_changes.get();
                for seconds in 20..25 {
                    send_position(ui, seconds);
                    ui.frame().await;
                }
                let after = ui.update(|music, _, cx| render_counts(music, cx));
                if bounds_changes.get() == bounds_before {
                    break (before, after);
                }
                assert!(
                    Instant::now() < deadline,
                    "Window bounds kept changing during artist position measurement"
                );
                println!("BROWSE_POSITION_MEASUREMENT_RETRY window_bounds_changed=true");
            };
            assert_eq!(
                after.0, before.0,
                "Position samples must reuse the artist page body"
            );
            assert!(after.1 >= before.1 + 5);
            println!(
                "BROWSE_POSITION_RENDERS body=0 bar={} root={}",
                after.1 - before.1,
                after.2 - before.2
            );
        }
        for step in 0..24 {
            let before = ui
                .cx
                .update_window(ui.window.into(), |_, window, cx| window.focused(cx))
                .unwrap();
            ui.key("tab").await;
            let focused = ui.update(|_, window, cx| {
                assert_ne!(
                    window.focused(cx),
                    before,
                    "Tab must advance on a scrolled artist page"
                );
                logical_capture(window, &format!("artist-{paused}-focus-{step}"))
            });
            assert_page_retained(&baseline, &focused);
            // The header's right end is left out: like the web, a focused Sign in pill
            // turns clear inside its ring, which is meant to darken it. Other focus
            // styles move a few percent of a region's bright pixels; an erased region
            // loses most of them.
            for (region, x0, y0, x1, y1) in [
                ("header", 0, 0, baseline.width() - 240, 64),
                ("sidebar", 0, 64, 240, 400),
            ] {
                let bright = |image: &image::RgbaImage| {
                    (y0..y1)
                        .flat_map(|y| (x0..x1).map(move |x| image.get_pixel(x, y)))
                        .filter(|pixel| pixel.0[..3].iter().any(|channel| *channel >= 100))
                        .count()
                };
                let before = bright(&baseline);
                let after = bright(&focused);
                let area = f64::from((x1 - x0) * (y1 - y0));
                println!(
                    "ARTIST_TAB paused={paused} step={step} {region}_bright before={:.6} after={:.6}",
                    before as f64 / area,
                    after as f64 / area
                );
                assert!(
                    before > 100 && after as f64 >= before as f64 * 0.9,
                    "Tab erased {region}"
                );
            }
            if !paused {
                send_position(ui, 30 + step);
                ui.frame().await;
                ui.update(|_, window, _| {
                    assert_page_retained(
                        &baseline,
                        &logical_capture(window, &format!("artist-{paused}-tick-{step}")),
                    );
                });
            }
        }
    }
    let sidebar = ui.update(|music, window, cx| {
        window.resize(size(px(1280.), px(900.)));
        let sidebar = music.sidebar_collapsed;
        music.sidebar_collapsed = false;
        for shelf in &mut music.page.shelves[1..] {
            let Item::Collection(album) = &mut shelf.items[0] else {
                panic!()
            };
            std::sync::Arc::make_mut(album).title =
                "Random Access Memories (Drumless Edition)".into();
        }
        music.rebuild_rows();
        music.detail_list.state.remeasure();
        music.detail_list.state.scroll_to(gpui::ListOffset {
            item_ix: albums_row,
            offset_in_item: px(0.),
        });
        window.focus(&music.focus, cx);
        cx.notify();
        sidebar
    });
    ui.frame().await;
    let shelf_height = ui.update(|music, window, _| {
            let height = f32::from(music.detail_list.state.bounds_for_item(albums_row).unwrap().size.height);
            // The shelf follows the top songs directly (five, so no Show all), so it
            // also carries the web's 32px margin under a list of songs.
            assert!((height - 32. - 347.8).abs() < 1., "A two-line title and one-line subtitle shelf must match the web's 347.8px pitch below the songs' 32px margin, got {height}");
            println!("SHELF_GEOMETRY width=1280 pitch={height:.2} web=347.8");
            capture(window, "shelf-geometry-1280");
            let scroll = &music.shelf_scroll[&1];
            scroll.set_offset(point(-scroll.max_offset().x, px(0.)));
            window.refresh();
            height
        });
    ui.frame().await;
    ui.update(|music, _, _| {
        assert_eq!(
            f32::from(
                music
                    .detail_list
                    .state
                    .bounds_for_item(albums_row)
                    .unwrap()
                    .size
                    .height
            ),
            shelf_height,
            "Scrolling past a wrapped title must not change shelf height"
        );
    });
    artist_revisit_shows_hero(ui).await;
    ui.update(|music, window, cx| {
        music.playback = Playback::Loaded {
            paused: false,
            buffering: false,
        };
        music.sidebar_collapsed = sidebar;
        window.resize(size(px(850.), px(560.)));
        window.focus(&music.focus, cx);
        cx.notify();
    });
    ui.frame().await;
}

async fn artist_revisit_shows_hero(ui: &mut NativeWindow<'_>) {
    use crate::app::{CatalogRequests, CatalogResult, Query, Route};
    use crate::catalog::{Item, ShelfLayout};

    let artist = ui.update(|music, window, cx| {
        music.catalog_requests = CatalogRequests::new();
        music.page_cache.clear();
        music.forward_page = None;
        music.account = None;
        music.library.saved = Default::default();
        music
            .detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        window.focus(&music.focus, cx);
        cx.notify();
        let Route::Browse(artist) = music.route.clone() else {
            panic!()
        };
        let page = music.page.clone();
        music.navigate(Route::Browse(artist.clone()), cx);
        super::navigation::reply(music, page, cx);
        artist
    });
    wait_for_quiescence(ui.window, ui.cx).await;
    let baseline = capture_frame(ui.window, ui.cx, "artist-first-visit-hero");
    // This patch of the decoded photo is clear of the header controls and artist text.
    let hero = image::imageops::crop_imm(&baseline, 1000, 90, 500, 120).to_image();
    let colorful = hero
        .pixels()
        .filter(|pixel| {
            let [r, g, b, _] = pixel.0;
            r.max(g).max(b) - r.min(g).min(b) > 20
        })
        .count();
    assert!(
        colorful > 30_000,
        "First visit must contain the seeded hero photo: {colorful}"
    );
    ui.update(|music, _, cx| {
        // Opened with the mouse, so Tab starts from the top of the window.
        music.keyboard_in_use = false;
        music.navigate(Route::Home, cx);
        let job = music.catalog_requests.pending.try_recv().unwrap();
        assert!(matches!(job.query, Query::Home));
        let mut home = crate::app::sync::tests::page(0, false);
        home.shelves[0].layout = ShelfLayout::Cards;
        home.shelves[0].items.push(Item::from(artist.clone()));
        music.catalog_result(CatalogResult::fixture(job, Ok(home)), cx);
    });
    ui.frame().await;
    // Six header controls and six expanded sidebar controls precede the artist link.
    for _ in 0..13 {
        ui.key("tab").await;
    }
    capture_frame(ui.window, ui.cx, "artist-revisit-link-focused");
    ui.key("enter").await;
    ui.update(|music, _, _| {
        assert!(
            music.route == Route::Browse(artist.clone()),
            "Enter must reopen the artist through the Home link"
        );
        assert!(
            music.catalog_requests.pending.is_empty(),
            "A fresh artist revisit must not fetch again"
        );
        assert!(
            !music.rows.is_empty(),
            "The cached artist must be present before another response"
        );
        assert!(
            music.artwork.is_idle(),
            "Revisit must use decoded artwork without a late image completion"
        );
        assert!(
            music
                .artwork
                .get(
                    music
                        .page
                        .header
                        .as_ref()
                        .unwrap()
                        .thumbnail
                        .as_ref()
                        .unwrap(),
                    size(px(96.), px(96.))
                )
                .is_some()
        );
    });
    // No response, scroll, resize or manual notify after reopening. The cached
    // page and decoded hero must appear in the first redraw.
    ui.frame().await;
    let revisit = capture_frame(ui.window, ui.cx, "artist-revisit-first-frames");
    let revisit = image::imageops::crop_imm(&revisit, 1000, 90, 500, 120).to_image();
    let missing = hero
        .pixels()
        .zip(revisit.pixels())
        .filter(|(before, after)| {
            before.0[..3]
                .iter()
                .zip(&after.0[..3])
                .any(|(a, b)| a.abs_diff(*b) > 6)
        })
        .count();
    println!("ARTIST_REVISIT_HERO changed_pixels={missing}/60000 colorful_baseline={colorful}");
    assert!(
        missing < 600,
        "Cached hero photo must be present in the first presented frames after reopening through a link: {missing}/60000 changed pixels"
    );
}

fn resize_for_render(
    ui: &mut NativeWindow<'_>,
    (width, height): (f32, f32),
    prepare: impl FnOnce(&mut Music, &mut Window, &mut Context<Music>),
) {
    ui.update(|music, window, cx| {
        window.resize(size(px(width), px(height)));
        prepare(music, window, cx);
        cx.notify();
    });
}

fn set_responsive_page(music: &mut Music, route: Route, page: crate::catalog::Page, compact: bool) {
    music.sidebar_collapsed = compact;
    music.account = None;
    music.catalog_requests = crate::app::CatalogRequests::new();
    music.pending_navigation = None;
    music.player_open = false;
    music.library.queue = Default::default();
    music.route = route;
    music.page = page;
    music.error = None;
    music.notice = None;
    music.detail_list = crate::app::DetailList::new();
    music.rebuild_rows();
}

#[test]
#[ignore = "requires an isolated native window; synthetic genre response only"]
fn genre_row_reserves_space_for_the_album_link() -> Result<()> {
    use crate::app::PendingNavigation;
    use crate::catalog::{BrowseLink, Shelf};

    super::navigation::check_cache_window(async |mut ui| {
        let genre = Route::Browse(BrowseLink::new(
            "FEmusic_moods_and_genres_category",
            "African",
        ));
        let album = BrowseLink::new("MPREgenreAlbum", "Rave & Roses Ultra");
        let column = |runs| serde_json::json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        let row = serde_json::json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "flexColumns":[
                column(serde_json::json!([{"text":"Calm Down"}])),
                column(serde_json::json!([
                    {"text":"Rema","navigationEndpoint":{"browseEndpoint":{"browseId":"UCgenreArtist"}}},
                    {"text":" & Selena Gomez • 160M views"}
                ])),
                column(serde_json::json!([
                    {"text":album.title,"navigationEndpoint":{"browseEndpoint":{"browseId":album.id}}}
                ]))
            ]
        }});
        let mut page = crate::app::sync::tests::page(1, false);
        page.title = "African".into();
        page.shelves[0].items = vec![crate::catalog::parse_item(&row).unwrap()];
        page.shelves.push(Shelf {
            title: "Featured playlists".into(),
            ..Default::default()
        });
        ui.update(|music, _, cx| {
            set_responsive_page(music, genre, page, true);
            cx.notify();
        });
        ui.frame().await;
        let album_position = point(px(420.), px(252.));
        ui.hover(album_position).await;
        ui.click(album_position, gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert!(matches!(
                &music.pending_navigation,
                Some(PendingNavigation::Opening(Route::Browse(link))) if link.id == album.id
            ));
        });
    })
}

/// As on the web, hovering a Home Song mixes row shows Like and Dislike beside More.
/// They rate the song without playing it: a guest's Like is kept locally and Dislike
/// asks them to sign in.
#[test]
#[ignore = "requires an isolated native window; synthetic Home response only"]
fn home_song_mixes_rows_rate_songs_on_hover() -> Result<()> {
    use crate::app::SignInPrompt;

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(2, false);
        page.shelves[0].title = "Song mixes".into();
        let track = page.tracks().remove(0);
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(music, Route::Home, page, false);
        });
        ui.frame().await;
        ui.hover(point(px(600.), px(202.))).await;
        ui.click(point(px(665.), px(202.)), gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(music.is_liked(&track), "Like must like the hovered song");
            assert!(
                music.library.queue.current().is_none(),
                "Like must not play it"
            );
        });
        ui.click(point(px(704.), px(202.)), gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                matches!(
                    music.overlay_kind(),
                    Some(Overlay::SignInPrompt(SignInPrompt::Dislike))
                ),
                "A guest's Dislike asks them to sign in"
            );
            assert!(
                music.library.queue.current().is_none(),
                "Dislike must not play it"
            );
        });
    })
}

/// As in a browser, Tab and Shift+Tab bring a clipped carousel column into view, so
/// keyboard focus never moves out of sight.
#[test]
#[ignore = "requires an isolated native window and isolated guest data"]
fn tab_keeps_a_song_mixes_column_in_view() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(12, false);
        page.shelves[0].title = "Song mixes".into();
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(music, Route::Home, page, false);
        });
        ui.frame().await;
        fn scrolled(
            music: &mut crate::app::Music,
            _: &mut Window,
            _: &mut Context<crate::app::Music>,
        ) -> f32 {
            -f32::from(music.shelf_scroll[&0].offset().x)
        }
        // The fourth row of the first column spans y 370..418; its Like sits at x 665.
        ui.hover(point(px(600.), px(394.))).await;
        ui.click(point(px(665.), px(394.)), gpui::MouseButton::Left);
        ui.frame().await;
        ui.hover(point(px(1200.), px(700.))).await;
        assert_eq!(ui.update(scrolled), 0., "the first column starts in view");
        // Dislike, More, then the second column's first row.
        for _ in 0..3 {
            ui.key("tab").await;
        }
        ui.frame().await;
        let next = ui.update(scrolled);
        assert!(
            next > 0.,
            "Tab onto the clipped second column scrolls it in"
        );
        // Left still scrolls the shelf back while focus stays put.
        ui.key("left").await;
        ui.frame().await;
        assert!(ui.update(scrolled) < next, "Left moves the shelf on");
        for _ in 0..3 {
            ui.key("shift-tab").await;
        }
        ui.frame().await;
        assert_eq!(
            ui.update(scrolled),
            0.,
            "Shift+Tab back brings the first column in"
        );
    })
}

/// A guest's Dislike opens its sign-in prompt over the button under the still pointer, and
/// the prompt's message must not sit under the button's "Dislike song" tooltip.
#[test]
#[ignore = "requires an isolated native window and isolated guest data"]
fn dislike_tooltip_stays_off_the_sign_in_prompt() -> Result<()> {
    use super::layout::PlacedHint;
    use crate::app::SignInPrompt;

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(2, false);
        page.shelves[0].title = "Song mixes".into();
        resize_for_render(&mut ui, (1280., 800.), |music, _, cx| {
            cx.set_global(PlacedHint::default());
            set_responsive_page(music, Route::Home, page, false);
        });
        ui.frame().await;
        // Where a tooltip was drawn since the last look, if any was.
        let drawn = async |ui: &mut NativeWindow<'_>| {
            ui.cx
                .background_executor()
                .timer(std::time::Duration::from_millis(800))
                .await;
            ui.frame().await;
            ui.cx
                .update(|cx| cx.global_mut::<PlacedHint>().0.take())
                .map(|(_, hint)| hint)
        };
        // The first row spans y 178..226; its Dislike sits at x 704.
        let (row, dislike) = (point(px(600.), px(202.)), point(px(704.), px(202.)));
        ui.hover(row).await;
        ui.hover(dislike).await;
        assert!(
            drawn(&mut ui).await.is_some(),
            "a hovered Dislike shows its tooltip"
        );
        ui.hover(row).await;
        drawn(&mut ui).await;
        // A click soon after the pointer arrives, before the tooltip would show.
        ui.hover(dislike).await;
        ui.click(dislike, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(matches!(
                music.overlay_kind(),
                Some(Overlay::SignInPrompt(SignInPrompt::Dislike))
            ));
        });
        assert_eq!(
            drawn(&mut ui).await,
            None,
            "no tooltip covers the prompt while the pointer rests"
        );
    })
}

/// A guest's Dislike prompt hangs from the row's Like and Dislike, as on the web. From the
/// keyboard the pointer can rest anywhere, and near the window's right edge a prompt hung
/// from the pointer would cover the row.
#[test]
#[ignore = "requires an isolated native window and isolated guest data"]
fn dislike_prompt_hangs_from_the_rating_buttons() -> Result<()> {
    use crate::app::SignInPrompt;

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(2, false);
        page.shelves[0].title = "Song mixes".into();
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(music, Route::Home, page, false);
        });
        ui.frame().await;
        // The first row spans x 346..782 and y 178..226. Its Like starts at x 647.5 and
        // Dislike ends at y 220.
        ui.hover(point(px(600.), px(202.))).await;
        ui.click(point(px(665.), px(202.)), gpui::MouseButton::Left);
        ui.frame().await;
        ui.hover(point(px(1200.), px(700.))).await;
        ui.key("tab").await;
        ui.key("enter").await;
        let prompt = |music: &mut Music, window: &Window| {
            assert!(
                matches!(
                    music.overlay_kind(),
                    Some(Overlay::SignInPrompt(SignInPrompt::Dislike))
                ),
                "Dislike asks a guest to sign in"
            );
            assert!(music.library.queue.current().is_none(), "nothing plays");
            let pair = music
                .overlay
                .as_ref()
                .and_then(crate::app::OpenOverlay::button_bounds)
                .expect("the prompt hangs from Like and Dislike");
            // The first song's Like starts 134.5 px from the right of its column.
            // The 36 px buttons are centered in a 48 px row.
            let column = music.shelf_scroll[&0].bounds_for_item(0).unwrap();
            assert_eq!(pair.left(), column.right() - px(134.5));
            assert_eq!(
                window.pixel_snap(pair.bottom() - column.top()),
                window.pixel_snap(px(42.))
            );
        };
        ui.update(|music, window, _| prompt(music, window));
        ui.key("escape").await;
        let dislike = point(px(704.), px(202.));
        ui.hover(dislike).await;
        ui.click(dislike, gpui::MouseButton::Left);
        ui.update(|music, window, _| prompt(music, window));
        ui.frame().await;
        // The page stays live under the prompt, as on the web.
        let liked = |music: &mut Music| music.library.liked.iter().len();
        let before = ui.update(|music, _, _| liked(music));
        ui.click(point(px(665.), px(202.)), gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert!(music.overlay.is_none(), "a press outside closes the prompt");
            assert_eq!(liked(music), before - 1, "and still reaches Like");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic artist response only"]
fn narrow_top_songs_truncate_each_byline_column() -> Result<()> {
    use crate::app::PendingNavigation;
    use crate::catalog::{BrowseLink, Shelf, ShelfLayout};

    super::navigation::check_cache_window(async |mut ui| {
        let album = BrowseLink::new("MPREtopSongAlbum", "Top song album");
        let column = |runs| serde_json::json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        let row = serde_json::json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "flexColumns":[
                column(serde_json::json!([{"text":"Get Lucky"}])),
                column(serde_json::json!([
                    {"text":"Daft Punk","navigationEndpoint":{"browseEndpoint":{"browseId":"UCtopSongArtist"}}},
                    {"text":", Pharrell Williams & Nile Rodgers".repeat(8)}
                ])),
                column(serde_json::json!([{"text":"1.9B plays"}])),
                column(serde_json::json!([
                    {"text":album.title,"navigationEndpoint":{"browseEndpoint":{"browseId":album.id}}}
                ]))
            ]
        }});
        let mut page = crate::app::sync::tests::page(1, false);
        page.title = "Artist".into();
        page.header = crate::catalog::parse_page(
            &serde_json::json!({"header": {"musicImmersiveHeaderRenderer": {
                "title": {"runs": [{"text": "Artist"}]}
            }}, "contents": []}),
            "Artist",
        )
        .unwrap()
        .header;
        page.shelves = vec![Shelf {
            title: "Top songs".into(),
            layout: ShelfLayout::Songs,
            items: vec![crate::catalog::parse_item(&row).unwrap()],
            ..Default::default()
        }];
        resize_for_render(&mut ui, (850., 800.), |music, _, _| {
            set_responsive_page(
                music,
                Route::Browse(BrowseLink::new("UCtopSongs", "Artist")),
                page,
                true,
            );
        });
        ui.frame().await;
        ui.frame().await;
        // The album keeps the last third of the byline instead of following the whole artist
        // list, and makes room for the hovered row's buttons instead of lying under them.
        let album_position = ui.update(|music, _, _| {
            let list = &music.detail_list.state;
            let row = list.bounds_for_item(list.item_count() - 1).unwrap();
            point(row.right() - px(270.), row.top() + px(38.))
        });
        ui.hover(album_position).await;
        ui.click(album_position, gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert!(matches!(
                &music.pending_navigation,
                Some(PendingNavigation::Opening(Route::Browse(link))) if link.id == album.id
            ));
        });
    })
}

/// Home's Song mixes rows put the artist link, a separator and the plays in one
/// byline column as separate runs. Each run is its own text element, rounded up to
/// whole pixels, and the column must leave room for that, or a row with plenty of
/// space cuts its plays to "76M pla…". Plays that don't fit beside a long album are left
/// out rather than cut to a different number.
#[test]
#[ignore = "requires an isolated native window; synthetic Home response only"]
fn home_song_bylines_show_plays_whole_or_not_at_all() -> Result<()> {
    use crate::catalog::{BrowseLink, CreditRun, Item, Track};

    super::navigation::check_cache_window(async |mut ui| {
        let render = async |ui: &mut NativeWindow<'_>,
                            artist: Vec<CreditRun>,
                            album: &str,
                            name: &str| {
            let mut track: Track = serde_json::from_value(
                serde_json::json!({"id":"abcdefghijk","title":"Amnesia","artist":"Dalvin La Melodia"}),
            )
            .unwrap();
            track.details.byline_columns = Some(Box::new([
                artist,
                vec![CreditRun::Link(BrowseLink::new("MPREsongMixAlbum", album))],
            ]));
            let mut page = crate::app::sync::tests::page(0, false);
            page.shelves[0].title = "Song mixes".into();
            page.shelves[0].items = vec![Item::from(track)];
            resize_for_render(ui, (1280., 800.), |music, _, _| {
                set_responsive_page(music, Route::Home, page, false);
            });
            ui.frame().await;
            ui.hover(point(px(1279.), px(799.))).await;
            let image = capture_frame(ui.window, ui.cx, name);
            // The byline's ink, which moves by subpixels between runs but keeps its amount
            // unless a run is cut short.
            let scale = ui.update(|_, window, _| window.scale_factor());
            let device = |from: f32, to: f32| (from * scale) as u32..(to * scale) as u32;
            device(200., 225.)
                .flat_map(|y| device(400., 900.).map(move |x| (x, y)))
                .map(|(x, y)| u64::from(image.get_pixel(x, y).0[1]))
                .sum::<u64>()
        };
        let artist = || CreditRun::Link(BrowseLink::new("UCsongMixArtist", "Dalvin La Melodia"));
        let counted = || {
            vec![
                artist(),
                CreditRun::Plain(" • ".into()),
                CreditRun::Plain("76M plays".into()),
            ]
        };
        for zoom in ["100", "90", "80", "75"] {
            let linked = render(&mut ui, counted(), "Amnesia", "home-song-byline-linked").await;
            let plain = render(
                &mut ui,
                vec![CreditRun::Plain("Dalvin La Melodia • 76M plays".into())],
                "Amnesia",
                "home-song-byline-plain",
            )
            .await;
            println!("HOME_SONG_BYLINE_INK zoom={zoom} linked={linked} plain={plain}");
            assert!(
                linked.abs_diff(plain) * 50 < plain,
                "A Song mixes row with room to spare must show its plays whole at {zoom}%, not \"76M pla…\": ink linked={linked} plain={plain}"
            );
            ui.key("ctrl--").await;
        }
        ui.key("ctrl-0").await;
        let album = "Amnesia ".repeat(12);
        let crowded = render(&mut ui, counted(), &album, "home-song-byline-crowded").await;
        let uncounted = render(
            &mut ui,
            vec![artist()],
            &album,
            "home-song-byline-uncounted",
        )
        .await;
        println!("HOME_SONG_BYLINE_INK crowded={crowded} uncounted={uncounted}");
        assert_eq!(
            crowded, uncounted,
            "Plays that don't fit must leave the same line as a song without plays"
        );
    })
}

/// An album's songs credit everyone on them, and a phone-width row has no room for it all.
/// The names end early so the plays after them stay readable.
#[test]
#[ignore = "requires an isolated native window; synthetic album response only"]
fn narrow_album_rows_shorten_credits_before_plays() -> Result<()> {
    use crate::catalog::BrowseLink;

    super::navigation::check_cache_window(async |mut ui| {
        let credits = "Florilegium, Ashley Solomon, Rodolfo Richter & Jennifer Morsches";
        let render = async |ui: &mut NativeWindow<'_>, plays: &str, name: &str| {
            let column = |text: &str| serde_json::json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":text}]}}});
            let row = serde_json::json!({"musicResponsiveListItemRenderer":{
                "playlistItemData": {"videoId": "abcdefghijk"},
                "flexColumns": [column("Concerto"), column(credits), column(plays)]
            }});
            let mut page = crate::app::sync::tests::page(0, false);
            page.shelves[0].items = vec![crate::catalog::parse_item(&row).unwrap()];
            resize_for_render(ui, (420., 800.), |music, _, _| {
                set_responsive_page(
                    music,
                    Route::Browse(BrowseLink::new("MPREalbumRowPlays", "Album")),
                    page,
                    false,
                );
            });
            ui.frame().await;
            ui.hover(point(px(419.), px(799.))).await;
            capture_frame(ui.window, ui.cx, name)
        };
        let counted = render(&mut ui, "250 plays", "album-row-counted").await;
        let uncounted = render(&mut ui, "", "album-row-uncounted").await;
        assert!(
            counted != uncounted,
            "An album row with long credits must still show its plays"
        );
    })
}

/// Songs in History and Library name their album after the artist, and its name opens it.
#[test]
#[ignore = "requires an isolated native window; synthetic history only"]
fn a_history_song_opens_its_album() -> Result<()> {
    use crate::app::PendingNavigation;
    use crate::catalog::{BrowseLink, Item, Track};

    super::navigation::check_cache_window(async |mut ui| {
        let album = BrowseLink::new("MPREhistoryAlbum", "Discovery");
        let track: Track = serde_json::from_value(serde_json::json!({
            "id":"abcdefghijk","title":"Digital Love","artist":"Daft Punk","album":album.title,
            "details":{"plays":"300M plays","links":[album]}
        }))
        .unwrap();
        let mut page = crate::app::sync::tests::page(0, false);
        page.shelves[0].items = vec![Item::from(track)];
        resize_for_render(&mut ui, (850., 800.), |music, _, _| {
            set_responsive_page(music, Route::Recent, page, true);
        });
        ui.frame().await;
        ui.frame().await;
        let name = ui.update(|music, _, _| {
            let list = &music.detail_list.state;
            let row = list.bounds_for_item(list.item_count() - 1).unwrap();
            point(row.left() + px(238.), row.top() + px(44.))
        });
        ui.hover(name).await;
        ui.click(name, gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert!(matches!(
                &music.pending_navigation,
                Some(PendingNavigation::Opening(Route::Browse(link))) if link.id == album.id
            ));
        });
    })
}

/// An album by several artists names them all above its cover. Each name opens its own artist.
#[test]
#[ignore = "requires an isolated native window; synthetic album response only"]
fn each_album_artist_opens_their_own_page() -> Result<()> {
    use crate::app::PendingNavigation;
    use crate::catalog::BrowseLink;

    super::navigation::check_cache_window(async |mut ui| {
        let artist = |id: &str, name: &str| serde_json::json!({"text":name,"navigationEndpoint":{"browseEndpoint":{"browseId":id}}});
        let page = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                "title":{"runs":[{"text":"Shared album"}]},
                "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                    {"url":"https://lh3.googleusercontent.com/shared","width":544,"height":544}
                ]}}},
                "straplineTextOne":{"runs":[
                    artist("UCfirstArtist", "First artist"),
                    {"text":" & "},
                    artist("UCsecondArtist", "Other artist")
                ]},
                "subtitle":{"runs":[{"text":"Album"}]}
            }},"contents":[]}),
            "Shared album",
        )
        .unwrap();
        for (offset, id) in [(-50., "UCfirstArtist"), (50., "UCsecondArtist")] {
            resize_for_render(&mut ui, (420., 800.), |music, _, _| {
                set_responsive_page(
                    music,
                    Route::Browse(BrowseLink::new("MPREsharedAlbum", "Shared album")),
                    page.clone(),
                    false,
                );
            });
            ui.frame().await;
            let name = point(px(210. + offset), px(96.));
            ui.hover(name).await;
            ui.click(name, gpui::MouseButton::Left);
            ui.update(|music, _, _| {
                assert!(matches!(
                    &music.pending_navigation,
                    Some(PendingNavigation::Opening(Route::Browse(link))) if link.id == id
                ));
            });
        }
    })
}

/// A wide Top songs row ends its title column with the explicit badge, a column gap
/// before the artist, as on the web. A long title stops short of the badge.
#[test]
#[ignore = "requires an isolated native window; synthetic artist response only"]
fn top_songs_explicit_badge_keeps_a_gap_on_both_sides() -> Result<()> {
    use crate::catalog::{BrowseLink, Shelf, ShelfLayout};

    super::navigation::check_cache_window(async |mut ui| {
        let column = |text: &str| serde_json::json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":text}]}}});
        let row = serde_json::json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "badges":[{"musicInlineBadgeRenderer":{"icon":{"iconType":"MUSIC_EXPLICIT_BADGE"}}}],
            "flexColumns":[
                column(&"Paranoid Android ".repeat(6)),
                column("Radiohead"),
                column("2.4B plays"),
                column("Pablo Honey"),
            ]
        }});
        let mut page = crate::app::sync::tests::page(1, false);
        page.title = "Artist".into();
        page.header = crate::catalog::parse_page(
            &serde_json::json!({"header": {"musicImmersiveHeaderRenderer": {
                "title": {"runs": [{"text": "Artist"}]}
            }}, "contents": []}),
            "Artist",
        )
        .unwrap()
        .header;
        page.shelves = vec![Shelf {
            title: "Top songs".into(),
            layout: ShelfLayout::Songs,
            items: vec![crate::catalog::parse_item(&row).unwrap()],
            ..Default::default()
        }];
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(
                music,
                Route::Browse(BrowseLink::new("UCtopSongs", "Artist")),
                page,
                true,
            );
        });
        ui.frame().await;
        ui.frame().await;
        ui.hover(point(px(1.), px(400.))).await;
        let row = ui.update(|music, _, _| {
            let list = &music.detail_list.state;
            list.bounds_for_item(list.item_count() - 1).unwrap()
        });
        let image = capture_frame(ui.window, ui.cx, "top-songs-explicit");
        let (top, bottom) = (f32::from(row.top()) as u32, f32::from(row.bottom()) as u32);
        let lit =
            |x: u32| (top..bottom).any(|y| image.get_pixel(x, y).0[..3].iter().all(|&c| c > 90));
        // Runs of drawn columns split at gaps wider than a word space: the art, the title,
        // the badge, the artist.
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for x in (f32::from(row.left()) as u32..f32::from(row.right()) as u32).filter(|&x| lit(x)) {
            match runs.last_mut() {
                Some(run) if x - run.1 < 8 => run.1 = x,
                _ => runs.push((x, x)),
            }
        }
        let [_, title, badge, artist, ..] = runs[..] else {
            panic!("expected art, title, badge and artist runs, got {runs:?}");
        };
        assert!(
            (11..=16).contains(&(badge.1 - badge.0))
                && badge.0 - title.1 >= 12
                && artist.0 - badge.1 >= 12,
            "the badge needs a column gap before and after it: {runs:?}"
        );
    })
}

/// As on the web, Home's Song mixes mark the current song: its row takes a 10% white
/// fill and its thumbnail the play-state glyph over a scrim.
#[test]
#[ignore = "requires an isolated native window; synthetic Home response only"]
fn home_song_mixes_mark_the_current_song() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(2, false);
        page.shelves[0].title = "Song mixes".into();
        let tracks = page.tracks();
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(music, Route::Home, page, false);
            music.library.queue.replace(tracks, 0);
        });
        ui.frame().await;
        ui.hover(point(px(1279.), px(799.))).await;
        let idle = ui.logical_frame("home-song-mixes-idle");
        ui.update(|music, _, cx| {
            music.active_id = Some(1);
            cx.notify();
        });
        ui.frame().await;
        let current = ui.logical_frame("home-song-mixes-current");
        let changed = idle
            .enumerate_pixels()
            .filter(|(x, y, pixel)| current.get_pixel(*x, *y) != *pixel)
            .map(|(x, y, _)| (x, y))
            .collect::<Vec<_>>();
        let left = changed.iter().map(|p| p.0).min().unwrap_or_default();
        let right = changed.iter().map(|p| p.0).max().unwrap_or_default();
        let top = changed.iter().map(|p| p.1).min().unwrap_or_default();
        let bottom = changed.iter().map(|p| p.1).max().unwrap_or_default();
        assert!(
            right - left > 400 && bottom - top + 1 == 48,
            "The current song's whole 48px row must change, not {left}..{right} x {top}..{bottom}"
        );
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to check keyboard focus"]
fn guest_history_sign_in_stays_above_the_player() -> Result<()> {
    use crate::app::window::Network;

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (360., 480.), |music, window, cx| {
            music.account = None;
            music.clear_account_state(cx);
            music.library.queue.replace(music.page.tracks(), 0);
            music.navigate(Route::Recent, cx);
            music.network =
                Network::Offline(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        let before = ui.logical_frame("empty-history");
        // Sign in is the only page control between the header and the raised player.
        for _ in 0..10 {
            ui.key("tab").await;
            let after = ui.logical_frame("history-sign-in");
            if let Some((l, t, r, b)) = new_ring_bounds(&before, &after, (90, 64, 270, 388)) {
                assert!(r - l >= 87 && b - t >= 35, "Sign in focus is clipped");
                return;
            }
        }
        panic!("Tab never showed focus on the History sign-in button");
    })
}

/// A guest's Library adds History beside Sign in. At the 360px minimum window the whole
/// pill and its focus ring fit before the page scrollbar.
#[test]
#[ignore = "requires an isolated native window and guest data"]
fn guest_library_header_fits_sign_in_at_the_minimum_width() -> Result<()> {
    // The rightmost run of the pill's #f1f1f1 at its middle row, from the end of its label.
    fn pill_end(image: &image::RgbaImage) -> (u32, u32) {
        let pill = |x: u32| image.get_pixel(x, 32).0[..3].iter().all(|&c| c > 220);
        let end = (0..image.width()).rev().find(|&x| pill(x)).unwrap();
        let start = (0..end).rev().find(|&x| !pill(x)).unwrap() + 1;
        (start, end)
    }

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (360., 600.), |music, window, cx| {
            set_responsive_page(
                music,
                Route::Home,
                crate::app::sync::tests::page(1, false),
                true,
            );
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        ui.hover(point(px(1.), px(90.))).await;
        let home = pill_end(&ui.logical_frame("guest-home-header-360"));
        ui.key("g").await;
        ui.key("l").await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(matches!(music.route, Route::Saved) && music.account.is_none());
        });
        let library = pill_end(&ui.logical_frame("guest-library-header-360"));
        assert!(
            library.1 + 2 < 360 - crate::app::pages::SCROLLBAR_WIDTH as u32
                && library.1 - library.0 == home.1 - home.0,
            "The scrollbar must clear Sign in and its focus ring: library={library:?} home={home:?}"
        );
    })
}

/// Tab reaches every name in a Top songs credit. A name past the column's clip takes
/// priority while it has keyboard focus, so its underline shows before Enter opens it.
#[test]
#[ignore = "requires an isolated native window; synthetic artist response only"]
fn a_focused_clipped_credit_link_comes_into_view() -> Result<()> {
    use crate::catalog::{BrowseLink, Shelf, ShelfLayout};

    super::navigation::check_cache_window(async |mut ui| {
        let names = ["Daft Punk", "Pharrell Williams", "Nile Rodgers"];
        let artist = |index: usize| serde_json::json!({"text":names[index],"navigationEndpoint":{"browseEndpoint":{"browseId":format!("UCcredit{index}")}}});
        let column = |runs| serde_json::json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        let row = serde_json::json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"abcdefghijk"},
            "flexColumns":[
                column(serde_json::json!([{"text":"Get Lucky"}])),
                column(serde_json::json!([artist(0),{"text":", "},artist(1),{"text":" & "},artist(2)])),
                column(serde_json::json!([{"text":"1.9B plays"}])),
                column(serde_json::json!([{"text":"Top song album","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREcreditAlbum"}}}]))
            ]
        }});
        let mut page = crate::app::sync::tests::page(1, false);
        page.title = "Artist".into();
        page.header = crate::catalog::parse_page(
            &serde_json::json!({"header": {"musicImmersiveHeaderRenderer": {
                "title": {"runs": [{"text": "Artist"}]}
            }}, "contents": []}),
            "Artist",
        )
        .unwrap()
        .header;
        page.shelves = vec![Shelf {
            title: "Top songs".into(),
            layout: ShelfLayout::Songs,
            items: vec![crate::catalog::parse_item(&row).unwrap()],
            ..Default::default()
        }];
        resize_for_render(&mut ui, (1280., 800.), |music, window, cx| {
            set_responsive_page(
                music,
                Route::Browse(BrowseLink::new("UCcreditSongs", "Artist")),
                page,
                false,
            );
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        ui.hover(point(px(1.), px(90.))).await;
        let mut row = None;
        for _ in 0..32 {
            ui.key("tab").await;
            row = ui.update(|music, window, cx| {
                let list = &music.detail_list;
                let item = list.state.item_count() - 1;
                (list.focused_item(window, cx) == Some(item))
                    .then(|| list.state.bounds_for_item(item).unwrap())
            });
            if row.is_some() {
                break;
            }
        }
        let row = row.expect("Tab must reach the song row");
        let scale = ui.update(|_, window, _| window.scale_factor());
        let device = |n: f32| (n * scale).round() as u32;
        let (top, bottom) = (device(row.top().into()), device(row.bottom().into()));
        let row_focused = capture_frame(ui.window, ui.cx, "credit-row-focused");
        ui.key("tab").await;
        let first = capture_frame(ui.window, ui.cx, "credit-first-focused");
        ui.key("tab").await;
        let second = capture_frame(ui.window, ui.cx, "credit-second-focused");
        // Focus moving off the first name starts the artist column, which is 106.8px wide here.
        let left = (0..first.width())
            .find(|&x| (top..bottom).any(|y| first.get_pixel(x, y) != second.get_pixel(x, y)))
            .unwrap();
        let width = device(106.);
        let underline = |image: &image::RgbaImage| {
            (top..bottom)
                .map(|y| {
                    let mut run = 0;
                    let mut longest = 0;
                    for x in left..left + width {
                        run = if image.get_pixel(x, y)[0] > 120 {
                            run + 1
                        } else {
                            0
                        };
                        longest = longest.max(run);
                    }
                    longest
                })
                .max()
                .unwrap()
        };
        let column = |image: &image::RgbaImage| {
            let inset = device(4.);
            image::imageops::crop_imm(image, left, top + inset, width, bottom - top - 2 * inset)
                .to_image()
        };
        ui.key("tab").await;
        let third = capture_frame(ui.window, ui.cx, "credit-third-focused");
        assert!(
            underline(&third) >= device(60.),
            "The focused third name must show its underline in the column, longest run {}",
            underline(&third)
        );
        ui.key("tab").await;
        let past = capture_frame(ui.window, ui.cx, "credit-past-focused");
        assert!(
            column(&past) == column(&row_focused),
            "The credit must return to its resting layout once focus moves on"
        );
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|music, _, _| {
            assert!(
                matches!(super::keyboard::destination(music), Route::Browse(link) if link.id == "UCcredit2"),
                "Enter must open the focused third name"
            );
        });
    })
}

async fn home_chips_and_narrow_error(ui: &mut NativeWindow<'_>) {
    let chip = |label, selected, params| {
        serde_json::json!({"chipCloudChipRenderer": {
            "text":{"simpleText":label}, "isSelected":selected,
            "navigationEndpoint":{"browseEndpoint":{"browseId":"FEmusic_home","params":params}},
            "onDeselectedCommand":{"browseEndpoint":{"browseId":"FEmusic_home","params":"all-filter"}}
        }})
    };
    let response = serde_json::json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
        "sectionListRenderer":{"contents":[],"header":{"chipCloudRenderer":{"chips":[
            chip("Relax", true, "relax-filter"), chip("Focus", false, "focus-filter")
        ]}}}
    }}}]}}});
    resize_for_render(ui, (956., 1050.), |music, _, _| {
        music.player_open = false;
        music.playback = Playback::Stopped;
        music.route = crate::app::Route::Home;
        music.catalog_requests.cancel(CatalogTarget::Page);
        music.page = crate::catalog::parse_home(&response, "Home").unwrap();
        assert_eq!(music.page.chips.len(), 2);
        music.page.shelves = crate::app::sync::tests::page(1, false).shelves;
        music.rebuild_rows();
        music
            .detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        music.notice = None;
        music.error = Some("Could not load Home: error sending request for url (https://music.youtube.com/youtubei/v1/browse): client error (Connect): dns error: failed to lookup address information".into());
    });
    ui.frame().await;
    capture_frame(ui.window, ui.cx, "home-chips-network-error-956");
    // The dismiss control stays at the right of the constrained content column.
    let position = ui.update(|music, window, _| {
        let layout = music.page_layout(window);
        point(
            window.viewport_size().width - px(layout.inset + 20.),
            px(84.),
        )
    });
    ui.click(position, gpui::MouseButton::Left);
    ui.frame().await;
    ui.update(|music, window, cx| {
        assert!(
            music.error.is_none(),
            "The visible dismiss button must accept a click at 956px"
        );
        capture(window, "home-chips-dismissed-956");
        // This browse row used to add a second hover style to navigation().
        music.route = crate::app::Route::Browse(crate::catalog::BrowseLink::new(
            "FEmusic_moods_and_genres",
            "Moods",
        ));
        music.page = crate::app::sync::tests::page(0, false);
        music.page.shelves[0].items.push(crate::catalog::Item::from(
            crate::catalog::BrowseLink::new("FEmusic_home", "Home"),
        ));
        music.rebuild_rows();
        cx.notify();
        println!("DEBUG_HOME_CHIPS rendered=true narrow_error_dismissed=true");
    });
    ui.frame().await;
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read Home chips"]
fn home_filter_chips_match_web_while_held() -> Result<()> {
    use crate::catalog::{BrowseChoice, BrowseLink};

    super::navigation::check_cache_window(async |mut ui| {
        let chip = point(px(187.), px(118.));
        let outside = point(px(330.), px(118.));
        for selected in [false, true] {
            ui.update(|music, _, cx| {
                let mut page = crate::app::sync::tests::page(1, false);
                page.chips = vec![BrowseChoice {
                    label: "Energize".into(),
                    selected,
                    target: BrowseLink::new("FEmusic_home", "Home"),
                }];
                set_responsive_page(music, Route::Home, page, true);
                cx.notify();
            });
            ui.frame().await;
            ui.hover(chip).await;
            let hover = ui.logical_frame("home-chip-hover");
            ui.press(chip).await;
            let held = ui.logical_frame("home-chip-held");
            let at = |image: &image::RgbaImage| image.get_pixel(187, 118)[0];
            let background = hover.get_pixel(330, 118)[0] as f32;
            let blend = |opacity: f32| (255. * opacity + background * (1. - opacity)) as u8;
            if selected {
                assert_eq!(at(&hover), 255);
                assert!(at(&held).abs_diff(blend(0.7)) <= 1);
            } else {
                assert!(at(&hover).abs_diff(blend(0.2)) <= 1);
                assert_eq!(at(&held), at(&hover));
            }
            ui.drag_to(outside).await;
            ui.release(outside);
        }
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick"]
fn search_rows_and_explore_tiles_match_the_web_at_each_breakpoint() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        search_song_rows(&mut ui).await;
        responsive_search(&mut ui).await;
        responsive_explore(&mut ui).await;
    })
}

async fn search_song_rows(ui: &mut NativeWindow<'_>) {
    let route = Route::Search(crate::app::Search {
        query: "Synthetic search".into(),
        filter: crate::search::SearchFilter::Songs,
        scope: crate::search::SearchScope::Catalog,
        params: None,
    });
    let mut page = crate::app::sync::tests::page(3, false);
    for item in &mut page.shelves[0].items {
        if let Some(track) = item.track_mut() {
            track.duration = Some(266);
            track.details.byline = Some("Synthetic artist • Album • 4:26".into());
        }
    }
    for (width, inset) in [(956., 62.), (1920., 410.)] {
        resize_for_render(ui, (width, 1050.), |music, window, cx| {
            set_responsive_page(music, route.clone(), page.clone(), false);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        let baseline = capture_frame(ui.window, ui.cx, &format!("search-songs-{width}"));
        // The 6 px margins around the filters and each 1 px divider snap independently.
        let (column, top, height, pitch) = ui.update(|_, window, _| {
            let snap = |n| super::device_pixel(window, n);
            let column = snap(240.) + snap(inset)..baseline.width() - snap(inset);
            let top = snap(160.) + 2 * snap(6.);
            (column, top, snap(80.), snap(80.) + snap(1.))
        });
        for row in 0..3 {
            let y = top + row * pitch + height;
            let separator = baseline.get_pixel(column.start, y);
            assert!(
                separator.0[0] > baseline.get_pixel(column.start, y - 1).0[0] + 15,
                "{width} {column:?} {y}"
            );
            assert!(
                column
                    .clone()
                    .all(|x| baseline.get_pixel(x, y) == separator)
            );
        }
        ui.update(|music, _, cx| {
            let track = music
                .page
                .shelves
                .iter_mut()
                .flat_map(|shelf| &mut shelf.items)
                .next()
                .and_then(crate::catalog::Item::track_mut)
                .expect("Expected a song search result");
            // Only the byline should display duration in search results.
            track.duration = Some(600);
            cx.notify();
        });
        ui.frame().await;
        let changed = capture_frame(ui.window, ui.cx, &format!("search-duration-{width}"));
        // Filter-chip hover can settle between frames; compare all song-row pixels.
        assert!(
            (top..top + 3 * pitch).all(|y| {
                column
                    .clone()
                    .all(|x| baseline.get_pixel(x, y) == changed.get_pixel(x, y))
            }),
            "Search must not repeat duration in a column"
        );
    }
    println!("SEARCH_ROWS widths=956,1920 duration=byline_only");
}

async fn responsive_search(ui: &mut NativeWindow<'_>) {
    use crate::app::Search;
    use crate::catalog::{Item, ShelfLayout};
    use crate::search::{SearchFilter, SearchScope};
    let route = Route::Search(Search {
        query: "daft punk".into(),
        filter: SearchFilter::All,
        scope: SearchScope::Catalog,
        params: None,
    });
    let mut page = crate::app::sync::tests::page(3, false);
    let artist = crate::catalog::parse_page(&serde_json::json!({"contents":[{"musicCardShelfRenderer":{
        "title":{"runs":[{"text":"Daft Punk","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
        "subtitle":{"simpleText":"Artist • 67.4M monthly audience"},
        "buttons":[
            {"buttonRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"command":{"watchPlaylistEndpoint":{"playlistId":"RDAOshuffle"}}}},
            {"buttonRenderer":{"icon":{"iconType":"MIX"},"command":{"watchPlaylistEndpoint":{"playlistId":"RDEMmix"}}}}
        ]
    }}]}), "Top result").unwrap().shelves.remove(0).items.remove(0);
    assert!(matches!(&artist, Item::Collection(_)));
    page.shelves[0].items.insert(0, artist);
    page.shelves[0].layout = ShelfLayout::Featured;
    // A top result's shelf is titled by its related heading; this one has none.
    page.shelves[0].title.clear();
    for (width, compact, left, column, height) in [
        (956., false, 302, 592, 396),
        (956., true, 154, 720, 396),
        (1280., false, 330, 860, 232),
        (1920., false, 650, 860, 232),
    ] {
        resize_for_render(ui, (width, 900.), |music, window, cx| {
            set_responsive_page(music, route.clone(), page.clone(), compact);
            music
                .search
                .update(cx, |search, cx| search.set_query("daft punk".into(), cx));
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        let image = ui.logical_frame(&format!("responsive-search-{width}-{compact}"));
        // The card starts 24px below the guest's 44px filter row and the header.
        let x = left + column / 2;
        assert!(
            image.get_pixel(x, 136).0[0] > 3,
            "Top-result background must span the search column"
        );
        assert!(
            image.get_pixel(x, 132 + height - 4).0[0] > 3,
            "Top-result card must use the web's height"
        );
        assert_eq!(
            image.get_pixel(x, 132 + height + 2).0[0],
            3,
            "Top-result card must end at the web's height"
        );
        println!(
            "RESPONSIVE_SEARCH width={width} mini={compact} left={left} column={column} card_height={height}"
        );
    }
}

async fn responsive_explore(ui: &mut NativeWindow<'_>) {
    use crate::catalog::{BrowseLink, Item, Shelf, ShelfLayout};
    let mut page = crate::app::sync::tests::page(6, false);
    page.shelves.insert(
        0,
        Shelf {
            rows_per_column: None,
            strapline: String::new(),
            link: None,
            title: String::new(),
            thumbnail: None,
            items: [
                ("FEmusic_new_releases", "New releases"),
                ("FEmusic_charts", "Charts"),
                ("FEmusic_moods_and_genres", "Moods & genres"),
                ("FEmusic_podcasts", "Podcasts"),
            ]
            .into_iter()
            .map(|(id, title)| Item::from(BrowseLink::new(id, title)))
            .collect(),
            layout: ShelfLayout::Cards,
            more: None,
        },
    );
    for (width, left, top, tile_width, height) in [
        (400., 16, 88, 176, 88),
        (935., 134, 96, 361, 88),
        (936., 302, 96, 131, 103),
        (956., 302, 96, 136, 103),
        (1149., 302, 96, 184, 88),
        (1150., 346, 96, 156, 129),
        (1280., 346, 96, 189, 110),
        (1920., 346, 104, 349, 132),
    ] {
        resize_for_render(ui, (width, 900.), |music, _, _| {
            set_responsive_page(music, Route::Explore, page.clone(), false);
        });
        ui.frame().await;
        let image = ui.logical_frame(&format!("responsive-explore-{width}"));
        let x = left + tile_width / 2;
        assert_eq!(image.get_pixel(x, top - 1).0[0], 3);
        assert!(image.get_pixel(x, top).0[0] > 3);
        assert!(
            image.get_pixel(x, top + height - 1).0[0] > 3,
            "Explore tile must reach y={} at {width}px",
            top + height - 1
        );
        assert_eq!(
            image.get_pixel(x, top + height + 1).0[0],
            3,
            "Tile height must follow the longest wrapped label"
        );
        println!(
            "RESPONSIVE_EXPLORE width={width} left={left} top={top} tile_width={tile_width} height={height}"
        );
    }
}

const HOME_BACKGROUND_URL: &str = "https://i.ytimg.com/vi/native-home-background/cover.png";

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read the song card"]
fn square_song_cards_show_play_before_hover() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(1, false);
        page.shelves[0].layout = crate::catalog::ShelfLayout::Cards;
        resize_for_render(&mut ui, (1280., 800.), |music, window, cx| {
            set_responsive_page(music, Route::Home, page, true);
            window.focus(&music.focus, cx);
        });
        ui.hover(point(px(1.), px(1.))).await;
        let image = ui.logical_frame("square-song-idle");
        assert!(
            image.get_pixel(268, 268).0[0] > 240,
            "The square card should show the white play triangle at the center"
        );
        assert_eq!(
            image.get_pixel(279, 256),
            image.get_pixel(300, 256),
            "The music note should not show behind the play triangle"
        );
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to measure chart rows"]
fn weekly_podcast_chart_rows_keep_their_larger_artwork_and_spacing() -> Result<()> {
    use crate::catalog::{BrowseLink, ChartRank, Collection, CollectionDetails, Item, Shelf};

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(0, false);
        page.title = "Charts".into();
        let shelf = &mut page.shelves[0];
        shelf.title = "Weekly top podcast shows".into();
        shelf.items = (1..=2)
            .map(|position| {
                Item::from(Collection {
                    id: format!("MPSPshow{position}"),
                    title: format!("Show {position}"),
                    subtitle: "Host".into(),
                    thumbnail: None,
                    details: CollectionDetails {
                        rank: Some(ChartRank {
                            position: position.to_string(),
                            movement: None,
                        }),
                        ..Default::default()
                    },
                })
            })
            .collect();
        page.shelves.push(Shelf {
            title: "Top artists".into(),
            ..Default::default()
        });
        resize_for_render(&mut ui, (1280., 800.), |music, window, cx| {
            let charts = Route::Browse(BrowseLink::new("FEmusic_charts", "Charts"));
            set_responsive_page(music, charts, page, true);
            window.focus(&music.focus, cx);
        });
        ui.hover(point(px(1.), px(1.))).await;
        let image = ui.logical_frame("weekly-podcast-chart");
        let art = |y| image.get_pixel(192, y).0[0] > 3;
        let tops: Vec<_> = (150..500)
            .filter(|&y| art(y) && !art(y - 1) && art(y + 55) && !art(y + 56))
            .collect();
        assert_eq!(tops.len(), 2, "Both podcast covers should be 56 px tall");
        assert_eq!(
            tops[1] - tops[0],
            96,
            "Rows should be 80 px with a 16 px gap"
        );
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick"]
fn home_art_scrolls_with_the_feed_and_returns_on_back() -> Result<()> {
    super::isolate()?;
    // Seed before the artwork workers first scan the private disk cache.
    let image = image::RgbaImage::from_fn(1280, 720, |x, _| {
        image::Rgba(if x < 640 {
            [200, 40, 20, 255]
        } else {
            [20, 60, 200, 255]
        })
    });
    super::cache_artwork(HOME_BACKGROUND_URL, image);
    super::navigation::check_cache_window(async |mut ui| home_background(&mut ui).await)
}

async fn home_background(ui: &mut NativeWindow<'_>) {
    let url = HOME_BACKGROUND_URL;
    let mut page = crate::catalog::parse_home(
        &serde_json::json!({"contents":[],"background":{"musicThumbnailRenderer":{
            "thumbnail":{"thumbnails":[{"url":url,"width":1280,"height":720}]}
        }}}),
        "Home",
    )
    .unwrap();
    let shelves = crate::app::sync::tests::page(6, false).shelves;
    page.shelves = vec![shelves[0].clone(); 8];
    resize_for_render(ui, (1280., 800.), |music, _, _| {
        set_responsive_page(music, Route::Home, page, false);
        music.artwork.get(url, size(px(1280.), px(392.)));
    });
    wait_for_quiescence(ui.window, ui.cx).await;
    let (baseline, scale) = ui.update(|music, window, _| {
        assert!(music.artwork.get(url, size(px(1280.), px(392.))).is_some());
        (
            capture(window, "home-background-top"),
            window.scale_factor(),
        )
    });
    let device = |n: u32| (n as f32 * scale) as u32;
    let sample = |frame: &image::RgbaImage, x, y| *frame.get_pixel(device(x), device(y));
    let bg = image::Rgba([3, 3, 3, 255]);
    assert_eq!(sample(&baseline, 100, 4), bg, "Expanded guide stays opaque");
    assert!(
        sample(&baseline, 1220, 20).0[2] > 50,
        "Home art reaches behind its header"
    );
    // Compare the outer edges of the two source pixels straddling the color change.
    // Upscaling blends the device pixels at the center.
    let red = |x| baseline.get_pixel(x, device(75))[0];
    assert!(
        red(device(639)) > red(device(641) - 1) + 40,
        "Home art keeps its sharp edge"
    );
    assert_eq!(sample(&baseline, 1220, 400), bg, "Home art ends at 49vh");
    ui.dispatch([gpui::PlatformInput::Scroll(gpui::ScrollEvent {
        position: point(px(1220.), px(500.)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-260.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    })]);
    ui.frame().await;
    ui.update(|music, window, cx| {
        let offset = music.detail_list.state.scroll_px_offset_for_scrollbar().y;
        assert!(
            (f32::from(offset) + 260.).abs() < 1.,
            "The Home feed scrolls 260px"
        );
        let scrolled = capture(window, "home-background-scrolled");
        assert_eq!(
            sample(&scrolled, 1220, 20),
            bg,
            "Scrolled header stays solid"
        );
        assert_eq!(
            sample(&scrolled, 1220, 180),
            bg,
            "Home art scrolls with the feed"
        );
        music
            .detail_list
            .state
            .scroll_to(gpui::ListOffset::default());
        music.navigate(Route::Saved, cx);
        assert!(music.page.background.is_none());
    });
    ui.frame().await;
    ui.update(|music, window, cx| {
        let library = capture(window, "home-background-library");
        assert_eq!(sample(&library, 1220, 20), bg);
        music.go_back(cx);
        assert_eq!(music.page.background.as_deref(), Some(url));
    });
    ui.frame().await;
    ui.update(|music, window, cx| {
        let restored = capture(window, "home-background-restored");
        assert_eq!(sample(&restored, 1220, 75), sample(&baseline, 1220, 75));
        music.page =
            crate::catalog::parse_home(&serde_json::json!({"contents":[]}), "Home").unwrap();
        music.rebuild_rows();
        music.detail_list = crate::app::DetailList::new();
        cx.notify();
    });
    ui.frame().await;
    ui.update(|_, window, _| {
        let empty = capture(window, "home-background-absent");
        for y in [20, 75, 200] {
            assert_eq!(
                sample(&empty, 1220, y),
                bg,
                "Home without artwork uses the page color"
            );
        }
    });
    println!("HOME_BACKGROUND loaded=passed scroll=passed navigation=passed absent=passed");
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick"]
fn the_guide_and_player_line_up_when_the_sidebar_changes() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        guide_chrome(&mut ui).await;
        player_chrome(&mut ui).await;
    })
}

async fn guide_chrome(ui: &mut NativeWindow<'_>) {
    let mut page = crate::app::sync::tests::page(6, false);
    page.shelves = vec![page.shelves[0].clone(); 8];
    for width in [956., 1920.] {
        for (route, page_name) in [(Route::Home, "home"), (Route::Explore, "explore")] {
            for scrolled in [false, true] {
                resize_for_render(ui, (width, 1050.), |music, _, _| {
                    set_responsive_page(music, route.clone(), page.clone(), false);
                });
                ui.frame().await;
                if scrolled {
                    ui.update(|music, _, cx| {
                        music.detail_list.state.scroll_to(gpui::ListOffset {
                            item_ix: 2,
                            offset_in_item: px(0.),
                        });
                        cx.notify();
                    });
                    ui.frame().await;
                }
                let automatic = width < 936.;
                for compact in [automatic, !automatic] {
                    if compact != automatic {
                        ui.click(point(px(36.), px(32.)), gpui::MouseButton::Left);
                        ui.frame().await;
                    }
                    ui.window
                        .update(ui.cx, |music, window, _| {
                            assert_eq!(
                                music.sidebar_compact(width),
                                compact,
                                "Hamburger must override the automatic guide size"
                            );
                            assert_eq!(music.header_solid(), scrolled);
                            let name = format!(
                                "guide-{}-{}-{}-{}",
                                if compact { "mini" } else { "expanded" },
                                page_name,
                                if scrolled { "scroll" } else { "top" },
                                width as u32
                            );
                            let image = logical_capture(window, &name);
                            let pixel = |x, y| *image.get_pixel(x, y);
                            let bg = image::Rgba([3, 3, 3, 255]);
                            let border = image::Rgba([41, 41, 41, 255]);
                            if compact || scrolled {
                                assert_eq!(
                                    pixel(8, 4),
                                    pixel(180, 4),
                                    "Header must not split at the mini guide: {name}"
                                );
                                assert_eq!(
                                    pixel(72, 4),
                                    pixel(300, 4),
                                    "No guide rule may cross the mini or scrolled header: {name}"
                                );
                            } else {
                                assert_eq!(pixel(238, 4), bg);
                                assert_eq!(
                                    pixel(239, 4),
                                    border,
                                    "Expanded rule starts at the top: {name}"
                                );
                            }
                            if scrolled {
                                if route == Route::Home {
                                    assert_eq!(
                                        pixel(width as u32 - 2, 200),
                                        bg,
                                        "The Home wash must scroll out with the feed"
                                    );
                                }
                                assert_eq!(pixel(8, 4), bg);
                                assert_eq!(
                                    pixel(300, 64),
                                    border,
                                    "Scrolled header has a bottom rule: {name}"
                                );
                                let edge = if compact { 72 } else { 240 };
                                assert_eq!(
                                    pixel(edge, 68),
                                    image::Rgba([28, 28, 28, 255]),
                                    "Scrolled guide has an outer 10% rule: {name}"
                                );
                                assert_eq!(pixel(edge, image.height() - 1), pixel(edge, 68));
                            } else if compact {
                                assert_eq!(
                                    pixel(71, 68),
                                    pixel(72, 68),
                                    "Unscrolled mini guide has no rule: {name}"
                                );
                                assert_eq!(pixel(72, 68), pixel(73, 68));
                            }
                            if !compact {
                                assert_eq!(pixel(239, 68), border);
                                assert_eq!(pixel(239, image.height() - 1), border);
                            }
                        })
                        .unwrap();
                }
            }
        }
    }
    println!(
        "GUIDE_CHROME home_explore=passed top_scrolled=passed widths=956,1920 hamburger=passed"
    );
}

fn watch_without_panels(track: crate::catalog::Track) -> Watch {
    Watch {
        current: Some(track),
        current_index: Some(0),
        ..Watch::default()
    }
}

#[test]
#[ignore = "requires X11, ImageMagick and an isolated native window"]
fn restored_video_uses_its_song_counterpart_in_the_song_bar() -> Result<()> {
    use crate::app::{PlaybackResult, QueueUpdate};
    use crate::catalog::{Credits, Track};
    use crate::watch::MediaPair;

    super::run_window_test("Paired song player bar", None, |cx| {
        let track = |id, url: &str, width, color, byline| {
            let image = image::RgbaImage::from_pixel(width, 100, image::Rgba(color));
            super::cache_artwork(url, image);
            let mut track: Track = serde_json::from_value(serde_json::json!({
                "id":id,"title":"One More Time","artist":"Daft Punk","thumbnail":url,
            }))
            .unwrap();
            track.details.wide_thumbnail = width > 100;
            track.details.byline = Some(crate::catalog::text(&byline));
            track.details.credits = Some(Credits::parse(&[&byline], true));
            track
        };
        let song = track(
            "abcdefghijk",
            "https://yt3.googleusercontent.com/test-song",
            100,
            [30, 150, 210, 255],
            serde_json::json!({"runs":[{"text":"Daft Punk"},{"text":" • "},{"text":"Discovery","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREdiscovery"}}},{"text":" • "},{"text":"2001"}]}),
        );
        let video = track(
            "FGBhQbmPwH8",
            "https://i.ytimg.com/vi/FGBhQbmPwH8/test-video",
            178,
            [190, 30, 30, 255],
            serde_json::json!({"runs":[{"text":"Daft Punk"},{"text":" • "},{"text":"628M views"},{"text":" • "},{"text":"3.6M likes"}]}),
        );
        let window = cx
            .open_window(
                super::popup(point(px(4.), px(4.)), size(px(1440.), px(760.)), true, None),
                |window, cx| {
                    cx.new(|cx| {
                        let mut music = Music::new(Startup::Guest, None, window, cx);
                        set_responsive_page(&mut music, Route::Explore, Default::default(), false);
                        super::isolate_playback(&mut music);
                        music.player = None;
                        music.library.queue.replace(vec![song.clone()], 0);
                        music.now_playing = Some(watch_without_panels(song.clone()));
                        music
                    })
                },
            )
            .unwrap();
        cx.spawn(async move |cx| {
            let bar = |cx: &mut AsyncApp, name| {
                let image = capture_frame(window, cx, name);
                image::imageops::crop_imm(&image, 340, image.height() - 70, 700, 70).to_image()
            };
            wait_for_quiescence(window, cx).await;
            let reference = bar(cx, "bar-direct-song");
            assert!(reference.pixels().any(|p| p.0 == [30, 150, 210, 255]));
            window.update(cx, |music, _, cx| {
                let mut queued = video.clone();
                queued.thumbnail.clone_from(&song.thumbnail);
                music.library.queue.replace(vec![queued], 0);
                music.playback_result(PlaybackResult::Watch {
                    id: music.playback_generation.load(std::sync::atomic::Ordering::Relaxed),
                    account_revision: music.account_revision,
                    update: QueueUpdate::Preserve,
                    collection: None,
                    result: Ok(Box::new(Watch {
                        alternatives: Some(Box::new(MediaPair { song, video: video.clone() })),
                        ..watch_without_panels(video.clone())
                    })),
                    session_rejected: false,
                }, cx);
                assert_eq!(music.library.queue.current().unwrap().id, video.id);
            }).unwrap();
            wait_for_quiescence(window, cx).await;
            let restored_song = bar(cx, "bar-paired-song");
            assert!(reference == restored_song, "A paired video in Song mode must draw the same cover and song credits as the song itself");
            window.update(cx, |music, _, cx| {
                music.library.video = true;
                music.notify_playback(cx);
            }).unwrap();
            wait_for_quiescence(window, cx).await;
            let paired_video = bar(cx, "bar-paired-video");
            assert!(paired_video.pixels().any(|p| p.0 == [190, 30, 30, 255]));
            window.update(cx, |music, _, cx| {
                music.library.video = false;
                music.media_pair = None;
                music.notify_playback(cx);
            }).unwrap();
            wait_for_quiescence(window, cx).await;
            let unpaired_video = bar(cx, "bar-unpaired-video");
            assert!(paired_video == unpaired_video, "An unpaired video must keep its video artwork and credits in Song mode");
        })
    })
}

async fn player_chrome(ui: &mut NativeWindow<'_>) {
    use crate::app::{Route, Search};
    use crate::search::{SearchFilter, SearchScope};
    ui.update(|music, window, cx| {
        music.account = None;
        music.catalog_requests = crate::app::CatalogRequests::new();
        music.player = None;
        music.now_playing = None;
        music.autoplay_tracks.clear();
        music.measured_duration = Some(("khnokW3Mw24".into(), 337.8));
        music.position = 3.;
        music.playback = Playback::Loaded {
            paused: true,
            buffering: false,
        };
        music.error = None;
        music.notice = None;
        music.route = Route::Home;
        let mut track: crate::catalog::Track = serde_json::from_value(serde_json::json!({
            "id": "khnokW3Mw24",
            "title": "Instant Crush (feat. Julian Casablancas)",
            "artist": "Daft Punk & Julian Casablancas",
            "album": "Random Access Memories",
            "duration": 338
        }))
        .unwrap();
        track.details.year = Some("2013".into());
        music.library.queue.replace(vec![track.clone(); 12], 0);
        music.library.queue.playing_from = Some("Daft Punk".into());
        music.now_playing = Some(watch_without_panels(track));
        music.select_player_tab(PlayerTab::UpNext, cx);
        music
            .player_page
            .queue_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        window.focus(&music.focus, cx);
        cx.notify();
    });
    for (width, compact, left, margin, wrapped) in [
        (1280., false, 889.92, 32., false),
        (956., true, 592.8, 24., false),
        (956., false, 660., 24., true),
        (1920., false, 1288.32, 64., false),
    ] {
        ui.update(|music, window, cx| {
            window.resize(size(px(width), px(800.)));
            music.sidebar_collapsed = compact;
            music.player_open = true;
            cx.notify();
        });
        // Up next lays its rows below the header measured on the previous frame, so
        // wait for the queue to settle after the resize.
        let mut settled = None;
        for _ in 0..10 {
            ui.frame().await;
            let bounds = ui.update(|music, _, _| music.player_page.queue_bounds.get());
            if settled.replace(bounds) == Some(bounds) {
                break;
            }
        }
        let queue = ui.update(|music, window, _| {
            capture(window, &format!("chrome-queue-{width}-{compact}"));
            let bounds = music.player_page.queue_bounds.get();
            // The tabs, source and Autoplay each snap to device pixels before layout.
            let snap = |n| window.pixel_snap(px(n));
            let autoplay = snap(50.) + if wrapped { snap(18.) } else { px(0.) };
            let top = px(64. + margin + 12.) + snap(49.) + snap(70.) + autoplay;
            assert_eq!(
                bounds.origin.map(|x| window.pixel_snap(x)),
                point(snap(left), window.pixel_snap(top)),
                "Queue must align with the web's tabs and Autoplay header at {width}, compact={compact}"
            );
            println!("PLAYER_CHROME width={width} queue={bounds:?}");
            bounds
        });
        ui.hover(queue.origin + point(px(120.), px(28.))).await;
        capture_frame(
            ui.window,
            ui.cx,
            &format!("chrome-queue-hover-{width}-{compact}"),
        );
        if width == 956. && !compact {
            ui.click(point(px(892.), px(112.)), gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|music, window, _| {
                assert!(
                    music.player_page.tabs_scroll.offset().x < px(0.),
                    "The tab arrow must reveal the clipped tabs"
                );
                capture(window, "chrome-tabs-scrolled-956");
            });
        }
        if width == 956. && compact {
            // Open the compact controls with a real pointer event, then dismiss with Escape.
            ui.click(point(px(834.), px(764.)), gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|music, window, cx| {
                assert!(music.player_bar.read(cx).controls_expanded);
                capture(window, "chrome-controls-expanded-956");
            });
            ui.key("escape").await;
            ui.update(|music, _, cx| assert!(!music.player_bar.read(cx).controls_expanded));
        }
    }
    // The field's left edge on music.youtube.com: search_left is pinned to the web's
    // measurements by a unit test. A collapsed guide below 1150px centers the field
    // beside the account controls instead, at 216.7px in a 1000px window.
    let web = |width, compact, search| match (width, compact, search) {
        (1000., true, false) => 216.7,
        // The open field's 1px border sits outside its 480px.
        (_, _, true) => crate::app::header::search_left(width, compact, search) - 1.,
        _ => crate::app::header::search_left(width, compact, search),
    };
    for (width, compact, search) in [
        (1280., true, false),
        (1000., true, false),
        (1280., false, true),
    ] {
        ui.update(|music, window, cx| {
            window.resize(size(px(width), px(800.)));
            music.player_open = false;
            music.sidebar_collapsed = compact;
            music
                .detail_list
                .state
                .scroll_to(gpui::ListOffset::default());
            music.route = if search {
                Route::Search(Search {
                    query: "daft punk".into(),
                    filter: SearchFilter::All,
                    params: None,
                    scope: SearchScope::Catalog,
                })
            } else {
                Route::Home
            };
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, window, _| {
            let image = logical_capture(window, &format!("chrome-header-{width}-{search}"));
            let edge = |x: u32| {
                let (a, b) = (image.get_pixel(x - 1, 32).0, image.get_pixel(x, 32).0);
                a.iter().zip(b).any(|(a, b)| a.abs_diff(b) > 4)
            };
            // The first edge past the logo is the field's left side.
            let from = if compact { 160 } else { 250 };
            let left = (from..width as u32 - 480)
                .find(|&x| edge(x))
                .expect("header search field");
            let expected = web(width, compact, search);
            assert!(
                (left as f32 - expected).abs() <= 1.,
                "Search must start at the web's {expected}px at {width}px, not {left}px"
            );
            assert!(
                (left + 478..=left + 483).any(edge),
                "Search must retain its 480px width at {width}px"
            );
        });
    }
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated XDG runtime/data; set YT_MUSIC_NATIVE_TESTS=1"]
fn position_samples_only_render_the_player_bar() -> Result<()> {
    super::run_window_test(
        "Render isolation",
        // A debug run draws and samples real frames for more than two minutes.
        Some(Duration::from_secs(300)),
        move |cx| {
            let window = cx
                .open_window(
                    super::popup(
                        point(px(2.), px(2.)),
                        size(px(850.), px(560.)),
                        false,
                        Some("Music render isolation test"),
                    ),
                    |window, cx| {
                        cx.new(|cx| {
                            let mut music = Music::new(Startup::Guest, None, window, cx);
                            for target in CatalogTarget::ALL {
                                music.catalog_requests.cancel(target);
                            }
                            // Deliver Started before the first frame: hidden windows must prepare too.
                            music.library.queue.replace(
                                ["dQw4w9WgXcQ", "fJ9rUzIMcZQ"]
                                    .map(|id| {
                                        serde_json::from_value(
                                            serde_json::json!({"id":id,"title":id,"artist":"Test"}),
                                        )
                                        .unwrap()
                                    })
                                    .to_vec(),
                                0,
                            );
                            music.active_id = Some(42);
                            music.player_event(
                                PlayerEvent::Started {
                                    track_id: 42,
                                    paused: false,
                                    captions: false,
                                    live: false,
                                },
                                cx,
                            );
                            assert_eq!(music.content_view.read(cx).renders, 0);
                            assert_eq!(
                                music.player.as_ref().unwrap().next_preparation().as_deref(),
                                Some("https://music.youtube.com/watch?v=fJ9rUzIMcZQ")
                            );
                            println!("STARTED_WITHOUT_RENDER prepared=fJ9rUzIMcZQ");
                            music.catalog_requests = crate::app::CatalogRequests::new();
                            // These startup workers are replaced by synthetic state below.
                            // Close their subscriptions so late startup events cannot redraw
                            // the body during the position-only measurement.
                            music.player.as_ref().unwrap().events().close();
                            if let Some(service) = &music.media_controls {
                                service.events().close();
                            }
                            music.player = None;
                            music.media_controls = None;
                            music.video = None;
                            music.store = None;
                            music.library.volume = 0.;
                            music.library.queue.replace(
                                vec![serde_json::from_value(serde_json::json!({
                                    "id": "render-test", "title": "Render test", "artist": "Test"
                                })).unwrap()],
                                0,
                            );
                            music.active_id = Some(42);
                            music.playback = Playback::Loaded {
                                paused: false,
                                buffering: false,
                            };
                            music.measured_duration = Some(("render-test".into(), 120.));
                            // Playback opens the player page, so measure with it showing.
                            music.player_open = true;
                            music
                        })
                    },
                )
                .unwrap();
            let bounds_changes = Rc::new(Cell::new(0_u64));
            let observed_changes = bounds_changes.clone();
            let bounds_subscription = window
                .update(cx, |_, window, cx| {
                    cx.observe_window_bounds(window, move |_, window, _| {
                        observed_changes.set(observed_changes.get() + 1);
                        println!("MEASUREMENT_BOUNDS_CHANGED bounds={:?}", window.bounds());
                    })
                })
                .unwrap();
            cx.spawn(async move |cx| {
                let mut ui = NativeWindow { window, cx };
                let _bounds_subscription = bounds_subscription;
                // X11 ConfigureNotify can arrive after the first frame. It refreshes
                // every view, independently of playback samples or wheel events.
                let deadline = Instant::now() + Duration::from_secs(10);
                let (before, after) = loop {
                    let before = wait_for_quiescence(ui.window, ui.cx).await;
                    let bounds_before = bounds_changes.get();
                    for seconds in 1..=5 {
                        send_position(&mut ui, seconds);
                        ui.cx
                            .background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                    ui.frame().await;
                    let after = ui.update(|music, _, cx| render_counts(music, cx));
                    if bounds_changes.get() == bounds_before {
                        break (before, after);
                    }
                    assert!(
                        Instant::now() < deadline,
                        "Window bounds kept changing during position measurement"
                    );
                    println!("POSITION_MEASUREMENT_RETRY window_bounds_changed=true");
                };
                assert_eq!(
                    after.0, before.0,
                    "Position samples must reuse the page body"
                );
                assert!(
                    after.1 >= before.1 + 5,
                    "Each position update must reach the player bar"
                );
                ui.update(|music, _, cx| {
                    music.player_event(
                        PlayerEvent::Position {
                            track_id: 41,
                            seconds: 99.,
                        },
                        cx,
                    );
                    assert_eq!(music.position, 5., "An old track must not update the clock");
                    music.player_event(
                        PlayerEvent::Duration {
                            track_id: 42,
                            seconds: 180.,
                        },
                        cx,
                    );
                });
                wait_for_quiescence(ui.window, ui.cx).await;
                ui.update(|music, _, cx| {
                    assert!(
                        music.content_view.read(cx).renders > after.0,
                        "Other playback changes must still update the page"
                    );
                    assert_eq!(music.transport().duration, 180.);
                });
                println!(
                    "POSITION_RENDERS body={} bar={} root={}",
                    after.0 - before.0,
                    after.1 - before.1,
                    after.2 - before.2
                );
                // Settle pointer hover before measuring stationary wheel input.
                let deadline = Instant::now() + Duration::from_secs(10);
                let (before_wheel, after_wheel) = loop {
                    ui.cx
                        .update_window(ui.window.into(), |_, window, cx| {
                            window.dispatch_event(
                                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                                    position: point(window.viewport_size().width * 0.54, px(190.)),
                                    pressed_button: None,
                                    modifiers: Default::default(),
                                }),
                                cx,
                            );
                        })
                        .unwrap();
                    let before = wait_for_quiescence(ui.window, ui.cx).await;
                    let bounds_before = bounds_changes.get();
                    // The stacked page is at its top, so wheeling up over the artwork has
                    // no scrolling work to do.
                    scroll_wheel(&mut ui, 10, 0.54, px(190.), point(px(0.), px(50.))).await;
                    ui.frame().await;
                    let after = ui.update(|music, _, cx| render_counts(music, cx));
                    if bounds_changes.get() == bounds_before {
                        break (before, after);
                    }
                    assert!(
                        Instant::now() < deadline,
                        "Window bounds kept changing during wheel measurement"
                    );
                    println!("WHEEL_MEASUREMENT_RETRY window_bounds_changed=true");
                };
                println!(
                    "IDLE_WHEEL_RENDERS body={} bar={} root={}",
                    after_wheel.0 - before_wheel.0,
                    after_wheel.1 - before_wheel.1,
                    after_wheel.2 - before_wheel.2
                );
                assert_eq!(
                    after_wheel, before_wheel,
                    "A wheel tick outside a scroller must not redraw playback"
                );
                // Off the cover, whose buttons hide once a key is pressed.
                ui.hover(point(px(5.), px(400.))).await;
                // Keep the artwork and tabs in the same frame. Tabbing to an
                // offscreen control would scroll the pixels we compare.
                ui.update(|music, _, _| {
                    let player = &music.player_page;
                    let page = &player.page_scroll;
                    page.set_offset(point(
                        px(0.),
                        page.bounds().center().y - player.tabs_scroll.bounds().top(),
                    ));
                });
                for tab in [PlayerTab::Lyrics, PlayerTab::Comments, PlayerTab::Related] {
                    ui.update(|music, window, cx| {
                        if tab == PlayerTab::Comments {
                            music.seed_comments_for_render();
                        }
                        music.select_player_tab(tab, cx);
                        // Earlier Tab presses can leave a focus ring in the page body.
                        // Moving it off would then read as missing content.
                        window.focus(&music.focus, cx);
                    });
                    ui.frame().await;
                    let frame = |ui: &mut NativeWindow<'_>, label: &str| {
                        ui.update(|music, window, _| {
                            assert_eq!(music.player_page.selected_tab(), tab, "{label}");
                            logical_capture(window, &format!("{tab:?}-{label}"))
                        })
                    };
                    let baseline = frame(&mut ui, "before");
                    for step in 0..16 {
                        ui.cx
                            .update_window(ui.window.into(), |root, window, cx| {
                                let music = root.downcast::<Music>().unwrap();
                                let before = window.focused(cx);
                                assert!(window.dispatch_keystroke(
                                    gpui::Keystroke::parse("tab").unwrap(),
                                    cx
                                ));
                                assert_ne!(window.focused(cx), before, "Tab must move focus");
                                assert_eq!(
                                    music.read(cx).player_page.selected_tab(),
                                    tab,
                                    "Tab must preserve the selected player tab"
                                );
                            })
                            .unwrap();
                        ui.frame().await;
                        assert_page_retained(&baseline, &frame(&mut ui, &format!("focus-{step}")));
                        send_position(&mut ui, 10 + step);
                        ui.frame().await;
                        assert_page_retained(&baseline, &frame(&mut ui, &format!("tab-{step}")));
                    }
                }
                scrolled_artist_survives_tab(&mut ui, &bounds_changes).await;
                ui.update(|music, _, cx| {
                    music.player_open = false;
                    music.route = crate::app::Route::Browse(crate::catalog::BrowseLink::new(
                        "VLsynthetic",
                        "Scroll test",
                    ));
                    music.page = crate::app::sync::tests::page(500, true);
                    music.rebuild_rows();
                    cx.notify();
                });
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                scroll_wheel(&mut ui, 10, 0.75, px(400.), point(px(0.), px(-5000.))).await;
                ui.update(|music, _, _| {
                    let offset = music.detail_list.state.scroll_px_offset_for_scrollbar();
                    assert!(offset.y < px(-1000.));
                    assert!(
                        !music.catalog_requests.pending.is_empty(),
                        "Scrolling near the end must request the next page"
                    );
                    println!("SCROLL_PREFETCH offset={:?} pending=true", offset);
                });
                ui.update(|music, _, cx| {
                    music.route = crate::app::Route::Home;
                    music.page.continuation = None;
                    cx.notify();
                });
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                scroll_wheel(&mut ui, 5, 0.75, px(300.), point(px(-500.), px(0.))).await;
                ui.update(|music, window, _| {
                    assert!(music.shelf_scroll[&0].offset().x < px(-100.));
                    println!(
                        "CAROUSEL_SCROLL offset={:?}",
                        music.shelf_scroll[&0].offset()
                    );
                    capture(window, "carousel-scrolled");
                });
                keyboard_survives_replacement_and_scrolls_lists(&mut ui).await;
                library_sort_and_compact_layouts(&mut ui).await;
                home_chips_and_narrow_error(&mut ui).await;
            })
        },
    )
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic podcast response only"]
fn an_empty_podcast_filter_keeps_the_header_height() -> Result<()> {
    use crate::app::sync::tests::response;
    use crate::catalog::{BrowseLink, PodcastFilters};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            window.resize(size(px(900.), px(800.)));
            music.account = None;
            music.navigate(Route::Browse(BrowseLink::new("MPSPPLshow", "Show")), cx);
            let mut page = response(&[("", vec![0])], None, false);
            page.header = crate::catalog::parse_page(
                &serde_json::json!({
                    "header": {"musicResponsiveHeaderRenderer": {
                        "title": {"simpleText": "Show"}
                    }},
                    "contents": []
                }),
                "Show",
            )
            .unwrap()
            .header;
            super::navigation::reply(music, page, cx);
        });
        ui.frame().await;
        let header_height = |cx: &mut AsyncApp| {
            window
                .update(cx, |music, _, _| {
                    assert!(music.detail_list.inline_header);
                    music
                        .detail_list
                        .state
                        .bounds_for_item(0)
                        .unwrap()
                        .size
                        .height
                })
                .unwrap()
        };
        let populated = header_height(ui.cx);
        ui.update(|music, _, cx| {
            music.page.shelves.clear();
            music.page.podcast = Some(PodcastFilters {
                reload: None,
                chips: Vec::new(),
                empty: Some("No episodes match the filters you applied.".into()),
            });
            music.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        assert_eq!(
            header_height(ui.cx),
            populated,
            "The empty message belongs in the episode list, not the header"
        );
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn short_player_window_keeps_video_and_queue_visible() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        for (width, height) in [(914., 481.), (850., 700.)] {
            resize_for_render(&mut ui, (width, height), |music, _, _| {
                let songs = music.page.tracks();
                music.library.queue.replace(songs, 0);
                music.library.video = true;
                music.player_open = true;
            });
            ui.frame().await;
            // The stacked page starts Up next below the fold, as the web does.
            ui.update(|music, _, cx| {
                let page = &music.player_page.page_scroll;
                page.set_offset(point(px(0.), -page.max_offset().y));
                cx.notify();
            });
            ui.frame().await;
            ui.update(|music, window, _| {
                super::assert_viewport(window, size(px(width), px(height)));
                let video = music.player_page.video_bounds.get().unwrap();
                let queue = music.player_page.queue_bounds.get();
                assert!(
                    video.size.width >= px(240.),
                    "Video must be legible at {width}x{height}: {video:?}"
                );
                assert!(
                    queue.size.height >= px(57.),
                    "Up next must show a complete song row: {queue:?}"
                );
                assert!(video.bottom() <= queue.top());
            });
        }
    })
}

#[test]
#[ignore = "requires a private native desktop, D-Bus and X11 pixel capture; synthetic tracks only"]
fn the_sidebar_rail_stays_opaque_beside_a_playing_video() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let (width, height) = (760., 560.);
        resize_for_render(&mut ui, (width, height), |music, _, _| {
            music.library.queue.replace(music.page.tracks(), 0);
            music.library.video = true;
            music.player_open = true;
            // A playing video turns the window transparent so mpv shows through.
            music.active_id = Some(1);
            music.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            // Hold the first slide frame, before the bar moves into the reserved space.
            music.network =
                crate::app::window::Network::Offline(Instant::now() + Duration::from_secs(30));
        });
        ui.frame().await;
        ui.update(|music, window, _| {
            assert!(music.sidebar_compact(width));
            let scale = window.scale_factor();
            let image = capture(window, "video-sidebar-rail");
            let bg = music.theme.bg.to_rgb();
            let expected = [bg.r, bg.g, bg.b].map(|channel| (channel * 255.).round() as u8);
            let bar_top = height - crate::app::window::player_bar_height(width, false);
            for (x, y, area) in [
                (36., bar_top - 48., "below the sidebar links"),
                (width / 2., bar_top - 14., "above the moving player bar"),
            ] {
                let pixel = image.get_pixel((x * scale) as u32, (y * scale) as u32);
                assert_eq!(
                    pixel.0[..3],
                    expected,
                    "The desktop must not show through {area}"
                );
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick; fixture comments and queue"]
fn player_tabs_restore_their_text_and_scrollbar_on_the_first_frame() -> Result<()> {
    use PlayerTab::{Comments, UpNext};

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1280., 460.), |music, _, cx| {
            music.account = None;
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(30, false).tracks(), 0);
            music.now_playing = Some(Watch {
                comments: crate::catalog::Continuation::from_response(
                    "comments",
                    &serde_json::json!({}),
                    None,
                )
                .ok(),
                ..watch_without_panels(music.library.queue.current().unwrap().clone())
            });
            music.player_open = true;
            music.seed_comments_for_render();
            music.select_player_tab(UpNext, cx);
            music.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
        });
        ui.frame().await;
        ui.frame().await;
        let click_tab = |ui: &mut NativeWindow, tab: PlayerTab| {
            let center = ui.update(|music, _, _| {
                music
                    .player_page
                    .tabs_scroll
                    .bounds_for_item(tab as usize)
                    .unwrap()
                    .center()
            });
            ui.click(center, gpui::MouseButton::Left);
        };
        let panel = |ui: &mut NativeWindow, name: &str| {
            ui.update(|music, window, _| {
                let bounds = music
                    .player_page
                    .queue_scroll
                    .0
                    .borrow()
                    .base_handle
                    .bounds();
                let device =
                    |n: gpui::Pixels| (f32::from(n) * window.scale_factor()).round() as u32;
                let image = capture(window, name);
                image::imageops::crop_imm(
                    &image,
                    device(bounds.left()),
                    device(bounds.top()),
                    device(bounds.size.width),
                    device(bounds.size.height),
                )
                .to_image()
            })
        };
        let queue = panel(&mut ui, "queue-at-top");
        click_tab(&mut ui, Comments);
        ui.frame().await;
        scroll_wheel(&mut ui, 2, 0.8, px(205.), point(px(0.), px(-60.))).await;
        ui.frame().await;
        ui.update(|music, _, _| {
            let Some(crate::app::Scroller::List(list)) = &music.scroll_areas.page else {
                panic!("Comments should be visible");
            };
            assert!(list.scroll_px_offset_for_scrollbar().y < px(0.));
        });
        let comments = panel(&mut ui, "comments-scrolled");
        click_tab(&mut ui, UpNext);
        ui.frame().await;
        let restored_queue = panel(&mut ui, "queue-first-frame");
        click_tab(&mut ui, Comments);
        ui.frame().await;
        let restored_comments = panel(&mut ui, "comments-first-frame");
        assert!(
            queue == restored_queue,
            "Up next should still be at the top"
        );
        assert!(
            comments == restored_comments,
            "Comments should keep the reading position"
        );
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn resizing_keeps_the_focused_player_tab_visible_at_fractional_scale() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            let song = music.page.tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            music.now_playing = Some(crate::watch::Watch {
                lyrics: Some("MPLYt_lyrics".into()),
                related: Some("MPTRt_related".into()),
                comments: crate::catalog::Continuation::from_response(
                    "comments",
                    &serde_json::json!({}),
                    None,
                )
                .ok(),
                ..watch_without_panels(song)
            });
            music.player_open = true;
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        ui.update(|music, _, _| {
            let strip = &music.player_page.tabs_scroll;
            assert!(
                strip.max_offset().x > px(0.),
                "The four tabs must overflow the strip at this width"
            );
            assert_eq!(strip.offset().x, px(0.));
        });
        resize_for_render(&mut ui, (1060., 700.), |_, _, _| {});
        ui.frame().await;
        ui.update(|music, window, cx| {
            let strip = &music.player_page.tabs_scroll;
            assert!(
                strip.bounds_for_item(2).unwrap().right() <= strip.bounds().right() + px(1.),
                "Comments must fit before the forward arrow"
            );
            let comments = &music.player_page.tab_focus.as_ref().unwrap()[2];
            window.focus(comments, cx);
        });
        key(ui.window, ui.cx, "right").await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let focus = music.player_page.tab_focus.as_ref().unwrap();
            assert!(
                focus[3].is_focused(window),
                "Right moves from Comments to Related"
            );
            let strip = &music.player_page.tabs_scroll;
            let related = strip.bounds_for_item(3).unwrap() + strip.offset();
            let shown = strip.bounds();
            let lyrics = strip.bounds_for_item(1).unwrap() + strip.offset();
            assert!(
                lyrics.left() >= shown.left() - px(1.),
                "Lyrics must fit after the back arrow"
            );
            assert!(
                related.left() >= shown.left() && related.right() <= shown.right(),
                "Related must be fully visible once focused: {related:?} in {shown:?}"
            );
        });
        // The second width gives the pair an odd number of device pixels at 150%.
        for width in [936., 938.] {
            resize_for_render(&mut ui, (width, 700.), |_, _, _| {});
            ui.frame().await;
            ui.update(|music, window, _| {
                let strip = &music.player_page.tabs_scroll;
                let related = strip.bounds_for_item(3).unwrap() + strip.offset();
                assert!(
                    window.pixel_snap(related.right() - strip.bounds().right()) <= px(0.),
                    "The right edge of Related must fit at {width}px"
                );
            });
        }
        for _ in 0..3 {
            key(ui.window, ui.cx, "left").await;
        }
        ui.update(|music, window, _| {
            let focus = music.player_page.tab_focus.as_ref().unwrap();
            assert!(focus[0].is_focused(window), "Left returns to Up next");
            // The strip shows its Back arrow while its offset orders below zero.
            assert!(
                music.player_page.tabs_scroll.offset().x >= px(0.),
                "Up next scrolls the strip back to its start"
            );
        });
        // As the wheel does over a still pointer.
        ui.update(|music, _, cx| {
            let strip = &music.player_page.tabs_scroll;
            strip.set_offset(point(-strip.max_offset().x, px(0.)));
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.tabs_scroll.offset().x < px(0.),
                "The strip must stay scrolled while Up next keeps focus"
            );
        });

        resize_for_render(&mut ui, (1440., 820.), |music, _, _| {
            music.seed_comments_for_render();
        });
        ui.frame().await;
        ui.frame().await;
        let comments = ui.update(|music, _, _| {
            let strip = &music.player_page.tabs_scroll;
            (strip.bounds_for_item(2).unwrap() + strip.offset()).center()
        });
        ui.click(comments, gpui::MouseButton::Left);
        ui.frame().await;
        resize_for_render(&mut ui, (966., 820.), |_, _, _| {});
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            super::assert_viewport(window, size(px(966.), px(820.)));
            assert_eq!(music.player_page.selected_tab(), PlayerTab::Comments);
            let strip = &music.player_page.tabs_scroll;
            let tab = strip.bounds_for_item(2).unwrap() + strip.offset();
            assert!(
                tab.left() >= strip.bounds().left() - px(1.)
                    && tab.right() <= strip.bounds().right() + px(1.),
                "Resizing hid the selected Comments tab: {tab:?} in {:?}",
                strip.bounds()
            );
        });
    })
}

/// The tabs are one Tab stop, as on the web: Tab lands on the selected tab and Tab again
/// leaves them, Left and Right move focus round the available tabs without selecting,
/// Up and Down select, and Shift+Tab returns to the tab Left or Right last moved to.
#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn player_tabs_are_one_tab_stop_moved_with_arrows() -> Result<()> {
    use PlayerTab::{Comments, Lyrics, Related, UpNext};

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1440., 900.), |music, _, cx| {
            let song = music.page.tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            // Without lyrics, Lyrics is disabled and focus passes over it.
            music.now_playing = Some(crate::watch::Watch {
                related: Some("MPTRt_related".into()),
                comments: crate::catalog::Continuation::from_response(
                    "comments",
                    &serde_json::json!({}),
                    None,
                )
                .ok(),
                ..watch_without_panels(song)
            });
            music.player_open = true;
            music.select_player_tab(Comments, cx);
        });
        ui.frame().await;
        ui.update(|music, window, cx| {
            let comments = &music.player_page.tab_focus.as_ref().unwrap()[2];
            window.focus(comments, cx);
        });
        for (keys, focused, selected) in [
            (&["right"][..], Some(Related), Comments),
            (&["right"][..], Some(UpNext), Comments),
            (&["right"][..], Some(Comments), Comments),
            (&["left"][..], Some(UpNext), Comments),
            (&["tab"][..], None, Comments),
            (&["shift-tab"][..], Some(UpNext), Comments),
            (&["shift-tab", "tab"][..], Some(Comments), Comments),
            (&["right", "down"][..], Some(Related), Related),
            (&["left", "up"][..], Some(Comments), Comments),
        ] {
            for name in keys {
                key(ui.window, ui.cx, name).await;
                ui.frame().await;
            }
            ui.update(|music, window, _| {
                let focus = music.player_page.tab_focus.as_ref().unwrap();
                let at = [UpNext, Lyrics, Comments, Related]
                    .into_iter()
                    .zip(focus)
                    .find_map(|(tab, focus)| focus.is_focused(window).then_some(tab));
                assert_eq!(at, focused, "focus after {keys:?}");
                assert_eq!(
                    music.player_page.selected_tab(),
                    selected,
                    "tab after {keys:?}"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn up_next_centers_a_new_song_only_when_its_row_is_out_of_view() -> Result<()> {
    // Where the playing row's center sits relative to the list's center, in rows.
    fn rows_from_center(music: &Music) -> f32 {
        let state = music.player_page.queue_scroll.0.borrow();
        let header = music.player_page.queue_header.get();
        // The header scrolls with the rows, so the visible list is both.
        let viewport = header + state.last_item_size.unwrap().item.height;
        let index = music.library.queue.index.unwrap() as f32;
        let center = header + px(57.) * (index + 0.5) + state.base_handle.offset().y;
        (center - viewport / 2.) / px(57.)
    }
    fn offset(music: &Music) -> gpui::Pixels {
        music
            .player_page
            .queue_scroll
            .0
            .borrow()
            .base_handle
            .offset()
            .y
    }

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(30, false).tracks(), 0);
            music.toggle_player_page(cx);
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        let start = ui.update(|music, _, cx| {
            music.library.queue.select(15);
            cx.notify();
            offset(music)
        });
        ui.frame().await;
        let centered = ui.update(|music, _, cx| {
            assert!(
                offset(music) < start,
                "Up next must follow the song off screen"
            );
            assert!(
                rows_from_center(music).abs() <= 0.5,
                "{}",
                rows_from_center(music)
            );
            music.library.queue.select(16);
            cx.notify();
            offset(music)
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert_eq!(
                offset(music),
                centered,
                "A visible row must not move the list"
            );
            music
                .player_page
                .queue_scroll
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            music.library.queue.select(20);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                rows_from_center(music).abs() <= 0.5,
                "{}",
                rows_from_center(music)
            );
        });
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn resizing_up_next_keeps_visible_songs_in_view_at_fractional_scale() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, win, cx| {
            win.resize(size(px(1200.), px(820.)));
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(30, false).tracks(), 29);
            music.toggle_player_page(cx);
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        for (width, height) in [(1200., 670.), (800., 480.), (1200., 560.)] {
            ui.update(|_, win, _| win.resize(size(px(width), px(height))));
            ui.frame().await;
        }
        ui.update(|music, win, cx| {
            assert_row_visible(
                &music.player_page.queue_scroll,
                29,
                music.up_next_layout().rows(),
            );
            win.resize(size(px(390.), px(640.)));
            music.player_page.sheet_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            let scroll = &music.player_page.queue_scroll;
            assert_row_visible(scroll, 29, music.up_next_layout().rows());
            scroll.scroll_to_item_strict(15, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, win, _| win.resize(size(px(1200.), px(480.))));
        ui.frame().await;
        ui.update(|music, _, _| {
            assert_row_visible(
                &music.player_page.queue_scroll,
                15,
                music.up_next_layout().rows(),
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop at 150% scale"]
fn dragging_a_queue_row_at_fractional_scale() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, win, cx| {
            assert_eq!(win.scale_factor(), 1.5);
            win.resize(size(px(1100.), px(660.)));
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(240, false).tracks(), 200);
            music.toggle_player_page(cx);
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        let origin = ui.update(|music, _, _| music.player_page.queue_bounds.get().origin);
        // Song 201 starts at the list origin. Drag Song 202 down two rows.
        let from = origin + point(px(92.), px(85.));
        let to = origin + point(px(92.), px(199.));
        ui.hover(from).await;
        ui.press(from).await;
        ui.drag_to(to).await;
        ui.release(to);
        ui.frame().await;
        ui.update(|music, _, _| {
            let queue = &music.library.queue;
            assert_eq!(queue.tracks[203].title, "Song 202");
            assert_eq!(queue.index, Some(200));
        });
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn a_scrolled_up_next_autoscrolls_only_at_its_visible_top_edge() -> Result<()> {
    fn offset(music: &Music) -> gpui::Pixels {
        music
            .player_page
            .queue_scroll
            .0
            .borrow()
            .base_handle
            .offset()
            .y
    }

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(30, false).tracks(), 0);
            music.toggle_player_page(cx);
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        // Scrolled past the header, so rows fill the list from its top.
        let scrolled = px(400.);
        ui.update(|music, _, cx| {
            let scroll = music.player_page.queue_scroll.0.borrow();
            scroll.base_handle.set_offset(point(px(0.), -scrolled));
            drop(scroll);
            cx.notify();
        });
        ui.frame().await;
        let (bounds, header) = ui.update(|music, _, _| {
            (
                music.player_page.queue_bounds.get(),
                music.player_page.queue_header.get(),
            )
        });
        assert!(scrolled > header);
        let at = |y: f32| point(bounds.left() + px(120.), bounds.top() - header + px(y));
        ui.hover(at(300.)).await;
        ui.press(at(300.)).await;
        ui.drag_to(at(280.)).await;
        // The second visible row, well clear of the list's top edge.
        ui.drag_to(at(90.)).await;
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(200))
            .await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.reorder.is_some(),
                "The row must be dragging"
            );
            assert_eq!(
                offset(music),
                -scrolled,
                "Hovering a visible row must not scroll the list"
            );
        });
        ui.drag_to(at(8.)).await;
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(200))
            .await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                offset(music) > -scrolled,
                "The top edge must still scroll the list up"
            );
        });
        ui.release(at(8.));
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn removing_a_row_above_the_playing_song_keeps_up_next_in_place() -> Result<()> {
    fn offset(music: &Music) -> gpui::Pixels {
        music
            .player_page
            .queue_scroll
            .0
            .borrow()
            .base_handle
            .offset()
            .y
    }

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            music
                .library
                .queue
                .replace(crate::app::sync::tests::page(30, false).tracks(), 20);
            music.toggle_player_page(cx);
            music.select_player_tab(PlayerTab::UpNext, cx);
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert!(
                offset(music) < px(0.),
                "Up next must open at the playing song"
            );
            music
                .player_page
                .queue_scroll
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        ui.frame().await;
        let playing = ui.update(|music, _, cx| {
            assert_eq!(offset(music), px(0.));
            let playing = music.library.queue.current().unwrap().id.clone();
            music.remove_queue_track(3, cx);
            playing
        });
        ui.frame().await;
        ui.update(|music, _, _| {
            assert_eq!(music.library.queue.index, Some(19));
            assert_eq!(music.library.queue.current().unwrap().id, playing);
            assert_eq!(
                offset(music),
                px(0.),
                "Up next must stay where the user is editing it"
            );
        });
    })
}

/// X11 and Windows cut the buttons out of the video, which leaves a black box without them.
#[test]
#[ignore = "requires an isolated native window; synthetic tracks only"]
fn the_video_makes_room_for_its_buttons_only_while_they_show() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let show = |ui: &mut NativeWindow<'_>, video: bool| {
            resize_for_render(ui, (920., 640.), |music, _, _| {
                let songs = music.page.tracks();
                music.library.queue.replace(songs, 0);
                music.library.video = video;
                music.player_open = true;
            });
        };
        show(&mut ui, true);
        ui.frame().await;
        let video = ui.update(|music, _, _| music.player_page.video_bounds.get().unwrap());
        // Beside the Song and Video choices, which also sit on the cover.
        let above = point(video.center().x + px(150.), video.top() - px(4.));

        show(&mut ui, false);
        ui.frame().await;
        ui.hover(above).await;
        show(&mut ui, true);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                !music.player_page.media_buttons_shown,
                "The cover was under the pointer, but the video is not"
            );
        });

        for (pointer, shown) in [(video.center(), true), (above, false)] {
            ui.hover(pointer).await;
            ui.update(|music, _, _| assert_eq!(music.player_page.media_buttons_shown, shown));
        }
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn song_and_video_select_the_requested_mode_and_escape_dismisses_help_first() -> Result<()> {
    use crate::app::{PlaybackJobs, PlaybackQuery};
    use crate::watch::{MediaPair, WatchMode};

    super::navigation::check_cache_window(async |mut ui| {
        let (song, video) = ui.update(|music, _, cx| {
            let (jobs, pending) = async_channel::bounded(1);
            music.playback_jobs = PlaybackJobs::capture(jobs, pending);
            let tracks = music.page.tracks();
            let (song, video) = (tracks[0].clone(), tracks[1].clone());
            music.media_pair = Some(Box::new(MediaPair {
                song: song.clone(),
                video: video.clone(),
            }));
            music.library.queue.replace(tracks, 1);
            music.library.autoplay = false;
            music.library.video = true;
            music.now_playing = Some(watch_without_panels(video.clone()));
            music.toggle_player_page(cx);
            (song, video)
        });
        ui.frame().await;
        let center = ui.update(|music, _, _| {
            // The choices straddle the pane center, level with the tab strip.
            point(
                music.player_page.video_bounds.get().unwrap().center().x,
                music.player_page.tabs_scroll.bounds().top() + px(18.),
            )
        });
        let mut requests = Vec::new();
        for (video_mode, changed) in [(true, false), (false, true), (false, false), (true, true)] {
            let pos = point(center.x + px(if video_mode { 30. } else { -30. }), center.y);
            ui.click(pos, gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|music, _, _| {
                assert_eq!(music.library.video, video_mode);
                let request = music.playback_jobs.captured().try_recv().ok();
                if !changed {
                    assert!(request.is_none(), "The current mode is already selected");
                }
                requests.push(request);
            });
        }
        let [_, song_request, _, video_request] = requests.try_into().ok().unwrap();
        let song_request = song_request.expect("Switching to Song must request its details");
        assert!(
            matches!(&song_request.query, PlaybackQuery::Watch { track, mode: WatchMode::Details } if track.id == song.id)
        );

        ui.update(|music, _, cx| {
            music.playback_result(
                song_request.watch_result(Ok(watch_without_panels(song))),
                cx,
            );
            assert!(
                music.now_playing.is_none(),
                "A stale reply must not replace Video details"
            );
        });

        let video_request = video_request
            .expect("Returning to Video while Song details load must request Video details");
        assert!(
            matches!(&video_request.query, PlaybackQuery::Watch { track, mode: WatchMode::Details } if track.id == video.id)
        );
        ui.update(|music, _, cx| {
            let mut details = watch_without_panels(video);
            details.lyrics = Some("video-lyrics".into());
            music.playback_result(video_request.watch_result(Ok(details)), cx);
            assert_eq!(
                music.current_watch().unwrap().lyrics.as_deref(),
                Some("video-lyrics")
            );
            assert_eq!(music.playback, Playback::Stopped);

            let unpaired_song = music.page.tracks()[2].clone();
            music.library.queue.replace(vec![unpaired_song.clone()], 0);
            music.library.video = false;
            music.now_playing = Some(watch_without_panels(unpaired_song));
            cx.notify();
        });
        ui.frame().await;
        ui.click(point(center.x + px(30.), center.y), gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert!(
                !music.library.video,
                "An unpaired song should have no Video button"
            );
        });

        for (input, help, open) in [
            ("?", true, true),
            ("escape", false, true),
            ("escape", false, false),
        ] {
            key(ui.window, ui.cx, input).await;
            ui.update(|music, _, _| {
                assert_eq!(
                    matches!(music.overlay_kind(), Some(Overlay::Help)),
                    help,
                    "{input}"
                );
                assert_eq!(music.player_open, open, "{input}");
                assert_eq!(music.overlay.is_none(), !help, "{input}");
            });
        }
    })
}

/// Where a failed Lyrics or Related tab drew its Retry button, recorded only while a test asks.
#[derive(Default)]
struct SongTextRetry(Option<gpui::Bounds<gpui::Pixels>>);
impl gpui::Global for SongTextRetry {}

#[derive(Default)]
struct OverlayBounds([Option<gpui::Bounds<gpui::Pixels>>; 2]);

impl gpui::Global for OverlayBounds {}

pub(in crate::app) fn observe_overlay_bounds(
    slot: usize,
    element: gpui::AnyElement,
) -> gpui::AnyElement {
    use gpui::{IntoElement as _, ParentElement as _, Styled as _};
    gpui::div()
        .absolute()
        .inset_0()
        .on_children_prepainted(move |children, _, cx| {
            if cx.has_global::<OverlayBounds>() {
                cx.global_mut::<OverlayBounds>().0[slot] = children.first().copied();
            }
        })
        .child(element)
        .into_any_element()
}

pub(in crate::app) fn observe_song_text_retry(body: gpui::Div) -> gpui::Div {
    body.on_children_prepainted(|children, _, cx| {
        if cx.has_global::<SongTextRetry>() {
            cx.global_mut::<SongTextRetry>().0 = children.last().copied();
        }
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn timed_lyrics_follow_the_playing_line_until_the_user_scrolls() -> Result<()> {
    use crate::{
        player::record_play_requests,
        song_text::{Lyrics, LyricsText, TimedLine},
    };

    super::navigation::check_cache_window(async |mut ui| {
        let (player, play_requests) = record_play_requests();
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            music.account = None;
            music.player = Some(player);
            let song = music.page.tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            // A restored song: clicking a line moves its start position.
            music.listening.restored = Some(crate::library::LastPosition {
                track_id: song.id.clone(),
                seconds: 151.,
                duration: None,
            });
            music.position = 151.;
            music.now_playing = Some(crate::watch::Watch {
                lyrics: Some("MPLYtimed".into()),
                ..watch_without_panels(song)
            });
            music.player_open = true;
            music.select_player_tab(PlayerTab::Lyrics, cx);
            let lines = (0..40)
                .map(|line| TimedLine {
                    start_seconds: f64::from(line) * 5. + 0.5,
                    text: format!("Line {line}"),
                })
                .collect();
            music.player_page.show_lyrics(
                "MPLYtimed",
                Lyrics {
                    text: LyricsText::Timed(lines),
                    source: None,
                },
            );
        });
        // The lines have no layout until their first frame, so following starts on the next.
        ui.frame().await;
        ui.frame().await;
        let on_screen = |music: &Music, line: usize| {
            let list = &music.player_page.lyrics_follow.list;
            let shown = list.viewport_bounds();
            let line = list.bounds_for_item(line)?;
            (line.top() >= shown.top() && line.bottom() <= shown.bottom()).then_some(line)
        };
        let lyrics = ui.update(|music, window, cx| {
            assert_eq!(music.player_page.lyrics_follow.line, Some(30));
            assert!(
                on_screen(music, 30).is_some(),
                "Lyrics follow the playing line"
            );
            window.focus(&music.focus, cx);
            music
                .player_page
                .lyrics_follow
                .list
                .viewport_bounds()
                .center()
        });
        // The user scrolls back to the top with Home, which counts as scrolling like the wheel.
        ui.hover(lyrics).await;
        key(ui.window, ui.cx, "home").await;
        ui.update(|music, _, cx| {
            music.position = 156.;
            cx.notify();
        });
        ui.frame().await;
        let clicked = ui.update(|music, _, _| {
            assert_eq!(music.player_page.lyrics_follow.line, Some(31));
            assert!(
                on_screen(music, 31).is_none(),
                "A new line must not pull the reader back while they read elsewhere"
            );
            on_screen(music, 6).expect("the top of the lyrics stays where the user scrolled")
        });
        ui.click(clicked.center(), gpui::MouseButton::Left);
        assert_eq!(
            play_requests(),
            [(30.5, false)],
            "A stopped song should begin playing at the clicked cue"
        );
        ui.frame().await;
        ui.update(|music, _, _| {
            assert_eq!(
                music.playback_position(),
                30.5,
                "Clicking a line plays from it"
            );
            assert_eq!(music.player_page.lyrics_follow.line, Some(6));
            let list = &music.player_page.lyrics_follow.list;
            assert!(
                list.logical_scroll_top() != gpui::ListOffset::default()
                    && on_screen(music, 6).is_some(),
                "Following resumes from the clicked line"
            );
        });

        key(ui.window, ui.cx, "home").await;
        let sync = ui.update(|music, _, _| {
            let list = &music.player_page.lyrics_follow.list;
            assert_eq!(list.logical_scroll_top(), gpui::ListOffset::default());
            list.viewport_bounds().bottom_right() - point(px(60.), px(26.))
        });
        ui.click(sync, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.lyrics_follow.list.logical_scroll_top()
                    != gpui::ListOffset::default(),
                "Sync lyrics returns to the playing line"
            );
            assert_eq!(music.playback_position(), 30.5);
        });
        assert!(
            play_requests().is_empty(),
            "Sync lyrics must not play the line under it"
        );

        let copy = ui.update(|music, _, _| {
            let list = &music.player_page.lyrics_follow.list;
            list.viewport_bounds().bottom_right() - point(px(60.), px(26.))
        });
        ui.click(copy, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, cx| {
            let expected = music.loaded_lyrics_text().expect("timed lyrics are loaded");
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some(expected)
            );
            assert_eq!(
                music.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("Lyrics copied")
            );
            assert_eq!(music.playback_position(), 30.5);
        });
        assert!(
            play_requests().is_empty(),
            "Copy lyrics must not play the line under it"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_song_menu_holds_the_stacked_player_page_still() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (800., 600.), |music, _, _| {
            music.account = None;
            let tracks = crate::app::sync::tests::page(30, false).tracks();
            music.library.queue.replace(tracks, 0);
            music.player_open = true;
        });
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert!(music.player_page.stacked);
            music.open_player_menu(window, cx);
        });
        ui.frame().await;
        let down = point(px(0.), px(-60.));
        for menu_open in [true, false] {
            scroll_wheel(&mut ui, 2, 0.5, px(300.), down).await;
            ui.update(|music, window, cx| {
                assert_eq!(music.overlay.is_some(), menu_open);
                let scrolled = music.player_page.page_scroll.offset().y < px(0.);
                assert_eq!(scrolled, !menu_open);
                music.close_overlay(window, cx);
            });
            ui.frame().await;
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn the_playing_song_in_related_pauses_and_resumes_in_place() -> Result<()> {
    use crate::player::record_play_requests;

    super::navigation::check_cache_window(async |mut ui| {
        let (player, play_requests) = record_play_requests();
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            super::isolate_playback(music);
            music.account = None;
            music.player = Some(player);
            let related = crate::app::sync::tests::page(3, false);
            let tracks = related.tracks();
            music.library.queue.replace(tracks.clone(), 1);
            music.active_id = Some(42);
            music.playback = crate::app::Playback::Loaded {
                paused: false,
                buffering: false,
            };
            music.position = 23.;
            music.now_playing = Some(crate::watch::Watch {
                related: Some("MPTRrelated".into()),
                ..watch_without_panels(tracks[1].clone())
            });
            music.player_open = true;
            music.select_player_tab(PlayerTab::Related, cx);
            music.show_related("MPTRrelated", related, cx);
        });
        ui.frame().await;
        // The playing song is the shelf's second row: 48px rows 16px apart, art 8px in.
        let art = ui.update(|music, _, _| {
            let carousel = music.related_carousel(0).0.bounds();
            point(carousel.left() + px(32.), carousel.top() + px(88.))
        });
        ui.hover(art).await;
        for paused in [true, false] {
            ui.click(art, gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|music, _, _| {
                assert_eq!(music.playback.is_paused(), paused);
                assert_eq!(music.position, 23.);
                assert!(music.player_open);
                assert!(play_requests().is_empty(), "The song must not restart");
            });
        }
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_long_biography_in_related_opens_on_click_and_tab_reaches_its_link() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            super::isolate_playback(music);
            music.account = None;
            let song = crate::app::sync::tests::page(1, false).tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            music.now_playing = Some(crate::watch::Watch {
                related: Some("MPTRrelated".into()),
                ..watch_without_panels(song)
            });
            music.player_open = true;
            music.select_player_tab(PlayerTab::Related, cx);
            let description = "A biography of some length. ".repeat(80) + "https://example.com";
            let link = description.len() - 19..description.len();
            let related = crate::catalog::Page {
                about: Some(crate::catalog::DescriptionSection {
                    title: "About the artist".into(),
                    subheader: None,
                    description,
                    links: vec![(link, "https://example.com".parse().unwrap())],
                    footer: None,
                }),
                ..Default::default()
            };
            music.show_related("MPTRrelated", related, cx);
        });
        ui.frame().await;
        let about = |ui: &mut super::NativeWindow<'_>| {
            ui.update(|music, _, _| music.related_bounds(0).expect("the biography is drawn"))
        };
        let closed = about(&mut ui);
        for open in [true, false] {
            ui.click(closed.center(), gpui::MouseButton::Left);
            ui.frame().await;
            let height = about(&mut ui).size.height;
            assert_eq!(height > closed.size.height, open);
        }
        ui.click(closed.center(), gpui::MouseButton::Left);
        ui.frame().await;
        key(ui.window, ui.cx, "tab").await;
        ui.frame().await;
        assert!(
            about(&mut ui).top() < closed.top(),
            "Tab scrolls to the link at the end"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_related_carousel_can_scroll_away_from_the_focused_song() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            super::isolate_playback(music);
            music.account = None;
            let related = crate::app::sync::tests::page(40, false);
            let song = related.tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            music.now_playing = Some(crate::watch::Watch {
                related: Some("MPTRrelated".into()),
                ..watch_without_panels(song)
            });
            music.player_open = true;
            music.select_player_tab(PlayerTab::Related, cx);
            music.show_related("MPTRrelated", related, cx);
        });
        ui.frame().await;
        key(ui.window, ui.cx, "tab").await;
        ui.update(|music, window, cx| {
            let (_, songs) = music.related_carousel(0);
            window.focus(&songs[39], cx);
        });
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert!(window.last_input_was_keyboard());
            let (scroll, _) = music.related_carousel(0);
            assert!(
                scroll.offset().x < px(0.),
                "Focusing the last song scrolls it into view"
            );
            // As the wheel does over a still pointer.
            scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, _| {
            assert_eq!(
                music.related_carousel(0).0.offset().x,
                px(0.),
                "The carousel must stay where it was scrolled"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn covers_below_the_page_load_early_at_the_size_their_shelf_draws() -> Result<()> {
    use crate::{app::sync::tests::page, catalog::ShelfLayout};

    super::navigation::check_cache_window(async |mut ui| {
        for layout in [
            ShelfLayout::Cards,
            ShelfLayout::Videos,
            ShelfLayout::Songs,
            ShelfLayout::Episodes,
        ] {
            let url = format!("https://invalid.example/{layout:?}");
            ui.update(|view, window, cx| {
                window.resize(size(px(1280.), px(800.)));
                view.route = Route::Home;
                let mut shelf = page(8, false).shelves.remove(0);
                shelf.layout = ShelfLayout::Cards;
                view.page.shelves = vec![shelf; 4];
                let below = &mut view.page.shelves[3];
                below.layout = layout;
                below.items[0].track_mut().unwrap().thumbnail = Some(url.clone());
                view.player_open = false;
                view.error = None;
                view.shelf_scroll.clear();
                view.catalog_requests.cancel(CatalogTarget::Page);
                view.rebuild_rows();
                view.detail_list.reset(5);
                // The workers start with the first visible cover.
                view.artwork
                    .get("https://invalid.example/visible", size(px(48.), px(48.)));
                cx.notify();
            });
            for _ in 0..20 {
                ui.update(|_, _, cx| cx.notify());
                ui.frame().await;
            }
            let early = ui.update(|view, _, _| {
                assert!(view.detail_list.state.bounds_for_item(4).is_none());
                view.artwork.requested_sizes(&url)
            });
            assert_eq!(early.len(), 1, "{layout:?}");

            ui.update(|view, _, cx| {
                view.detail_list.state.scroll_to_reveal_item(4);
                cx.notify();
            });
            ui.frame().await;
            let shown = ui.update(|view, _, _| {
                assert!(view.detail_list.state.bounds_for_item(4).is_some());
                view.artwork.requested_sizes(&url)
            });
            assert_eq!(shown, early, "{layout:?}");
        }
    })
}

/// A song YouTube Music won't play shows no play button on hover in a song shelf such as
/// Quick picks, as in a list, while the songs beside it still do.
#[test]
#[ignore = "requires an isolated native X11 window; synthetic songs only"]
fn an_unavailable_song_in_a_song_shelf_shows_no_play_button_on_hover() -> Result<()> {
    use crate::app::sync::tests::page;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.route = Route::Home;
            view.page = page(4, false);
            if let Some(track) = view.page.shelves[0].items[0].track_mut() {
                track.details.unavailable = true;
            }
            view.player_open = false;
            view.error = None;
            view.shelf_scroll.clear();
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            cx.notify();
        });
        let mut column = None;
        for _ in 0..10 {
            ui.frame().await;
            column = ui.update(|view, _, _| {
                view.shelf_scroll
                    .get(&0)
                    .and_then(|shelf| shelf.bounds_for_item(0))
            });
            if column.is_some() {
                break;
            }
        }
        let column = column.expect("the shelf is drawn");
        let scale = ui.update(|_, window, _| window.scale_factor());
        // The first column holds four 48px rows 16px apart; hover each row's art.
        let row_top = |row: f32| column.top() + px(row * 64.);
        let changed_when_hovered =
            |ui: &mut super::NativeWindow<'_>, idle: &image::RgbaImage, row: f32, name: &str| {
                let hovered = capture_frame(ui.window, ui.cx, name);
                let top = (f32::from(row_top(row)) * scale) as u32;
                let left = (f32::from(column.left()) * scale) as u32;
                let right = (f32::from(column.right()) * scale) as u32;
                (top..top + (48. * scale) as u32)
                    .flat_map(|y| (left..right).map(move |x| (x, y)))
                    .any(|(x, y)| idle.get_pixel(x, y) != hovered.get_pixel(x, y))
            };
        ui.hover(point(px(2.), px(400.))).await;
        let idle = capture_frame(ui.window, ui.cx, "song-shelf-idle");
        ui.hover(point(column.left() + px(32.), row_top(1.) + px(24.)))
            .await;
        assert!(
            changed_when_hovered(&mut ui, &idle, 1., "song-shelf-hover-available"),
            "an available song shows its play button"
        );
        ui.hover(point(column.left() + px(32.), row_top(0.) + px(24.)))
            .await;
        assert!(
            !changed_when_hovered(&mut ui, &idle, 0., "song-shelf-hover-unavailable"),
            "an unavailable song shows nothing new on hover"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic lyrics only"]
fn unavailable_lyrics_do_not_redraw_on_position_samples() -> Result<()> {
    use crate::song_text::{Lyrics, LyricsText, TimedLine};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            let song = prepare_panel_song(music);
            music.catalog_requests = crate::app::CatalogRequests::new();
            music.position = 6.;
            music.now_playing = Some(Watch {
                lyrics: Some("MPLYtimed".into()),
                ..watch_without_panels(song)
            });
            music.player_page.show_lyrics(
                "MPLYtimed",
                Lyrics {
                    text: LyricsText::Timed(vec![TimedLine {
                        start_seconds: 5.,
                        text: "First line".into(),
                    }]),
                    source: None,
                },
            );
            music.select_player_tab(PlayerTab::Lyrics, cx);
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert_eq!(music.player_page.lyrics_follow.line, Some(0));
            let next = music.page.tracks().remove(1);
            music.library.queue.replace(vec![next.clone()], 0);
            music.now_playing = Some(watch_without_panels(next));
            music.active_id = Some(42);
            music.position = 0.;
            music.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            cx.notify();
        });
        let before = wait_for_quiescence(ui.window, ui.cx).await;
        send_position(&mut ui, 1);
        ui.frame().await;
        let after = ui.update(|music, _, cx| render_counts(music, cx));
        assert!(after.1 > before.1, "The player bar must still advance");
        assert_eq!(after.0, before.0, "Unavailable lyrics should stay idle");
    })
}

/// Lyrics under the lowered phone-width sheet are not on screen, so positions must neither
/// redraw them nor keep arriving several times a second. Raising the sheet shows the playing
/// line at once and asks for those positions again, without waiting for the next sample.
#[test]
#[ignore = "requires an isolated native window; synthetic lyrics only"]
fn hidden_lyrics_stay_idle_until_the_sheet_shows_them() -> Result<()> {
    use crate::song_text::{Lyrics, LyricsText, TimedLine};

    fn position(ui: &mut NativeWindow<'_>, seconds: f64) {
        ui.update(|music, _, cx| {
            music.player_event(
                PlayerEvent::Position {
                    track_id: 42,
                    seconds,
                },
                cx,
            );
        });
    }

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (400., 800.), |music, _, cx| {
            let song = prepare_panel_song(music);
            music.catalog_requests = crate::app::CatalogRequests::new();
            music.active_id = Some(42);
            music.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            music.position = 6.;
            music.now_playing = Some(Watch {
                lyrics: Some("MPLYtimed".into()),
                ..watch_without_panels(song)
            });
            let lines = (0..40)
                .map(|line| TimedLine {
                    start_seconds: f64::from(line) * 5. + 0.5,
                    text: format!("Line {line}"),
                })
                .collect();
            music.player_page.show_lyrics(
                "MPLYtimed",
                Lyrics {
                    text: LyricsText::Timed(lines),
                    source: None,
                },
            );
            music.select_player_tab(PlayerTab::Lyrics, cx);
            music.set_sheet(true, cx);
        });
        wait_for_quiescence(ui.window, ui.cx).await;
        ui.update(|music, _, cx| {
            assert_eq!(music.player_page.lyrics_follow.line, Some(1));
            assert_eq!(music.visible_lyric_range(), Some(5.5..10.5));
            music.set_sheet(false, cx);
        });
        position(&mut ui, 11.);
        let before = wait_for_quiescence(ui.window, ui.cx).await;
        ui.update(|music, _, _| {
            assert_eq!(music.visible_lyric_range(), None);
        });
        // Samples within one second change only the hidden line.
        position(&mut ui, 11.2);
        ui.frame().await;
        position(&mut ui, 11.4);
        ui.frame().await;
        let after = ui.update(|music, _, cx| render_counts(music, cx));
        assert_eq!(after.0, before.0, "Hidden lyrics must not redraw");

        ui.update(|music, _, cx| music.set_sheet(true, cx));
        wait_for_quiescence(ui.window, ui.cx).await;
        ui.update(|music, _, _| {
            assert_eq!(
                music.player_page.lyrics_follow.line,
                Some(2),
                "The sheet shows the playing line as it rises"
            );
            assert_eq!(music.visible_lyric_range(), Some(10.5..15.5));
        });

        #[cfg(target_os = "linux")]
        if ui.update(|_, win, _| {
            matches!(
                HasWindowHandle::window_handle(win).unwrap().as_raw(),
                RawWindowHandle::Xcb(_)
            )
        }) {
            for visible in [false, true] {
                super::preparation::map_window(&mut ui, visible).await;
                ui.update(|music, _, _| {
                    assert_eq!(
                        music.visible_lyric_range(),
                        visible.then_some(10.5..15.5),
                        "Only visible lyrics need cue updates"
                    );
                });
            }
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic lyrics only"]
fn plain_lyrics_reach_the_source_and_start_at_the_top_of_the_next_song() -> Result<()> {
    use crate::song_text::{Lyrics, LyricsText};

    super::navigation::check_cache_window(async |mut ui| {
        let show = |music: &mut Music, id: &str, cx: &mut Context<Music>| {
            let song = prepare_panel_song(music);
            music.now_playing = Some(Watch {
                lyrics: Some(id.into()),
                ..watch_without_panels(song)
            });
            music.select_player_tab(PlayerTab::Lyrics, cx);
            music.player_page.show_lyrics(
                id,
                Lyrics {
                    text: LyricsText::Plain((0..203).map(|i| format!("Line {i}")).collect()),
                    source: Some("Source: test".into()),
                },
            );
            cx.notify();
        };
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            show(music, "first", cx)
        });
        ui.frame().await;
        let pane = ui.update(|music, window, cx| {
            window.focus(&music.focus, cx);
            music.player_page.lyrics_follow.list.viewport_bounds()
        });
        ui.hover(pane.center()).await;
        ui.key("end").await;
        ui.update(|music, _, _| {
            let follow = &music.player_page.lyrics_follow;
            let source = follow
                .list
                .bounds_for_item(follow.list.item_count() - 1)
                .expect("source below the last line");
            assert!(source.top() >= pane.top() && source.bottom() <= pane.bottom());
            let last = follow
                .list
                .bounds_for_item(follow.list.item_count() - 2)
                .unwrap();
            assert!(
                last.top() >= pane.top() && last.bottom() <= source.top(),
                "final three lines are visible above the source"
            );
            assert!(
                (1..follow.list.item_count()).contains(&follow.rows_rendered.get()),
                "scrolling rebuilt the whole song"
            );
        });
        ui.update(|music, _, cx| show(music, "second", cx));
        ui.frame().await;
        ui.update(|music, _, _| {
            let list = &music.player_page.lyrics_follow.list;
            assert_eq!(
                list.bounds_for_item(0).unwrap().top(),
                list.viewport_bounds().top()
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic lyrics only"]
fn paused_lyrics_keep_the_current_line_visible_after_rewrapping() -> Result<()> {
    use crate::song_text::{Lyrics, LyricsText, TimedLine};

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            let song = prepare_panel_song(music);
            music.position = 151.;
            music.now_playing = Some(Watch {
                lyrics: Some("MPLYtimed".into()),
                ..watch_without_panels(song)
            });
            music.select_player_tab(PlayerTab::Lyrics, cx);
            let lines = (0..40)
                .map(|line| TimedLine {
                    start_seconds: f64::from(line) * 5. + 0.5,
                    text: format!(
                        "Line {line} {}",
                        "a group of words ".repeat(if line < 20 { 12 } else { 25 })
                    ),
                })
                .collect();
            music.player_page.show_lyrics(
                "MPLYtimed",
                Lyrics {
                    text: LyricsText::Timed(lines),
                    source: None,
                },
            );
        });
        ui.frame().await;
        ui.frame().await;
        // Seek past several screens of wrapped lines in either direction while paused.
        for (width, current) in [(990., 12), (1240., 12), (1240., 30), (1240., 8)] {
            let requested = size(px(width), px(700.));
            ui.update(|music, window, cx| {
                music.position = current as f64 * 5. + 1.;
                window.resize(requested);
                cx.notify();
            });
            ui.frame().await;
            ui.frame().await;
            ui.update(|music, window, _| {
                super::assert_viewport(window, requested);
                let follow = &music.player_page.lyrics_follow;
                assert_eq!(follow.line, Some(current));
                let pane = follow.list.viewport_bounds();
                let line = follow.list.bounds_for_item(current).expect("current line");
                assert!(
                    line.top() >= pane.top() && line.bottom() <= pane.bottom(),
                    "Current lyric at {width}px: {line:?} outside {pane:?}"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic playback events only"]
fn paused_mobile_player_shows_newly_buffered_audio() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (400., 800.), |music, _, _| {
            let song = prepare_panel_song(music);
            music.catalog_requests = crate::app::CatalogRequests::new();
            music.measured_duration = Some((song.id.clone(), 200.));
            music.now_playing = Some(watch_without_panels(song));
            music.position = 40.;
        });
        wait_for_quiescence(ui.window, ui.cx).await;
        let first = ui.logical_frame("paused-buffer-start");
        let center = ui.update(|music, _, cx| {
            assert!(music.mobile_page_shows_progress());
            music.player_event(
                PlayerEvent::Buffered {
                    track_id: 1,
                    seconds: 140.,
                },
                cx,
            );
            music.seek_bounds.get().center()
        });
        let x = f32::from(center.x).round() as u32;
        let y = f32::from(center.y).round() as u32;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            ui.cx
                .background_executor()
                .timer(Duration::from_secs(1))
                .await;
            let frame = ui.logical_frame("paused-buffer-end");
            if frame.get_pixel(x, y)[0] > first.get_pixel(x, y)[0] {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "The buffer should reach the midpoint without a position event"
            );
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic playback events only"]
fn hidden_window_and_non_visual_events_skip_idle_redraws() -> Result<()> {
    use crate::player::{AudioDevice, PlayerEvent};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            super::isolate_playback(music);
            music.account = None;
            music.account_operation = None;
            music.catalog_requests = crate::app::CatalogRequests::new();
            let song = prepare_panel_song(music);
            music.active_id = Some(1);
            music.playback = crate::app::Playback::Loaded {
                paused: false,
                buffering: false,
            };
            music.measured_duration = Some((song.id.clone(), 200.));
            music.now_playing = Some(watch_without_panels(song));
            music.position = 10.;
            music.set_window_visible(true, cx);
            cx.notify();
        });
        wait_for_quiescence(ui.window, ui.cx).await;

        macro_rules! counts {
            () => {
                ui.update(|music, _, cx| {
                    (
                        music.renders,
                        music.player_bar.read(cx).renders,
                        music.content_view.read(cx).renders,
                    )
                })
            };
        }

        let before = counts!();
        ui.update(|music, _, cx| {
            music.player_event(
                PlayerEvent::Seekable {
                    track_id: 1,
                    seekable: true,
                },
                cx,
            );
            music.player_event(
                PlayerEvent::AudioDevices(vec![AudioDevice {
                    name: "pulse/sink".into(),
                    description: "Speakers".into(),
                }]),
                cx,
            );
        });
        ui.frame().await;
        assert_eq!(
            counts!(),
            before,
            "Seekable and background AudioDevices must not redraw any view"
        );

        ui.update(|music, window, cx| {
            music.open_overlay(Overlay::Settings, window, cx);
            if let Some(overlay) = &mut music.overlay {
                overlay.kind = Overlay::SettingChoices(
                    crate::app::SettingMenu::AudioDevice,
                    None,
                    std::rc::Rc::default(),
                );
            }
            cx.notify();
        });
        ui.frame().await;
        let picker_open = counts!();
        ui.update(|music, _, cx| {
            music.player_event(
                PlayerEvent::AudioDevices(vec![
                    AudioDevice {
                        name: "pulse/sink".into(),
                        description: "Speakers".into(),
                    },
                    AudioDevice {
                        name: "pulse/headset".into(),
                        description: "Headset".into(),
                    },
                ]),
                cx,
            );
        });
        ui.frame().await;
        assert!(
            counts!().0 > picker_open.0,
            "AudioDevices arriving while the Audio output picker is open must redraw it"
        );
        ui.update(|music, window, cx| music.close_overlay(window, cx));
        ui.frame().await;

        ui.update(|music, _, cx| music.set_window_visible(false, cx));
        ui.frame().await;
        let hidden = counts!();
        ui.update(|music, _, cx| {
            music.player_event(
                PlayerEvent::Position {
                    track_id: 1,
                    seconds: 25.,
                },
                cx,
            );
            music.player_event(
                PlayerEvent::Buffered {
                    track_id: 1,
                    seconds: 90.,
                },
                cx,
            );
            assert!(
                music.buffered_redraw.is_none(),
                "hidden window must not schedule a buffered redraw timer"
            );
        });
        ui.frame().await;
        assert_eq!(
            counts!(),
            hidden,
            "hidden window must not redraw on Position or Buffered updates"
        );

        ui.update(|music, _, cx| music.set_window_visible(true, cx));
        ui.frame().await;
        let shown = counts!();
        assert!(
            shown.1 > hidden.1,
            "restoring window visibility must redraw the player bar"
        );
    })
}

/// Keyboard focus must not paint over Play's white circle, which would hide its dark icon.
#[test]
#[ignore = "requires an isolated native window; synthetic playback events only"]
fn tabbing_through_the_mobile_player_keeps_play_white() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (400., 800.), |music, _, _| {
            let song = prepare_panel_song(music);
            music.catalog_requests = crate::app::CatalogRequests::new();
            music.now_playing = Some(watch_without_panels(song));
        });
        wait_for_quiescence(ui.window, ui.cx).await;
        for step in 0..14 {
            let frame = ui.logical_frame("mobile-play-focus");
            let white = image::imageops::crop_imm(&frame, 160, 560, 80, 180)
                .to_image()
                .pixels()
                .filter(|pixel| pixel.0[..3].iter().all(|channel| *channel > 240))
                .count();
            assert!(
                white > 2_500,
                "Play lost its circle after {step} tabs: {white}"
            );
            ui.key("tab").await;
            ui.frame().await;
        }
    })
}

fn prepare_panel_song(music: &mut Music) -> crate::catalog::Track {
    super::isolate_playback(music);
    music.account = None;
    music.player_open = true;
    let song = music.page.tracks().remove(0);
    music.library.queue.replace(vec![song.clone()], 0);
    music.active_id = Some(1);
    music.playback = Playback::Loaded {
        paused: true,
        buffering: false,
    };
    song
}

#[test]
#[ignore = "requires an isolated native window; uses fixture comments"]
fn read_more_wraps_the_whole_comment() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            prepare_panel_song(music);
            music.seed_comments_for_render();
            music.select_player_tab(PlayerTab::Comments, cx);
        });
        for (width, lines) in [(1280., 11.), (1920., 7.)] {
            resize_for_render(&mut ui, (width, 900.), |_, _, _| {});
            ui.frame().await;
            let list = ui.update(|music, window, cx| {
                music
                    .focus_first_comment_reply_for_test(window, cx)
                    .unwrap();
                let Some(crate::app::Scroller::List(list)) = &music.scroll_areas.page else {
                    panic!("expected a comment list");
                };
                list.clone()
            });
            ui.frame().await;
            for _stop in ["Reply", "Dislike", "Like", "Read more"] {
                ui.key("shift-tab").await;
            }
            let height = || list.bounds_for_item(1).unwrap().size.height;
            let collapsed = height();
            ui.key("enter").await;
            assert_eq!(
                height() - collapsed,
                px((lines - 4.) * 20.),
                "Read more at {width}px"
            );
            ui.key("enter").await;
            assert_eq!(height(), collapsed);
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; uses fixture comments"]
fn hiding_replies_keeps_the_same_toggle_under_the_pointer() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, _| {
            prepare_panel_song(music);
        });
        for nested in [false, true] {
            let (list, toggle) = ui.update(|music, _, cx| {
                let thread = music.seed_open_thread_for_test(nested);
                music.select_player_tab(PlayerTab::Comments, cx);
                cx.notify();
                thread
            });
            ui.frame().await;
            let count = list.item_count();
            let bounds = list.bounds_for_item(toggle).unwrap();
            let button = bounds.origin + point(px(110.), px(30.));
            ui.click(button, gpui::MouseButton::Left);
            ui.frame().await;
            assert!(list.item_count() < count);
            ui.click(button, gpui::MouseButton::Left);
            ui.frame().await;
            assert_eq!(
                list.item_count(),
                count,
                "reopen at {button:?}, nested={nested}"
            );
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; uses fixture comments"]
fn tab_into_scrolled_comments_starts_at_the_first_control() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let list = ui.update(|music, _, cx| {
            let song = prepare_panel_song(music);
            music.now_playing = Some(Watch {
                comments: Some(
                    crate::catalog::Continuation::from_response(
                        "fixture",
                        &serde_json::json!({}),
                        None,
                    )
                    .unwrap(),
                ),
                ..watch_without_panels(song)
            });
            let (list, _) = music.seed_open_thread_for_test(false);
            music.select_player_tab(PlayerTab::Comments, cx);
            cx.notify();
            list
        });
        resize_for_render(&mut ui, (1280., 700.), |_, _, _| {});
        ui.frame().await;
        assert!(list.logical_scroll_top().item_ix > 1);
        ui.update(|music, window, cx| {
            let comments = &music.player_page.tab_focus.as_ref().unwrap()[2];
            window.focus(comments, cx);
        });
        for _stop in ["More tabs", "Sort by"] {
            ui.key("tab").await;
        }
        ui.frame().await;
        assert_eq!(list.logical_scroll_top().item_ix, 0);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data"]
fn failed_lyrics_offer_a_retry_that_asks_again() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            cx.set_global(SongTextRetry::default());
            let song = prepare_panel_song(music);
            music.select_player_tab(PlayerTab::Lyrics, cx);
            music.load_current_details(cx);
            let job = music.playback_jobs.captured().try_recv().unwrap();
            // The song text worker rejects this ID before any request leaves the app.
            let watch = Watch {
                lyrics: Some("MPLY!invalid".into()),
                ..watch_without_panels(song)
            };
            music.playback_result(job.watch_result(Ok(watch)), cx);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let retry = loop {
            ui.frame().await;
            if let Some(retry) = ui.cx.update(|cx| cx.global::<SongTextRetry>().0) {
                break retry;
            }
            assert!(
                Instant::now() < deadline,
                "the failed lyrics never offered Retry"
            );
        };
        let failed = ui.update(|music, _, _| music.player_page.latest_request);
        ui.click(retry.center(), gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.latest_request > failed,
                "Retry must request the lyrics again"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read the player tabs"]
fn a_focused_player_tab_shows_its_whole_focus_ring() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            music.player_open = true;
            let song = music.page.tracks().remove(0);
            music.library.queue.replace(vec![song.clone()], 0);
            music.now_playing = Some(watch_without_panels(song));
            music.select_player_tab(PlayerTab::UpNext, cx);
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        // The tab strip clips everything outside a tab, so the ring's top and bottom
        // edges must be drawn within Up next itself.
        for _ in 0..60 {
            ui.key("tab").await;
            let ringed = ui.update(|music, window, _| {
                let Some(tab) = music.player_page.tabs_scroll.bounds_for_item(0) else {
                    return false;
                };
                let image = capture(window, "player-tab-focus");
                let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()) as u32;
                let edge = |y: gpui::Pixels| {
                    (device(tab.left() + px(8.))..device(tab.right() - px(8.)))
                        .all(|x| image.get_pixel(x, device(y))[0] > 200)
                };
                edge(tab.top() + px(1.)) && edge(tab.bottom() - px(1.))
            });
            if ringed {
                return;
            }
        }
        panic!("No Tab stop drew a whole focus ring on Up next");
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks and covers only"]
fn the_player_page_has_the_next_songs_cover_ready() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let covers = [(64, [200, 40, 20, 255]), (800, [20, 60, 200, 255])].map(|(edge, color)| {
            let url = format!("https://i.ytimg.com/vi/native-cover-{}/cover.png", color[0]);
            super::cache_artwork(
                &url,
                image::RgbaImage::from_pixel(edge, edge, image::Rgba(color)),
            );
            url
        });
        ui.update(|music, _, cx| {
            music.account = None;
            let mut songs = music.page.tracks()[..2].to_vec();
            for (song, cover) in songs.iter_mut().zip(&covers) {
                song.thumbnail = Some(cover.clone());
            }
            music.library.queue.replace(songs, 0);
            music.player_open = true;
            cx.notify();
        });
        // Drawing one cover asks for the next, so wait until no frame asks for more.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut idle_frames = 0;
        while idle_frames < 3 {
            assert!(Instant::now() < deadline, "The covers did not load");
            ui.frame().await;
            let idle = ui.update(|music, _, _| music.artwork.is_idle());
            idle_frames = if idle { idle_frames + 1 } else { 0 };
        }
        // The small cover should stay red all the way to its straight edges.
        #[cfg(target_os = "linux")]
        {
            let frame = capture_frame(ui.window, ui.cx, "enlarged-cover");
            let mid = frame.width() / 2;
            let row = |x| frame.get_pixel(x, frame.height() / 2).0;
            assert_eq!(row(mid), [200, 40, 20, 255]);
            let left = (0..mid).rev().find(|&x| row(x)[0] < 20).unwrap();
            let right = (mid..frame.width()).find(|&x| row(x)[0] < 20).unwrap();
            assert_eq!(row(left + 1), row(mid));
            assert_eq!(row(right - 1), row(mid));
        }
        ui.update(|music, _, _| {
            music.library.queue.select(1);
            let next = music.current_thumbnail().unwrap();
            assert_eq!(next, covers[1]);
            assert!(
                music.artwork.get(&next, size(px(400.), px(400.))).is_some(),
                "The next song must open with its cover, not a blank one"
            );
        });
    })
}

/// As on the web, the playing song's row keeps its speaker while the pointer is on the row
/// and shows Pause only over the artwork.
#[test]
#[ignore = "requires a private native desktop and D-Bus; synthetic tracks only"]
fn the_playing_row_shows_pause_only_over_its_artwork() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            music.player_open = true;
            music.library.queue.replace(music.page.tracks(), 0);
            music.select_player_tab(PlayerTab::UpNext, cx);
            music.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let row = ui.update(|music, _, _| music.player_page.queue_bounds.get().origin);
        let art = |ui: &mut NativeWindow| {
            ui.update(|_, window, _| {
                let image = capture(window, "playing-row-art");
                let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()) as u32;
                let (left, top) = (device(row.x + px(8.)), device(row.y + px(13.)));
                image::imageops::crop_imm(&image, left, top, device(px(32.)), device(px(30.)))
                    .to_image()
            })
        };
        ui.hover(point(px(4.), px(4.))).await;
        let away = art(&mut ui);
        ui.hover(row + point(px(160.), px(28.))).await;
        assert!(
            art(&mut ui) == away,
            "The row alone must leave the speaker in place"
        );
        ui.hover(row + point(px(24.), px(28.))).await;
        assert!(art(&mut ui) != away, "The artwork must show Pause");
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read the header over artist artwork"]
fn header_focus_keeps_the_artist_artwork_visible() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let url = "https://i.ytimg.com/vi/native-header-focus/cover.png";
        super::cache_artwork(
            url,
            image::RgbaImage::from_pixel(96, 96, image::Rgba([180, 100, 50, 255])),
        );
        let mut page = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicImmersiveHeaderRenderer":{
                "title":{"simpleText":"Artist"}
            }},"contents":[]}),
            "Artist",
        )
        .unwrap();
        page.header.as_mut().unwrap().thumbnail = Some(url.into());
        resize_for_render(&mut ui, (800., 800.), |music, window, cx| {
            let artist = crate::catalog::BrowseLink::new("UCnative-header", "Artist");
            set_responsive_page(music, Route::Browse(artist), page, true);
            window.focus(&music.focus, cx);
        });
        wait_for_quiescence(ui.window, ui.cx).await;
        let rest = capture_frame(ui.window, ui.cx, "artist-header-unfocused");
        ui.key("tab").await;
        ui.key("tab").await;
        let logo = capture_frame(ui.window, ui.cx, "artist-header-logo-focused");
        let scale = ui.update(|_, window, _| window.scale_factor());
        let pixel = |image: &image::RgbaImage, x: f32, y: f32| {
            *image.get_pixel((x * scale) as u32, (y * scale) as u32)
        };
        let backdrop = pixel(&rest, 97., 22.);
        let blue = image::Rgba([62, 166, 255, 255]);
        assert!(backdrop.0[0] > 50, "The photo must show behind the logo");
        assert_eq!(pixel(&logo, 97., 22.), backdrop);
        assert_eq!(pixel(&logo, 97., 18.), blue);
        for _ in 0..3 {
            ui.key("tab").await;
        }
        let sign_in = capture_frame(ui.window, ui.cx, "artist-header-sign-in-focused");
        assert_eq!(pixel(&sign_in, 674., 24.), pixel(&rest, 750., 24.));
        assert_eq!(pixel(&sign_in, 700., 14.), blue);
        assert_eq!(
            pixel(&sign_in, 700., 15.),
            image::Rgba([241, 241, 241, 255])
        );
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read a song menu's focused action"]
fn a_focused_menu_action_keeps_the_menu_color() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        // The menu opens at the pointer: a fixed spot, not wherever the desktop's pointer rests.
        ui.hover(point(px(320.), px(120.))).await;
        ui.update(|music, window, cx| {
            music.account = None;
            music.route = Route::Browse(crate::catalog::BrowseLink::new("VLmenu", "Playlist"));
            music.page = crate::app::sync::tests::response(&[("Songs", vec![0, 1])], None, true);
            music.rebuild_rows();
            music.open_item_menu(1, window, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("down").await;
        ui.key("down").await;
        let (focused, panel) = ui.update(|music, window, _| {
            let image = capture(window, "menu-action-focus");
            let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()).round() as u32;
            let scroll = &music.menu_scroll;
            let offset = scroll.offset().y;
            // The ring's inner blue band runs inside the focused action's top and bottom edges;
            // a neighbor only touches its outer band on one side.
            let blue = |y: u32, x: gpui::Pixels| {
                let pixel = image.get_pixel(device(x), y);
                pixel[2] > 200 && pixel[0] < 100
            };
            let focused = (1..)
                .map_while(|child| scroll.bounds_for_item(child))
                .map(|row| row + point(px(0.), offset))
                .filter(|row| {
                    blue(device(row.top()), row.center().x)
                        && blue(device(row.bottom()) - 1, row.center().x)
                })
                .map(|row| {
                    let inside = point(row.right() - px(24.), row.center().y);
                    image.get_pixel(device(inside.x), device(inside.y)).0
                })
                .collect::<Vec<_>>();
            let panel = music.theme.panel.to_rgb();
            let panel = [panel.r, panel.g, panel.b].map(|channel| (channel * 255.).round() as u8);
            (focused, panel)
        });
        assert_eq!(
            focused.len(),
            1,
            "Exactly one menu action must show the focus ring"
        );
        assert_eq!(
            focused[0][..3],
            panel,
            "A focused menu action must keep the menu's color inside its ring, not the page's"
        );
    })
}

/// The bounds of the pixels within `area` (left, top, right, bottom) that turned
/// bright between two captures, such as a focus ring that appeared. A ring that
/// went away elsewhere darkens its pixels, so it is left out.
fn new_ring_bounds(
    before: &image::RgbaImage,
    after: &image::RgbaImage,
    (left, top, right, bottom): (u32, u32, u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in top..bottom {
        for x in left..right {
            let pixel = after.get_pixel(x, y);
            if pixel[0] > 200 && before.get_pixel(x, y) != pixel {
                found = Some(found.map_or((x, y, x, y), |(l, t, r, b)| {
                    (l.min(x), t.min(y), r.max(x), b.max(y))
                }));
            }
        }
    }
    found
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read song row controls"]
fn a_focused_song_row_button_shows_its_whole_focus_ring() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.account = None;
            music.route = Route::Search(crate::app::Search::new(
                "test",
                crate::search::SearchScope::Catalog,
            ));
            music.page = crate::app::sync::tests::page(1, false);
            music.rebuild_rows();
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let shot = |window: WindowHandle<Music>, cx: &mut AsyncApp| {
            window
                .update(cx, |_, window, _| capture(window, "song-row-focus"))
                .unwrap()
        };
        // The song's line in the page list, in device pixels, with room for its ring.
        let (item_left, item_top, item_right, item_bottom) = ui.update(|music, window, _| {
            let row = music
                .list_rows
                .iter()
                .position(|row| matches!(row, crate::app::ListRow::Item(_)))
                .unwrap();
            let item = music
                .detail_list
                .state
                .bounds_for_item(row + usize::from(music.detail_list.inline_header))
                .unwrap();
            let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()) as u32;
            (
                device(item.left()),
                device(item.top()).saturating_sub(8),
                device(item.right()),
                device(item.bottom()) + 8,
            )
        });
        let mut previous = shot(window, ui.cx);
        // The song row is the first stop whose ring spans most of that line.
        let mut row = None;
        for _ in 0..60 {
            ui.key("tab").await;
            let image = shot(window, ui.cx);
            let ring = new_ring_bounds(
                &previous,
                &image,
                (item_left, item_top, item_right, item_bottom),
            );
            previous = image;
            if let Some((left, top, right, bottom)) = ring
                && right - left > 400
            {
                row = Some((left, top, right, bottom));
                break;
            }
        }
        let (left, top, right, bottom) = row.expect("No Tab stop focused a song row");
        // Inside the row's own ring, the first stop in its right third is Like.
        let controls = (right - (right - left) / 3, top + 6, right - 6, bottom - 6);
        for _ in 0..8 {
            ui.key("tab").await;
            let image = shot(window, ui.cx);
            let ring = new_ring_bounds(&previous, &image, controls);
            previous = image;
            let Some((l, t, r, b)) = ring else {
                continue;
            };
            let (ring_width, ring_height) = (r - l + 1, b - t + 1);
            assert!(
                ring_height >= 30 && ring_width.abs_diff(ring_height) <= 2,
                "Like's focus ring must be a whole circle, not clipped by the row: \
                 {ring_width}x{ring_height}"
            );
            return;
        }
        panic!("No Tab stop focused the row's Like button");
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read search row actions"]
fn a_keyboard_focused_search_row_shows_its_play_glyph_and_more_button() -> Result<()> {
    use crate::catalog::{Collection, CollectionDetails, PlaylistTarget};
    use serde_json::json;
    use std::sync::Arc;

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.account = None;
            music.route = Route::Search(crate::app::Search::new(
                "test",
                crate::search::SearchScope::Catalog,
            ));
            music.page = crate::app::sync::tests::page(1, false);
            music.page.shelves[0].items.insert(
                0,
                crate::catalog::Item::from(Collection {
                    details: CollectionDetails {
                        play: PlaylistTarget::from_navigation(&json!({
                            "watchPlaylistEndpoint": {"playlistId": "OLAKsynthetic"}
                        }))
                        .map(Arc::new),
                        ..Default::default()
                    },
                    ..serde_json::from_value(json!({
                        "id": "MPREb_synthetic", "title": "Synthetic album", "subtitle": "Album"
                    }))
                    .unwrap()
                }),
            );
            music.rebuild_rows();
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let shot = |window: WindowHandle<Music>, cx: &mut AsyncApp| {
            window
                .update(cx, |_, window, _| capture(window, "search-row-actions"))
                .unwrap()
        };
        // White pixels in an area: the play glyph and More's dots. The thumbnail
        // placeholder is grey and the row's text sits outside both areas.
        let white = |image: &image::RgbaImage, (left, top, right, bottom): (u32, u32, u32, u32)| {
            (top..bottom)
                .flat_map(|y| (left..right).map(move |x| (x, y)))
                .filter(|&(x, y)| image.get_pixel(x, y).0[..3].iter().all(|&c| c > 230))
                .count()
        };
        // The album's line in the page list, in device pixels, with room for its ring.
        let item = ui.update(|music, window, _| {
            let row = music
                .list_rows
                .iter()
                .position(|row| matches!(row, crate::app::ListRow::Item(_)))
                .unwrap();
            let item = music
                .detail_list
                .state
                .bounds_for_item(row + usize::from(music.detail_list.inline_header))
                .unwrap();
            let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()) as u32;
            (
                device(item.left()),
                device(item.top()).saturating_sub(8),
                device(item.right()),
                device(item.bottom()) + 8,
            )
        });
        let mut previous = shot(window, ui.cx);
        let mut unfocused = previous.clone();
        let mut row = None;
        for _ in 0..60 {
            ui.key("tab").await;
            let image = shot(window, ui.cx);
            let ring = new_ring_bounds(&previous, &image, item);
            if let Some((left, top, right, bottom)) = ring
                && right - left > 400
            {
                row = Some((left, top, right, bottom));
                unfocused = previous;
                previous = image;
                break;
            }
            previous = image;
        }
        let (left, top, right, bottom) = row.expect("No Tab stop focused the album's row");
        let scale = ui.update(|_, window, _| window.scale_factor());
        let device = |n: f32| (n * scale).round() as u32;
        // Inside the ring: the 56px thumbnail 8px in, and the 36px More button 8px from the end.
        let art = (
            left + device(12.),
            top + device(16.),
            left + device(60.),
            bottom - device(16.),
        );
        let more = (
            right - device(40.),
            top + device(24.),
            right - device(12.),
            bottom - device(24.),
        );
        assert_eq!(
            white(&unfocused, art),
            0,
            "An unfocused row shows its artwork"
        );
        assert_eq!(white(&unfocused, more), 0, "An unfocused row hides More");
        assert!(
            white(&previous, art) > 0,
            "Keyboard focus must show the play glyph over the art"
        );
        assert!(
            white(&previous, more) > 0,
            "Keyboard focus must show the row's More button"
        );
        // Tab leaves the row through its More button, after which it looks unfocused again.
        for _ in 0..4 {
            ui.key("tab").await;
            let image = shot(window, ui.cx);
            if white(&image, art) == 0 {
                assert_eq!(
                    white(&image, more),
                    0,
                    "More must hide once focus leaves the row"
                );
                return;
            }
        }
        panic!("The play glyph stayed after focus left the row");
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read the top result's focus ring"]
fn a_focused_top_result_shows_its_ring_inside_the_card() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let (left, top, right, bottom) = show_top_result_with_a_song(&mut ui).await;
        let shot = |window: WindowHandle<Music>, cx: &mut AsyncApp| {
            window
                .update(cx, |_, window, _| capture(window, "top-result-focus"))
                .unwrap()
        };
        let mut previous = shot(window, ui.cx);
        for _ in 0..60 {
            ui.key("tab").await;
            let image = shot(window, ui.cx);
            let ring = new_ring_bounds(&previous, &image, (left, top, right, bottom));
            previous = image;
            // The card fills the left half beside its related songs; their rows start mid-way.
            if let Some((l, _, r, _)) = ring
                && r - l > 300
            {
                assert!(
                    l < left + (right - left) / 3,
                    "The first wide ring must be the top result card's, not a related song's"
                );
                return;
            }
        }
        panic!("Focusing the top result card drew no visible ring");
    })
}

/// A guest search for "daft punk" whose top result card holds one related song, at
/// 1280x800. Returns the card's line in the page list, in device pixels.
async fn show_top_result_with_a_song(ui: &mut NativeWindow<'_>) -> (u32, u32, u32, u32) {
    use crate::app::ListRow;
    use crate::catalog::{Item, ShelfLayout};

    let mut page = crate::app::sync::tests::page(1, false);
    let artist = crate::catalog::parse_page(&serde_json::json!({"contents":[{"musicCardShelfRenderer":{
        "title":{"runs":[{"text":"Daft Punk","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}}]},
        "subtitle":{"simpleText":"Artist • 67.4M monthly audience"},
        "buttons":[{"buttonRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"command":{"watchPlaylistEndpoint":{"playlistId":"RDAOshuffle"}}}}]
    }}]}), "Top result").unwrap().shelves.remove(0).items.remove(0);
    assert!(matches!(&artist, Item::Collection(_)));
    page.shelves[0].items.insert(0, artist);
    page.shelves[0].layout = ShelfLayout::Featured;
    ui.update(|music, window, cx| {
        window.resize(size(px(1280.), px(800.)));
        music.account = None;
        music.route = Route::Search(crate::app::Search::new(
            "daft punk",
            crate::search::SearchScope::Catalog,
        ));
        music.page = page;
        music.rebuild_rows();
        window.focus(&music.focus, cx);
        cx.notify();
    });
    ui.frame().await;
    ui.update(|music, window, _| {
        let row = music
            .list_rows
            .iter()
            .position(|row| matches!(row, ListRow::Featured { .. }))
            .unwrap();
        let card = music
            .detail_list
            .state
            .bounds_for_item(row + usize::from(music.detail_list.inline_header))
            .unwrap();
        let device = |n: gpui::Pixels| (f32::from(n) * window.scale_factor()) as u32;
        (
            device(card.left()),
            device(card.top()),
            device(card.right()),
            device(card.bottom()),
        )
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read the hovered row menu"]
fn a_hovered_row_more_lets_the_top_result_card_show_through() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let (_, top, _, _) = show_top_result_with_a_song(&mut ui).await;
        let scale = ui.update(|_, window, _| window.scale_factor());
        let device = |n: f32| (n * scale) as u32;
        let logical = |x: u32, y: u32| point(px(x as f32 / scale), px(y as f32 / scale));
        ui.hover(point(px(1.), px(70.))).await;
        let rest = capture_frame(ui.window, ui.cx, "row-more-rest");
        // The related song sits under the card's heading, between x 775 and 1190.
        ui.hover(logical(device(950.), top + device(101.))).await;
        let row = capture_frame(ui.window, ui.cx, "row-more-row-hover");
        let (dot_left, dot_top, dot_right, dot_bottom) = new_ring_bounds(
            &rest,
            &row,
            (device(1100.), top, device(1200.), top + device(164.)),
        )
        .expect("Hovering the related song must reveal its More button");
        let (x, y) = ((dot_left + dot_right) / 2, (dot_top + dot_bottom) / 2);
        ui.hover(logical(x, y)).await;
        let hovered = capture_frame(ui.window, ui.cx, "row-more-hover");
        // The web fills it with white at 20% over the card, not a fixed gray.
        let fill = (x - device(12.), y);
        let card = rest.get_pixel(fill.0, fill.1)[0] as f32;
        let expected = (255. * 0.2 + card * 0.8) as u8;
        let actual = hovered.get_pixel(fill.0, fill.1)[0];
        assert!(
            actual.abs_diff(expected) <= 1,
            "A hovered row More must blend 20% white over the card ({card}): \
             expected {expected}, drew {actual}"
        );
        let brightest = (dot_left..=dot_right)
            .flat_map(|x| (dot_top..=dot_bottom).map(move |y| (x, y)))
            .map(|(x, y)| hovered.get_pixel(x, y)[0])
            .max();
        assert_eq!(
            brightest,
            Some(0xf1),
            "Row More dots are #f1f1f1, as on the web"
        );
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop and ImageMagick to read player panel frames"]
fn player_tabs_stop_loading_after_a_failed_or_missing_panel() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let song = ui.update(|music, _, cx| {
            let song = prepare_panel_song(music);
            cx.notify();
            song
        });
        for (tab, watch) in [
            (PlayerTab::Lyrics, None),
            (PlayerTab::Comments, None),
            (PlayerTab::Related, None),
            (PlayerTab::Related, Some(watch_without_panels(song))),
        ] {
            let job = ui.update(|music, _, cx| {
                music.select_player_tab(tab, cx);
                music.load_current_details(cx);
                music.playback_jobs.captured().try_recv().unwrap()
            });
            ui.frame().await;
            let pending = ui.logical_frame(&format!("panel-{tab:?}-pending"));
            ui.update(|music, _, cx| {
                music.playback_result(
                    job.watch_result(
                        watch.ok_or_else(|| anyhow::anyhow!("Fixture watch read failed")),
                    ),
                    cx,
                );
                assert!(music.watch_pending.is_none());
                assert_eq!(music.player_page.selected_tab(), tab);
                assert!(music.playback.is_paused());
            });
            ui.frame().await;
            let unavailable = ui.logical_frame(&format!("panel-{tab:?}-unavailable"));

            // The player panels occupy the rightmost third of this window. Compare
            // directly below the tabs, away from the playback notice and controls.
            let left = pending.width() * 2 / 3;
            let content = |frame: &image::RgbaImage| {
                image::imageops::crop_imm(frame, left, 155, frame.width() - left, 45).to_image()
            };
            assert!(
                content(&pending) != content(&unavailable),
                "{tab:?} still shows Loading"
            );
        }
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic Top songs page only"]
fn show_all_top_songs_keeps_sort_and_selects_songs_by_row() -> Result<()> {
    use crate::catalog::{BrowseLink, Continuation, SortChoice};

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = crate::app::sync::tests::page(30, false);
        page.shelves[0].title.clear();
        page.title = "Top songs".into();
        page.playlist_sort.push(SortChoice {
            label: "Title".into(),
            selected: false,
            reload: Continuation::from_response("sort-title", &serde_json::Value::Null, None).ok(),
        });
        resize_for_render(&mut ui, (1280., 800.), |music, _, _| {
            set_responsive_page(
                music,
                Route::Browse(BrowseLink::new("VLOLAK5uy_artist", "Top songs")),
                page,
                false,
            );
        });
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert!(music.focus.contains(&music.sort_focus, window));
            window.focus(&music.sort_focus, cx);
        });
        ui.key("enter").await;
        ui.update(|music, _, _| {
            assert!(matches!(
                music.overlay_kind(),
                Some(Overlay::PageSort(PageSort::Playlist))
            ));
        });
        ui.key("down").await;
        ui.key("enter").await;
        ui.update(|music, _, cx| {
            let mut sorted = music.page.clone();
            sorted.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Playlist"}
                }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            assert!(sorted.header.is_some());
            assert!(matches!(
                super::navigation::reply(music, sorted, cx),
                crate::app::Query::Reload(_)
            ));
            assert!(music.page.header.is_none());
        });
        for (width, height, selected) in [(1280., 49., 1), (850., 57., 0)] {
            resize_for_render(&mut ui, (width, 800.), |_, _, _| {});
            ui.frame().await;
            let checkbox = ui.update(|music, window, _| {
                let first = music.detail_list.state.bounds_for_item(1).unwrap();
                assert_eq!(
                    window.pixel_snap(first.size.height),
                    window.pixel_snap(px(height))
                );
                point(
                    first.right() - px(music.page_layout(window).inset + 22.),
                    first.center().y,
                )
            });
            ui.hover(checkbox).await;
            ui.click(checkbox, gpui::MouseButton::Left);
            ui.update(|music, _, _| assert_eq!(music.selected_songs.len(), selected));
            if selected == 0 {
                continue;
            }
            ui.frame().await;
            let next_title = ui.update(|music, window, _| {
                let row = music.detail_list.state.bounds_for_item(2).unwrap();
                point(
                    row.left() + super::row_left(music, window) + px(80.),
                    row.center().y,
                )
            });
            for count in [selected + 1, selected] {
                ui.click(next_title, gpui::MouseButton::Left);
                ui.frame().await;
                ui.update(|music, _, _| {
                    assert_eq!(
                        music.selected_songs.len(),
                        count,
                        "a title selects its song while songs are selected"
                    );
                    assert!(music.library.queue.current().is_none(), "and plays nothing");
                });
            }
        }
    })
}

fn open_sortable_playlist(music: &mut Music, cx: &mut Context<Music>) {
    use crate::catalog::{BrowseLink, Continuation, SortChoice};
    use serde_json::{Value, json};
    music.navigate(Route::Browse(BrowseLink::new("VLPLsort", "Sort songs")), cx);
    let mut page = crate::app::sync::tests::response(&[("Songs", (0..180).collect())], None, false);
    let header = json!({"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Sort songs"}}});
    page.header =
        crate::catalog::parse_page(&json!({"header": header, "contents": []}), "Sort songs")
            .unwrap()
            .header;
    page.playlist_sort = [
        "Top voted",
        "Default ordering",
        "Newest first",
        "Oldest first",
        "Title",
        "Artist",
        "Album",
    ]
    .into_iter()
    .map(|label| SortChoice {
        label: label.into(),
        selected: label == "Default ordering",
        reload: Continuation::from_response(label, &Value::Null, None).ok(),
    })
    .collect();
    super::navigation::reply(music, page, cx);
}

#[test]
#[ignore = "requires a native window with isolated playlist data"]
fn the_last_playlist_sort_option_fits_in_a_short_window() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            window.resize(size(px(640.), px(480.)));
            open_sortable_playlist(music, cx);
        });
        ui.frame().await;
        ui.update(|music, window, cx| window.focus(&music.sort_focus, cx));
        ui.key("enter").await;
        // Album is the last of seven choices, below the window if the menu only opens down.
        ui.click(point(px(170.), px(440.)), gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(matches!(
                super::navigation::take_page_request(music).query,
                crate::app::Query::Reload(choice) if choice.token() == "Album"
            ));
        });
    })
}

#[test]
#[ignore = "requires X11, ImageMagick, private D-Bus and isolated runtime/data"]
fn scrolling_past_the_playlist_sort_button_restores_keyboard_controls() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            open_sortable_playlist(music, cx);
        });
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert!(music.focus.contains(&music.sort_focus, window));
            window.focus(&music.sort_focus, cx);
        });
        key(ui.window, ui.cx, "enter").await;
        ui.update(|music, window, cx| {
            assert!(matches!(
                music.overlay_kind(),
                Some(Overlay::PageSort(PageSort::Playlist))
            ));
            assert!(music.overlay_focus.contains_focused(window, cx));
        });
        scroll_wheel(&mut ui, 1, 0.79, px(530.), point(px(0.), px(-5.))).await;
        ui.frame().await;
        ui.update(|music, _, _| assert!(music.overlay.is_some()));
        scroll_wheel(&mut ui, 2, 0.79, px(530.), point(px(0.), px(-6000.))).await;
        ui.frame().await;
        ui.update(|music, window, _| {
            assert!(
                music.detail_list.state.logical_scroll_top().item_ix > 0,
                "The playlist must scroll past the Sort button"
            );
            assert!(
                music.overlay.is_none(),
                "The sort menu must close when its button scrolls away"
            );
            assert!(
                music.focus.is_focused(window),
                "Keyboard focus must return to the page"
            );
        });
        key(ui.window, ui.cx, "?").await;
        ui.update(|music, _, _| assert!(matches!(music.overlay_kind(), Some(Overlay::Help))));
    })
}

fn open_stacked_playlist(
    view: &mut Music,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Music>,
) {
    use crate::{app::Route, catalog::BrowseLink};

    window.resize(size(px(1280.), px(800.)));
    view.sidebar_collapsed = false;
    view.navigate(Route::Browse(BrowseLink::new("VLPLlayout", "Playlist")), cx);
    let mut page = crate::app::sync::tests::page(4, false);
    page.header = crate::catalog::parse_page(
        &serde_json::json!({
            "header": {"musicResponsiveHeaderRenderer": {"title": {"simpleText": "Playlist"}}},
            "contents": []
        }),
        "Playlist",
    )
    .unwrap()
    .header;
    super::navigation::reply(view, page, cx);
    assert!(!view.back.is_empty());
    assert!(view.page.header.is_some());
}

#[test]
#[ignore = "requires X11, ImageMagick, private D-Bus and isolated runtime/data"]
fn an_update_banner_leaves_a_stacked_playlists_back_button_clear() -> anyhow::Result<()> {
    use crate::updates::{ReleaseInfo, UpdateStatus, Version};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let (x, edge) = ui.update(|view, window, cx| {
            open_stacked_playlist(view, window, cx);
            view.update_status = UpdateStatus::Idle;
            cx.notify();
            let scale = window.scale_factor();
            (
                ((240. + view.page_layout(window).inset) * scale).round() as u32,
                (24. * scale).round() as u32,
            )
        });
        ui.frame().await;
        let back = |frame: &image::RgbaImage| {
            image::imageops::crop_imm(frame, x, edge * 64 / 24, edge, edge).to_image()
        };
        let clear = back(&capture_frame(window, ui.cx, "stacked-back"));
        ui.update(|view, _, cx| {
            view.update_status = UpdateStatus::Available(ReleaseInfo {
                version: Version {
                    major: 9,
                    minor: 9,
                    patch: 9,
                },
                url: String::new(),
            });
            cx.notify();
        });
        ui.frame().await;
        let banner = capture_frame(window, ui.cx, "stacked-back-update");
        assert!(
            clear == back(&banner),
            "the update message must not cover the Back button"
        );
    })
}

#[test]
#[ignore = "requires X11, ImageMagick, private D-Bus and isolated runtime/data"]
fn stacked_playlist_back_stays_above_a_retained_page_error() -> anyhow::Result<()> {
    use image::GenericImageView;

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let error = "Could not load more playlist songs";
        let crop = ui.update(|view, window, cx| {
            open_stacked_playlist(view, window, cx);
            view.error = Some(error.into());
            view.notice = None;
            cx.notify();
            let scale = window.scale_factor();
            let pixels = |logical: f32| (logical * scale).round() as u32;
            (
                pixels(240. + view.page_layout(window).inset - 4.),
                pixels(64.),
                pixels(320.),
                pixels(94.),
            )
        });
        ui.frame().await;
        let reference = capture_frame(window, ui.cx, "playlist-banner-general");
        ui.update(|view, _, cx| {
            view.error = None;
            view.sync.page_error = Some(error.into());
            cx.notify();
        });
        ui.frame().await;
        let retained = capture_frame(window, ui.cx, "playlist-banner-retained");
        let (x, y, w, h) = crop;
        let reference = image::imageops::crop_imm(&reference, x, y, w, h);
        let retained = image::imageops::crop_imm(&retained, x, y, w, h);
        assert!(
            reference.pixels().any(|(_, _, pixel)| {
                pixel[0] >= 200 && pixel[1] >= 130 && pixel[0].saturating_sub(pixel[1]) > 40
            }),
            "The reference must contain the visible error text"
        );
        let changed = reference
            .pixels()
            .zip(retained.pixels())
            .filter(|((_, _, a), (_, _, b))| a != b)
            .count();
        assert_eq!(
            changed, 0,
            "Back must stay above the visible banner after the general error clears"
        );
    })
}

#[test]
#[ignore = "requires an isolated desktop with a native video renderer and libmpv"]
fn enabling_restored_video_respects_the_opening_seek() -> Result<()> {
    super::run_window_test("Restored video", Some(Duration::from_secs(30)), |cx| {
        let window = cx
            .open_window(
                super::popup(point(px(0.), px(0.)), size(px(160.), px(90.)), false, None),
                |_, cx| cx.new(|_| gpui::EmptyView),
            )
            .unwrap();
        cx.spawn(async move |cx| {
            for seeking in [false, true] {
                let video = window
                    .update(cx, |_, window, _| {
                        crate::video::NativeVideo::new(
                            gpui::Bounds::new(point(px(0.), px(0.)), window.viewport_size()),
                            window,
                        )
                    })
                    .unwrap()
                    .unwrap();
                cx.background_executor()
                    .spawn(async move {
                        crate::player::check_restored_video_seek(video, seeking);
                    })
                    .await;
            }
        })
    })
}

#[test]
#[ignore = "requires an isolated X11 desktop, libmpv and ImageMagick; set YT_MUSIC_NATIVE_TESTS=1"]
fn paused_video_stays_visible_under_menus() -> Result<()> {
    use crate::player::{Player, VideoStatus, tests::local_video_extractor};

    let directory = tempfile::tempdir()?;
    let video = super::account::track("red-video-1");
    let extractor = local_video_extractor(directory.path(), &video.id)?;
    super::run_window_test("Paused video", Some(Duration::from_secs(45)), move |cx| {
        let window = cx
            .open_window(
                super::popup(
                    point(px(0.), px(0.)),
                    size(px(1280.), px(800.)),
                    false,
                    None,
                ),
                |window, cx| {
                    cx.new(|cx| {
                        let mut music = Music::new_with_workers(
                            Startup::Guest,
                            window,
                            cx,
                            |mut options| {
                                options.volume = 0.;
                                options.audio_output = Some("null".into());
                                Player::with_extractor(options, extractor)
                            },
                            crate::account::start,
                            |_| crate::app::CatalogRequests::new(),
                        );
                        music.library.volume = 0.;
                        music.library.autoplay = false;
                        music
                    })
                },
            )
            .unwrap();
        cx.spawn(async move |cx| {
            window
                .update(cx, |music, _, cx| {
                    music.library.video = true;
                    music.library.queue.replace(vec![video], 0);
                    music.player_open = true;
                    music.play_current(cx);
                })
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            while !window
                .update(cx, |music, _, _| {
                    music.playback.is_advancing()
                        && music.position > 1.
                        && music
                            .video
                            .as_ref()
                            .is_some_and(|video| video.status() == VideoStatus::Ready)
                })
                .unwrap()
            {
                assert!(Instant::now() < deadline, "The video did not start");
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
            window
                .update(cx, |music, _, cx| music.toggle_play(cx))
                .unwrap();
            let settle = async |cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                wait_for_presented_frame(window, cx).await;
            };
            settle(cx).await;
            let (video, scale) = window
                .update(cx, |music, window, _| {
                    assert!(music.playback.is_paused());
                    (
                        music.player_page.video_bounds.get().unwrap(),
                        window.scale_factor(),
                    )
                })
                .unwrap();
            let pixel = |image: &image::RgbaImage, at: gpui::Point<gpui::Pixels>| {
                *image.get_pixel(
                    (f32::from(at.x) * scale) as u32,
                    (f32::from(at.y) * scale) as u32,
                )
            };
            let close = |a: image::Rgba<u8>, b: image::Rgba<u8>| {
                a.0.iter().zip(b.0).all(|(a, b)| a.abs_diff(b) <= 8)
            };
            let red = image::Rgba([255, 0, 0, 255]);
            let menu_color = image::Rgba([0x21, 0x21, 0x21, 0xff]);
            // The menu opens over the right half of the frame and leaves its left half clear.
            let beside = point(video.center().x - px(60.), video.center().y);
            let under = point(video.center().x + px(60.), video.center().y);
            // The renderer is ready before the first frame is decoded, which a busy machine
            // can finish after the pause.
            let deadline = Instant::now() + Duration::from_secs(10);
            let paused = loop {
                let frame = capture_frame(window, cx, "video-paused");
                if [beside, under]
                    .iter()
                    .all(|at| close(pixel(&frame, *at), red))
                {
                    break frame;
                }
                assert!(
                    Instant::now() < deadline,
                    "Expected a red video frame, got {:?} and {:?}",
                    pixel(&frame, beside),
                    pixel(&frame, under)
                );
                settle(cx).await;
            };
            window
                .update(cx, |music, window, cx| {
                    let track = music.library.queue.current().unwrap().clone();
                    music.open_track_menu(track, None, window, cx);
                    if let Some(overlay) = &mut music.overlay {
                        overlay.placement = Some(crate::app::OverlayPlacement::Pointer(point(
                            video.center().x,
                            video.top(),
                        )));
                    }
                })
                .unwrap();
            settle(cx).await;
            let menu = capture_frame(window, cx, "video-paused-menu");
            assert!(
                close(pixel(&menu, beside), pixel(&paused, beside)),
                "The paused frame must stay visible beside an open menu"
            );
            assert!(
                close(pixel(&menu, under), menu_color),
                "The menu must draw above the video"
            );
            window
                .update(cx, |music, window, cx| music.close_overlay(window, cx))
                .unwrap();
            settle(cx).await;
            let closed = capture_frame(window, cx, "video-paused-closed");
            assert!(
                close(pixel(&closed, under), pixel(&paused, under)),
                "Closing the menu must show the paused frame again"
            );
            // Song and Video can both be pressed before the next frame. The old
            // red image can stay on screen even when mpv has stopped decoding video.
            window
                .update(cx, |music, _, cx| {
                    music.set_video_mode(false, cx);
                    music.set_video_mode(true, cx);
                    music.toggle_stats(cx);
                })
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !window
                .update(cx, |music, _, cx| {
                    assert!(music.playback.is_paused());
                    music.stats_view.read(cx).shows_video(music.active_id)
                })
                .unwrap()
            {
                assert!(
                    Instant::now() < deadline,
                    "Video stayed disabled after switching back"
                );
                settle(cx).await;
            }
        })
    })
}

#[derive(Default)]
struct BiographyControls {
    toggle: Option<gpui::FocusHandle>,
    links: Vec<gpui::FocusHandle>,
    text: Option<gpui::TextLayout>,
    clamp: Option<gpui::Bounds<gpui::Pixels>>,
    opened: Vec<reqwest::Url>,
}
impl gpui::Global for BiographyControls {}

pub(in crate::app) fn observe_about_clamp(clamp: Option<gpui::Bounds<gpui::Pixels>>, cx: &mut App) {
    if cx.has_global::<BiographyControls>() {
        cx.global_mut::<BiographyControls>().clamp = clamp;
    }
}

pub(in crate::app) fn observe_biography(
    toggle: Option<&gpui::FocusHandle>,
    links: &[gpui::FocusHandle],
    text: Option<&gpui::TextLayout>,
    cx: &mut App,
) {
    if cx.has_global::<BiographyControls>() {
        let controls = cx.global_mut::<BiographyControls>();
        controls.toggle = toggle.cloned();
        controls.links = links.to_vec();
        controls.text = text.cloned();
    }
}

pub(in crate::app) fn record_biography_open(url: &reqwest::Url, cx: &mut App) -> bool {
    if !cx.has_global::<BiographyControls>() {
        return false;
    }
    cx.global_mut::<BiographyControls>()
        .opened
        .push(url.clone());
    true
}

fn daft_punk_about() -> crate::catalog::Page {
    crate::catalog::parse_page(
        &serde_json::from_str(include_str!(
            "../../fixtures/artists/daft-punk-attribution.json"
        ))
        .unwrap(),
        "Daft Punk",
    )
    .unwrap()
}

fn about_link_position(text: &gpui::TextLayout, label: &str) -> gpui::Point<gpui::Pixels> {
    let joined = label
        .chars()
        .map(String::from)
        .collect::<Vec<_>>()
        .join("\u{2060}");
    let start = text.text().find(&joined).unwrap();
    text.position_for_index(start + 1).unwrap()
}

fn about_link_visible(view: &Music, cx: &App, label: &str) -> bool {
    let controls = cx.global::<BiographyControls>();
    let text = controls.text.as_ref().unwrap();
    let position = about_link_position(text, label);
    let viewport = view.detail_list.state.viewport_bounds();
    [px(1.), text.line_height() - px(1.)].into_iter().all(|y| {
        let point = position + point(px(0.), y);
        viewport.contains(&point) && controls.clamp.is_none_or(|clamp| clamp.contains(&point))
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; URLs are intercepted"]
fn narrow_artist_about_tabs_reveal_and_open_both_citations() -> Result<()> {
    use crate::catalog::BrowseLink;

    super::navigation::check_cache_window(async |mut ui| {
        let mut page = daft_punk_about();
        let links = &mut page.header.as_mut().unwrap().description_links;
        let gap = "\nBiography text.".repeat(65);
        let [wiki, license] = links.as_mut_slice() else {
            panic!("Expected two citations");
        };
        page.description.insert_str(license.0.start, &gap);
        license.0 = license.0.start + gap.len()..license.0.end + gap.len();
        page.description.insert_str(wiki.0.start, &gap);
        for (range, _) in links.iter_mut() {
            range.start += gap.len();
            range.end += gap.len();
        }
        let links = links.clone();
        let labels = links
            .iter()
            .map(|(range, _)| page.description.get(range.clone()).unwrap().to_owned())
            .collect::<Vec<_>>();

        resize_for_render(&mut ui, (850., 900.), |music, window, cx| {
            cx.set_global(BiographyControls::default());
            let artist = BrowseLink::new("UC_kRDKYrUlrbtrSiyu5Tflg", "Daft Punk");
            set_responsive_page(music, Route::Browse(artist), page, true);
            window.focus(&music.page_start, cx);
        });
        ui.frame().await;
        let visible =
            |view: &Music, cx: &App, index: usize| about_link_visible(view, cx, &labels[index]);
        let focused = |window: &Window, cx: &App| {
            let links = &cx.global::<BiographyControls>().links;
            links.iter().position(|link| link.is_focused(window))
        };
        for _ in 0..12 {
            ui.key("tab").await;
            if ui.update(|_, window, cx| focused(window, cx).is_some()) {
                break;
            }
        }
        for (step, (key, index)) in [("", 0), ("tab", 1), ("shift-tab", 0)]
            .into_iter()
            .enumerate()
        {
            if step > 0 {
                ui.update(|view, _, cx| assert!(!visible(view, cx, index)));
                ui.key(key).await;
            }
            ui.frame().await;
            ui.update(|view, window, cx| {
                assert_eq!(focused(window, cx), Some(index));
                assert!(
                    visible(view, cx, index),
                    "Focused citation {index} is clipped"
                );
            });
            ui.key("enter").await;
        }
        ui.update(|_, _, cx| {
            assert_eq!(
                cx.global::<BiographyControls>().opened,
                [links[0].1.clone(), links[1].1.clone(), links[0].1.clone()]
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; URLs are intercepted"]
fn narrow_artist_about_clamps_to_four_lines_until_opened() -> Result<()> {
    use crate::catalog::BrowseLink;
    use gpui::MouseButton;

    super::navigation::check_cache_window(async |mut ui| {
        let page = daft_punk_about();
        let links = page.header.as_ref().unwrap().description_links.clone();
        let wiki = page.description.get(links[0].0.clone()).unwrap().to_owned();
        resize_for_render(&mut ui, (850., 900.), |music, window, cx| {
            cx.set_global(BiographyControls::default());
            let artist = BrowseLink::new("UC_kRDKYrUlrbtrSiyu5Tflg", "Daft Punk");
            set_responsive_page(music, Route::Browse(artist), page, true);
            window.focus(&music.page_start, cx);
        });
        ui.frame().await;
        let toggle_focused = |window: &Window, cx: &App| {
            let toggle = cx.global::<BiographyControls>().toggle.clone();
            toggle.is_some_and(|toggle| toggle.is_focused(window))
        };
        for _ in 0..12 {
            ui.key("tab").await;
            if ui.update(|_, window, cx| toggle_focused(window, cx)) {
                break;
            }
        }
        let opened = |cx: &App| {
            let controls = cx.global::<BiographyControls>();
            let text = controls.text.as_ref().unwrap();
            if let Some(clamp) = controls.clamp {
                assert!((clamp.size.height - px(78.4)).abs() <= px(1.));
            }
            assert_eq!(controls.clamp.is_none(), text.text().contains('\n'));
            controls.clamp.is_none()
        };
        ui.update(|view, window, cx| {
            assert!(
                toggle_focused(window, cx),
                "The clamped biography is a Tab stop"
            );
            assert!(!opened(cx));
            assert!(!about_link_visible(view, cx, &wiki));
        });
        for expected in [true, false] {
            ui.key("enter").await;
            ui.frame().await;
            ui.update(|_, window, cx| {
                assert_eq!(opened(cx), expected);
                assert!(toggle_focused(window, cx));
            });
        }

        // Focus scrolls the clamped lines to the link, which opens without opening them.
        ui.key("tab").await;
        ui.frame().await;
        let link = ui.update(|view, window, cx| {
            let controls = cx.global::<BiographyControls>();
            assert!(controls.links[0].is_focused(window));
            assert!(about_link_visible(view, cx, &wiki));
            let text = controls.text.as_ref().unwrap();
            about_link_position(text, &wiki) + point(px(0.), px(8.))
        });
        ui.key("enter").await;
        ui.click(link, MouseButton::Left);
        ui.frame().await;
        ui.update(|_, _, cx| {
            assert!(!opened(cx));
            assert_eq!(
                cx.global::<BiographyControls>().opened,
                [links[0].1.clone(), links[0].1.clone()]
            );
        });

        // A click elsewhere on the text opens and closes it.
        for expected in [true, false] {
            let corner = ui.update(|_, _, cx| {
                let controls = cx.global::<BiographyControls>();
                let text = controls.text.as_ref().unwrap().bounds();
                controls.clamp.unwrap_or(text).origin + point(px(4.), px(4.))
            });
            ui.click(corner, MouseButton::Left);
            ui.frame().await;
            ui.frame().await;
            ui.update(|_, _, cx| assert_eq!(opened(cx), expected));
        }

        // A biography that fits four lines shows whole, with no control around it.
        ui.update(|music, _, cx| {
            let mut page = daft_punk_about();
            let header = page.header.as_mut().unwrap();
            let (start, end) = (header.description_links[0].0.start, page.description.len());
            let intro = "White Town is a British singer.\n\nFrom Wikipedia (";
            let shift = start - intro.len();
            page.description = format!("{intro}{}", page.description.get(start..end).unwrap());
            for (range, _) in &mut header.description_links {
                *range = range.start - shift..range.end - shift;
            }
            music.list_id = music.list_id.wrapping_add(1);
            let artist = BrowseLink::new("UCjct1Am9Wi9tB076rIBrlMg", "White Town");
            set_responsive_page(music, Route::Browse(artist), page, true);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|_, _, cx| {
            let controls = cx.global::<BiographyControls>();
            assert!(controls.toggle.is_none());
            assert!(opened(cx));
        });

        ui.update(|_, window, _| window.resize(size(px(1280.), px(900.))));
        ui.frame().await;
        ui.update(|music, _, cx| {
            music.list_id = music.list_id.wrapping_add(1);
            let artist = BrowseLink::new("UC_kRDKYrUlrbtrSiyu5Tflg", "Daft Punk");
            set_responsive_page(music, Route::Browse(artist), daft_punk_about(), true);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, window, _| window.resize(size(px(850.), px(900.))));
        ui.frame().await;
        ui.frame().await;
        ui.update(|_, _, cx| {
            let controls = cx.global::<BiographyControls>();
            assert!(controls.toggle.is_none(), "Loaded wide, then resized");
            assert!(
                controls
                    .text
                    .as_ref()
                    .unwrap()
                    .text()
                    .starts_with("Daft Punk")
            );
            assert!(opened(cx));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; URLs are intercepted"]
fn artist_biography_reveals_links_and_ignores_secondary_clicks() -> anyhow::Result<()> {
    use super::navigation::check_cache_window;
    use crate::{app::sync::tests::page, catalog::BrowseLink};
    use gpui::MouseButton;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let prefix = "Artist biography.\n".repeat(48);
        let first = prefix.len();
        let first_label = "Wikipedia";
        let second_label = "License";
        let second = first + first_label.len() + 1;
        let wiki: reqwest::Url = "https://example.com/wiki".parse().unwrap();
        let license: reqwest::Url = "https://example.com/license".parse().unwrap();

        ui.update(|view, _, cx| {
            cx.set_global(BiographyControls::default());
            view.navigate(Route::Browse(BrowseLink::new("UCartist", "Artist")), cx);
            let mut artist = page(1, false);
            artist.header = crate::catalog::parse_page(
                &serde_json::json!({"header": {"musicResponsiveHeaderRenderer": {
                    "title": {"simpleText": "Artist"}
                }}, "contents": []}),
                "Artist",
            )
            .unwrap()
            .header;
            artist.description = format!("{prefix}{first_label}\n{second_label}");
            artist.header.as_mut().unwrap().description_links = vec![
                (first..first + first_label.len(), wiki.clone()),
                (second..second + second_label.len(), license.clone()),
            ];
            super::navigation::reply(view, artist, cx);
        });
        ui.frame().await;
        ui.update(|_, win, cx| {
            let toggle = cx.global::<BiographyControls>().toggle.clone().unwrap();
            win.focus(&toggle, cx);
        });
        key(window, ui.cx, "enter").await;
        ui.frame().await;
        let wiki_position = |view: &Music, cx: &App| {
            let position = cx
                .global::<BiographyControls>()
                .text
                .as_ref()
                .unwrap()
                .position_for_index(first + 1)
                .unwrap()
                + point(px(1.), px(6.));
            assert!(view.detail_list.state.viewport_bounds().contains(&position));
            position
        };
        ui.update(|view, win, cx| {
            assert!(cx.global::<BiographyControls>().links[0].is_focused(win));
            wiki_position(view, cx);
        });
        key(window, ui.cx, "tab").await;
        ui.update(|_, win, cx| {
            assert!(cx.global::<BiographyControls>().links[1].is_focused(win));
        });
        key(window, ui.cx, "enter").await;
        ui.update(|_, _, cx| {
            assert_eq!(
                cx.global::<BiographyControls>().opened.as_slice(),
                std::slice::from_ref(&license)
            );
        });
        // The clamped biography scrolled to show the license, moving the Wikipedia link up.
        let position = ui.update(|view, _, cx| wiki_position(view, cx));
        ui.hover(position).await;
        for button in [MouseButton::Right, MouseButton::Left] {
            let [press, release] = super::mouse_click(position, button);
            ui.dispatch([press]);
            ui.frame().await;
            ui.dispatch([release]);
            ui.update(|_, _, cx| {
                let opened = &cx.global::<BiographyControls>().opened;
                if button == MouseButton::Right {
                    assert_eq!(opened.as_slice(), std::slice::from_ref(&license));
                } else {
                    assert_eq!(*opened, [license.clone(), wiki.clone()]);
                }
            });
        }
    })
}

#[test]
#[ignore = "requires an isolated desktop; set YT_MUSIC_NATIVE_TESTS=1"]
fn cached_chrome_keeps_scrollbar_and_guide_in_sync() -> Result<()> {
    use crate::catalog::{Collection, Track};

    super::run_window_test(
        "Cached chrome scrollbar and guide sync",
        Some(Duration::from_secs(90)),
        move |cx| {
            let window = cx
                .open_window(
                    super::popup(point(px(0.), px(0.)), size(px(1320.), px(860.)), true, None),
                    |window, cx| {
                        cx.new(|cx| {
                            let mut music = Music::new(Startup::Guest, None, window, cx);
                            super::isolate_playback(&mut music);
                            let (tx, _rx) = async_channel::bounded(8);
                            super::intercept_guest_requests(&mut music, tx);
                            music.library.liked = (0..200)
                                .map(|i| {
                                    serde_json::from_value::<Track>(serde_json::json!({
                                        "id": format!("like{i:07}"),
                                        "title": format!("Liked Song {i}"),
                                        "artist": format!("Artist {i}"),
                                        "album": format!("Album {}", i % 20),
                                        "duration": 180 + (i % 90),
                                    }))
                                    .unwrap()
                                })
                                .collect::<Vec<_>>()
                                .into();
                            let active = music.library.liked.iter().next().unwrap().clone();
                            music.library.queue.replace(vec![active], 0);
                            music.playback = Playback::Loaded {
                                paused: true,
                                buffering: false,
                            };
                            music.sidebar_collapsed = false;
                            music.navigate(Route::Liked, cx);
                            music
                        })
                    },
                )
                .unwrap();
            cx.spawn(async move |cx| {
                let mut ui = NativeWindow { window, cx };
                ui.frame().await;
                ui.frame().await;

                // 1. Toggle guide in both directions (collapse then expand), move across the
                // header without touching any song row, verify zero idle redraws, and drag
                // the scrollbar thumb cleanly deep into Liked Music.
                for collapsed in [true, false] {
                    let (first, frame) = async_channel::bounded(1);
                    ui.update(|music, window, cx| {
                        music.detail_list.state.scroll_to_reveal_item(0);
                        music.sidebar_collapsed = collapsed;
                        window.on_next_frame(move |window, _| {
                            window.on_next_frame(move |window, _| {
                                let image = logical_capture(window, "guide-width-change");
                                first.try_send(image).unwrap();
                            });
                        });
                        cx.notify();
                    });
                    let image = frame.recv().await.unwrap();
                    let thumb = (0..image.height())
                        .filter(|&y| image.get_pixel(image.width() - 5, y)[0] > 128)
                        .count();
                    assert!(
                        (16..100).contains(&thumb),
                        "200 songs should keep a short thumb on the first frame, got {thumb}px"
                    );
                    ui.frame().await;
                    ui.frame().await;

                    let (max_y, width) = ui.update(|music, window, _| {
                        (
                            music.detail_list.state.max_offset_for_scrollbar().y,
                            f32::from(window.viewport_size().width),
                        )
                    });
                    assert!(
                        max_y > px(5000.),
                        "collapsed={collapsed}: scrollbar max offset stayed stale at {max_y:?}"
                    );

                    // Move straight across the header to the right scrollbar edge.
                    let sb_x = px(width - 5.);
                    ui.hover(point(px(200.), px(20.))).await;
                    ui.hover(point(sb_x, px(18.))).await;
                    let before_idle = ui.update(|music, _, cx| music.content_view.read(cx).renders);
                    ui.cx
                        .background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let after_idle = ui.update(|music, _, cx| music.content_view.read(cx).renders);
                    assert_eq!(
                        after_idle, before_idle,
                        "collapsed={collapsed}: width-change refresh caused idle redraws"
                    );

                    // Grab thumb at the top and drag to y=351 (skipping frame 0 where header_solid flips).
                    ui.press(point(sb_x, px(18.))).await;
                    ui.drag_to(point(sb_x, px(60.))).await;
                    let before_drag = ui.update(|music, _, cx| {
                        let content = music.content_view.read(cx);
                        (
                            content.header_view.read(cx).renders,
                            content.sidebar_view.read(cx).renders,
                            music.player_bar.read(cx).renders,
                        )
                    });
                    for y in [140., 220., 290., 351.] {
                        ui.drag_to(point(sb_x, px(y))).await;
                    }
                    let (after_drag, landed) = ui.update(|music, _, cx| {
                        let content = music.content_view.read(cx);
                        (
                            (
                                content.header_view.read(cx).renders,
                                content.sidebar_view.read(cx).renders,
                                music.player_bar.read(cx).renders,
                            ),
                            music.detail_list.state.logical_scroll_top().item_ix,
                        )
                    });
                    ui.release(point(sb_x, px(351.)));
                    ui.frame().await;
                    assert!(
                        landed >= 40,
                        "collapsed={collapsed}: first scrollbar drag only reached song {landed}"
                    );
                    assert_eq!(
                        after_drag, before_drag,
                        "collapsed={collapsed}: scrollbar drag redrew cached chrome/bar"
                    );
                }

                // 2. Saving a guest playlist updates the cached guide immediately and Tab
                // focus lands on that playlist row.
                let before_save = ui.update(|music, _, cx| {
                    music.content_view.read(cx).sidebar_view.read(cx).renders
                });
                ui.update(|music, _, cx| {
                    let playlist: Collection = serde_json::from_value(serde_json::json!({
                        "id": "VLPLguestcheck1",
                        "title": "Guest Saved Mix",
                        "subtitle": "Playlist • 12 songs",
                    }))
                    .unwrap();
                    music.save_collection(playlist, cx);
                });
                ui.frame().await;
                let (after_save, count) = ui.update(|music, _, cx| {
                    (
                        music.content_view.read(cx).sidebar_view.read(cx).renders,
                        music.sidebar_playlist_count(),
                    )
                });
                assert!(
                    after_save > before_save,
                    "saving a guest playlist did not redraw sidebar"
                );
                assert_eq!(count, 1);

                ui.update(|music, window, cx| {
                    window.focus(&music.guide_toggle, cx);
                });
                let mut reached_saved = false;
                for _ in 0..20 {
                    key(window, ui.cx, "tab").await;
                    if ui.update(|music, window, _| music.sidebar_focus.focused(window) == Some(0))
                    {
                        reached_saved = true;
                        break;
                    }
                }
                assert!(
                    reached_saved,
                    "Tab did not reach the newly saved guest playlist in the cached sidebar"
                );

                // 3. Updating search text redraws HeaderView without redrawing the page,
                // sidebar or player bar.
                ui.update(|music, window, cx| music.open_search(window, cx));
                ui.frame().await;
                let before_search = ui.update(|music, _, cx| {
                    let content = music.content_view.read(cx);
                    (
                        content.renders,
                        content.header_view.read(cx).renders,
                        content.sidebar_view.read(cx).renders,
                        music.player_bar.read(cx).renders,
                    )
                });
                for step in 0..5 {
                    ui.update(|music, _, cx| {
                        music
                            .search
                            .update(cx, |s, cx| s.set_query(format!("mix {step}"), cx));
                    });
                    ui.frame().await;
                }
                let after_search = ui.update(|music, _, cx| {
                    let content = music.content_view.read(cx);
                    (
                        content.renders,
                        content.header_view.read(cx).renders,
                        content.sidebar_view.read(cx).renders,
                        music.player_bar.read(cx).renders,
                    )
                });
                assert!(after_search.1 > before_search.1);
                assert_eq!(after_search.0, before_search.0);
                assert_eq!(after_search.2, before_search.2);
                assert_eq!(after_search.3, before_search.3);
            })
        },
    )
}

#[test]
#[ignore = "requires an isolated desktop; set YT_MUSIC_NATIVE_TESTS=1"]
fn targeted_repaints_isolate_volume_seek_hover_scroll_keys_and_toast() -> Result<()> {
    use crate::{catalog::Track, library::Repeat, media_controls::Event};

    super::run_window_test(
        "Targeted repaints for playback ticks, volume drag, seek hover, scroll keys and toast",
        Some(Duration::from_secs(90)),
        move |cx| {
            let window = cx
                .open_window(
                    super::popup(point(px(0.), px(0.)), size(px(1320.), px(860.)), true, None),
                    |window, cx| {
                        cx.new(|cx| {
                            let mut music = Music::new(Startup::Guest, None, window, cx);
                            super::isolate_playback(&mut music);
                            let (tx, _rx) = async_channel::bounded(8);
                            super::intercept_guest_requests(&mut music, tx);
                            let tracks: Vec<Track> = (0..200)
                                .map(|i| {
                                    serde_json::from_value::<Track>(serde_json::json!({
                                        "id": format!("perf{i:07}"),
                                        "title": format!("Perf Song {i}"),
                                        "artist": format!("Artist {i}"),
                                        "album": format!("Album {}", i % 20),
                                        "duration": 200,
                                    }))
                                    .unwrap()
                                })
                                .collect();
                            music.library.liked = tracks.clone().into();
                            music.library.queue.replace(tracks, 0);
                            music.active_id = Some(7);
                            music.playback = Playback::Loaded {
                                paused: false,
                                buffering: false,
                            };
                            music.position = 10.;
                            music.measured_duration = Some(("perf0000000".into(), 200.));
                            music.sidebar_collapsed = false;
                            music.navigate(Route::Liked, cx);
                            music
                        })
                    },
                )
                .unwrap();
            cx.spawn(async move |cx| {
                let mut ui = NativeWindow { window, cx };
                ui.frame().await;
                ui.frame().await;
                let counts = |music: &mut Music, _: &mut Window, cx: &mut Context<Music>| {
                    let content = music.content_view.read(cx);
                    (
                        music.renders,
                        content.renders,
                        content.header_view.read(cx).renders,
                        content.sidebar_view.read(cx).renders,
                        music.player_bar.read(cx).renders,
                        music.toast_view.read(cx).renders,
                    )
                };

                // 1. 10 seconds of steady Position ticks (50 ticks at 200ms) never call
                // transport() inside player_event and never redraw root/content/header/sidebar.
                let before_pos = ui.update(|music, window, cx| {
                    music.transport_calls.set(0);
                    counts(music, window, cx)
                });
                let mut transport_during_ticks = 0usize;
                for step in 1..=50 {
                    let seconds = 10. + step as f64 * 0.2;
                    ui.update(|music, _, cx| {
                        let t0 = music.transport_calls.get();
                        music.player_event(
                            PlayerEvent::Position {
                                track_id: 7,
                                seconds,
                            },
                            cx,
                        );
                        transport_during_ticks += music.transport_calls.get() - t0;
                    });
                }
                ui.frame().await;
                let after_pos = ui.update(counts);
                assert_eq!(
                    transport_during_ticks, 0,
                    "steady Position ticks past 3s must not scan transport()"
                );
                assert_eq!(after_pos.1, before_pos.1, "Position ticks redrew page body");
                assert_eq!(after_pos.2, before_pos.2, "Position ticks redrew header");
                assert_eq!(after_pos.3, before_pos.3, "Position ticks redrew sidebar");
                assert!(after_pos.4 > before_pos.4, "Position ticks must redraw player bar");

                ui.update(|music, _, cx| music.desktop_event(Event::Play, cx));
                ui.frame().await;
                assert_eq!(ui.update(counts), after_pos, "Play redrew an already playing song");

                ui.update(|music, _, cx| {
                    let speed = crate::player::PlaybackSpeed::try_from(1.5).unwrap();
                    music.desktop_event(Event::Rate(speed), cx);
                });
                ui.frame().await;
                let after_speed = ui.update(counts);
                assert_eq!(after_speed.1, after_pos.1, "changing speed outside Settings redrew Liked Music");
                assert_eq!(after_speed.2, after_pos.2, "changing speed outside Settings redrew header");
                assert_eq!(after_speed.3, after_pos.3, "changing speed outside Settings redrew sidebar");
                assert!(after_speed.4 > after_pos.4, "changing speed must redraw the player bar");

                ui.update(|music, _, cx| {
                    music.desktop_event(Event::LoopStatus(Repeat::All), cx);
                });
                ui.frame().await;
                let after_repeat = ui.update(counts);
                assert_eq!(after_repeat.1, after_speed.1, "changing repeat redrew Liked Music");
                assert!(after_repeat.4 > after_speed.4, "repeat must redraw the player bar");

                // Mute changes the speaker icon. With no visible slider, other levels look alike.
                ui.update(|music, _, cx| music.desktop_event(Event::Volume(52.), cx));
                ui.frame().await;
                let unmuted = ui.update(counts);
                assert!(unmuted.4 > after_repeat.4);
                ui.update(|music, _, cx| music.desktop_event(Event::Volume(61.), cx));
                ui.frame().await;
                ui.update(|music, window, cx| {
                    assert_eq!(music.library.volume, 61.);
                    if !window.is_a11y_active() {
                        assert_eq!(music.player_bar.read(cx).renders, unmuted.4,
                            "a hidden volume change redrew the bar");
                    }
                });

                // 2. Volume drag across 10 steps redraws only PlayerBar (zero body/chrome renders).
                let vol_bounds = ui.update(|music, _, _| music.volume_bounds.get());
                assert!(vol_bounds.size.width > px(0.), "volume slider must be laid out");
                let before_vol = ui.update(|music, window, cx| {
                    music.transport_calls.set(0);
                    counts(music, window, cx)
                });
                let mut vol_transport_calls = 0usize;
                ui.update(|music, _, cx| {
                    music.drag = Some(crate::app::interaction::Drag::Volume);
                    for step in 1..=10 {
                        let x = vol_bounds.left() + vol_bounds.size.width * (step as f32 / 10.);
                        let t0 = music.transport_calls.get();
                        music.drag_to(point(x, vol_bounds.center().y), cx);
                        vol_transport_calls += music.transport_calls.get() - t0;
                    }
                    music.end_drag(cx);
                });
                ui.frame().await;
                let after_vol = ui.update(counts);
                assert_eq!(vol_transport_calls, 0, "volume drag must not call transport()");
                assert_eq!(after_vol.1, before_vol.1, "volume drag redrew page body");
                assert_eq!(after_vol.2, before_vol.2, "volume drag redrew header");
                assert_eq!(after_vol.3, before_vol.3, "volume drag redrew sidebar");
                assert!(after_vol.4 > before_vol.4, "volume drag must redraw player bar");

                // 3. Sub-pixel moves on #seek-track redraw nothing (not even PlayerBar).
                let seek_bounds = ui.update(|music, _, _| music.seek_bounds.get());
                assert!(seek_bounds.size.width > px(0.), "seek bar must be laid out");
                let start_x = seek_bounds.left() + seek_bounds.size.width * 0.4;
                let seek_y = seek_bounds.center().y;
                ui.hover(point(start_x, seek_y)).await;
                let before_hover = ui.update(counts);
                for step in 1..=20 {
                    ui.hover(point(start_x + px(step as f32 * 0.01), seek_y))
                        .await;
                }
                let after_hover = ui.update(counts);
                assert_eq!(after_hover.1, before_hover.1, "seek hover redrew page body");
                assert_eq!(after_hover.2, before_hover.2, "seek hover redrew header");
                assert_eq!(after_hover.3, before_hover.3, "seek hover redrew sidebar");
                assert_eq!(
                    after_hover.4, before_hover.4,
                    "sub-pixel seek hover within one pixel must not redraw player bar"
                );

                let target = seek_bounds.center();
                ui.press(point(start_x, seek_y)).await;
                ui.drag_to(target).await;
                let held = ui.update(counts);
                let below = target + point(px(0.), px(3.));
                ui.drag_to(below).await;
                assert_eq!(ui.update(counts), held, "vertical motion redrew the same seek preview");
                ui.key("escape").await;
                ui.release(below);

                // 4. Keyboard scrolling after leaving top redraws only MusicContent, not chrome/bar.
                ui.update(|music, window, cx| window.focus(&music.focus, cx));
                ui.hover(point(px(800.), px(400.))).await;
                // First key crosses top -> header_solid flips; measure subsequent steady scroll keys.
                key(window, ui.cx, "pagedown").await;
                let before_scroll = ui.update(counts);
                for name in ["down", "down", "pagedown", "up"] {
                    key(window, ui.cx, name).await;
                }
                let after_scroll = ui.update(counts);
                assert!(after_scroll.1 > before_scroll.1, "scroll keys must redraw page body");
                assert_eq!(after_scroll.2, before_scroll.2, "scroll keys redrew header");
                assert_eq!(after_scroll.3, before_scroll.3, "scroll keys redrew sidebar");
                assert_eq!(after_scroll.4, before_scroll.4, "scroll keys redrew player bar");

                // 5. Toast show, slide animation, and dismiss redraw only ToastView.
                let before_toast = ui.update(counts);
                ui.update(|music, _, cx| music.show_toast("Saved to playlist", cx));
                ui.frame().await;
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                ui.frame().await;
                ui.update(|music, _, cx| music.dismiss_toast(cx));
                ui.frame().await;
                let after_toast = ui.update(counts);
                assert!(after_toast.5 > before_toast.5, "toast must render ToastView");
                assert_eq!(after_toast.1, before_toast.1, "toast redrew page body");
                assert_eq!(after_toast.2, before_toast.2, "toast redrew header");
                assert_eq!(after_toast.3, before_toast.3, "toast redrew sidebar");
                assert_eq!(after_toast.4, before_toast.4, "toast redrew player bar");

                // mpv can confirm the target already shown, or settle at a different time.
                let (player, _requests) = crate::player::record_play_requests();
                ui.update(|music, _, _| {
                    music.player = Some(player);
                    music.seekable = true;
                });
                for (target, actual, corrected) in [(30., 30., false), (25., 24., true)] {
                    let before = ui.update(counts);
                    let revision = ui.update(|music, _, cx| {
                        music.desktop_event(
                            crate::media_controls::Event::SetPosition { track_id: 7, seconds: target },
                            cx,
                        );
                        assert_eq!(music.playback_position(), target);
                        music.pending_seek.unwrap().revision
                    });
                    ui.frame().await;
                    let pending = ui.update(counts);
                    assert!(pending.4 > before.4, "seeking left the time stale");
                    ui.update(|music, _, cx| {
                        music.player_event(
                            PlayerEvent::SeekFinished { track_id: 7, revision, result: Ok(actual) },
                            cx,
                        );
                        assert_eq!(music.playback_position(), actual);
                    });
                    ui.frame().await;
                    let after = ui.update(counts);
                    assert_eq!(after.1, before.1, "desktop seek redrew Liked Music");
                    assert_eq!(after.4 > pending.4, corrected, "seek correction at {actual}");
                }

                // Seeking before Play changes the restored position in the bar.
                ui.update(|music, _, cx| {
                    music.active_id = None;
                    music.playback = Playback::Stopped;
                    music.notify_playback(cx);
                });
                ui.frame().await;
                let before_seek = ui.update(counts);
                key(window, ui.cx, "right").await;
                assert_eq!(ui.update(|music, _, _| music.playback_position()), 29.);
                let after_seek = ui.update(counts);
                assert!(after_seek.4 > before_seek.4, "seeking left the time stale");
                assert_eq!(after_seek.1, before_seek.1, "seeking redrew Liked Music");

                println!(
                    "TARGETED_REPAINTS_OK pos_transport={transport_during_ticks} vol_transport={vol_transport_calls} hover_bar_delta={} scroll_chrome_delta={} toast_body_delta={} toast_leaf_delta={}",
                    after_hover.4 - before_hover.4,
                    (after_scroll.2 - before_scroll.2)
                        + (after_scroll.3 - before_scroll.3)
                        + (after_scroll.4 - before_scroll.4),
                    after_toast.1 - before_toast.1,
                    after_toast.5 - before_toast.5,
                );
            })
        },
    )
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn queue_ends_above_the_player_bar_while_offline() -> Result<()> {
    use crate::app::window::Network;

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1200., 750.), |music, _, _| {
            let tracks = crate::app::sync::tests::page(30, false).tracks();
            music.library.queue.replace(tracks, 0);
            music.library.autoplay = false;
            music.player_open = true;
            music.network =
                Network::Offline(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
        });
        ui.frame().await;
        ui.key("end").await;
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert_eq!(
                music.player_page.queue_bounds.get().bottom(),
                px(650.),
                "The last row must be reachable above the lifted player bar"
            );
            music.back_online(cx);
        });

        // Stay idle. A key press or a requested frame could hide a missed redraw.
        let deadline = Instant::now() + Duration::from_secs(8);
        while ui
            .window
            .read_with(ui.cx, |music, _| music.network != Network::Online)
            .unwrap()
        {
            assert!(
                Instant::now() < deadline,
                "The connection banner never settled"
            );
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
        ui.window
            .read_with(ui.cx, |music, _| {
                assert_eq!(
                    music.player_page.queue_bounds.get().bottom(),
                    px(678.),
                    "The queue must reclaim the space without further input"
                );
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic overlays only"]
fn toast_and_selection_bar_lift_above_offline_banner() -> Result<()> {
    use crate::app::window::Network;

    super::navigation::check_cache_window(async |mut ui| {
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            cx.set_global(OverlayBounds::default());
            let tracks = music.page.tracks();
            music.library.queue.replace(tracks[..1].to_vec(), 0);
            music.selected_songs = tracks[..2].to_vec();
            music.player_open = false;
            music.network = Network::Online;
            music.show_toast("Saved to playlist", cx);
            cx.notify();
        });
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(350))
            .await;
        ui.frame().await;
        let online = ui.update(|_, _, cx| cx.global::<OverlayBounds>().0);
        let online_selection = online[0].expect("selection bar painted while online");
        let online_toast = online[1].expect("toast painted while online");

        ui.update(|music, _, cx| {
            music.network =
                Network::Offline(Instant::now().checked_sub(Duration::from_secs(2)).unwrap());
            cx.notify();
        });
        ui.frame().await;
        let offline = ui.update(|_, _, cx| cx.global::<OverlayBounds>().0);
        let offline_selection = offline[0].expect("selection bar painted while offline");
        let offline_toast = offline[1].expect("toast painted while offline");

        let lift = px(Network::HEIGHT);
        assert!(
            (online_selection.bottom() - offline_selection.bottom() - lift).abs() < px(1.),
            "selection bar must lift by banner height ({lift:?}): online={online_selection:?} offline={offline_selection:?}"
        );
        assert!(
            (online_toast.bottom() - offline_toast.bottom() - lift).abs() < px(1.),
            "toast must lift by banner height ({lift:?}): online={online_toast:?} offline={offline_toast:?}"
        );
        assert!(
            offline_toast.bottom() <= px(700. - 72. - Network::HEIGHT),
            "toast must stay above lifted player bar and offline banner: {offline_toast:?}"
        );

        // In a narrow window the message covers part of Clear selection.
        resize_for_render(&mut ui, (360., 480.), |_, _, _| {});
        ui.frame().await;
        let [bar, toast] = ui.update(|_, _, cx| cx.global::<OverlayBounds>().0);
        let bar = bar.unwrap();
        let clear = point(bar.left() + px(32.), bar.bottom() - px(22.));
        assert!(toast.unwrap().contains(&clear));
        ui.click(clear, gpui::MouseButton::Left);
        ui.update(|music, _, _| {
            assert_eq!(
                music.selected_songs.len(),
                2,
                "a click went through the toast"
            );
        });

        ui.key("shift-tab").await;
        ui.update(|music, _, _| assert!(music.toast.is_none(), "toast can cover keyboard focus"));
        ui.click(clear, gpui::MouseButton::Left);
        ui.update(|music, _, _| assert!(music.selected_songs.is_empty()));
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic lyrics and shelves only"]
fn virtualized_lyrics_and_grid_shelf_isolate_repaints_to_content_view() -> Result<()> {
    use crate::{
        app::pages::shelves::LAST_GRID_ROWS_RENDERED,
        catalog::{BrowseLink, Item, Page, Shelf, ShelfLayout},
        song_text::{Lyrics, LyricsText, TimedLine},
    };
    use std::sync::atomic::Ordering;

    super::navigation::check_cache_window(async |mut ui| {
        let counts = |music: &mut Music, _: &mut Window, cx: &mut Context<Music>| {
            let content = music.content_view.read(cx);
            (
                music.renders,
                content.renders,
                content.header_view.read(cx).renders,
                content.sidebar_view.read(cx).renders,
                music.player_bar.read(cx).renders,
            )
        };

        // 1. Virtualized 200-line timed lyrics + targeted content_view repaint on line advance.
        resize_for_render(&mut ui, (1240., 700.), |music, _, cx| {
            let song = prepare_panel_song(music);
            music.position = 751.;
            music.active_id = Some(77);
            music.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            music.now_playing = Some(Watch {
                lyrics: Some("MPLYlong".into()),
                ..watch_without_panels(song)
            });
            music.select_player_tab(PlayerTab::Lyrics, cx);
            let lines = (0..200)
                .map(|line| TimedLine {
                    start_seconds: f64::from(line) * 5. + 0.5,
                    text: format!("Synthetic lyric line {line}"),
                })
                .collect();
            music.player_page.show_lyrics(
                "MPLYlong",
                Lyrics {
                    text: LyricsText::Timed(lines),
                    source: Some("Source: synthetic".into()),
                },
            );
        });
        ui.frame().await;
        ui.frame().await;

        let lyrics_rendered = ui.update(|music, _, _| {
            let follow = &music.player_page.lyrics_follow;
            assert_eq!(follow.line, Some(150));
            assert!(
                follow.list.bounds_for_item(150).is_some(),
                "active line 150 must be laid out"
            );
            assert!(
                follow.list.bounds_for_item(0).is_none(),
                "far-offscreen line 0 must not be laid out"
            );
            follow.rows_rendered.get()
        });
        assert!(
            lyrics_rendered > 0 && lyrics_rendered < 45,
            "200-line song should only render visible lines + overdraw, got {lyrics_rendered}"
        );

        // Cross a cue within one second so only the lyrics change.
        ui.update(|music, _, _| {
            music.position = 755.1;
        });
        let before_lyric = ui.update(counts);
        ui.update(|music, _, cx| {
            music.player_event(
                PlayerEvent::Position {
                    track_id: 77,
                    seconds: 755.6,
                },
                cx,
            );
        });
        ui.frame().await;
        let after_lyric = ui.update(counts);
        assert!(
            after_lyric.1 > before_lyric.1,
            "lyrics line change must redraw content_view"
        );
        assert_eq!(
            after_lyric.2, before_lyric.2,
            "lyrics line change must not redraw header"
        );
        assert_eq!(
            after_lyric.3, before_lyric.3,
            "lyrics line change must not redraw sidebar"
        );
        assert_eq!(
            after_lyric.4, before_lyric.4,
            "sub-second lyrics line change must not redraw player bar"
        );

        // Grab the thumb near line 151 of 200. Hold it past the usual three-second
        // follow delay, then release it while the player page is closed.
        let pane = ui.update(|music, _, _| music.player_page.lyrics_follow.list.viewport_bounds());
        let thumb = point(pane.right() - px(5.), pane.top() + pane.size.height * 0.75);
        let middle = point(thumb.x, pane.center().y);
        ui.hover(thumb).await;
        ui.press(thumb).await;
        ui.drag_to(middle).await;
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(3300))
            .await;
        let reading = ui.update(|music, _, _| {
            let list = &music.player_page.lyrics_follow.list;
            let line = list.bounds_for_item(100).expect("middle line");
            assert!(list.viewport_bounds().contains(&line.center()));
            list.logical_scroll_top()
        });
        ui.key("q").await;
        ui.release(middle);
        ui.key("q").await;
        ui.hover(pane.origin + point(px(12.), px(12.))).await;
        ui.update(|music, _, _| {
            let list = &music.player_page.lyrics_follow.list;
            assert_eq!(list.logical_scroll_top(), reading, "hover must not drag");
        });

        // 2. Virtualized 200-item grid_shelf + targeted content_view repaint on carousel scroll.
        let mood_items: Vec<Item> = (0..200)
            .map(|i| {
                Item::from(BrowseLink::new(
                    format!("FEmusic_mood_{i}"),
                    format!("Mood {i}"),
                ))
            })
            .collect();
        let carousel_items: Vec<Item> = (0..24)
            .map(|i| {
                Item::Track(
                    serde_json::from_value(serde_json::json!({
                        "id": format!("car{i:08}"),
                        "title": format!("Carousel Song {i}"),
                        "artist": format!("Artist {i}"),
                    }))
                    .unwrap(),
                )
            })
            .collect();
        resize_for_render(&mut ui, (1240., 700.), move |music, _, cx| {
            music.close_player_page();
            music.route = Route::Home;
            music.page = Page {
                title: "Home".into(),
                shelves: vec![
                    Shelf {
                        rows_per_column: None,
                        strapline: String::new(),
                        link: None,
                        title: "Carousel".into(),
                        thumbnail: None,
                        layout: ShelfLayout::Cards,
                        more: None,
                        items: carousel_items,
                    },
                    Shelf {
                        rows_per_column: None,
                        strapline: String::new(),
                        link: None,
                        title: "Moods".into(),
                        thumbnail: None,
                        layout: ShelfLayout::Grid,
                        more: None,
                        items: mood_items,
                    },
                ],
                ..Page::default()
            };
            music.rebuild_rows();
            LAST_GRID_ROWS_RENDERED.store(0, Ordering::Relaxed);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;

        let grid_rows = LAST_GRID_ROWS_RENDERED.load(Ordering::Relaxed);
        assert!(
            grid_rows > 0 && grid_rows < 25,
            "200-item grid shelf (50 rows) must virtualize to visible rows, got {grid_rows}"
        );

        // Focus a card in the carousel. The first keystroke flips GPUI into keyboard-focus
        // mode (one window refresh); subsequent carousel scroll keys must redraw only
        // content_view, leaving header, sidebar, and player bar cached.
        ui.update(|music, _, cx| {
            music.card_focus = Some(0);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        key(ui.window, ui.cx, "right").await;
        let offset_after_first = ui.update(|music, _, _| music.shelf_scroll[&0].offset().x);
        assert!(
            offset_after_first < px(0.),
            "first Right key on focused carousel must scroll the carousel"
        );
        let before_key_scroll = ui.update(counts);
        for name in ["right", "right", "left"] {
            key(ui.window, ui.cx, name).await;
        }
        let (after_key_scroll, key_offset) = ui.update(|music, window, cx| {
            (counts(music, window, cx), music.shelf_scroll[&0].offset().x)
        });
        assert!(
            key_offset < offset_after_first,
            "steady Right/Left keys on focused carousel must keep scrolling ({key_offset:?} vs {offset_after_first:?})"
        );
        assert!(
            after_key_scroll.1 > before_key_scroll.1,
            "carousel scroll must redraw content_view"
        );
        assert_eq!(
            after_key_scroll.2, before_key_scroll.2,
            "carousel scroll must not redraw header (before={before_key_scroll:?}, after={after_key_scroll:?})"
        );
        assert_eq!(
            after_key_scroll.3, before_key_scroll.3,
            "carousel scroll must not redraw sidebar"
        );
        assert_eq!(
            after_key_scroll.4, before_key_scroll.4,
            "carousel scroll must not redraw player bar"
        );

        // Also verify clicking the carousel Next arrow scrolls further.
        let arrow_pos = ui.update(|music, _, _| {
            let shelf = music.detail_list.state.bounds_for_item(1).unwrap();
            let carousel = music.shelf_scroll[&0].bounds();
            point(carousel.right() - px(18.), shelf.top() + px(48.))
        });
        ui.click(arrow_pos, gpui::MouseButton::Left);
        ui.frame().await;
        let arrow_offset = ui.update(|music, _, _| music.shelf_scroll[&0].offset().x);
        assert!(
            arrow_offset < key_offset,
            "clicking shelf Next arrow must scroll the carousel further ({arrow_offset:?} vs {key_offset:?})"
        );
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn hidden_network_banner_and_page_progress_settle_cleanly() -> anyhow::Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        // An expired BackOnline banner must reset network state back to Online.
        ui.update(|music, _, cx| {
            music.network = crate::app::window::Network::BackOnline(
                Instant::now()
                    .checked_sub(Duration::from_secs(10))
                    .unwrap_or_else(Instant::now),
            );
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.network == crate::app::window::Network::Online,
                "finished BackOnline banner must settle back to Network::Online"
            );
        });

        // A PageProgress bar whose load finishes behind a solid header must clear itself.
        ui.update(|music, _, cx| {
            music.pending_navigation = None;
            music.route = Route::Browse(crate::catalog::BrowseLink::new("VLsolid", "Solid"));
            music.page = super::sync::playlist(60, false, "60 songs");
            music.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            music.detail_list.state.scroll_to(gpui::ListOffset {
                item_ix: 12,
                offset_in_item: px(10.),
            });
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert!(music.header_solid(), "scrolled page must have solid header");
            music.navigate(
                Route::Browse(crate::catalog::BrowseLink::new("VLother", "Other")),
                cx,
            );
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert!(music.header_solid(), "scrolled page keeps solid header");
            assert!(music.page_progress.read(cx).is_active());
            music
                .catalog_requests
                .cancel(crate::app::CatalogTarget::Page);
            music.pending_navigation = None;
            cx.notify();
        });
        ui.frame().await;
        ui.update(|music, _, cx| {
            assert!(
                !music.page_progress.read(cx).is_active(),
                "PageProgress must not remain active after loading finishes behind a solid header"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn overlays_report_video_cutouts_and_clear_when_closed() -> anyhow::Result<()> {
    use crate::app::{Overlay, player_page::VideoCoverSlot, queue_panel::Reorder};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            let page = super::sync::playlist(5, false, "5 songs");
            music.library.queue.replace(page.tracks(), 0);
            music.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;

        // 1. SearchBox suggestions dropdown reports and clears its cutout slot.
        ui.update(|music, window, cx| {
            music.search.update(cx, |search, cx| {
                window.focus(&search.focus_handle(cx), cx);
                search.show_history(&[("Daft Punk", "t1"), ("Discovery", "t2")], cx);
            });
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let slot = music.player_page.video_cover_slots
                [VideoCoverSlot::SearchSuggestions as usize]
                .get();
            assert!(
                slot.is_some_and(|b| b.size.width > px(100.) && b.size.height > px(40.)),
                "search dropdown cutout missing: {slot:?}"
            );
            let (cutouts, _) = music.active_video_cutouts(window);
            assert!(cutouts.contains(&slot.unwrap()));
        });
        ui.update(|music, window, cx| {
            window.focus(&music.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.video_cover_slots[VideoCoverSlot::SearchSuggestions as usize]
                    .get()
                    .is_none(),
                "closing search dropdown must clear its cutout"
            );
        });

        // 2. Toast reports its cutout slot and clears when dismissed.
        ui.update(|music, _, cx| {
            music.show_toast("Added to queue", cx);
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let slot = music.player_page.video_cover_slots[VideoCoverSlot::Toast as usize].get();
            assert!(
                slot.is_some_and(|b| b.size.width > px(100.) && b.size.height >= px(40.)),
                "toast cutout missing: {slot:?}"
            );
            let (cutouts, _) = music.active_video_cutouts(window);
            assert!(cutouts.contains(&slot.unwrap()));
        });
        ui.update(|music, _, cx| {
            music.toast = None;
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, _, _| {
            assert!(
                music.player_page.video_cover_slots[VideoCoverSlot::Toast as usize]
                    .get()
                    .is_none(),
                "clearing toast must clear its cutout"
            );
        });

        // 3. Guide drawer (below 936px) dims the video and cuts out its 240px panel.
        ui.update(|music, window, cx| {
            window.resize(size(px(850.), px(700.)));
            music.guide_drawer = true;
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let (cutouts, dimmed) = music.active_video_cutouts(window);
            assert!(dimmed, "guide drawer must dim the video");
            assert!(
                cutouts
                    .iter()
                    .any(|b| b.size.width >= px(200.) && b.size.height > px(200.)),
                "guide drawer panel cutout missing: {cutouts:?}"
            );
        });
        ui.update(|music, window, cx| {
            music.close_guide_drawer(window, cx);
            window.resize(size(px(1280.), px(700.)));
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let (_, dimmed) = music.active_video_cutouts(window);
            assert!(!dimmed, "closing guide drawer must clear dim");
        });

        // 4. ClearHistory dialog cuts out both Settings and the confirmation dialog.
        ui.update(|music, window, cx| {
            music.open_overlay(Overlay::ClearHistory(Some(music.focus.clone())), window, cx);
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let (cutouts, dimmed) = music.active_video_cutouts(window);
            assert!(dimmed);
            assert!(
                cutouts.len() >= 2,
                "ClearHistory must cut out both Settings and the confirmation dialog: {cutouts:?}"
            );
        });
        ui.update(|music, window, cx| {
            music.close_overlay(window, cx);
        });
        ui.frame().await;

        // 5. Dragged queue row reports its cutout slot and clears when drag ends.
        ui.update(|music, _, cx| {
            music.drag = Some(crate::app::interaction::Drag::Queue);
            music.player_page.reorder = Some(Reorder { from: 0, to: 1 });
            music.player_page.press = None;
            music.player_page.drag_pointer = point(px(800.), px(300.));
            music.player_page.queue_bounds.set(gpui::Bounds {
                origin: point(px(700.), px(200.)),
                size: size(px(400.), px(400.)),
            });
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let slot =
                music.player_page.video_cover_slots[VideoCoverSlot::DraggedRow as usize].get();
            assert!(
                slot.is_some_and(|b| b.size.width > px(200.) && b.size.height > px(30.)),
                "dragged queue row cutout missing: {slot:?}"
            );
            let (cutouts, _) = music.active_video_cutouts(window);
            assert!(cutouts.contains(&slot.unwrap()));
        });
        ui.update(|music, _, cx| {
            music.cancel_queue_drag();
            cx.notify();
        });
        ui.frame().await;
        ui.frame().await;
        ui.update(|music, window, _| {
            let (cutouts, _) = music.active_video_cutouts(window);
            assert!(
                cutouts.is_empty(),
                "ending queue drag must leave no cutout: {cutouts:?}"
            );
        });
    })
}
