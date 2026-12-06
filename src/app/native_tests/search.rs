//! Search box input with the real window event path.
use super::navigation::check_cache_window;
use super::render::{capture, key, wait_for_presented_frame};
use crate::app::{Music, Route};
use crate::library::Repeat;
use crate::search::{Search, SearchFilter, SearchScope};
use gpui::{
    AppContext, AsyncApp, Focusable, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollWheelEvent, TouchPhase, WindowHandle, point, px, size,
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

fn searched(window: WindowHandle<Music>, cx: &mut AsyncApp) -> String {
    window
        .update(cx, |music, _, _| match &music.route {
            Route::Search(search) => search.query.clone(),
            _ => String::new(),
        })
        .unwrap()
}

#[test]
#[ignore = "requires an isolated native window"]
fn episode_title_opens_notes_and_its_thumbnail_plays() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        let mut ui = super::NativeWindow { window, cx };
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
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "MPEDabcdefghijk"));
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
    check_cache_window(async |window, cx| {
        let mut ui = super::NativeWindow { window, cx };
        ui.update(|view, _, cx| {
            view.account = None;
            view.route = Route::Search(Search::new("test", SearchScope::Catalog));
            view.page = crate::app::sync::tests::page(1, false);
            // Without a shelf title the first row starts at the top, under the hover point.
            view.page.shelves[0].title.clear();
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        // Hovering the row shows its Like and Dislike buttons.
        ui.hover(point(px(426.), px(136.))).await;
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
#[ignore = "requires an isolated native window"]
fn mouse_reaches_the_last_filter_in_a_clipped_search_row() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        let mut ui = super::NativeWindow { window, cx };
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
        let right = ui.update(|view, win, _| {
            let layout = view.page_layout(win);
            px(72. + layout.search_inset() + layout.search_width())
        });
        let next = point(right - px(16.), px(86.));
        ui.hover(next).await;
        ui.click(next, MouseButton::Left);
        ui.frame().await;
        let podcasts = point(right - px(62.), px(86.));
        ui.hover(podcasts).await;
        ui.click(podcasts, MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(matches!(
                &view.route,
                Route::Search(search) if search.filter == SearchFilter::Podcasts
            ));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn composition_selects_within_the_marked_text() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |_, window, cx| {
                crate::input::check_composition(window, cx)
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_multi_line_field_wraps_and_moves_by_row() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |_, window, cx| {
                crate::input::check_multiline(window, cx)
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_playlist_description_keeps_its_lines_through_an_edit() -> anyhow::Result<()> {
    use crate::account::{Command, Mutation};
    use crate::catalog::BrowseLink;
    const DESCRIPTION: &str = "First line\nSecond line, long enough to wrap in the dialog's description box in a café\r\n\nLast line";

    check_cache_window(async |window, cx| {
        let (sender, commands) = async_channel::unbounded();
        window
            .update(cx, |view, window, cx| {
                view.account_commands = sender;
                view.route = Route::Browse(BrowseLink::new("VLlines", "Lines"));
                view.page = crate::app::sync::tests::page(0, false);
                view.page.title = "Lines".into();
                view.page.description = DESCRIPTION.into();
                view.page.editable = true;
                view.page.privacy = Some("PRIVATE".into());
                view.playlist_form(true, Vec::new(), window, cx);
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        // Insert at the end of the CRLF line, then append with Enter without saving.
        for keystroke in [
            "tab", "home", "up", "up", "end", "x", "down", "down", "end", "enter", "o", "k",
            "enter",
        ] {
            key(window, cx, keystroke).await;
        }
        assert!(
            commands.is_empty(),
            "Enter in the description must not save"
        );
        key(window, cx, "secondary-enter").await;
        let Ok(Command::Apply { mutation, .. }) = commands.try_recv() else {
            panic!("Cmd/Ctrl+Enter saves the form")
        };
        let Mutation::EditPlaylist { description, .. } = *mutation else {
            panic!("Expected a playlist edit")
        };
        assert_eq!(
            description,
            format!("{}\nok\n", DESCRIPTION.replace("\r\n", "x\r\n")),
            "End and insertion must keep the existing CRLF break intact"
        );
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
        let [Item::Track(track)] = view.rows.as_slice() else {
            panic!("The playlist must still show one track");
        };
        assert_eq!(track.details.set_video_id.as_deref(), Some("occurrence-0"));
        let [entry] = view.sidebar_playlists.as_slice() else {
            panic!("The guide must still show one playlist");
        };
        assert_eq!((entry.id.as_str(), entry.title.as_str()), (ID, title));
    };

    check_cache_window(async move |window, cx| {
        let (sender, commands) = async_channel::unbounded();
        let (initial, stale_read, guide, stale_guide) = window
            .update(cx, |view, _, cx| {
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
                    .push(Item::Collection(view.sidebar_playlists[0].clone()));
                view.request(Query::SidebarPlaylists, cx);
                let stale_guide = view.catalog_requests.pending.try_recv().unwrap();
                (initial, stale_read, guide, stale_guide)
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        window
            .update(cx, |view, window, cx| {
                view.playlist_form(true, Vec::new(), window, cx)
            })
            .unwrap();
        // Enter in the one-line title saves the form.
        wait_for_presented_frame(window, cx).await;
        for keystroke in ["s", "enter"] {
            key(window, cx, keystroke).await;
        }
        let Ok(Command::Apply { session, mutation }) = commands.try_recv() else {
            panic!("Saving the form must send the edit")
        };
        assert!(
            matches!(&*mutation, Mutation::EditPlaylist { id, title, description, privacy }
            if id == ID && title == NEW_TITLE && description == DESCRIPTION && *privacy == Privacy::Private),
            "Expected the submitted title with the untouched description and privacy"
        );
        window
            .update(cx, |view, window, cx| {
                assert!(Arc::ptr_eq(
                    &session,
                    &view.account.as_ref().unwrap().session
                ));
                assert!(
                    view.overlay.is_none(),
                    "Saving closes the form before acknowledgement"
                );
                check_playlist(view, OLD_TITLE);
                confirm(view, window, *mutation, cx);
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        window
            .update(cx, |view, _, cx| {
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
            })
            .unwrap();
        key(window, cx, "alt-left").await;
        window
            .update(cx, |view, _, _| check_playlist(view, NEW_TITLE))
            .unwrap();
        assert!(
            matches!(commands.try_recv(), Err(async_channel::TryRecvError::Empty)),
            "The form submits exactly one edit"
        );
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn undo_and_redo_step_through_typed_runs_in_the_search_box() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |music, window, cx| {
                window.focus(&music.search.focus_handle(cx), cx)
            })
            .unwrap();
        for keystroke in ["l", "o", "f", "i", "secondary-a", "j", "a", "z", "z"] {
            key(window, cx, keystroke).await;
        }
        assert_eq!(field(window, cx), "jazz");
        // Replacing the selection and the typing after it undo together.
        key(window, cx, "secondary-z").await;
        assert_eq!(field(window, cx), "lofi");
        key(window, cx, "secondary-z").await;
        assert_eq!(field(window, cx), "");
        key(window, cx, "secondary-z").await;
        assert_eq!(field(window, cx), "");
        key(window, cx, "secondary-shift-z").await;
        assert_eq!(field(window, cx), "lofi");
        key(window, cx, "secondary-shift-z").await;
        assert_eq!(field(window, cx), "jazz");
        // Undo brings back the selection too, so typing replaces "lofi", and that
        // new edit drops the step Redo would bring back.
        key(window, cx, "secondary-z").await;
        key(window, cx, "s").await;
        key(window, cx, "secondary-shift-z").await;
        assert_eq!(field(window, cx), "s");
        assert!(search_focused(window, cx));
        key(window, cx, "backspace").await;
        assert_eq!(field(window, cx), "");
        key(window, cx, "secondary-z").await;
        key(window, cx, "o").await;
        assert_eq!(field(window, cx), "so");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn letter_shortcuts_work_outside_search_and_type_inside_it() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        let repeat = |cx: &mut AsyncApp| window.update(cx, |music, _, _| music.library.repeat);
        window
            .update(cx, |music, window, cx| window.focus(&music.focus, cx))
            .unwrap();
        assert_eq!(repeat(cx).unwrap(), Repeat::Off);
        key(window, cx, "r").await;
        assert_eq!(repeat(cx).unwrap(), Repeat::All);
        key(window, cx, "r").await;
        assert_eq!(repeat(cx).unwrap(), Repeat::One);

        window
            .update(cx, |music, window, cx| {
                window.focus(&music.search.focus_handle(cx), cx)
            })
            .unwrap();
        key(window, cx, "r").await;
        key(window, cx, "enter").await;
        assert_eq!(searched(window, cx), "r");
        assert_eq!(repeat(cx).unwrap(), Repeat::One);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn enter_searches_the_typed_text_unless_a_suggestion_was_chosen_with_the_keyboard()
-> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        type_with_suggestions(window, cx).await;
        // At 1280px the 480px box starts at 340px and its first suggestion row is centered 83px down.
        cx.update_window(window.into(), |_, window, cx| {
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
        wait_for_presented_frame(window, cx).await;
        key(window, cx, "enter").await;
        assert_eq!(
            searched(window, cx),
            "typed query",
            "A suggestion under the pointer must not replace the typed text"
        );

        type_with_suggestions(window, cx).await;
        key(window, cx, "down").await;
        key(window, cx, "down").await;
        key(window, cx, "enter").await;
        assert_eq!(searched(window, cx), "second suggestion");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn arrows_preview_suggestions_and_escape_closes_in_one_press() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        type_with_suggestions(window, cx).await;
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
            key(window, cx, pressed).await;
            assert_eq!(field(window, cx), shown, "after {pressed}");
        }

        key(window, cx, "escape").await;
        assert_eq!(field(window, cx), "typed query");
        assert!(
            !search_focused(window, cx),
            "One Escape must leave the field"
        );

        // Clicking back into the field reopens the same suggestions. At 1280px the box spans
        // 340-820px and its first suggestion row is centered 83px down.
        mouse(window, cx, 580., 32., true);
        mouse(window, cx, 580., 32., false);
        wait_for_presented_frame(window, cx).await;
        assert!(search_focused(window, cx));
        mouse(window, cx, 580., 83., true);
        wait_for_presented_frame(window, cx).await;
        assert!(
            searched(window, cx).is_empty(),
            "A suggestion must open on release, not on press"
        );
        mouse(window, cx, 580., 83., false);
        wait_for_presented_frame(window, cx).await;
        assert_eq!(searched(window, cx), "first suggestion");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn typing_requests_at_once_then_throttles_to_the_newest_text() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    check_cache_window(async |window, cx| {
        let requests = window
            .update(cx, |music, window, cx| {
                window.focus(&music.search.focus_handle(cx), cx);
                music
                    .search
                    .update(cx, |search, _| search.intercept_requests())
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        // Each key is its own event, without waiting for a frame in between.
        let typed = |cx: &mut AsyncApp, keys: &[&str]| {
            for key in keys {
                cx.update_window(window.into(), |_, window, cx| {
                    window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
                })
                .unwrap();
            }
        };
        let collect = async |cx: &mut AsyncApp, start: Instant| {
            let mut sent = Vec::new();
            while start.elapsed() < Duration::from_millis(400) {
                while let Some((query, _)) = requests() {
                    sent.push((query, start.elapsed()));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(5))
                    .await;
            }
            sent
        };

        let start = Instant::now();
        typed(cx, &["l", "o", "f", "i"]);
        let first = requests().map(|(query, _)| query);
        assert_eq!(
            first.as_deref(),
            Some("l"),
            "The first keystroke must be requested without a pause"
        );
        let sent = collect(cx, start).await;
        assert_eq!(
            sent.iter()
                .map(|(query, _)| query.as_str())
                .collect::<Vec<_>>(),
            ["lofi"],
            "Keystrokes within 100ms must collapse into one request for the newest text"
        );
        assert!(sent[0].1 >= Duration::from_millis(100), "{sent:?}");

        // Leaving the field drops a request still waiting for its turn.
        let start = Instant::now();
        typed(cx, &["x", "y", "escape"]);
        let sent = collect(cx, start).await;
        assert_eq!(
            sent.iter()
                .map(|(query, _)| query.as_str())
                .collect::<Vec<_>>(),
            ["lofix"]
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn song_suggestion_actions_never_open_sign_in_for_a_guest() -> anyhow::Result<()> {
    use crate::app::Overlay;
    use crate::catalog::{Item, Track};

    check_cache_window(async |window, cx| {
        let track: Track = serde_json::from_value(
            serde_json::json!({"id":"song","title":"Song","artist":"Synthetic"}),
        )
        .unwrap();
        window
            .update(cx, |music, window, cx| {
                music.account = None;
                window.focus(&music.search.focus_handle(cx), cx);
                music.search.update(cx, |search, cx| {
                    search.set_query("song".into(), cx);
                    search.show_items(vec![Item::Track(track)], cx);
                });
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        // At 1280px the only row spans 59-115px, and its actions end 12px inside the 820px edge,
        // where the web puts Like at 682, Dislike at 720 and the menu at 772.
        cx.update_window(window.into(), |_, window, cx| {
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
        wait_for_presented_frame(window, cx).await;
        let click = async |cx: &mut AsyncApp, x: f32| {
            mouse(window, cx, x, 87., true);
            mouse(window, cx, x, 87., false);
            wait_for_presented_frame(window, cx).await;
        };

        click(cx, 699.).await;
        window
            .update(cx, |music, _, _| {
                assert!(music.library.liked.iter().any(|liked| liked.id == "song"));
                assert!(music.overlay.is_none());
            })
            .unwrap();

        click(cx, 737.).await;
        window
            .update(cx, |music, _, _| {
                assert_eq!(music.notice.as_deref(), Some("Sign in to dislike songs"));
                assert!(music.overlay.is_none() && music.account_operation.is_none());
            })
            .unwrap();
        assert!(
            searched(window, cx).is_empty(),
            "An action must not open the row"
        );

        click(cx, 789.).await;
        window
            .update(cx, |music, _, _| {
                assert!(matches!(music.overlay, Some(Overlay::Track { .. })));
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn focusing_the_empty_field_shows_only_an_accounts_recent_searches() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        let dropdown = |cx: &mut AsyncApp| {
            window
                .update(cx, |music, window, cx| {
                    music.search.read(cx).dropdown_open(window, cx)
                })
                .unwrap()
        };
        let requests = window
            .update(cx, |music, window, cx| {
                window.focus(&music.focus, cx);
                music
                    .search
                    .update(cx, |search, _| search.intercept_requests())
            })
            .unwrap();
        key(window, cx, "/").await;
        assert!(search_focused(window, cx));
        let (query, session) =
            requests().expect("An account must be asked for its recent searches");
        assert_eq!(query, "");
        assert!(session.is_some());
        assert!(
            !dropdown(cx),
            "The box must wait for the recent searches to arrive"
        );
        window
            .update(cx, |music, _, cx| {
                music.search.update(cx, |search, cx| {
                    search.show_suggestions(&["recent search"], cx)
                });
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        assert!(dropdown(cx), "Recent searches must open the box");

        window
            .update(cx, |music, window, cx| {
                music.account = None;
                music.clear_account_state(cx);
                window.focus(&music.focus, cx);
            })
            .unwrap();
        key(window, cx, "/").await;
        assert!(search_focused(window, cx));
        assert!(
            requests().is_none(),
            "A guest has no recent searches to ask for"
        );
        assert!(
            !dropdown(cx),
            "An empty field must not open an empty suggestions box"
        );
        type_with_suggestions(window, cx).await;
        assert!(dropdown(cx), "Suggestions must still open the dropdown");
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn tab_reaches_the_search_field_after_the_logo() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |music, window, cx| window.focus(&music.focus, cx))
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        // The guide button, the logo, then the field, as on the web.
        for _ in 0..3 {
            key(window, cx, "tab").await;
        }
        assert!(search_focused(window, cx));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn tab_reaches_the_clear_button() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        type_with_suggestions(window, cx).await;
        key(window, cx, "tab").await;
        assert!(!search_focused(window, cx));
        assert_eq!(field(window, cx), "typed query");
        key(window, cx, "enter").await;
        assert_eq!(field(window, cx), "");
        assert!(
            search_focused(window, cx),
            "Clearing must return to the field"
        );
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn escape_or_tabbing_out_folds_the_narrow_search_field() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        let open = |cx: &mut AsyncApp| window.update(cx, |music, _, _| music.search_open).unwrap();
        window
            .update(cx, |_, window, _| window.resize(size(px(850.), px(600.))))
            .unwrap();
        wait_for_presented_frame(window, cx).await;

        open_search(window, cx).await;
        assert!(open(cx));
        key(window, cx, "escape").await;
        assert!(!open(cx), "Escape must fold the field into its button");

        open_search(window, cx).await;
        type_with_suggestions(window, cx).await;
        key(window, cx, "tab").await;
        assert!(open(cx), "The clear button is part of the field");
        key(window, cx, "tab").await;
        assert!(!open(cx), "Leaving the clear button must fold the field");
    })
}

#[test]
#[ignore = "requires X11, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn search_suggestions_fit_the_narrow_field() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |music, window, cx| {
                music.sidebar_collapsed = false;
                window.resize(size(px(850.), px(560.)));
                cx.notify();
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        // A narrow window shows the field once its search button opens it.
        open_search(window, cx).await;
        type_with_suggestions(window, cx).await;

        let click = |cx: &mut AsyncApp, x: f32| {
            mouse(window, cx, x, 83., true);
            mouse(window, cx, x, 83., false);
        };
        window
            .update(cx, |_, window, _| {
                capture(window, "narrow-search-suggestions")
            })
            .unwrap();

        // This point is under the account controls, past the signed-in search field.
        click(cx, 740.);
        wait_for_presented_frame(window, cx).await;
        assert!(
            searched(window, cx).is_empty(),
            "Clicking outside must not select a suggestion"
        );

        // Clicking outside folds the field, but only once the window has focus, which
        // a test window never takes. Open it again as a user would.
        open_search(window, cx).await;
        type_with_suggestions(window, cx).await;
        click(cx, 400.);
        wait_for_presented_frame(window, cx).await;
        assert_eq!(searched(window, cx), "first suggestion");
    })
}

#[test]
#[ignore = "requires X11, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn last_search_suggestion_is_clickable_in_a_short_window() -> anyhow::Result<()> {
    check_cache_window(async |window, cx| {
        window
            .update(cx, |music, window, cx| {
                music.sidebar_collapsed = false;
                window.resize(size(px(850.), px(560.)));
                cx.notify();
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        let suggestions = (1..=12)
            .map(|i| format!("suggestion {i}"))
            .collect::<Vec<_>>();
        let suggestions = suggestions.iter().map(String::as_str).collect::<Vec<_>>();
        for by_keyboard in [true, false] {
            // Each pass opens the field again, since leaving for a result folds it.
            open_search(window, cx).await;
            window
                .update(cx, |music, _, cx| {
                    music.search.update(cx, |search, cx| {
                        search.set_query("typed query".into(), cx);
                        search.show_suggestions(&suggestions, cx);
                    });
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;

            if by_keyboard {
                key(window, cx, "up").await;
            } else {
                cx.update_window(window.into(), |_, window, cx| {
                    window.dispatch_event(
                        PlatformInput::ScrollWheel(ScrollWheelEvent {
                            position: point(px(400.), px(200.)),
                            delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
                            modifiers: Default::default(),
                            touch_phase: TouchPhase::Moved,
                        }),
                        cx,
                    );
                })
                .unwrap();
                wait_for_presented_frame(window, cx).await;
            }

            let tail = cx
                .update_window(window.into(), |_, window, _| {
                    if by_keyboard {
                        capture(window, "compact-suggestion-tail");
                    }
                    f32::from(window.viewport_size().height) - 28.
                })
                .unwrap();
            mouse(window, cx, 400., tail, true);
            mouse(window, cx, 400., tail, false);
            wait_for_presented_frame(window, cx).await;
            assert_eq!(searched(window, cx), "suggestion 12");
            // Use a distinct route so the next click cannot pass by keeping this result.
            window
                .update(cx, |music, _, cx| music.navigate(Route::Home, cx))
                .unwrap();
            wait_for_presented_frame(window, cx).await;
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

    check_cache_window(async |window, cx| {
        let next = super::account::session("autocomplete-renewed");
        let (sender, commands) = async_channel::bounded(2);
        let (old, requests) = window
            .update(cx, |view, window, cx| {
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
            })
            .unwrap();
        key(window, cx, "y").await;
        let deadline = Instant::now() + Duration::from_secs(5);
        let (query, session) = loop {
            if let Some(request) = requests() {
                break request;
            }
            assert!(Instant::now() < deadline, "Typing must request suggestions");
            cx.background_executor()
                .timer(Duration::from_millis(15))
                .await;
        };
        assert_eq!(query, "unfinished query");
        assert!(Arc::ptr_eq(&session.unwrap(), &old));
        window
            .update(cx, |view, window, cx| {
                view.search.update(cx, |search, cx| {
                    let unrelated = super::account::session("stale-suggestion");
                    search.reject_test_suggestion(unrelated, window, cx);
                    search.reject_test_suggestion(old, window, cx);
                });
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        let Command::Refresh {
            operation,
            expected,
        } = commands
            .try_recv()
            .expect("Autocomplete must request a reconnect")
        else {
            panic!("Expected an account refresh");
        };
        key(window, cx, "x").await;
        window
            .update(cx, |view, window, cx| {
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
                    window,
                    cx,
                );
            })
            .unwrap();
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
            cx.background_executor()
                .timer(Duration::from_millis(15))
                .await;
        };
        assert_eq!(query, "unfinished queryx");
        assert!(
            commands.is_empty(),
            "Reconnection must issue one refresh and no mutations"
        );
        window
            .update(cx, |view, window, cx| {
                assert!(Arc::ptr_eq(&view.account.as_ref().unwrap().session, &next));
                view.search.update(cx, |search, cx| {
                    search.reject_test_suggestion(expected, window, cx)
                });
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
        assert!(
            commands.is_empty(),
            "A stale rejection must not trigger another renewal"
        );
        window
            .update(cx, |view, window, cx| {
                window.focus(&view.focus, cx);
                let later = super::account::session("autocomplete-background-renewal");
                view.search.update(cx, |search, cx| {
                    search.renew_session(Some(&next), later, window, cx);
                });
            })
            .unwrap();
        cx.background_executor()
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

    check_cache_window(async |window, cx| {
        for card_first in [true, false] {
            window
                .update(cx, |music, window, cx| {
                    let mut results = crate::app::sync::tests::page(1, false);
                    let mut card = parse_page(
                        &json!({"contents": [{"musicCardShelfRenderer": {
                            "title": {"runs": [{"text": "My playlist", "navigationEndpoint": {
                                "browseEndpoint": {"browseId": "VLPLdelete"}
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
                    assert!(matches!(&music.route, Route::Browse(link) if link.id == "VLPLdelete"));
                    reply(music, crate::app::sync::tests::page(1, false), cx);

                    let (sender, commands) = async_channel::bounded(1);
                    music.account_commands = sender;
                    assert!(music.mutate(
                        Mutation::DeletePlaylist {
                            id: "PLdelete".into()
                        },
                        cx
                    ));
                    let Command::Apply { mutation, .. } = commands.try_recv().unwrap() else {
                        panic!("Expected playlist deletion");
                    };
                    confirm(music, window, *mutation, cx);
                    // Deleting sends us to Library. Back twice returns through the playlist to search.
                    music.go_back(cx);
                    music.go_back(cx);
                    assert!(matches!(music.route, Route::Search(_)));
                })
                .unwrap();
            wait_for_presented_frame(window, cx).await;
            window
                .update(cx, |music, _, _| {
                    assert!(matches!(
                        music.list_rows[..],
                        [ListRow::Heading(_), ListRow::Item(0)]
                    ));
                    assert_eq!(music.rows[0].title(), "Song 1");
                })
                .unwrap();
        }
    })
}

#[test]
#[ignore = "requires an isolated desktop; synthetic shelves only"]
fn search_cards_and_following_rows_stay_in_their_own_shelves() -> anyhow::Result<()> {
    use crate::app::{ListRow, Search};
    use crate::catalog::{Item, ShelfLayout};
    use crate::search::SearchScope;

    check_cache_window(async |window, cx| {
        window
            .update(cx, |music, _, _| {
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
                            let Item::Track(track) = item else {
                                panic!("Expected song")
                            };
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
                                ListRow::Item(index) => vec![music.rows[index].title()],
                                ListRow::Featured { shelf, first } => {
                                    let section = &shelves[shelf];
                                    let end = first + section.items.len().min(4);
                                    std::iter::once(section.title.as_str())
                                        .chain(music.rows[first..end].iter().map(Item::title))
                                        .collect()
                                }
                                _ => panic!("Unexpected search row"),
                            })
                            .collect();
                        assert_eq!(actual, expected, "case {case}, split {split}");
                    }
                }
            })
            .unwrap();
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn removing_a_recent_search_hides_it_at_once_and_restores_it_if_youtube_refuses()
-> anyhow::Result<()> {
    use crate::account::{Command, Effect, Event, Mutation};

    check_cache_window(async |window, cx| {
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
        window
            .update(cx, |music, window, cx| {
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
            })
            .unwrap();
        wait_for_presented_frame(window, cx).await;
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
                        window,
                        cx,
                    )
                })
                .unwrap();
        };

        remove(cx, 1.).await;
        assert_eq!(shown(cx), ["first recent"], "The row leaves at once");
        assert!(search_focused(window, cx), "The X leaves the search open");
        reply(
            cx,
            "remove-second",
            Err("YouTube rejected the change".into()),
        );
        wait_for_presented_frame(window, cx).await;
        assert_eq!(shown(cx), ["first recent", "second recent"]);
        window
            .update(cx, |music, _, _| {
                assert_eq!(
                    music.toast.as_ref().map(|toast| toast.text.as_ref()),
                    Some("Couldn't remove from search history")
                );
                assert!(music.error.is_none(), "A toast replaces the page error");
            })
            .unwrap();

        remove(cx, 0.).await;
        reply(cx, "remove-first", Ok(Effect::Changed));
        wait_for_presented_frame(window, cx).await;
        assert_eq!(
            shown(cx),
            ["second recent"],
            "A confirmed removal stays removed"
        );
    })
}
