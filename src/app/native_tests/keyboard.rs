//! Keyboard input must act on the visible dialog rather than a background control.

use super::navigation::{check_cache_window, reply};
use super::render::{key, wait_for_presented_frame};
use crate::app::{Overlay, PendingNavigation, Route};
use crate::catalog::{BrowseChoice, BrowseLink};
use crate::media_controls;
use crate::player::Equalizer;
use gpui::{AppContext, MouseMoveEvent, PlatformInput, point};

/// Where the app is going: a navigation from a page on screen waits for its read, so
/// the route changes only when the page arrives.
pub(super) fn destination(music: &crate::app::Music) -> &Route {
    match &music.pending_navigation {
        Some(PendingNavigation::Opening(route)) => route,
        _ => &music.route,
    }
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn autoplay_off_explains_the_setting_once_without_closing_the_player() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.library.queue.replace(music.page.tracks(), 0);
            music.player_open = true;
            window.focus(&music.focus, cx);
            music.toggle_autoplay(cx);
            assert!(!music.library.autoplay);
            assert!(music.autoplay_notice_open);
            assert!(music.library.autoplay_notice_seen);
            assert_eq!(
                music.up_next_layout().rows(),
                music.library.queue.tracks.len() + 1,
                "the off status stays after the last explicit song"
            );
        });
        ui.frame().await;
        ui.key("escape").await;
        ui.update(|music, _, cx| {
            assert!(music.player_open);
            assert!(!music.autoplay_notice_open);
            music.toggle_autoplay(cx);
            music.toggle_autoplay(cx);
            assert!(!music.library.autoplay);
            assert!(!music.autoplay_notice_open);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn chart_cover_plays_while_the_title_opens_the_show() -> anyhow::Result<()> {
    use crate::app::{PlaybackJobs, PlaybackQuery, sync::tests::page};
    use crate::catalog::{ChartRank, Collection, CollectionDetails, Item, PlaylistTarget, Shelf};
    use gpui::{px, size};
    use std::sync::Arc;

    check_cache_window(async |mut ui| {
        let charts = Route::Browse(BrowseLink::new("FEmusic_charts", "Charts"));
        let show = BrowseLink::new("MPSPPLrankedShow", "Ranked show");
        let (jobs, pending) = async_channel::unbounded();
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.sidebar_collapsed = true;
            view.account = None;
            view.route = charts.clone();
            view.page = page(0, false);
            view.page.title = "Charts".into();
            view.page.shelves[0].title = "Weekly top podcast shows".into();
            view.page.shelves[0].items.push(Item::from(Collection {
                id: show.id.clone(),
                title: show.title.clone(),
                subtitle: "The host".into(),
                thumbnail: None,
                details: CollectionDetails {
                    play: PlaylistTarget::from_navigation(&serde_json::json!({
                        "watchPlaylistEndpoint": {"playlistId": "PLrankedShow"}
                    }))
                    .map(Arc::new),
                    rank: Some(ChartRank {
                        position: "1".into(),
                        movement: None,
                    }),
                    ..Default::default()
                },
            }));
            view.page.shelves.push(Shelf {
                title: "Top artists".into(),
                ..Default::default()
            });
            view.rebuild_rows();
            view.playback_jobs = PlaybackJobs::capture(jobs, pending.clone());
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        for _ in 0..12 {
            ui.key("tab").await;
        }
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            assert!(destination(view) == &charts);
            view.player_open = false;
            window.focus(&view.focus, cx);
            cx.notify();
        });
        assert!(matches!(
            pending.try_recv().unwrap().query,
            PlaybackQuery::Collection(_) | PlaybackQuery::Playlist(_)
        ));
        ui.frame().await;
        for _ in 0..13 {
            ui.key("tab").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| assert!(destination(view) == &Route::Browse(show)));
    })
}

/// Autoplay songs have no menu button, as on the web, so the keys that stand in for a
/// right-click open a focused one's menu, and closing it returns focus to the row.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn menu_keys_open_a_focused_autoplay_songs_menu_which_can_remove_it() -> anyhow::Result<()> {
    use crate::app::{Playback, player_page::PlayerTab, sync::tests::page};

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.library.queue.replace(page(2, false).tracks(), 0);
            let mut autoplay = page(3, false).tracks();
            for (index, track) in autoplay.iter_mut().enumerate() {
                track.id = format!("autoplay{index:03}");
                track.title = format!("Autoplay {}", index + 1);
            }
            view.autoplay_tracks = autoplay.into();
            view.player_open = true;
            view.select_player_tab(PlayerTab::UpNext, cx);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        for menu_key in ["shift-f10", "menu"] {
            let last = ui.update(|view, window, cx| {
                let last = view.up_next_layout().stops() - 1;
                view.queue_focus.focus(last, window, cx);
                last
            });
            ui.frame().await;
            ui.key(menu_key).await;
            ui.update(|view, _, _| match view.overlay_kind() {
                Some(Overlay::Track { track, .. }) => assert_eq!(track.title, "Autoplay 3"),
                _ => panic!("{menu_key} must open the focused autoplay song's menu"),
            });
            ui.key("escape").await;
            ui.update(|view, window, _| {
                assert!(view.overlay.is_none());
                assert_eq!(view.queue_focus.focused(window), Some(last));
            });
        }
        ui.key("menu").await;
        ui.key("home").await;
        for _ in 0..5 {
            ui.key("down").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none());
            let left = view.autoplay_tracks.iter().map(|track| &track.title);
            assert!(left.eq(["Autoplay 1", "Autoplay 2"]));
            assert_eq!(view.library.queue.tracks.len(), 2);
        });
    })
}

/// An autoplay song that plays joins the queue above the filters.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn up_next_focus_stays_on_its_song_as_autoplay_moves_on() -> anyhow::Result<()> {
    use crate::app::{player_page::PlayerTab, sync::tests::page};
    use crate::{catalog::WatchTarget, watch::QueueChip};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.player = None;
            view.account = None;
            view.library.autoplay = true;
            view.library.queue.replace(page(1, false).tracks(), 0);
            let mut autoplay = page(3, false).tracks();
            for (index, track) in autoplay.iter_mut().enumerate() {
                track.id = format!("autoplay{index:03}");
            }
            view.autoplay_tracks = autoplay.into();
            view.autoplay_chips = ["All", "Familiar", "Discover"]
                .map(|label| QueueChip {
                    label: label.into(),
                    target: WatchTarget::try_from(
                        serde_json::json!({"playlistId": "RDATpYabcdefghijk"}),
                    )
                    .unwrap(),
                    selected: label == "All",
                })
                .into();
            view.player_open = true;
            view.select_player_tab(PlayerTab::UpNext, cx);
            view.queue_focus.focus(2 + 3, window, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("enter").await;
        ui.update(|view, window, cx| {
            assert_eq!(view.library.queue.index, Some(1), "Enter plays the song");
            assert_eq!(view.queue_focus.focused(window), Some(2));
            view.queue_focus.focus(4 + 3 + 1, window, cx);
            view.next(true, cx);
            assert_eq!(view.library.queue.tracks.len(), 3);
            assert_eq!(
                view.queue_focus.focused(window),
                Some(6 + 3),
                "The song after the one that started must keep the focus"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_modified_key_cancels_a_pending_navigation_shortcut() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.navigate(Route::Home, cx);
        });
        ui.frame().await;
        for key in ["shift-h", "ctrl-shift-right", "alt-x"] {
            ui.key("g").await;
            ui.key(key).await;
            ui.key("e").await;
            ui.update(|view, _, _| {
                assert!(
                    matches!(destination(view), Route::Home),
                    "G, {key}, E must stay on Home"
                );
            });
        }
        ui.key("g").await;
        ui.key("e").await;
        ui.update(|view, _, _| assert!(matches!(destination(view), Route::Explore)));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_in_up_next_cancels_a_pending_navigation_shortcut() -> anyhow::Result<()> {
    use crate::app::{player_page::PlayerTab, sync::tests::page};

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.navigate(Route::Home, cx);
            reply(view, page(3, false), cx);
            view.library.queue.replace(view.page.tracks(), 0);
            view.player_open = true;
            view.select_player_tab(PlayerTab::UpNext, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, window, cx| view.queue_focus.focus(2, window, cx));
        ui.frame().await;
        ui.key("g").await;
        ui.key("tab").await;
        ui.update(|view, window, _| assert_eq!(view.queue_focus.focused(window), Some(3)));
        ui.key("e").await;
        ui.update(|view, _, _| {
            assert!(matches!(destination(view), Route::Home));
            assert!(view.player_open);
        });
        ui.key("g").await;
        ui.key("e").await;
        ui.update(|view, _, _| assert!(matches!(destination(view), Route::Explore)));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_reaches_a_stacked_playlist_header_before_its_songs() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1470.), gpui::px(760.)));
            view.sidebar_collapsed = true;
            let mut playlist = page(40, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.navigate(Route::Browse(BrowseLink::new("VLtest", "Playlist")), cx);
            reply(view, playlist, cx);
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                !view.detail_list.inline_header,
                "the header stands beside the songs"
            );
            // Find sits above the first song, so the stop before it ends the header.
            view.open_playlist_find(window, cx);
        });
        ui.frame().await;

        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLtest"));
            assert!(
                matches!(view.overlay_kind(), Some(Overlay::Collection(_))),
                "Shift+Tab from the songs must reach the header's menu"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn typing_in_playlist_find_leaves_playback_and_navigation_alone() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        let before = ui.update(|view, window, cx| {
            view.account = None;
            view.route = Route::Browse(BrowseLink::new("VLtest", "Playlist"));
            view.page = page(8, false);
            view.page.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.library.queue.replace(view.page.tracks(), 2);
            view.rebuild_rows();
            view.open_playlist_find(window, cx);
            (view.library.clone(), view.playback, view.position)
        });
        ui.frame().await;

        let mut typed = String::new();
        for letter in ["m", "j", "k", "s", "r", "g", "h", "/"] {
            ui.key(letter).await;
            typed.push_str(letter);
            ui.update(|view, _, cx| {
                assert_eq!(view.library.volume, before.0.volume, "after {typed}");
                assert_eq!(view.library.muted, before.0.muted, "after {typed}");
                assert_eq!(view.library.repeat, before.0.repeat, "after {typed}");
                assert_eq!(
                    view.library.queue.index, before.0.queue.index,
                    "after {typed}"
                );
                assert_eq!(
                    view.library.queue.tracks, before.0.queue.tracks,
                    "after {typed}"
                );
                assert_eq!(
                    view.library.queue.shuffled, before.0.queue.shuffled,
                    "after {typed}"
                );
                assert_eq!(view.playback, before.1, "after {typed}");
                assert_eq!(view.position, before.2, "after {typed}");
                assert!(matches!(&view.route, Route::Browse(link) if link.id == "VLtest"));
                assert!(view.overlay.is_none());
                assert_eq!(view.playlist_find.as_ref().unwrap().text(cx), typed);
            });
        }

        ui.key("escape").await;
        ui.update(|view, _, _| assert!(view.playlist_find.is_none()));
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn secondary_f_opens_playlist_find_only_on_collection_pages() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        let find_key = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-f"
        };

        // Home has no collection header: Ctrl/Cmd+F leaves playlist_find closed.
        ui.key(find_key).await;
        ui.update(|view, _, _| assert!(view.playlist_find.is_none()));

        // A playlist page opens and focuses Find in playlist on Ctrl/Cmd+F.
        ui.update(|view, _, cx| {
            view.account = None;
            view.route = Route::Browse(BrowseLink::new("VLtest", "Playlist"));
            view.page = page(5, false);
            view.page.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        ui.key(find_key).await;
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                view.playlist_find.is_some(),
                "Ctrl/Cmd+F must open Find in playlist on a playlist page"
            );
        });
        ui.key("escape").await;
        ui.update(|view, _, _| assert!(view.playlist_find.is_none()));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn settings_dropdown_arrows_start_at_the_selected_option() -> anyhow::Result<()> {
    use crate::app::{Music, SettingsSection, playback::sleep::SleepChoice};
    use crate::player::{AudioQuality, PlaybackSpeed, VideoQuality};

    type SelectedIndex = fn(&Music) -> usize;
    check_cache_window(async |mut ui| {
        let choices: [(_, _, _, _, SelectedIndex); 6] = [
            ("Audio quality", 4, 1, 2, |view| {
                AudioQuality::ALL
                    .iter()
                    .position(|choice| *choice == view.library.quality)
                    .unwrap()
            }),
            ("Equalizer", 5, 0, 9, |view| {
                Equalizer::ALL
                    .iter()
                    .position(|choice| *choice == view.library.equalizer)
                    .unwrap()
            }),
            ("Video quality", 6, 4, 7, |view| {
                VideoQuality::ALL
                    .iter()
                    .position(|choice| *choice == view.library.video_quality)
                    .unwrap()
            }),
            ("Playback speed", 7, 3, 7, |view| {
                PlaybackSpeed::ALL
                    .iter()
                    .position(|choice| *choice == view.library.speed)
                    .unwrap()
            }),
            ("Podcast speed", 8, 0, 8, |view| {
                view.library.podcast_speed.map_or(0, |speed| {
                    PlaybackSpeed::ALL
                        .iter()
                        .position(|choice| *choice == speed)
                        .unwrap()
                        + 1
                })
            }),
            ("Sleep timer", 9, 0, 7, |view| {
                SleepChoice::ALL
                    .iter()
                    .position(|choice| *choice == view.sleep_choice())
                    .unwrap()
            }),
        ];
        for (label, tabs, selected, last, current) in choices {
            ui.update(|view, window, cx| {
                view.open_overlay(Overlay::Settings, window, cx);
                view.settings_section = SettingsSection::Playback;
            });
            ui.frame().await;
            for _ in 0..tabs {
                ui.key("tab").await;
            }
            let opener = ui.update(|view, window, cx| {
                assert_eq!(current(view), selected, "{label} initial value");
                window.focused(cx).unwrap()
            });

            for (keys, before, after) in [
                (&["down"][..], selected, selected + 1),
                (&["end", "down"][..], selected + 1, 0),
                (&["end", "home", "up"][..], 0, last),
                (&[][..], last, last),
            ] {
                ui.key("enter").await;
                for name in keys {
                    ui.key(name).await;
                }
                ui.update(|view, _, _| {
                    assert!(
                        matches!(view.overlay_kind(), Some(Overlay::SettingChoices(..))),
                        "{label} menu is open"
                    );
                    assert_eq!(current(view), before, "{label} before Enter");
                });
                ui.key("enter").await;
                ui.update(|view, window, _| {
                    assert_eq!(current(view), after, "{label} after {keys:?} and Enter");
                    assert!(
                        matches!(view.overlay_kind(), Some(Overlay::Settings)),
                        "{label} menu closed"
                    );
                    assert!(opener.is_focused(window), "{label} focus returned");
                });
            }
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn opening_location_centers_the_saved_country_in_a_short_window() -> anyhow::Result<()> {
    use crate::catalog::LOCATIONS;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        let index = LOCATIONS
            .iter()
            .position(|country| country.code == "US")
            .unwrap();
        ui.update(|view, window, cx| {
            window.resize(size(px(704.), px(220.)));
            view.library.location = Some(LOCATIONS[index]);
            view.open_overlay(Overlay::Settings, window, cx);
        });
        ui.frame().await;
        for key in ["tab", "tab", "tab", "tab", "enter"] {
            ui.key(key).await;
        }
        ui.frame().await;
        ui.update(|view, window, _| {
            assert!(view.settings_selection_focus.is_focused(window));
            let menu = &view.menu_scroll;
            // Automatic comes before the countries.
            let selected = menu.bounds_for_item(index + 1).unwrap() + menu.offset();
            let offset = selected.center().y - menu.bounds().center().y;
            assert!(offset.abs() <= px(1.), "Country is {offset:?} off center");
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn resizing_location_keeps_the_highlighted_country_in_view() -> anyhow::Result<()> {
    use crate::catalog::LOCATIONS;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(1200.), px(720.)));
            view.open_overlay(Overlay::Settings, window, cx);
        });
        ui.frame().await;
        for key in ["tab", "tab", "tab", "tab", "enter", "end"] {
            ui.key(key).await;
        }
        ui.update(|_, window, _| window.resize(size(px(616.), px(720.))));
        // The field gets narrower, then its menu follows the measured field.
        for _ in 0..3 {
            ui.frame().await;
        }
        ui.update(|view, window, _| {
            let scroll = &view.menu_scroll;
            // Automatic comes before the countries.
            let last = scroll.bounds_for_item(LOCATIONS.len()).unwrap() + scroll.offset();
            let menu = scroll.bounds();
            assert!(window.pixel_snap(last.top()) >= window.pixel_snap(menu.top()));
            assert!(
                window.pixel_snap(last.bottom()) <= window.pixel_snap(menu.bottom()),
                "{last:?} outside {menu:?}"
            );
        });
    })
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn ctrl_zoom_enlarges_the_interface_in_the_same_window() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|_, window, _| window.resize(size(px(1100.), px(880.))));
        ui.frame().await;
        let scale = ui.update(|_, window, _| window.scale_factor());
        for (key, viewport, zoom) in [
            ("ctrl-=", size(px(1000.), px(800.)), 1.1),
            ("ctrl-0", size(px(1100.), px(880.)), 1.),
        ] {
            ui.key(key).await;
            ui.frame().await;
            ui.update(|_, window, _| {
                super::assert_viewport(window, viewport);
                assert!((window.scale_factor() / scale - zoom).abs() < 0.001);
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn opening_audio_outputs_reveals_the_saved_device() -> anyhow::Result<()> {
    use crate::app::SettingsSection;
    use crate::player::AudioDevice;

    check_cache_window(async |mut ui| {
        let monitor = |i| AudioDevice {
            name: format!("pipewire/monitor-{i}"),
            description: format!("Monitor {i} · Digital Stereo (HDMI)"),
        };
        let headphones = AudioDevice {
            name: "pipewire/headphones".into(),
            description: "Studio headphones".into(),
        };
        ui.update(|view, window, cx| {
            view.audio_devices = (1..=20).map(monitor).collect();
            view.open_overlay(Overlay::Settings, window, cx);
            view.settings_section = SettingsSection::Playback;
        });
        ui.frame().await;
        for _ in 0..3 {
            ui.key("tab").await;
        }
        for (saved, row) in [(headphones, 21), (monitor(16), 16)] {
            ui.update(|view, _, _| view.library.audio_device = Some(saved));
            ui.key("enter").await;
            ui.frame().await;
            ui.update(|view, window, _| {
                assert!(view.settings_selection_focus.is_focused(window));
                let scroll = &view.menu_scroll;
                let chosen = scroll.bounds_for_item(row).unwrap() + scroll.offset();
                assert!(window.pixel_snap(chosen.top()) >= scroll.bounds().top());
                assert!(window.pixel_snap(chosen.bottom()) <= scroll.bounds().bottom());
            });
            ui.key("escape").await;
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn open_playback_choices_follow_the_field_on_resize() -> anyhow::Result<()> {
    use crate::app::SettingsSection;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(616.), px(480.)));
            view.open_overlay(Overlay::Settings, window, cx);
            view.settings_section = SettingsSection::Playback;
        });
        ui.frame().await;
        for _ in 0..7 {
            ui.key("tab").await;
        }
        ui.update(|view, _, _| {
            let pane = &view.overlay_scroll;
            let speed = pane.bounds_for_item(4).unwrap() + pane.offset();
            assert!(
                speed.is_contained_within(&pane.bounds()),
                "Playback speed must be visible before opening its menu"
            );
        });
        ui.key("enter").await;
        ui.update(|view, window, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::SettingChoices(..))
            ));
            window.resize(size(px(1470.), px(800.)));
        });
        ui.frame().await;
        ui.frame().await;
        let resized = ui.update(|view, _, _| view.menu_scroll.bounds());
        ui.key("escape").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(
                view.overlay_kind(),
                Some(Overlay::SettingChoices(..))
            ));
            assert_eq!(resized, view.menu_scroll.bounds());
        });
        ui.key("escape").await;
        ui.key("tab").await;
        ui.key("tab").await;
        ui.update(|_, window, _| window.resize(size(px(616.), px(480.))));
        ui.frame().await;
        ui.frame().await;
        ui.update(|view, window, _| {
            assert_eq!(window.viewport_size(), size(px(616.), px(480.)));
            let pane = &view.overlay_scroll;
            let timer = pane.bounds_for_item(6).unwrap() + pane.offset();
            assert!(
                timer.is_contained_within(&pane.bounds()),
                "Sleep timer must stay visible after tiling"
            );
        });
    })
}

/// The category list is one Tab stop, as on the web: Tab lands on the selected section, Up and
/// Down move focus round the list without selecting, Enter selects, and Shift+Tab from the
/// section returns to the category focus last moved to.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn settings_categories_are_one_tab_stop_moved_with_arrows() -> anyhow::Result<()> {
    use crate::app::SettingsSection::{About, General, Playback};
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(616.), px(480.)));
            view.open_overlay(Overlay::Settings, window, cx);
        });
        ui.frame().await;
        for (keys, focused, selected) in [
            (&["tab", "tab"][..], Some(General), General),
            (&["down"][..], Some(Playback), General),
            (&["tab"][..], None, General),
            (&["shift-tab"][..], Some(Playback), General),
            (&["up", "up"][..], Some(About), General),
            (&["enter"][..], Some(About), About),
            (
                &["down", "tab", "tab", "tab", "tab", "tab", "tab", "tab"][..],
                Some(About),
                About,
            ),
        ] {
            for name in keys {
                ui.key(name).await;
            }
            ui.update(|view, window, _| {
                assert_eq!(
                    view.focused_settings_category(window),
                    focused,
                    "focus after {keys:?}"
                );
                assert_eq!(view.settings_section, selected, "section after {keys:?}");
            });
        }
        ui.update(|view, _, _| assert!(view.overlay_scroll.offset().y < px(0.)));
        for name in ["down", "down", "enter"] {
            ui.key(name).await;
        }
        ui.update(|view, _, _| {
            assert_eq!(view.settings_section, Playback);
            assert_eq!(view.overlay_scroll.offset().y, px(0.));
        });
        ui.key("escape").await;
        ui.key("g").await;
        ui.key(",").await;
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Settings)));
            assert_eq!(view.settings_section, General);
        });

        // Tiling while Location is open must keep its field in the single pane.
        for _ in 0..4 {
            ui.key("tab").await;
        }
        let location = ui.update(|_, window, cx| window.focused(cx).unwrap());
        ui.key("enter").await;
        ui.update(|_, window, _| window.resize(size(px(360.), px(480.))));
        ui.frame().await;
        ui.frame().await;
        ui.key("escape").await;
        ui.update(|_, window, _| {
            assert!(
                location.is_focused(window),
                "Escape must return to Location"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn about_update_toggle_and_banner_stay_idle() -> anyhow::Result<()> {
    use crate::app::SettingsSection::About;
    use crate::updates::{ReleaseInfo, UpdateStatus, Version};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.open_overlay(Overlay::Settings, window, cx);
            view.settings_section = About;
            view.settings_listed = false;
            view.update_status = UpdateStatus::Available(ReleaseInfo {
                version: Version {
                    major: 9,
                    minor: 0,
                    patch: 0,
                },
                url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.0.0".into(),
            });
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(view.library.check_updates);
            view.set_check_updates(false, cx);
            assert!(!view.library.check_updates);
            assert!(view.update_timer.is_none());
            view.overlay = None;
            cx.notify();
        });
        ui.frame().await;
        let renders_before = ui.update(|view, _, _| view.renders);
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(300))
            .await;
        assert_eq!(
            ui.update(|view, _, _| view.renders),
            renders_before,
            "update banner should not schedule idle redraws"
        );
        ui.update(|view, _, cx| {
            view.update_dismissed = Some(Version {
                major: 9,
                minor: 0,
                patch: 0,
            });
            cx.notify();
        });
        ui.frame().await;
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn manual_update_check_reuses_in_flight_automatic_request_and_surfaces_timeout()
-> anyhow::Result<()> {
    use crate::app::SettingsSection::About;
    use crate::updates::{CheckOutcome, UpdateStatus, Version, check_latest_from};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}/releases/latest", listener.local_addr()?);
    let requests = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let server_requests = Arc::clone(&requests);
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        let mut held = Vec::new();
        while !server_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if server_requests.fetch_add(1, Ordering::SeqCst) == 0 {
                        let _ = accepted_tx.send(());
                    }
                    held.push(stream);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_millis(800))
        .build()?;

    let cleanup_stop = Arc::clone(&stop);
    let result = check_cache_window(async move |mut ui| {
        ui.update(|view, window, cx| {
            view.open_overlay(Overlay::Settings, window, cx);
            view.settings_section = About;
            view.settings_listed = false;
            cx.notify();
        });
        ui.frame().await;

        let auto_url = url.clone();
        let auto_client = client.clone();
        ui.update(|view, _, cx| {
            view.check_for_updates_with(
                false,
                move || check_latest_from(&auto_client, &auto_url, Version::current()),
                cx,
            );
        });
        let mut accepted = false;
        for _ in 0..200 {
            if accepted_rx.try_recv().is_ok() {
                accepted = true;
                break;
            }
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        assert!(
            accepted,
            "automatic update check should reach the release endpoint"
        );

        let extra_calls = Arc::new(AtomicUsize::new(0));
        let extra_calls_clone = Arc::clone(&extra_calls);
        ui.update(|view, _, cx| {
            assert!(
                view.update_check_in_flight.is_some(),
                "automatic update check must still be in flight before manual click"
            );
            assert_eq!(view.update_status, UpdateStatus::Idle);
            view.check_for_updates(true, cx);
            assert_eq!(
                view.update_status,
                UpdateStatus::Checking,
                "manual click must show Checking… while reusing an automatic check"
            );
            view.check_for_updates_with(
                true,
                move || {
                    extra_calls_clone.fetch_add(1, Ordering::SeqCst);
                    CheckOutcome::UpToDate
                },
                cx,
            );
        });
        ui.frame().await;

        let mut finished = false;
        for _ in 0..300 {
            if ui.update(|view, _, _| view.update_check_in_flight.is_none()) {
                finished = true;
                break;
            }
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(15))
                .await;
        }
        assert!(
            finished,
            "in-flight update check should time out and finish"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "manual check must reuse the single in-flight request"
        );
        assert_eq!(extra_calls.load(Ordering::SeqCst), 0);
        ui.update(|view, _, _| {
            assert_eq!(
                view.update_status,
                UpdateStatus::Failed("Update check timed out.".into()),
                "timeout from reused automatic check must surface to the user"
            );
        });
        ui.frame().await;
    });

    cleanup_stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
async fn settle(
    ui: &mut super::NativeWindow<'_>,
    mut done: impl FnMut(&crate::app::Music) -> bool,
) {
    for _ in 0..100 {
        if ui.update(|view, _, _| done(view)) {
            return;
        }
        ui.cx
            .background_executor()
            .timer(std::time::Duration::from_millis(10))
            .await;
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn installing_an_update_leaves_an_unchanged_library_alone() -> anyhow::Result<()> {
    use crate::library::{LibraryWriter, Store};
    use crate::updates::{InstallKind, ReleaseInfo, UpdateStatus, Version};

    check_cache_window(async |mut ui| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let saved = r#"{"volume":31,"check_updates":false}"#;
        std::fs::write(&path, saved).unwrap();
        let (store, library) = Store::open(path.clone()).unwrap();
        let version = Version::current();
        let release = ReleaseInfo {
            version,
            url: version.release_url(),
        };
        ui.update(|view, _, cx| {
            view.library = library.clone();
            view.store = Some(LibraryWriter::with_initial(store, library).0);
            view.update_install_kind = InstallKind::LinuxHome;
            view.install_update_with(release.clone(), || Ok(()), cx);
        });
        settle(&mut ui, |view| {
            !matches!(view.update_status, UpdateStatus::Installing(_))
        })
        .await;
        ui.update(|view, _, _| {
            assert_eq!(view.update_status, UpdateStatus::ReadyToRestart(release));
            drop(view.store.take());
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn linux_home_self_update_ui_states_and_fallback() -> anyhow::Result<()> {
    use crate::app::SettingsSection::About;
    use crate::updates::{CheckOutcome, InstallKind, ReleaseInfo, UpdateStatus, Version};
    use anyhow::Context as _;
    use std::time::Duration;

    check_cache_window(async |mut ui| {
        let release = ReleaseInfo {
            version: Version {
                major: 9,
                minor: 1,
                patch: 0,
            },
            url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.1.0".into(),
        };
        ui.update(|view, window, cx| {
            view.update_install_kind = InstallKind::LinuxHome;
            assert!(
                !view.library.auto_install_updates,
                "automatic update installation must default off"
            );
            view.set_auto_install_updates(true, cx);
            assert!(view.library.auto_install_updates);
            view.open_overlay(Overlay::Settings, window, cx);
            view.settings_section = About;
            view.settings_listed = false;
            view.update_status = UpdateStatus::Available(release.clone());
            cx.notify();
        });
        ui.frame().await;

        // 1. ManualRequired fallback keeps the release link and reason visible
        let fallback_release = release.clone();
        ui.update(|view, _, cx| {
            view.install_update_with(
                fallback_release,
                || Err(anyhow::anyhow!("gh is missing")),
                cx,
            );
            assert!(matches!(view.update_status, UpdateStatus::Installing(_)));
        });
        ui.frame().await;
        settle(&mut ui, |view| {
            !matches!(view.update_status, UpdateStatus::Installing(_))
        })
        .await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.update_status,
                UpdateStatus::ManualRequired {
                    release: release.clone(),
                    reason: "gh is missing".into(),
                    retry: false,
                }
            );
            assert_eq!(view.library.installer_required_update, None);
            assert_eq!(view.library.failed_update.take(), Some(release.version));
        });
        ui.frame().await;

        // A dropped connection leaves the update there to try again
        let interrupted = release.clone();
        ui.update(|view, _, cx| {
            view.install_update_with(
                interrupted,
                || {
                    reqwest::blocking::get("http://127.0.0.1:0").context("Download failed")?;
                    Ok(())
                },
                cx,
            );
            // A scheduled check can come due during a manual install.
            view.check_for_updates_with(false, || CheckOutcome::UpToDate, cx);
            assert!(view.update_check_in_flight.is_none());
            assert!(view.update_timer.is_none());
        });
        settle(&mut ui, |view| {
            !matches!(view.update_status, UpdateStatus::Installing(_))
        })
        .await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.update_status,
                UpdateStatus::ManualRequired {
                    release: release.clone(),
                    reason: "Download failed".into(),
                    retry: true,
                }
            );
            assert_eq!(view.library.failed_update, None);
            assert!(
                view.update_timer.is_some(),
                "The updater must keep checking"
            );
            assert_eq!(
                crate::updates::next_delay(view.update_failures, None),
                Duration::from_secs(15 * 60)
            );
        });

        // So does GitHub's limit on requests, which it reports as 403
        let github = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", github.local_addr().unwrap());
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = github.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]).unwrap();
            stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let limited = release.clone();
        ui.update(|view, _, cx| {
            view.install_update_with(
                limited,
                move || {
                    reqwest::blocking::get(url)?
                        .error_for_status()
                        .context("GitHub returned HTTP 403")?;
                    Ok(())
                },
                cx,
            );
        });
        settle(&mut ui, |view| {
            !matches!(view.update_status, UpdateStatus::Installing(_))
        })
        .await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.update_status,
                UpdateStatus::ManualRequired {
                    release: release.clone(),
                    reason: "GitHub returned HTTP 403".into(),
                    retry: true,
                }
            );
            assert_eq!(view.library.failed_update, None);
            assert_eq!(
                crate::updates::next_delay(view.update_failures, None),
                Duration::from_secs(30 * 60)
            );
        });

        // 1b. A release whose copy never replaced the app is remembered: a later check of it,
        // including after a restart, offers Open release, not Install
        let unfinished = ui.update(|view, _, _| {
            view.show_unfinished_update(release.version);
            assert_eq!(
                view.library.installer_required_update,
                Some(release.version)
            );
            view.update_status.clone()
        });

        let check = async |ui: &mut super::NativeWindow<'_>, found: &ReleaseInfo| {
            let found = found.clone();
            ui.update(|view, _, cx| {
                view.check_for_updates_with(false, move || CheckOutcome::Available(found), cx);
            });
            settle(ui, |view| view.update_check_in_flight.is_none()).await;
            ui.update(|view, _, _| view.update_status.clone())
        };
        assert_eq!(
            check(&mut ui, &release).await,
            unfinished,
            "a recheck keeps the detailed reason"
        );
        ui.update(|view, _, _| view.update_status = UpdateStatus::Idle);
        assert_eq!(
            check(&mut ui, &release).await,
            unfinished,
            "a restart must not offer Install for a release that couldn't replace the app"
        );

        let newer = ReleaseInfo {
            version: Version {
                major: 9,
                minor: 2,
                patch: 0,
            },
            url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.2.0".into(),
        };
        assert_eq!(check(&mut ui, &newer).await, UpdateStatus::Available(newer));

        // 2. Successful install transitions to ReadyToRestart without quitting or scheduling idle redraws
        let ok_release = release.clone();
        ui.update(|view, _, cx| {
            view.install_update_with(ok_release, || Ok(()), cx);
            view.set_check_updates(false, cx);
        });
        settle(&mut ui, |view| {
            !matches!(view.update_status, UpdateStatus::Installing(_))
        })
        .await;
        ui.update(|view, _, cx| {
            assert_eq!(view.update_status, UpdateStatus::ReadyToRestart(release));
            assert_eq!(view.library.installer_required_update, None);
            assert!(view.update_timer.is_none(), "Automatic checks stayed off");
            view.overlay = None;
            cx.notify();
        });
        ui.frame().await;

        let renders_before = ui.update(|view, _, _| view.renders);
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(300))
            .await;
        assert_eq!(
            ui.update(|view, _, _| view.renders),
            renders_before,
            "ready-to-restart banner must not schedule idle redraws"
        );
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn home_update_banner_keeps_its_place_while_installing() -> anyhow::Result<()> {
    use crate::updates::{InstallKind, ReleaseInfo, UpdateStatus, Version};
    use std::{sync::mpsc, time::Duration};

    check_cache_window(async |mut ui| {
        let release = ReleaseInfo {
            version: Version {
                major: 9,
                minor: 2,
                patch: 0,
            },
            url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.2.0".into(),
        };
        ui.update(|view, _, cx| {
            view.update_install_kind = InstallKind::LinuxHome;
            view.update_status = UpdateStatus::Available(release.clone());
            cx.notify();
        });
        ui.frame().await;
        let page_top = |view: &crate::app::Music| view.detail_list.state.viewport_bounds().top();
        let available_top = ui.update(|view, _, _| page_top(view));

        let (finish, finished) = mpsc::channel::<()>();
        let install_release = release.clone();
        ui.update(|view, _, cx| {
            view.install_update_with(
                install_release,
                move || {
                    let _ = finished.recv();
                    Ok(())
                },
                cx,
            );
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.update_status, UpdateStatus::Installing(_)));
            assert_eq!(
                page_top(view),
                available_top,
                "the banner must keep its place while the update installs"
            );
        });
        let renders_before = ui.update(|view, _, _| view.renders);
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(300))
            .await;
        assert_eq!(
            ui.update(|view, _, _| view.renders),
            renders_before,
            "the installing banner must not schedule idle redraws"
        );

        finish.send(()).unwrap();
        for _ in 0..100 {
            if ui.update(|view, _, _| matches!(view.update_status, UpdateStatus::ReadyToRestart(_)))
            {
                break;
            }
            ui.cx
                .background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(view.update_status, UpdateStatus::ReadyToRestart(release));
            assert_eq!(page_top(view), available_top);
        });
    })
}

/// Tab onto an About control past the fold scrolls the section to show it, as a browser does,
/// with its whole focus ring, and the wheel still scrolls away from it afterwards.
#[test]
#[ignore = "requires X11 pixel capture and isolated guest data"]
fn tab_brings_each_about_control_into_view() -> anyhow::Result<()> {
    use crate::app::SettingsSection::About;
    use crate::updates::{InstallKind, ReleaseInfo, UpdateStatus, Version};
    use gpui::{ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, px, size};

    check_cache_window(async |mut ui| {
        let release = ReleaseInfo {
            version: Version {
                major: 9,
                minor: 1,
                patch: 0,
            },
            url: "https://github.com/AksharP5/yt-music-gpui/releases/tag/v9.1.0".into(),
        };
        let failed = UpdateStatus::ManualRequired {
            release: release.clone(),
            reason: "Install manifest path mismatch for LICENSE, or XDG_DATA_HOME changed \
                     since installation"
                .into(),
            retry: false,
        };
        for (width, height, status) in [
            (360., 480., UpdateStatus::Available(release.clone())),
            (850., 680., failed),
        ] {
            ui.update(|view, window, cx| {
                window.resize(size(px(width), px(height)));
                view.update_install_kind = InstallKind::LinuxHome;
                view.open_overlay(Overlay::Settings, window, cx);
                view.settings_section = About;
                view.settings_listed = false;
                view.update_status = status;
                cx.notify();
            });
            ui.frame().await;
            // Rows: version, Updates, two toggles, Project website, Terms of Service, Privacy
            // Policy.
            let row = |view: &crate::app::Music, row: usize| {
                let scroll = &view.overlay_scroll;
                (
                    scroll.bounds_for_item(row).unwrap() + scroll.offset(),
                    scroll.bounds(),
                )
            };
            ui.update(|view, _, _| {
                let (website, shown) = row(view, 4);
                assert!(
                    website.bottom() > shown.bottom(),
                    "Project website must start below the fold at {width}"
                );
            });
            let mut reached = [false; 6];
            for _ in 0..12 {
                ui.key("tab").await;
                ui.frame().await;
                ui.update(|view, window, _| {
                    let Some(control) = view
                        .about_controls
                        .iter()
                        .position(|handle| handle.is_focused(window))
                    else {
                        return;
                    };
                    reached[control] = true;
                    // The ring reaches 2px outside its control.
                    let (focused, shown) = row(view, control + 1);
                    let ring = focused.dilate(px(2.));
                    assert!(
                        ring.top() >= shown.top() - px(0.5)
                            && ring.bottom() <= shown.bottom() + px(0.5),
                        "control {control} or its ring out of view at {width}: {ring:?} in {shown:?}"
                    );
                    if control != 3 {
                        return;
                    }
                    // Project website is its whole row, so its ring's blue band runs along
                    // the row's top and bottom edges.
                    let image = super::render::capture(window, &format!("about-website-{width}"));
                    let scale = window.scale_factor();
                    let device = |n: gpui::Pixels| (f32::from(n) * scale).round() as i64;
                    let (left, right) = (device(focused.left()) + 4, device(focused.right()) - 4);
                    let blue = |x: i64, y: i64| {
                        let [r, g, b, _] = image.get_pixel(x as u32, y as u32).0;
                        r.abs_diff(0x3e) < 40 && g.abs_diff(0xa6) < 40 && b > 215
                    };
                    let edge = |y: gpui::Pixels| {
                        (device(y) - 2..=device(y) + 2).any(|y| {
                            y >= 0
                                && y < i64::from(image.height())
                                && (left..right).filter(|&x| blue(x, y)).count() as i64 * 10
                                    >= (right - left) * 9
                        })
                    };
                    assert!(
                        edge(focused.top()) && edge(focused.bottom()),
                        "Project website's ring must show its top and bottom edges at {width}"
                    );
                });
            }
            assert_eq!(reached, [true; 6], "Tab must reach every About control");
            for _ in 0..8 {
                ui.key("shift-tab").await;
                ui.frame().await;
                if ui.update(|view, window, _| view.about_controls[0].is_focused(window)) {
                    break;
                }
            }
            let (offset, center) = ui.update(|view, window, _| {
                assert!(view.about_controls[0].is_focused(window));
                let (action, shown) = row(view, 1);
                assert!(
                    action.top() >= shown.top() - px(0.5) && action.bottom() <= shown.bottom(),
                    "Shift+Tab must bring the update action back into view at {width}"
                );
                (view.overlay_scroll.offset().y, shown.center())
            });
            let wheel = if offset < px(0.) { 80. } else { -80. };
            ui.dispatch([PlatformInput::Scroll(ScrollEvent {
                position: center,
                delta: ScrollDelta::Pixels(point(px(0.), px(wheel))),
                modifiers: Default::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            })]);
            ui.frame().await;
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_ne!(
                    view.overlay_scroll.offset().y,
                    offset,
                    "the wheel must still scroll the section at {width}"
                );
            });
        }
    })
}

mod focus_return {
    use super::super::navigation::{check_cache_window, reply};
    use super::super::render::{key, wait_for_presented_frame};
    use crate::app::{Music, Overlay, Route, Search, SettingsSection, sync::tests::page};
    use crate::catalog::{
        BrowseChoice, BrowseLink, Chapter, EpisodeContext, Item, Shelf, ShelfLayout,
    };
    use crate::search::{SearchFilter, SearchScope};
    use gpui::{
        AppContext, AsyncApp, Context, FocusHandle, Focusable, Pixels, Point, Window, WindowHandle,
        point, px, size,
    };

    enum Input {
        Keys(&'static [&'static str]),
        Click(fn(&Music, &Window) -> Point<Pixels>),
        Call(fn(&mut Music, &mut Window, &mut Context<Music>)),
    }

    enum Back {
        Opener,
        /// The opener is gone, so focus falls back to the page.
        Page,
    }

    struct Row {
        name: &'static str,
        prepare: fn(&mut Music, &mut Window, &mut Context<Music>),
        tabs: usize,
        open: Input,
        opened: fn(&Music) -> bool,
        close: &'static [Input],
        back: Back,
    }

    /// Returns where a click put focus on mouse down, which makes the clicked control the opener.
    async fn send(
        input: &Input,
        window: WindowHandle<Music>,
        cx: &mut AsyncApp,
    ) -> Option<FocusHandle> {
        match input {
            Input::Keys(keys) => {
                for name in *keys {
                    key(window, cx, name).await;
                }
                None
            }
            Input::Call(call) => {
                window.update(cx, call).unwrap();
                wait_for_presented_frame(window, cx).await;
                None
            }
            Input::Click(at) => {
                let position = window
                    .update(cx, |view, window, _| at(view, window))
                    .unwrap();
                // The handle form leaves Music free for the handlers the event reaches.
                let [down, up] = super::super::left_click(position);
                let focused = cx
                    .update_window(window.into(), |_, window, cx| {
                        window.dispatch_event(down, cx);
                        window.focused(cx)
                    })
                    .unwrap();
                cx.update_window(window.into(), |_, window, cx| {
                    window.dispatch_event(up, cx);
                })
                .unwrap();
                wait_for_presented_frame(window, cx).await;
                focused
            }
        }
    }

    /// One episode with a chapter on an editable playlist, so its header offers every dialog.
    fn collection(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        let mut track = page(1, false).tracks()[0].clone();
        track.details.episode = Some(Box::new(EpisodeContext {
            chapters: vec![Chapter {
                title: "Opening chapter".into(),
                start_seconds: 0,
            }],
            ..Default::default()
        }));
        // The default compact guide keeps the header tab order short.
        view.sidebar_collapsed = false;
        view.sidebar_playlists.clear();
        view.route = Route::Browse(BrowseLink::new("VLdialog", "Dialog playlist"));
        view.page = page(0, false);
        view.page.title = "Dialog playlist".into();
        view.page.description = "Read the complete playlist description".into();
        view.page.editable = true;
        view.page.privacy = Some("PRIVATE".into());
        view.page.shelves = vec![Shelf {
            rows_per_column: None,
            strapline: String::new(),
            link: None,
            title: String::new(),
            thumbnail: None,
            items: vec![Item::from(track)],
            layout: ShelfLayout::Songs,
            more: None,
        }];
        view.page.header = crate::catalog::parse_page(
            &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Dialog playlist"}}},"contents":[]}),
            "Dialog playlist",
        )
        .unwrap()
        .header;
        view.rebuild_rows();
        window.resize(size(px(850.), px(560.)));
        window.focus(&view.focus, cx);
    }

    fn countries(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        view.sidebar_collapsed = false;
        view.sidebar_playlists.clear();
        view.route = Route::Browse(BrowseLink::new("FEmusic_charts", "Charts"));
        view.page = page(1, false);
        view.page.title = "Charts".into();
        view.rebuild_rows();
        window.resize(size(px(850.), px(560.)));
        window.focus(&view.focus, cx);
        view.page.countries = (0..4)
            .map(|index| BrowseChoice {
                label: format!("Country {index}"),
                selected: index == 0,
                target: BrowseLink::new(format!("country-{index}"), format!("Country {index}")),
            })
            .collect();
    }

    fn songs(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        window.resize(size(px(1280.), px(800.)));
        view.sidebar_collapsed = false;
        view.route = Route::Browse(BrowseLink::new("VLfocus", "Songs"));
        view.page = page(2, false);
        view.library
            .queue
            .replace(vec![view.page.tracks()[0].clone()], 0);
        view.library.autoplay = false;
        view.rebuild_rows();
        window.focus(&view.search.focus_handle(cx), cx);
    }

    fn sidebar_row(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        songs(view, window, cx);
        view.sidebar_playlists = vec![
            serde_json::from_value(serde_json::json!({
                "id": "VLkeyboard",
                "title": "Keyboard playlist",
                "subtitle": "Playlist"
            }))
            .unwrap(),
        ];
        window.focus(&view.sidebar_focus.handle(0, cx), cx);
    }

    fn featured(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        songs(view, window, cx);
        view.route = Route::Search(Search {
            query: "Song".into(),
            filter: SearchFilter::All,
            scope: SearchScope::Catalog,
            params: None,
        });
        view.page.shelves[0].layout = ShelfLayout::Featured;
        view.rebuild_rows();
        window.focus(&view.focus, cx);
    }

    fn featured_save(view: &Music, window: &Window) -> Point<Pixels> {
        let bounds = view.detail_list.state.bounds_for_item(1).unwrap();
        let layout = view.page_layout(window);
        let inset = (bounds.size.width - px(layout.search_width())) / 2.;
        let save_center = if layout.tier < crate::app::pages::Tier::Wide {
            139.
        } else {
            173.
        };
        point(
            bounds.left() + inset + px(326.),
            bounds.top() + px(save_center),
        )
    }

    fn arriving_page(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        songs(view, window, cx);
        view.navigate(Route::Browse(BrowseLink::new("VLarriving", "Arriving")), cx);
    }

    fn open_menu(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        view.open_item_menu(1, window, cx);
    }

    fn open_account(view: &mut Music, window: &mut Window, cx: &mut Context<Music>) {
        view.open_overlay(Overlay::Account, window, cx);
    }

    const ESCAPE: &[Input] = &[Input::Keys(&["escape"])];
    const BACKDROP: &[Input] = &[Input::Click(|_, _| point(px(8.), px(8.)))];

    /// Every kind of overlay, opened from the real control where one is reachable and closed
    /// by Escape, a click outside, an action or code, must hand focus back to its opener.
    #[test]
    #[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
    fn overlays_return_focus_to_their_opener() -> anyhow::Result<()> {
        let rows = [
            Row {
                name: "Help, Escape",
                prepare: sidebar_row,
                tabs: 0,
                open: Input::Keys(&["?"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Help)),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Description, Escape",
                prepare: collection,
                tabs: 10,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Description { .. })),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Chapters, click outside",
                prepare: collection,
                tabs: 13,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Chapters(_))),
                close: BACKDROP,
                back: Back::Opener,
            },
            Row {
                name: "Playlist menu, Escape",
                prepare: collection,
                tabs: 12,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Collection(_))),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Playlist menu, Tab",
                prepare: collection,
                tabs: 12,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Collection(_))),
                close: &[Input::Keys(&["tab"])],
                back: Back::Opener,
            },
            Row {
                name: "Playlist menu, Shift+Tab",
                prepare: collection,
                tabs: 12,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Collection(_))),
                close: &[Input::Keys(&["shift-tab"])],
                back: Back::Opener,
            },
            Row {
                name: "Edit playlist form, Escape",
                prepare: collection,
                tabs: 14,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::PlaylistForm { .. })),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Delete playlist, Cancel",
                prepare: collection,
                tabs: 15,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::DeletePlaylist { .. })),
                close: &[Input::Keys(&["tab", "enter"])],
                back: Back::Opener,
            },
            Row {
                name: "Country picker, Escape",
                prepare: countries,
                tabs: 10,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::CountryPicker(_))),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Song menu, Add to queue",
                prepare: songs,
                tabs: 0,
                open: Input::Call(open_menu),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                close: &[Input::Keys(&["home", "down", "down", "enter"])],
                back: Back::Opener,
            },
            Row {
                name: "Song menu, Chapters, Escape",
                prepare: collection,
                tabs: 0,
                open: Input::Call(|view, window, cx| view.open_item_menu(0, window, cx)),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                close: &[Input::Keys(&["home", "down", "enter", "escape"])],
                back: Back::Opener,
            },
            Row {
                name: "Song menu, closed by a page arriving",
                prepare: arriving_page,
                tabs: 1,
                open: Input::Call(|view, window, cx| {
                    // Opened with a click, which ends keyboard use, so the arriving page
                    // leaves focus where the menu returns it.
                    view.keyboard_in_use = false;
                    view.open_track_menu(page(1, false).tracks()[0].clone(), None, window, cx)
                }),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                close: &[Input::Call(|view, _, cx| {
                    reply(view, page(2, false), cx);
                })],
                back: Back::Opener,
            },
            Row {
                name: "Account menu, click outside",
                prepare: songs,
                tabs: 0,
                open: Input::Call(open_account),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Account)),
                close: BACKDROP,
                back: Back::Opener,
            },
            Row {
                name: "Account menu, Settings, Escape",
                prepare: songs,
                tabs: 0,
                open: Input::Call(open_account),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Account)),
                close: &[Input::Keys(&[
                    "down", "down", "down", "down", "enter", "escape",
                ])],
                back: Back::Opener,
            },
            Row {
                name: "Setting choices, Escape",
                prepare: |view, window, cx| {
                    songs(view, window, cx);
                    view.open_overlay(Overlay::Settings, window, cx);
                    view.settings_section = SettingsSection::Playback;
                },
                tabs: 3,
                open: Input::Keys(&["enter"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::SettingChoices(..))),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Save to playlist, New playlist, Escape",
                prepare: songs,
                tabs: 0,
                open: Input::Call(|view, window, cx| {
                    view.playlist_picker(vec![view.page.tracks()[0].clone()], window, cx)
                }),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::PlaylistPicker { .. })),
                close: &[Input::Keys(&["shift-tab", "enter", "escape"])],
                back: Back::Opener,
            },
            Row {
                name: "Featured Save click, Escape",
                prepare: featured,
                tabs: 0,
                open: Input::Click(featured_save),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::PlaylistPicker { .. })),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Player bar More click, Escape",
                prepare: songs,
                tabs: 0,
                // The playing song's More button sits 16px past its rating buttons.
                open: Input::Click(|view, _| {
                    let ratings = view.rating_bounds.get();
                    point(ratings.right() + px(34.), ratings.center().y)
                }),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Track { .. })),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Sidebar New playlist click, Escape",
                prepare: |view, window, cx| {
                    songs(view, window, cx);
                    window.focus(&view.focus, cx);
                },
                tabs: 0,
                // The wide guide's New playlist button follows its three navigation rows.
                open: Input::Click(|_, _| point(px(120.), px(283.))),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::PlaylistForm { .. })),
                close: ESCAPE,
                back: Back::Opener,
            },
            Row {
                name: "Help after its opener is removed, Escape",
                prepare: sidebar_row,
                tabs: 0,
                open: Input::Keys(&["?"]),
                opened: |view| matches!(view.overlay_kind(), Some(Overlay::Help)),
                close: &[
                    Input::Call(|view, _, cx| {
                        view.sidebar_playlists.clear();
                        cx.notify();
                    }),
                    Input::Keys(&["escape"]),
                ],
                back: Back::Page,
            },
        ];
        check_cache_window(async move |mut ui| {
            let window = ui.window;
            let mut failures = Vec::new();
            for row in &rows {
                ui.update(|view, window, cx| {
                    view.close_overlay(window, cx);
                    (row.prepare)(view, window, cx);
                    cx.notify();
                });
                ui.frame().await;
                for _ in 0..row.tabs {
                    ui.key("tab").await;
                }
                let focused = ui.update(|_, window, cx| window.focused(cx));
                let opener = send(&row.open, window, ui.cx).await.or(focused);
                let opened = ui.update(|view, _, _| {
                    (row.opened)(view)
                        .then_some(())
                        .ok_or_else(|| view.overlay_kind().map(std::mem::discriminant))
                });
                if let Err(overlay) = opened {
                    failures.push(format!("{}: did not open; open: {overlay:?}", row.name));
                    continue;
                }
                for input in row.close {
                    send(input, window, ui.cx).await;
                }
                let returned = ui.update(|view, window, _| {
                    assert!(!(row.opened)(view), "{}: did not close", row.name);
                    match row.back {
                        Back::Opener => opener.as_ref().is_some_and(|o| o.is_focused(window)),
                        Back::Page => view.focus.is_focused(window),
                    }
                });
                println!("FOCUS_RETURN {}: {returned}", row.name);
                if !returned {
                    failures.push(format!("{}: focus did not return", row.name));
                }
            }
            assert!(failures.is_empty(), "{failures:#?}");
        })
    }

    #[test]
    #[ignore = "requires an isolated native window"]
    fn guest_search_save_anchors_the_prompt_for_mouse_and_keyboard() -> anyhow::Result<()> {
        check_cache_window(async |mut ui| {
            ui.update(|view, window, cx| {
                featured(view, window, cx);
                view.account = None;
                cx.notify();
            });
            ui.frame().await;

            let opener = send(&Input::Click(featured_save), ui.window, ui.cx)
                .await
                .unwrap();
            let button = ui.update(|view, window, _| {
                assert!(matches!(
                    view.overlay_kind(),
                    Some(Overlay::SignInPrompt(_))
                ));
                let button = view
                    .overlay
                    .as_ref()
                    .and_then(crate::app::OpenOverlay::button_bounds)
                    .unwrap();
                assert!(button.contains(&featured_save(view, window)));
                button
            });
            ui.key("escape").await;
            ui.update(|_, window, _| assert!(opener.is_focused(window)));

            ui.hover(point(px(1120.), px(52.))).await;
            ui.key("enter").await;
            ui.update(|view, _, _| {
                assert!(matches!(
                    view.overlay_kind(),
                    Some(Overlay::SignInPrompt(_))
                ));
                assert_eq!(
                    view.overlay
                        .as_ref()
                        .and_then(crate::app::OpenOverlay::button_bounds),
                    Some(button)
                );
            });
        })
    }

    /// As on the web, Tab moves on from a sign-in prompt into the page and leaves the prompt
    /// open, and Escape then closes it, back on the control that opened it.
    #[test]
    #[ignore = "requires an isolated native window"]
    fn tab_moves_on_from_a_sign_in_prompt_and_leaves_it_open() -> anyhow::Result<()> {
        use crate::app::dialogs::SignInPrompt;

        check_cache_window(async |mut ui| {
            for keys in [&["tab", "tab"][..], &["shift-tab"]] {
                ui.update(|view, window, cx| {
                    view.close_overlay(window, cx);
                    songs(view, window, cx);
                    view.account = None;
                    cx.notify();
                });
                ui.frame().await;
                ui.key("tab").await;
                let opener = ui.update(|view, window, cx| {
                    let opener = window.focused(cx).unwrap();
                    view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
                    opener
                });
                ui.frame().await;
                for key in keys {
                    ui.key(key).await;
                }
                ui.update(|view, window, cx| {
                    assert!(
                        matches!(view.overlay_kind(), Some(Overlay::SignInPrompt(_))),
                        "{keys:?} leaves the prompt open"
                    );
                    assert!(
                        window.focused(cx).is_some()
                            && !view.overlay_focus.contains_focused(window, cx),
                        "{keys:?} moves focus on into the page"
                    );
                });
                ui.key("escape").await;
                ui.update(|view, window, _| {
                    assert!(view.overlay.is_none(), "Escape closes the prompt");
                    assert!(opener.is_focused(window), "Escape returns to the opener");
                });
            }
        })
    }

    /// Left open, the prompt would hang over the next page or the search field and keep the
    /// mouse wheel from scrolling it.
    #[test]
    #[ignore = "requires an isolated native window"]
    fn going_to_another_page_or_search_closes_a_sign_in_prompt_tab_has_left() -> anyhow::Result<()>
    {
        use crate::app::dialogs::SignInPrompt;

        check_cache_window(async |mut ui| {
            for (keys, searches) in [
                (&["g", "e"][..], false),
                (&["alt-left"], false),
                (&["/"], true),
            ] {
                ui.update(|view, window, cx| {
                    view.navigate(Route::Home, cx);
                    reply(view, page(1, false), cx);
                    songs(view, window, cx);
                    view.account = None;
                    cx.notify();
                });
                ui.frame().await;
                ui.key("tab").await;
                let songs = ui.update(|view, window, cx| {
                    view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
                    view.route.clone()
                });
                ui.frame().await;
                for key in ["tab", "tab"].iter().chain(keys) {
                    ui.key(key).await;
                }
                ui.frame().await;
                ui.update(|view, window, cx| {
                    assert!(view.overlay.is_none(), "{keys:?} closes the prompt");
                    assert_eq!(view.route == songs, searches, "{keys:?} changes the page");
                    assert_eq!(
                        view.search.focus_handle(cx).is_focused(window),
                        searches,
                        "{keys:?} opens search"
                    );
                });
            }

            ui.update(|view, window, cx| {
                super::super::isolate_playback(view);
                view.library.queue.replace(page(1, false).tracks(), 0);
                window.focus(&view.focus, cx);
                cx.notify();
            });
            ui.frame().await;
            for opened in [true, false] {
                ui.update(|view, window, cx| {
                    view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
                });
                ui.frame().await;
                for key in ["tab", "tab", "q"] {
                    ui.key(key).await;
                }
                ui.frame().await;
                ui.update(|view, _, _| {
                    assert_eq!(view.player_open, opened);
                    assert!(view.overlay.is_none(), "q closes the prompt");
                });
            }
        })
    }

    /// GPUI turns Space on a focused control into a click. On the web Space only plays or
    /// pauses: after clicking Previous, or with Previous reached by Tab, it must not go back
    /// another song, and focus stays on Previous.
    #[test]
    #[ignore = "requires an isolated native window; records player commands without loading media"]
    fn space_on_a_focused_previous_pauses_instead_of_going_back_again() -> anyhow::Result<()> {
        use crate::app::Playback;
        use crate::player::record_play_requests;

        check_cache_window(async |mut ui| {
            let window = ui.window;
            let requests = ui.update(|view, window, cx| {
                songs(view, window, cx);
                super::super::isolate_playback(view);
                view.account = None;
                view.account_operation = None;
                view.library.queue.replace(page(3, false).tracks(), 2);
                view.active_id = Some(1);
                view.playback = Playback::Loaded {
                    paused: false,
                    buffering: false,
                };
                view.position = 0.;
                let (player, requests) = record_play_requests();
                view.player = Some(player);
                window.focus(&view.focus, cx);
                cx.notify();
                requests
            });
            ui.frame().await;
            let previous =
                ui.update(|_, window, _| point(px(26.), window.viewport_size().height - px(36.)));
            for event in super::super::left_click(previous) {
                ui.cx
                    .update_window(window.into(), |_, window, cx| {
                        window.dispatch_event(event, cx);
                    })
                    .unwrap();
            }
            ui.frame().await;
            let previous_focus = ui.update(|view, window, cx| {
                assert_eq!(
                    view.library.queue.index,
                    Some(1),
                    "the click goes back a song"
                );
                assert_eq!(requests().len(), 1);
                assert!(!view.playback.is_paused());
                let focused = window.focused(cx).unwrap();
                assert_ne!(focused, view.focus, "the click focuses Previous");
                focused
            });

            ui.key("space").await;
            ui.update(|view, window, cx| {
                assert_eq!(
                    view.library.queue.index,
                    Some(1),
                    "Space must not press Previous again"
                );
                assert!(requests().is_empty());
                assert!(view.playback.is_paused(), "Space pauses");
                assert_eq!(window.focused(cx), Some(previous_focus.clone()));
            });

            ui.key("shift-tab").await;
            ui.key("tab").await;
            ui.update(|_, window, cx| {
                assert_eq!(window.focused(cx), Some(previous_focus.clone()));
            });
            ui.key("space").await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.library.queue.index,
                    Some(1),
                    "Space doesn't press Previous reached by keyboard either"
                );
                assert!(!view.playback.is_paused(), "Space plays");
            });

            // The web takes Shift+Enter as Enter.
            ui.key("shift-enter").await;
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.library.queue.index,
                    Some(0),
                    "Shift+Enter presses Previous"
                );
            });
        })
    }
}

/// As on the web, an Up next row's Tab stop is the play button on its thumbnail rather
/// than the whole row, and Enter there still plays the row.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn enter_on_an_up_next_play_button_plays_its_row() -> anyhow::Result<()> {
    use crate::app::{Playback, player_page::PlayerTab, sync::tests::page};
    use crate::player::record_play_requests;

    check_cache_window(async |mut ui| {
        let requests = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            view.library.queue.replace(page(3, false).tracks(), 0);
            view.player_open = true;
            view.select_player_tab(PlayerTab::UpNext, cx);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            cx.notify();
            requests
        });
        ui.frame().await;
        // Each queued row has two stops, its play button and then its menu.
        ui.update(|view, window, cx| view.queue_focus.focus(2, window, cx));
        ui.frame().await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert_eq!(view.library.queue.index, Some(1));
            assert_eq!(requests().len(), 1, "Enter plays the focused row");
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn volume_shortcuts_change_the_level_by_ten_points() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.library.volume = 50.;
            music.library.muted = true;
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        for (shortcut, expected) in [("=", 60.), ("-", 50.)] {
            ui.key(shortcut).await;
            ui.update(|music, _, _| {
                assert_eq!(music.library.effective_volume(), expected);
            });
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn quitting_during_a_volume_drag_keeps_the_last_level() -> anyhow::Result<()> {
    use crate::library::{LibraryWriter, Store};

    check_cache_window(async |mut ui| {
        ui.update(|music, _, cx| {
            let track = music.page.tracks()[0].clone();
            music.library.queue.replace([track], 0);
            music.library.volume = 10.;
            let (mut store, _) = Store::load().unwrap();
            store.save(&music.library).unwrap();
            music.store = Some(LibraryWriter::with_initial(store, music.library.clone()).0);
            cx.notify();
        });
        ui.frame().await;
        let slider = ui.update(|music, _, _| music.volume_bounds.get());
        assert!(slider.size.width > gpui::px(0.));
        ui.hover(slider.center()).await;
        ui.press(slider.center()).await;
        ui.update(|music, _, _| {
            assert_eq!(music.library.effective_volume(), 50.);
            drop(music.store.take());
            let (_, saved) = Store::load().unwrap();
            assert_eq!(saved.effective_volume(), 50.);
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn mute_preserves_the_chosen_volume_and_slider_changes_unmute() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        let (player, commands) = crate::player::record_mpv_commands();
        let expect_volume = |percent: f64| {
            let volume = crate::player::mpv_volume(percent);
            assert_eq!(
                commands(),
                [serde_json::json!(["set_property", "volume", volume])]
            );
        };
        ui.update(|music, window, cx| {
            music.player = Some(player);
            let track = music.page.tracks()[0].clone();
            music.library.queue.replace(vec![track], 0);
            music.set_volume(25., cx);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        expect_volume(25.);
        let slider = ui.update(|music, _, _| {
            let bounds = music.volume_bounds.get();
            assert!(bounds.size.width > gpui::px(0.));
            point(bounds.left() + bounds.size.width * 0.25, bounds.center().y)
        });
        let hover_slider = async |cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: slider,
                        ..Default::default()
                    }),
                    cx,
                );
            })
            .unwrap();
            wait_for_presented_frame(window, cx).await;
        };
        hover_slider(ui.cx).await;
        super::render::capture_frame(window, ui.cx, "volume-before-mute");

        ui.key("m").await;
        ui.update(|music, window, _| {
            assert_eq!(music.library.volume, 25.);
            assert!(music.library.muted);
            assert_eq!(music.library.effective_volume(), 0.);
            expect_volume(0.);
            super::render::capture(window, "volume-muted");
        });
        ui.key("m").await;
        ui.update(|music, _, _| {
            assert_eq!(music.library.volume, 25.);
            assert!(!music.library.muted);
            assert_eq!(music.library.effective_volume(), 25.);
            expect_volume(25.);
        });

        ui.key("m").await;
        expect_volume(0.);
        assert!(
            window
                .update(ui.cx, |music, _, _| music.library.muted)
                .unwrap()
        );
        hover_slider(ui.cx).await;
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                for event in super::left_click(slider) {
                    window.dispatch_event(event, cx);
                }
            })
            .unwrap();
        ui.frame().await;
        ui.update(|music, window, cx| {
            assert_eq!(music.library.volume, 25.);
            assert!(
                !music.library.muted,
                "Clicking the same slider value must unmute"
            );
            expect_volume(25.);
            music.toggle_mute(cx);
            expect_volume(0.);
            music.desktop_event(media_controls::Event::Volume(25.), cx);
            assert!(!music.library.muted, "Desktop volume must also unmute");
            assert_eq!(music.library.effective_volume(), 25.);
            expect_volume(25.);
            super::render::capture(window, "volume-unmuted");
            music.set_volume(0., cx);
            expect_volume(0.);
            window.focus(&music.focus, cx);
        });
        ui.key("m").await;
        ui.update(|music, _, _| {
            assert!(!music.library.muted);
            assert_eq!(music.library.effective_volume(), 20.);
            expect_volume(20.);
        });
        super::render::capture_frame(window, ui.cx, "volume-unmuted-from-zero");

        // As on the web, every wheel event over the slider steps by 10, whatever
        // its size, and a muted slider steps from the volume it would unmute to.
        ui.key("m").await;
        expect_volume(0.);
        hover_slider(ui.cx).await;
        for (delta, volume) in [(4., 30.), (-400., 20.)] {
            ui.dispatch([PlatformInput::Scroll(gpui::ScrollEvent {
                position: slider,
                delta: gpui::ScrollDelta::Pixels(point(gpui::px(0.), gpui::px(delta))),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            })]);
            ui.frame().await;
            ui.update(|music, _, _| {
                assert!(!music.library.muted);
                assert_eq!(music.library.volume, volume);
            });
            expect_volume(volume);
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn expanded_seek_takes_slider_keys_in_a_narrow_window() -> anyhow::Result<()> {
    use gpui::{px, size};
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            let mut tracks = crate::app::sync::tests::page(1, false).tracks();
            tracks[0].duration = Some(200);
            view.library.queue.replace(tracks, 0);
            window.resize(size(px(500.), px(700.)));
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("q").await;
        let seek = ui.update(|view, _, _| view.seek_bounds.get().center());
        ui.dispatch(super::left_click(seek));
        ui.frame().await;
        ui.key("right").await;
        ui.update(|view, _, _| assert_eq!(view.playback_position(), 101.));
        ui.key("tab").await;
        ui.key("shift-tab").await;
        ui.key("home").await;
        ui.update(|view, _, _| assert_eq!(view.playback_position(), 0.));
    })
}

/// Until the song's length is known, End has no end to jump to and leaves the song playing.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn end_on_the_seek_bar_waits_for_the_songs_length() -> anyhow::Result<()> {
    use crate::app::{Playback, sync::tests::page};

    check_cache_window(async |mut ui| {
        let (player, commands) = crate::player::record_mpv_commands();
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let mut tracks = page(1, false).tracks();
            tracks[0].duration = None;
            view.library.queue.replace(tracks, 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.position = 30.;
            view.player = Some(player);
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let seek = ui.update(|view, _, _| {
            assert_eq!(view.transport().duration, 0.);
            let bounds = view.seek_bounds.get();
            point(bounds.left() + bounds.size.width * 0.25, bounds.center().y)
        });
        ui.dispatch(super::left_click(seek));
        ui.frame().await;
        ui.key("end").await;
        ui.update(|view, window, cx| {
            commands();
            assert!(view.player_bar.read(cx).seek.handle.is_focused(window));
            assert_eq!(
                view.playback_position(),
                30.,
                "End must not restart the song"
            );
        });
    })
}

/// As on the web, the seek bar is a Tab stop before Previous and the volume slider one
/// before Mute. Focused by click or by Tab, the arrows and Page keys step them by one,
/// Home and End jump to either end, and Space still plays or pauses. Only keyboard focus
/// shows the grey circle, even when a key follows the click.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn player_bar_sliders_take_the_webs_keys() -> anyhow::Result<()> {
    use crate::app::{Playback, components::SliderFocus, sync::tests::page};

    check_cache_window(async |mut ui| {
        let (player, commands) = crate::player::record_mpv_commands();
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let mut tracks = page(2, false).tracks();
            tracks[1].duration = Some(200);
            view.library.queue.replace(tracks, 1);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.position = 0.;
            view.player = Some(player);
            view.library.volume = 30.;
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        let seek = ui.update(|view, _, _| {
            let bounds = view.seek_bounds.get();
            assert!(bounds.size.width > gpui::px(0.));
            point(bounds.left() + bounds.size.width * 0.25, bounds.center().y)
        });
        ui.dispatch(super::left_click(seek));
        ui.frame().await;
        for (key, seconds) in [
            ("home", 0.),
            ("right", 1.),
            ("up", 2.),
            ("pageup", 3.),
            ("left", 2.),
            ("down", 1.),
            ("pagedown", 0.),
            ("end", 200.),
        ] {
            ui.key(key).await;
            ui.update(|view, window, cx| {
                // Drains the recorder so the next command has room.
                commands();
                assert_eq!(view.playback_position(), seconds, "{key}");
                let slider = &view.player_bar.read(cx).seek;
                assert!(slider.handle.is_focused(window), "{key}");
                assert_eq!(slider.focus, SliderFocus::Pointer, "{key} after a click");
            });
        }
        ui.key("space").await;
        ui.update(|view, window, cx| {
            commands();
            assert!(!view.playback.is_paused(), "Space plays");
            let bar = view.player_bar.read(cx);
            assert!(
                bar.seek.handle.is_focused(window),
                "the clicked slider keeps focus after Space"
            );
            assert!(
                !bar.holds_fullscreen_open(window, &view.focus),
                "Space after a mouse seek must still let full-screen controls hide"
            );
        });

        ui.key("tab").await;
        ui.key("shift-tab").await;
        ui.update(|view, window, cx| {
            let bar = view.player_bar.read(cx);
            assert!(
                bar.seek.handle.is_focused(window),
                "Shift+Tab from Previous"
            );
            assert_eq!(bar.seek.focus, SliderFocus::Keyboard);
            assert!(
                bar.holds_fullscreen_open(window, &view.focus),
                "Tab navigation keeps the full-screen controls visible"
            );
        });
        ui.key("tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            commands();
            assert_eq!(
                view.playback_position(),
                0.,
                "Tab from the seek bar reaches Previous, which restarts the song"
            );
        });

        let focus_volume = |view: &mut crate::app::Music,
                            window: &mut gpui::Window,
                            cx: &mut gpui::Context<crate::app::Music>| {
            let volume = view.player_bar.read(cx).volume.handle.clone();
            window.focus(&volume, cx);
        };
        ui.update(focus_volume);
        ui.frame().await;
        // A muted slider sits at zero, and the keys step from there.
        for (key, volume) in [
            ("right", 31.),
            ("up", 32.),
            ("pageup", 33.),
            ("left", 32.),
            ("down", 31.),
            ("pagedown", 30.),
            ("end", 100.),
            ("m", 0.),
            ("right", 1.),
            ("home", 0.),
            ("right", 1.),
        ] {
            ui.key(key).await;
            ui.update(|view, _, _| {
                commands();
                assert_eq!(view.library.effective_volume(), volume, "{key}");
            });
        }
        ui.key("space").await;
        ui.update(|view, window, cx| {
            commands();
            assert!(view.playback.is_paused(), "Space pauses");
            assert!(view.player_bar.read(cx).volume.handle.is_focused(window));
        });

        ui.key("tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            commands();
            assert!(
                view.library.muted,
                "Tab from the volume slider reaches Mute"
            );
        });
        ui.update(focus_volume);
        ui.frame().await;
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(
                view.overlay.is_some(),
                "Shift+Tab from the volume slider reaches the playing song's menu"
            );
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn help_blocks_background_keyboard_clicks_and_restores_focus() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let return_focus = ui.update(|music, _, cx| {
            music.sidebar_playlists = vec![
                serde_json::from_value(serde_json::json!({
                    "id": "VLkeyboard",
                    "title": "Keyboard playlist",
                    "subtitle": "Playlist"
                }))
                .unwrap(),
            ];
            music.sidebar_collapsed = false;
            cx.notify();
            music.sidebar_focus.handle(0, cx)
        });
        ui.frame().await;
        ui.update(|_, window, cx| window.focus(&return_focus, cx));
        ui.frame().await;

        ui.key("?").await;
        for activation in ["enter", "space"] {
            ui.key(activation).await;
            ui.update(|music, _, _| {
                assert!(matches!(music.overlay_kind(), Some(Overlay::Help)));
                assert!(
                    *destination(music) == Route::Explore,
                    "Keyboard activation inside Help must not open the background playlist"
                );
            });
        }

        ui.key("escape").await;
        ui.update(|music, window, _| {
            assert!(music.overlay.is_none());
            assert!(return_focus.is_focused(window));
        });
        ui.key("enter").await;
        ui.update(|music, _, _| {
            assert!(matches!(destination(music), Route::Browse(link) if link.id == "VLkeyboard"));
        });
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn escape_closes_the_top_visible_layer() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.library.queue.replace(music.page.tracks(), 0);
            music.player_open = true;
            window.resize(size(px(900.), px(800.)));
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        let open_drawer = async |cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                for event in super::left_click(point(px(36.), px(32.))) {
                    window.dispatch_event(event, cx);
                }
            })
            .unwrap();
            wait_for_presented_frame(window, cx).await;
        };
        open_drawer(ui.cx).await;
        ui.key("g").await;
        ui.key(",").await;
        for (settings, drawer) in [(true, true), (false, true), (false, false)] {
            ui.update(|music, _, _| {
                assert_eq!(
                    matches!(music.overlay_kind(), Some(Overlay::Settings)),
                    settings
                );
                assert_eq!(music.guide_drawer, drawer);
                assert!(music.player_open);
            });
            if drawer {
                ui.key("escape").await;
            }
        }

        open_drawer(ui.cx).await;
        ui.update(|_, window, _| window.resize(size(px(1280.), px(800.))));
        ui.frame().await;
        ui.key("escape").await;
        ui.update(|music, _, _| assert!(!music.player_open));
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn country_arrows_choose_the_highlighted_country_after_tabbing_into_rows() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.page.countries = (0..4)
                .map(|index| BrowseChoice {
                    label: format!("Country {index}"),
                    selected: index == 0,
                    target: BrowseLink::new(
                        format!("keyboard-country-{index}"),
                        format!("Country {index}"),
                    ),
                })
                .collect();
            music.country_picker(window, cx);
        });
        ui.frame().await;
        let opened = super::render::capture_frame(window, ui.cx, "country-opened");

        // Like the web, no row is highlighted until focus moves onto one, which
        // then gets a 5% white fill and Chrome's #3ea6ff focus ring.
        ui.key("tab").await;
        let focused = super::render::capture_frame(window, ui.cx, "country-focused");
        let count = |image: &image::RgbaImage, color: [u8; 3]| {
            image.pixels().filter(|pixel| pixel.0[..3] == color).count()
        };
        let fill = [0x2c, 0x2c, 0x2c];
        let ring = [0x3e, 0xa6, 0xff];
        assert!(
            count(&focused, fill) > count(&opened, fill) + 5000,
            "Only a focused country row gets the web's 5% fill"
        );
        assert!(
            count(&focused, ring) > count(&opened, ring) + 300,
            "A focused country row must show the web's blue focus ring"
        );

        // Tab onto the second country row.
        ui.key("tab").await;
        super::render::capture_frame(window, ui.cx, "country-before-arrow");
        ui.key("down").await;
        super::render::capture_frame(window, ui.cx, "country-after-arrow");
        ui.key("enter").await;
        ui.update(|music, _, _| {
            assert!(music.overlay.is_none());
            assert_eq!(
                match destination(music) {
                    Route::Browse(link) => Some(link.id.as_str()),
                    _ => None,
                },
                Some("keyboard-country-2"),
                "Down from the second country must make Enter choose the third country"
            );
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn shift_tab_reveals_the_last_country_at_fractional_scale() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            view.page.countries = (0..12)
                .map(|index| BrowseChoice {
                    label: format!("Country {index}"),
                    selected: index == 0,
                    target: BrowseLink::new(format!("country-{index}"), format!("Country {index}")),
                })
                .collect();
            view.country_picker(window, cx);
        });
        ui.frame().await;
        ui.key("shift-tab").await;
        ui.update(|_, window, _| window.resize(size(px(360.), px(480.))));
        ui.frame().await;
        ui.update(|view, window, _| {
            let scroll = &view.menu_scroll;
            let last = scroll.bounds_for_item(11).unwrap();
            assert!(scroll.bounds().bottom() <= window.viewport_size().height);
            let clipped = last.bottom() + scroll.offset().y - scroll.bounds().bottom();
            assert!(window.pixel_snap(clipped) <= px(0.));
        });
        let focused = super::render::capture_frame(ui.window, ui.cx, "country-shift-tab");
        assert!(
            focused
                .pixels()
                .filter(|p| p.0[..3] == [0x3e, 0xa6, 0xff])
                .count()
                > 300,
            "The focused country's blue ring must be visible"
        );
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(destination(view), Route::Browse(link) if link.id == "country-11"));
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn compact_playlist_menu_focus_reveals_the_last_action() -> anyhow::Result<()> {
    use crate::app::Music;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let visible = |view: &Music, window: &gpui::Window, child| {
            let scroll = &view.menu_scroll;
            let row = scroll.bounds_for_item(child).unwrap();
            let offset = scroll.offset().y;
            window.pixel_snap(row.top() + offset) >= window.pixel_snap(scroll.bounds().top())
                && window.pixel_snap(row.bottom() + offset)
                    <= window.pixel_snap(scroll.bounds().bottom())
        };

        // The hidden title row comes first.
        let (first, last) = (1, 12);
        let requested = size(px(850.), px(560.));
        ui.update(|view, window, cx| {
            window.resize(requested);
            view.route = Route::Browse(BrowseLink::new("VLcompact", "Editable playlist"));
            view.page =
                crate::app::sync::tests::response(&[("Songs", vec![0, 1, 2, 3])], None, true);
            view.page.editable = true;
            let song = view.page.shelves[0].items[1]
                .track_mut()
                .expect("Expected a song");
            song.details.add_library = Some("test-save".into());
            song.details.album_id = Some("MPREcompact".into());
            song.details.artist_id = Some("UCcompact".into());
            view.rebuild_rows();
            cx.notify();
        });
        ui.frame().await;
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(365.), px(250.)),
                        ..Default::default()
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.update(|view, window, cx| view.open_item_menu(1, window, cx));
        ui.frame().await;

        ui.update(|view, window, _| {
            super::assert_viewport(window, requested);
            assert!(visible(view, window, first));
            assert!(!visible(view, window, last));
            assert!(view.menu_scroll.bounds_for_item(last + 1).is_none());
        });
        for (press, expected) in [("end", last), ("home", first), ("up", last)] {
            ui.key(press).await;
            ui.update(|view, window, _| {
                assert!(
                    visible(view, window, expected),
                    "{press} must reveal action {expected}"
                );
            });
        }
        ui.update(|_, window, _| window.resize(size(px(850.), px(480.))));
        ui.frame().await;
        ui.update(|view, window, _| {
            assert!(visible(view, window, last), "Resize hid the focused action")
        });
        ui.key("escape").await;
        ui.update(|view, window, cx| view.open_item_menu(1, window, cx));
        ui.frame().await;
        ui.update(|view, window, _| {
            assert_eq!(view.menu_scroll.offset().y, px(0.));
            assert!(visible(view, window, first));
        });
        if crate::app::scrolling::scrollbars_always_shown() {
            let menu = ui.update(|view, _, _| view.menu_scroll.bounds());
            let start = point(menu.right() - px(4.), menu.top() + px(16.));
            let end = point(start.x, menu.bottom() - px(4.));
            ui.hover(start).await;
            ui.press(start).await;
            ui.drag_to(end).await;
            ui.release(end);
            ui.frame().await;
            ui.update(|view, window, _| {
                assert!(view.overlay.is_some());
                assert!(
                    visible(view, window, last),
                    "Dragging the menu scrollbar must reveal the last action"
                );
            });
        }
        ui.key("escape").await;
    })
}

/// An album card's menu offers what the album's own menu does: Play next,
/// Add to queue and Go to artist, in the web's order.
#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic accounts only"]
fn album_card_menu_queues_and_goes_to_its_artist() -> anyhow::Result<()> {
    use crate::catalog::{Collection, CollectionDetails, CreditRun};

    check_cache_window(async |mut ui| {
        let artist = BrowseLink::new("UCcardartist", "Card artist");
        let album = Collection {
            id: "MPREcard".into(),
            title: "Card album".into(),
            subtitle: "Album • Card artist • 2020".into(),
            thumbnail: None,
            details: CollectionDetails {
                subtitle_runs: vec![
                    CreditRun::Plain("Album • ".into()),
                    CreditRun::Link(artist.clone()),
                    CreditRun::Plain(" • 2020".into()),
                ],
                ..Default::default()
            },
        };
        ui.update(|view, window, cx| view.open_collection_menu(album.clone(), window, cx));
        ui.frame().await;
        ui.update(|view, _, _| {
            // The hidden title row comes first, then Play next, Add to queue,
            // Save album to library, Save to playlist, Go to artist and Share.
            let rows = (0..)
                .take_while(|row| view.menu_scroll.bounds_for_item(*row).is_some())
                .count();
            assert_eq!(rows, 7);
        });
        ui.key("end").await;
        ui.key("up").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(view.overlay.is_none());
            assert!(*destination(view) == Route::Browse(artist.clone()));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_guide_skips_saved_copies_of_the_liked_music_shortcut() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            view.clear_account_state(cx);
            view.library.saved = ["VLLM", "VLother"]
                .into_iter()
                .map(|id| {
                    serde_json::from_value(serde_json::json!({
                        "id": id, "title": id, "subtitle": "Playlist"
                    }))
                    .unwrap()
                })
                .collect::<Vec<_>>()
                .into();
            view.sidebar_focus.focus(0, window, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(matches!(destination(view), Route::Browse(link) if link.id == "VLother"));
            assert_eq!(view.library.saved[0].id, "VLLM");
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_liked_music_menu_queues_only_local_songs() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let songs = ui.update(|view, _, cx| {
            view.account = None;
            view.clear_account_state(cx);
            let songs = view.page.tracks()[..4].to_vec();
            view.library.queue.replace(songs[..2].to_vec(), 0);
            view.navigate(Route::Saved, cx);
            songs
        });
        for (key, expected) in [
            ("end", &[0, 1][..]),
            ("home", &[0, 2, 3, 1]),
            ("end", &[0, 2, 3, 1, 2, 3]),
        ] {
            ui.update(|view, window, cx| {
                view.open_item_menu(0, window, cx);
            });
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(view.menu_scroll.bounds_for_item(3).is_none());
            });
            ui.key(key).await;
            ui.key("enter").await;
            ui.update(|view, _, _| {
                if view.library.liked.iter().len() == 0 {
                    assert_eq!(view.toast.as_ref().unwrap().text, "No songs here yet.");
                    let mut unavailable = songs[1].clone();
                    unavailable.details.unavailable = true;
                    view.library.liked =
                        vec![songs[2].clone(), unavailable, songs[3].clone()].into();
                }
                assert_eq!(
                    view.library.queue.iter().cloned().collect::<Vec<_>>(),
                    expected
                        .iter()
                        .map(|&i: &usize| songs[i].clone())
                        .collect::<Vec<_>>()
                );
                assert_eq!(view.library.queue.index, Some(0));
                assert_eq!(view.playback, crate::app::Playback::Stopped);
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic tracks only"]
fn queue_menu_actions_show_the_first_song_without_starting_playback() -> anyhow::Result<()> {
    use crate::app::Playback;

    check_cache_window(async |mut ui| {
        let tracks = ui.update(|view, _, _| {
            let mut tracks = view.page.tracks()[..2].to_vec();
            tracks[0].duration = Some(120);
            tracks
        });
        let mut failed = Vec::new();
        for (first_action, second_action) in [(2, 1), (1, 2)] {
            ui.update(|view, window, cx| {
                view.clear_queue(cx);
                view.close_player_page();
                window.focus(&view.focus, cx);
            });
            for (index, (track, steps)) in
                tracks.iter().zip([first_action, second_action]).enumerate()
            {
                ui.update(|view, window, cx| {
                    view.open_track_menu(track.clone(), None, window, cx);
                });
                ui.frame().await;
                ui.key("home").await;
                for _ in 0..steps {
                    ui.key("down").await;
                }
                ui.key("enter").await;
                let confirmation = if steps == 1 {
                    "Song will play next"
                } else {
                    "Song added to queue"
                };
                ui.update(|view, _, _| {
                    assert_eq!(
                        view.toast.as_ref().map(|toast| toast.text.as_ref()),
                        Some(confirmation)
                    );
                    assert_eq!(view.player_open, index == 1);
                });
                if index == 0 {
                    ui.key("q").await;
                }
            }
            ui.update(|view, _, _| {
                let queue = &view.library.queue;
                assert_eq!(queue.tracks.len(), 2);
                if queue.current().map(|track| track.id.as_str()) != Some(&tracks[0].id)
                    || queue.tracks[1].id != tracks[1].id
                    || view.transport().duration != 120.
                    || !view.player_open
                {
                    failed.push(first_action);
                }
                assert_eq!(view.playback, Playback::Stopped);
                assert_eq!(view.position, 0.);
            });
        }
        assert!(
            failed.is_empty(),
            "Both queue actions must select the first song and make Up next reachable. Failed: {failed:?}"
        );

        let mut library = crate::library::Library::new();
        library.queue.add(crate::library::QueuePlace::End, tracks);
        let path = crate::dirs::data().unwrap().join("library.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(&library).unwrap()).unwrap();
        let (_, restored) = crate::library::Store::load().unwrap();
        assert_eq!(
            restored.queue.current().map(|track| track.id.as_str()),
            library.queue.tracks.first().map(|track| track.id.as_str()),
            "Older queues saved without a selection must open on their first song"
        );
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn tab_moves_past_the_visible_podcast_episodes() -> anyhow::Result<()> {
    use crate::app::sync::tests::response;
    use crate::catalog::EpisodeContext;
    use gpui::px;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.account = None;
            music.navigate(
                Route::Browse(BrowseLink::new("MPSPPLshow", "A long podcast show")),
                cx,
            );
            let mut page = response(&[("", (0..80).collect())], None, false);
            page.title = "A long podcast show".into();
            page.header = crate::catalog::parse_page(
                &serde_json::json!({
                    "header": {"musicResponsiveHeaderRenderer": {
                        "title": {"simpleText": "A long podcast show"}
                    }},
                    "contents": []
                }),
                "A long podcast show",
            )
            .unwrap()
            .header;
            for item in &mut page.shelves[0].items {
                let track = item.track_mut().expect("Expected an episode");
                track.details.episode = Some(Box::new(EpisodeContext {
                    description: "More about this episode.".into(),
                    duration_text: "40 min".into(),
                    ..Default::default()
                }));
            }
            super::navigation::reply(music, page, cx);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;

        let scroll = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |music, _, _| {
                    -music.detail_list.state.scroll_px_offset_for_scrollbar().y
                })
                .unwrap()
        };
        let mut tabs = 0;
        while tabs < 48 && scroll(ui.cx) < px(700.) {
            ui.key("tab").await;
            tabs += 1;
        }
        assert!(
            scroll(ui.cx) >= px(700.),
            "Tab must reach episodes below the first screen"
        );
        for _ in 0..tabs {
            ui.key("shift-tab").await;
        }
        assert!(
            scroll(ui.cx) < px(200.),
            "Shift+Tab must return to the first episodes"
        );
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn the_guide_drawer_keeps_keyboard_focus_until_it_closes() -> anyhow::Result<()> {
    use gpui::{Focusable, px, size};

    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            window.resize(size(px(900.), px(800.)));
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        ui.key("tab").await;
        let opener = ui.update(|_, window, cx| window.focused(cx).unwrap());
        ui.key("enter").await;
        for _ in 0..10 {
            ui.key("tab").await;
            ui.update(|music, window, cx| {
                assert!(music.guide_drawer);
                assert!(music.guide_focus.contains_focused(window, cx));
            });
        }
        ui.key("escape").await;
        ui.update(|music, window, _| {
            assert!(!music.guide_drawer);
            assert!(opener.is_focused(window));
        });
        ui.key("enter").await;
        ui.key("tab").await;
        ui.key("enter").await;
        ui.update(|music, window, _| {
            assert!(!music.guide_drawer, "Tab reached the Close button");
            assert!(opener.is_focused(window));
        });

        ui.key("enter").await;
        ui.key("/").await;
        ui.key("a").await;
        ui.update(|music, window, cx| {
            assert!(!music.guide_drawer, "Search must not open behind the guide");
            assert!(music.search.focus_handle(cx).is_focused(window));
            assert_eq!(music.search.read(cx).value(cx), "a");
        });
    })
}

/// As on the web, a page reached from the keyboard takes focus to its first control, so Tab
/// carries on through the page instead of starting again at the guide button.
#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn keyboard_navigation_focuses_the_page() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            music.navigate(Route::Home, cx);
            reply(music, crate::app::sync::tests::page(1, false), cx);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        ui.key("alt-left").await;
        ui.frame().await;
        ui.update(|music, window, _| {
            assert!(music.route == Route::Explore);
            assert!(!music.focus.is_focused(window), "focus moves into the page");
        });
        ui.key("tab").await;
        ui.update(|music, window, _| {
            assert!(
                !music.guide_toggle.is_focused(window),
                "Tab carries on through the page"
            );
        });
    })
}

/// Like following a link, going back or forward closes the narrow window's guide drawer
/// instead of leaving it over the new page.
#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn back_and_forward_close_the_guide_drawer() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            music.account = None;
            window.resize(size(px(900.), px(800.)));
            music.navigate(Route::Home, cx);
            reply(music, crate::app::sync::tests::page(1, false), cx);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;
        // Tab reaches the guide button first, as in the drawer focus test above.
        ui.key("tab").await;
        ui.key("enter").await;
        ui.update(|music, _, _| assert!(music.guide_drawer));
        ui.key("alt-left").await;
        ui.update(|music, window, cx| {
            assert!(music.route == Route::Explore);
            assert!(!music.guide_drawer, "Back closes the drawer");
            // Back from the keyboard focused the page; start again from the top.
            window.focus(&music.focus, cx);
        });

        ui.key("tab").await;
        ui.key("enter").await;
        ui.update(|music, _, _| assert!(music.guide_drawer));
        ui.key("alt-right").await;
        ui.update(|music, _, _| {
            assert!(music.route == Route::Home);
            assert!(!music.guide_drawer, "Forward closes the drawer");
        });
    })
}

#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn tab_reveals_links_in_long_episode_notes() -> anyhow::Result<()> {
    use crate::app::sync::tests::response;
    use crate::catalog::{EpisodeContext, EpisodeNoteLink};
    use gpui::px;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|music, window, cx| {
            music.account = None;
            music.navigate(
                Route::Browse(BrowseLink::new("MPED00000000000", "Episode notes")),
                cx,
            );
            let first = "Björk";
            let last = "日本語";
            let description = format!(
                "{first}\n{}{last}\n",
                "More about this episode.\n".repeat(100)
            );
            let last_start = description.find(last).unwrap();
            let mut page = response(&[("", vec![0])], None, false);
            page.title = "Episode notes".into();
            page.header = crate::catalog::parse_page(
                &serde_json::json!({"header": {"musicResponsiveHeaderRenderer": {
                        "title": {"simpleText": "Episode notes"}
                    }}, "contents": []}),
                "Episode notes",
            )
            .unwrap()
            .header;
            assert!(page.header.is_some());
            let track = page.shelves[0].items[0]
                .track_mut()
                .expect("Expected an episode");
            track.details.episode = Some(Box::new(EpisodeContext {
                description,
                description_links: vec![
                    (
                        0..first.len(),
                        EpisodeNoteLink::External("https://example.com/first".parse().unwrap()),
                    ),
                    (
                        last_start..last_start + last.len(),
                        EpisodeNoteLink::External("https://example.com/last".parse().unwrap()),
                    ),
                ],
                ..Default::default()
            }));
            super::navigation::reply(music, page, cx);
            window.focus(&music.focus, cx);
        });
        ui.frame().await;

        let scroll = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |music, _, _| {
                    -music.detail_list.state.scroll_px_offset_for_scrollbar().y
                })
                .unwrap()
        };
        for _ in 0..24 {
            ui.key("tab").await;
            ui.frame().await;
            if scroll(ui.cx) > px(500.) {
                break;
            }
        }
        let before = scroll(ui.cx);
        assert!(
            before > px(500.),
            "Tab must reveal the last link: {before:?}"
        );
        ui.key("shift-tab").await;
        ui.frame().await;
        let after = scroll(ui.cx);
        assert!(
            after < px(100.),
            "Shift+Tab must reveal the first link: {after:?}"
        );
    })
}

/// Like the web's, the description dialog's Tab order runs through its close button and
/// then each link, and stays inside the dialog.
#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn tab_reaches_each_link_in_the_description_dialog() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let links = ui.update(|music, window, cx| {
            let text = "From Wikipedia (https://en.wikipedia.org) under CC-BY-SA \
                        (https://creativecommons.org)"
                .to_owned();
            let links: Vec<_> = ["https://en.wikipedia.org", "https://creativecommons.org"]
                .into_iter()
                .map(|url| {
                    let start = text.find(url).unwrap();
                    (
                        start..start + url.len(),
                        url.parse().unwrap(),
                        cx.focus_handle().tab_stop(true),
                    )
                })
                .collect();
            let handles: Vec<_> = links.iter().map(|(_, _, focus)| focus.clone()).collect();
            music.open_overlay(
                Overlay::Description {
                    title: None,
                    text,
                    links,
                },
                window,
                cx,
            );
            handles
        });
        ui.frame().await;
        let focused = |ui: &mut super::NativeWindow<'_>| {
            ui.update(|music, window, cx| {
                assert!(
                    music.overlay_focus.contains_focused(window, cx),
                    "Focus must stay in the dialog"
                );
                links.iter().position(|link| link.is_focused(window))
            })
        };
        for expected in [None, Some(0), Some(1), None, Some(0)] {
            ui.key("tab").await;
            ui.frame().await;
            assert_eq!(focused(&mut ui), expected);
        }
        ui.key("shift-tab").await;
        ui.frame().await;
        assert_eq!(
            focused(&mut ui),
            None,
            "Shift+Tab goes back to the close button"
        );
    })
}

/// Tab brings a link into view, and the text then scrolls away from it freely.
#[test]
#[ignore = "requires a private native desktop and D-Bus"]
fn a_description_scrolls_past_its_focused_link() -> anyhow::Result<()> {
    use gpui::px;

    check_cache_window(async |mut ui| {
        ui.update(|music, window, cx| {
            let url = "https://example.com";
            let text = format!("{}{url}\n{}", "Above.\n".repeat(80), "Below.\n".repeat(80));
            let start = text.find(url).unwrap();
            let links = vec![(
                start..start + url.len(),
                url.parse().unwrap(),
                cx.focus_handle().tab_stop(true),
            )];
            music.open_overlay(
                Overlay::Description {
                    title: None,
                    text,
                    links,
                },
                window,
                cx,
            );
        });
        ui.frame().await;
        let scrolled = |ui: &mut super::NativeWindow<'_>| {
            ui.update(|music, _, _| -music.overlay_scroll.offset().y)
        };
        ui.key("tab").await;
        assert_eq!(scrolled(&mut ui), px(0.), "The close button is in view");
        ui.key("tab").await;
        ui.frame().await;
        let revealed = scrolled(&mut ui);
        assert!(revealed > px(0.), "Tab reveals the link");
        ui.key("end").await;
        ui.frame().await;
        let end = scrolled(&mut ui);
        assert!(
            end > revealed + px(500.),
            "End reaches the end of the text: {end:?} after {revealed:?}"
        );
        ui.key("home").await;
        ui.frame().await;
        assert_eq!(scrolled(&mut ui), px(0.), "Home goes back to the top");
    })
}

/// The last comment text drawn with links, recorded only while a test asks.
#[derive(Default)]
pub(in crate::app) struct CommentTextLayout(pub(in crate::app) Option<gpui::TextLayout>);
impl gpui::Global for CommentTextLayout {}

pub(in crate::app) fn observe_comment_text(layout: &gpui::TextLayout, cx: &mut gpui::App) {
    if cx.has_global::<CommentTextLayout>() {
        cx.global_mut::<CommentTextLayout>().0 = Some(layout.clone());
    }
}

#[derive(Default)]
struct EpisodeNotesLayout(Option<gpui::TextLayout>);
impl gpui::Global for EpisodeNotesLayout {}

pub(in crate::app) fn observe_episode_notes(layout: &gpui::TextLayout, cx: &mut gpui::App) {
    if cx.has_global::<EpisodeNotesLayout>() {
        cx.global_mut::<EpisodeNotesLayout>().0 = Some(layout.clone());
    }
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn episode_timestamp_only_plays_after_a_primary_press_and_release() -> anyhow::Result<()> {
    use crate::app::sync::tests::response;
    use crate::catalog::{EpisodeContext, EpisodeNoteLink};
    use gpui::{MouseButton, px};

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.navigate(
                Route::Browse(BrowseLink::new("MPED00000000000", "Episode")),
                cx,
            );
            // Real episode pages have one untitled shelf. A heading would add
            // a second notes row with the same GPUI element ID.
            let mut episode_page = response(&[("", vec![0])], None, false);
            episode_page.header = crate::catalog::parse_page(
                &serde_json::json!({"header": {"musicResponsiveHeaderRenderer": {
                    "title": {"simpleText": "Episode"}
                }}, "contents": []}),
                "Episode",
            )
            .unwrap()
            .header;
            let track = episode_page.shelves[0].items[0]
                .track_mut()
                .expect("Expected an episode");
            track.details.episode = Some(Box::new(EpisodeContext {
                description: "Jump to 07:16".into(),
                description_links: vec![(8..13, EpisodeNoteLink::Timestamp(436))],
                ..Default::default()
            }));
            super::navigation::reply(view, episode_page, cx);
            cx.set_global(EpisodeNotesLayout::default());
        });
        ui.frame().await;
        let link = ui.update(|_, _, cx| {
            cx.global::<EpisodeNotesLayout>()
                .0
                .as_ref()
                .unwrap()
                .position_for_index(9)
                .unwrap()
                + point(px(1.), px(6.))
        });
        ui.hover(link).await;
        for (down, up) in [
            (MouseButton::Right, MouseButton::Right),
            (MouseButton::Left, MouseButton::Right),
            (MouseButton::Right, MouseButton::Left),
            (MouseButton::Left, MouseButton::Left),
        ] {
            let [press, _] = super::mouse_click(link, down);
            let [_, release] = super::mouse_click(link, up);
            ui.dispatch([press]);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(view.library.queue.current().is_none());
                assert!(!view.player_open);
            });
            ui.dispatch([release]);
            ui.update(|view, _, _| {
                if down == MouseButton::Left && up == MouseButton::Left {
                    assert_eq!(view.position, 436.);
                    assert_eq!(view.library.queue.current().unwrap().id, "00000000000");
                    assert!(view.player_open);
                } else {
                    assert!(view.library.queue.current().is_none());
                    assert!(!view.player_open);
                }
            });
            ui.frame().await;
        }
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn scroll_keys_move_the_page_and_up_next_like_a_browser() -> anyhow::Result<()> {
    use crate::app::CatalogTarget;
    use crate::app::sync::tests::page;
    use gpui::px;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let press = async |name: &'static str, cx: &mut gpui::AsyncApp| {
            key(window, cx, name).await;
            // The first frame lays out the rows the key scrolled to.
            wait_for_presented_frame(window, cx).await;
        };
        ui.update(|view, window, cx| {
            view.route = Route::Browse(BrowseLink::new("VLtest", "Playlist"));
            view.page = page(300, true);
            view.page.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            // Explore, where the window opens, may still be loading its next page.
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            view.library.volume = 30.;
            window.focus(&view.focus, cx);
            cx.notify();
        });
        // Over the songs, away from the guide.
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(800.), px(400.)),
                        ..Default::default()
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        let offset =
            |view: &crate::app::Music| -view.detail_list.state.scroll_px_offset_for_scrollbar().y;
        let page_step = ui.update(|view, _, _| {
            assert_eq!(offset(view), px(0.));
            assert!(!view.catalog_requests.is_loading(CatalogTarget::Page));
            view.detail_list.state.viewport_bounds().size.height * 0.875
        });
        assert!(page_step > px(200.), "the playlist fills the window");

        for (name, expected) in [
            ("pagedown", page_step),
            ("down", page_step + px(40.)),
            ("up", page_step),
            ("pageup", px(0.)),
        ] {
            press(name, ui.cx).await;
            ui.update(|view, _, _| {
                assert!((offset(view) - expected).abs() < px(1.), "after {name}");
                assert_eq!(
                    view.library.volume, 30.,
                    "{name} scrolls instead of changing volume"
                );
            });
        }

        press("end", ui.cx).await;
        let (top, top_edge) = ui.update(|view, _, _| {
            let list = &view.detail_list.state;
            assert!(
                list.bounds_for_item(list.item_count() - 1).is_some(),
                "End shows the last song"
            );
            assert!(
                view.catalog_requests.is_loading(CatalogTarget::Page),
                "reaching the end loads the next page, as the wheel does"
            );
            let top = list.logical_scroll_top().item_ix;
            (top, list.bounds_for_item(top).unwrap().top())
        });
        // GPUI has not laid out the songs above, so this must neither jump to the top nor
        // crawl by the list's overdraw.
        press("pageup", ui.cx).await;
        ui.update(|view, _, _| {
            let moved = view.detail_list.state.bounds_for_item(top).unwrap().top() - top_edge;
            assert!(
                (moved - page_step).abs() < px(28.),
                "Page Up moved {moved:?}"
            );
        });
        press("home", ui.cx).await;
        ui.update(|view, _, cx| {
            assert_eq!(offset(view), px(0.));
            view.library.queue.replace(view.page.tracks(), 0);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;

        let queue =
            ui.update(|view, _, _| view.player_page.queue_scroll.0.borrow().base_handle.clone());
        assert_eq!(queue.offset().y, px(0.));
        press("pagedown", ui.cx).await;
        assert!((queue.offset().y + queue.bounds().size.height * 0.875).abs() < px(1.));
        press("end", ui.cx).await;
        ui.update(|_, window, _| {
            assert_eq!(
                window.pixel_snap(queue.offset().y),
                window.pixel_snap(-queue.max_offset().y)
            );
        });
        press("home", ui.cx).await;
        assert_eq!(queue.offset().y, px(0.));

        press("q", ui.cx).await;
        ui.update(|view, _, cx| {
            assert!(!view.player_open);
            assert_eq!(offset(view), px(0.));
            view.player_slide = Some(crate::app::Slide::new(false, 1.));
            cx.notify();
        });
        // Tests skip animations. Draw the page, then just the sliding player over it.
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
                window.dispatch_keystroke(gpui::Keystroke::parse("end").unwrap(), cx);
            })
            .unwrap();
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                offset(view) > page_step,
                "End should scroll the playlist while the player closes"
            );
            assert_eq!(queue.offset().y, px(0.));
        });
    })
}

/// A browser keeps focus on a control that scrolls out of view, and Tab or Shift+Tab
/// carries on from it.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_carries_on_from_a_focused_row_that_scrolled_away() -> anyhow::Result<()> {
    use crate::app::{pages::ListRow, sync::tests::page};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let focused = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |_, window, cx| window.focused(cx))
                .unwrap()
        };
        let hidden = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |view, window, cx| {
                    let list = &view.detail_list;
                    list.focused_item(window, cx)
                        .filter(|item| !list.shows(*item))
                })
                .unwrap()
        };
        let page_down = async |cx: &mut gpui::AsyncApp| {
            for _ in 0..3 {
                key(window, cx, "pagedown").await;
            }
        };
        let keys = async |names: &[&'static str], cx: &mut gpui::AsyncApp| {
            cx.update_window(window.into(), |_, window, cx| {
                for name in names {
                    let keystroke = gpui::Keystroke::parse(name).unwrap();
                    window.dispatch_keystroke(keystroke.clone(), cx);
                    window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
                }
            })
            .unwrap();
            for _ in 0..3 {
                wait_for_presented_frame(window, cx).await;
            }
        };
        let find = async |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |view, window, cx| view.open_playlist_find(window, cx))
                .unwrap();
            wait_for_presented_frame(window, cx).await;
        };
        let hide_song_two = async |cx: &mut gpui::AsyncApp| {
            find(cx).await;
            // Cancel, Song 1, Like, Dislike, Menu, Select, then Song 2.
            for _ in 0..7 {
                key(window, cx, "tab").await;
            }
            page_down(cx).await;
            assert_eq!(hidden(cx), Some(2), "focus must stay on Song 2");
        };
        let open_song_one_menu = async |cx: &mut gpui::AsyncApp| {
            key(window, cx, "enter").await;
            window
                .update(cx, |view, _, _| {
                    assert!(matches!(view.overlay_kind(), Some(Overlay::Track { track, .. }) if track.title == "Song 1"));
                })
                .unwrap();
            key(window, cx, "escape").await;
        };
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1470.), gpui::px(760.)));
            view.sidebar_collapsed = true;
            let mut playlist = page(60, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.navigate(Route::Browse(BrowseLink::new("VLtest", "Playlist")), cx);
            reply(view, playlist, cx);
        });
        ui.frame().await;
        find(ui.cx).await;
        // Find, then Cancel, then the first song.
        ui.key("tab").await;
        ui.key("tab").await;
        let row = focused(ui.cx);
        ui.key("tab").await;
        let next = focused(ui.cx);
        assert_ne!(next, row);
        ui.key("shift-tab").await;
        assert_eq!(focused(ui.cx), row);

        page_down(ui.cx).await;
        assert!(
            hidden(ui.cx).is_some(),
            "Page Down must scroll the focused row away"
        );
        assert_eq!(focused(ui.cx), row, "Scrolling must leave focus on the row");
        keys(&["tab"], ui.cx).await;
        assert_eq!(focused(ui.cx), next);
        assert!(hidden(ui.cx).is_none(), "The page must follow focus back");

        page_down(ui.cx).await;
        assert!(hidden(ui.cx).is_some());
        keys(&["shift-tab"], ui.cx).await;
        assert_eq!(focused(ui.cx), row);
        assert!(hidden(ui.cx).is_none());

        hide_song_two(ui.cx).await;
        keys(&["shift-tab"], ui.cx).await;
        open_song_one_menu(ui.cx).await;

        hide_song_two(ui.cx).await;
        keys(&["shift-tab", "?"], ui.cx).await;
        ui.update(|view, window, cx| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Help)));
            assert!(view.overlay_focus.contains_focused(window, cx));
        });
        ui.key("escape").await;

        hide_song_two(ui.cx).await;
        keys(&["shift-tab", "shift-tab"], ui.cx).await;
        // Undo one of the two steps. Both must have run to reach Song 1's menu again.
        ui.key("tab").await;
        open_song_one_menu(ui.cx).await;

        find(ui.cx).await;
        ui.key("tab").await; // Cancel
        page_down(ui.cx).await;
        let (source, position) = ui.update(|view, window, _| {
            let list = &view.detail_list.state;
            let source = list.logical_scroll_top().item_ix + 1;
            let row = list.bounds_for_item(source).unwrap();
            (
                source,
                point(
                    row.left() + super::row_left(view, window) + gpui::px(100.),
                    row.center().y,
                ),
            )
        });
        let [down, _] = super::left_click(position);
        let [_, up] = super::left_click(point(gpui::px(1.), position.y));
        super::NativeWindow { window, cx: ui.cx }.dispatch([down, up]);
        for _ in 0..4 {
            ui.key("tab").await;
        }
        for _ in 0..3 {
            ui.key("pageup").await;
        }
        assert_eq!(
            hidden(ui.cx),
            Some(source),
            "the focused song scrolled below the viewport"
        );
        let next_song = ui.update(|view, _, _| {
            let ListRow::Item(next) = view.list_rows[source + 1] else {
                panic!("the following row must be a song");
            };
            view.row_at(next).title().to_owned()
        });
        keys(&["tab"], ui.cx).await;
        ui.key("enter").await;
        ui.update(|view, _, cx| {
            let track = view
                .library
                .queue
                .current()
                .expect("Tab reaches the next song");
            assert_eq!(track.title, next_song);
            view.close_player_page();
            cx.notify();
        });

        hide_song_two(ui.cx).await;
        let list = ui.update(|view, _, _| view.detail_list.state.clone());
        let before = list.logical_scroll_top();
        keys(&["shift-tab", "alt-left"], ui.cx).await;
        ui.update(|view, window, _| {
            assert!(view.route == Route::Explore);
            assert!(
                !view.focus.is_focused(window),
                "Back from the keyboard focuses the page"
            );
        });
        let after = list.logical_scroll_top();
        assert_eq!(before.item_ix, after.item_ix);
        assert_eq!(before.offset_in_item, after.offset_in_item);
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn scroll_keys_keep_moving_the_guide_after_its_focused_playlist_scrolls_away() -> anyhow::Result<()>
{
    use crate::catalog::Collection;
    use gpui::px;

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.navigate(Route::Browse(BrowseLink::new("VLPLlong", "Playlist")), cx);
            reply(view, crate::app::sync::tests::page(100, false), cx);
            view.sidebar_playlists = (0..60)
                .map(|index| Collection {
                    id: format!("VLPLguide{index}"),
                    title: format!("Playlist {index}"),
                    subtitle: "Playlist".into(),
                    thumbnail: None,
                    details: Default::default(),
                })
                .collect();
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            view.sidebar_focus.focus(0, window, cx);
            cx.notify();
        });
        ui.frame().await;
        let (guide, page) = ui.update(|view, _, _| {
            (
                view.sidebar_scroll.0.borrow().base_handle.clone(),
                view.detail_list.state.clone(),
            )
        });
        let page_offset = || page.scroll_px_offset_for_scrollbar().y;
        let pointer = point(px(82.), px(90.));
        ui.hover(pointer).await;
        let page_before = page_offset();
        let mut previous = guide.offset().y;
        for press in ["pagedown", "pagedown", "end"] {
            ui.key(press).await;
            let offset = guide.offset().y;
            assert!(offset < previous, "{press} moves the guide");
            assert_eq!(page_offset(), page_before, "{press} leaves the page alone");
            previous = offset;
        }
        ui.update(|_, window, _| {
            assert_eq!(
                window.pixel_snap(guide.offset().y),
                window.pixel_snap(-guide.max_offset().y)
            );
        });

        // Wayland can report the same pointer position between key presses.
        ui.hover(pointer).await;
        ui.key("home").await;
        assert_eq!(guide.offset().y, px(0.));
        assert_eq!(page_offset(), page_before);

        ui.update(|_, window, _| window.resize(gpui::size(px(850.), px(560.))));
        ui.frame().await;
        ui.key("end").await;
        assert!(
            page_offset() < page_before,
            "End scrolls the visible playlist"
        );
        assert_eq!(guide.offset().y, px(0.));
    })
}

/// As on the web, Tab or Shift+Tab from a song's menu opened with a key closes it on the
/// song's Like button, which comes just before More.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_from_a_song_menu_opened_with_a_key_lands_on_its_like() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let focused = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |_, window, cx| window.focused(cx))
                .unwrap()
        };
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1470.), gpui::px(760.)));
            view.sidebar_collapsed = true;
            let mut playlist = page(3, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.navigate(Route::Browse(BrowseLink::new("VLtest", "Playlist")), cx);
            reply(view, playlist, cx);
        });
        ui.frame().await;
        ui.update(|view, window, cx| view.open_playlist_find(window, cx));
        ui.frame().await;
        // Find, then Cancel, Song 1, Like, Dislike and More.
        for _ in 0..3 {
            ui.key("tab").await;
        }
        let like = focused(ui.cx);
        ui.key("tab").await;
        let dislike = focused(ui.cx);
        ui.key("tab").await;
        let more = focused(ui.cx);
        assert_ne!(like, more);

        for close in ["tab", "shift-tab"] {
            ui.key("enter").await;
            ui.update(|view, _, _| {
                assert!(matches!(view.overlay_kind(), Some(Overlay::Track { track, .. }) if track.title == "Song 1"));
            });
            ui.key(close).await;
            ui.update(|view, _, _| assert!(view.overlay.is_none(), "{close} closes the menu"));
            assert_eq!(focused(ui.cx), like, "{close} lands on the song's Like");
            // On from Like as usual, back to More for the next pass.
            ui.key("tab").await;
            assert_eq!(focused(ui.cx), dislike);
            ui.key("tab").await;
            assert_eq!(focused(ui.cx), more);
        }
    })
}

/// As on the web, Left and Right scroll a shelf a line while focus is in it, and seek
/// everywhere else.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn left_and_right_scroll_a_focused_shelf_instead_of_seeking() -> anyhow::Result<()> {
    use super::performance::cards;
    use crate::app::CatalogTarget;
    use crate::app::sync::tests::page;
    use crate::library::LastPosition;
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, px, size};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.route = Route::Home;
            view.page = page(0, false);
            view.page.shelves = vec![cards(20)];
            view.player_open = false;
            view.error = None;
            view.shelf_scroll.clear();
            let mut song = page(1, false).tracks().remove(0);
            song.duration = Some(200);
            view.library.queue.replace(vec![song.clone()], 0);
            // A restored song seeks without a player.
            view.listening.restored = Some(LastPosition {
                track_id: song.id,
                seconds: 100.,
                duration: None,
            });
            view.position = 100.;
            // Explore, where the window opens, may still be loading over this page.
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            window.focus(&view.focus, cx);
            cx.notify();
        });
        // The resized window lays the shelf out over the next frames.
        let mut row = None;
        for _ in 0..10 {
            ui.frame().await;
            row = ui.update(|view, _, _| {
                view.shelf_scroll
                    .get(&0)
                    .and_then(|shelf| shelf.bounds_for_item(0))
            });
            if row.is_some() {
                break;
            }
        }
        let row = row.expect("the shelf is drawn");
        // Pressed on the first card and released off it: focus stays on the card, unclicked.
        let card = point(row.left() + px(40.), row.top() + px(40.));
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: card,
                        click_count: 1,
                        first_mouse: false,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(2.), px(2.)),
                        click_count: 1,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                window
                    .focused(cx)
                    .is_some_and(|focused| focused != view.focus)
            );
        });

        for (press, offset) in [("right", -40.), ("right", -80.), ("left", -40.)] {
            ui.key(press).await;
            ui.update(|view, _, _| {
                assert_eq!(
                    view.shelf_scroll[&0].offset().x,
                    px(offset),
                    "{press} scrolls the shelf"
                );
                assert_eq!(
                    view.playback_position(),
                    100.,
                    "{press} leaves the song alone"
                );
            });
        }

        ui.update(|view, window, cx| window.focus(&view.focus, cx));
        ui.key("right").await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.playback_position(),
                105.,
                "Right seeks away from shelves"
            );
            assert_eq!(view.shelf_scroll[&0].offset().x, px(-40.));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn shelf_card_play_and_title_are_separate_tab_stops() -> anyhow::Result<()> {
    use crate::app::{PlaybackJobs, PlaybackQuery, sync::tests::page};
    use crate::catalog::{Collection, Item, PlaylistTarget, ShelfLayout};
    use gpui::{px, size};
    use std::sync::Arc;

    check_cache_window(async |mut ui| {
        let link = BrowseLink::new("MPREb_shelf_card", "Album");
        let (jobs, pending) = async_channel::unbounded();
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.sidebar_collapsed = true;
            view.account = None;
            view.route = Route::Explore;
            view.page = page(0, false);
            let shelf = &mut view.page.shelves[0];
            shelf.layout = ShelfLayout::Cards;
            shelf.items.push(Item::from(Collection {
                id: link.id.clone(),
                title: link.title.clone(),
                subtitle: "An Artist".into(),
                thumbnail: None,
                details: crate::catalog::CollectionDetails {
                    play: PlaylistTarget::from_navigation(&serde_json::json!({
                        "watchPlaylistEndpoint": {"playlistId": "OLAKShelfCard"}
                    }))
                    .map(Arc::new),
                    ..Default::default()
                },
            }));
            view.rebuild_rows();
            view.playback_jobs = PlaybackJobs::capture(jobs, pending.clone());
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        for _ in 0..11 {
            ui.key("tab").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| assert!(destination(view) == &Route::Explore));
        let job = pending.try_recv().unwrap();
        assert!(matches!(
            job.query,
            PlaybackQuery::Collection(_) | PlaybackQuery::Playlist(_)
        ));
        ui.update(|view, _, _| {
            let scope = view.cache_scope();
            view.disk_page_cache.ensure_scope(&scope);
            view.disk_page_cache.save_page(
                scope,
                crate::page_cache::CacheKey::browse_id(&link.id),
                &page(5, false),
                None,
            );
            view.disk_page_cache.flush();
        });
        for _ in 0..13 {
            ui.key("tab").await;
        }
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        ui.cx
            .update_window(ui.window.into(), |_, window, cx| {
                window.dispatch_keystroke(keystroke.clone(), cx);
            })
            .unwrap();
        ui.update(|view, _, _| {
            assert!(destination(view) == &Route::Explore);
            assert!(
                view.pressed_playlist.is_some(),
                "Enter should prepare the cached album before release"
            );
        });
        ui.key("tab").await;
        ui.dispatch([PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke })]);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(destination(view) == &Route::Explore);
            assert!(view.pressed_playlist.is_none());
        });
        ui.key("shift-tab").await;
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert!(view.route == Route::Browse(link));
            assert_eq!(view.page.tracks().len(), 5);
        });
    })
}

/// As on the web, Enter on a shelf's Next arrow scrolls the shelf and focuses the card it
/// brought in, so Tab carries on from there.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn enter_on_a_shelf_arrow_focuses_the_card_it_brings_in() -> anyhow::Result<()> {
    use super::performance::cards;
    use crate::app::CatalogTarget;
    use crate::app::sync::tests::page;
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, px, size};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.route = Route::Home;
            view.page = page(0, false);
            view.page.shelves = vec![cards(20)];
            view.player_open = false;
            view.error = None;
            view.shelf_scroll.clear();
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            cx.notify();
        });
        let mut row = None;
        for _ in 0..10 {
            ui.frame().await;
            row = ui.update(|view, _, _| {
                view.shelf_scroll
                    .get(&0)
                    .and_then(|shelf| shelf.bounds_for_item(0))
            });
            if row.is_some() {
                break;
            }
        }
        let row = row.expect("the shelf is drawn");
        // Pressed on the first card and released off it: focus stays on the card, unclicked.
        let card = point(row.left() + px(40.), row.top() + px(40.));
        ui.cx
            .update_window(window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: card,
                        click_count: 1,
                        first_mouse: false,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(2.), px(2.)),
                        click_count: 1,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            })
            .unwrap();
        ui.frame().await;
        let first_card = ui.update(|_, window, cx| window.focused(cx).unwrap());

        ui.key("shift-tab").await;
        let next = ui.update(|view, window, cx| {
            assert_eq!(view.shelf_scroll[&0].offset().x, px(0.));
            window.focused(cx).unwrap()
        });
        ui.key("enter").await;
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                view.shelf_scroll[&0].offset().x < px(0.),
                "Next scrolls the shelf"
            );
            let focused = window.focused(cx).unwrap();
            assert_ne!(focused, next, "focus leaves the arrow");
            assert_ne!(focused, first_card, "for a card further along");
            assert_ne!(focused, view.focus);
        });
    })
}

/// Quick picks and other song shelves scroll by columns of rows. Enter on Next focuses the
/// first song of the column it brought in, as a card shelf focuses its card.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn enter_on_a_song_shelf_arrow_focuses_the_song_it_brings_in() -> anyhow::Result<()> {
    use crate::app::CatalogTarget;
    use crate::app::sync::tests::page;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.route = Route::Home;
            view.page = page(40, false);
            view.player_open = false;
            view.error = None;
            view.shelf_scroll.clear();
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            cx.notify();
        });
        let mut row = None;
        for _ in 0..10 {
            ui.frame().await;
            row = ui.update(|view, _, _| {
                view.shelf_scroll
                    .get(&0)
                    .and_then(|shelf| shelf.bounds_for_item(0))
            });
            if row.is_some() {
                break;
            }
        }
        let row = row.expect("the shelf is drawn");
        // Pressed past the first song's title and released off it: the row keeps focus.
        let song = point(row.left() + px(180.), row.top() + px(24.));
        ui.press(song).await;
        ui.release(point(px(2.), px(2.)));
        ui.frame().await;
        let first_song = ui.update(|_, window, cx| window.focused(cx).unwrap());

        ui.key("shift-tab").await;
        let next = ui.update(|view, window, cx| {
            assert_eq!(view.shelf_scroll[&0].offset().x, px(0.));
            window.focused(cx).unwrap()
        });
        assert_ne!(next, first_song, "Shift-Tab reaches the shelf's Next arrow");
        ui.key("enter").await;
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                view.shelf_scroll[&0].offset().x < px(0.),
                "Next scrolls the shelf"
            );
            let focused = window.focused(cx).unwrap();
            assert_ne!(focused, next, "focus leaves the arrow");
            assert_ne!(focused, first_song, "for a song further along");
            assert_ne!(focused, view.focus);
            assert_eq!(view.card_focus, None);
        });
    })
}

/// Explore's episode shelves scroll by columns of three rows. Enter on Next focuses the first
/// episode of the column it brought in, as song and card shelves do.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn enter_on_an_episode_shelf_arrow_focuses_the_episode_it_brings_in() -> anyhow::Result<()> {
    use crate::app::CatalogTarget;
    use crate::app::sync::tests::page;
    use crate::catalog::ShelfLayout;
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(1280.), px(800.)));
            view.route = Route::Home;
            view.page = page(30, false);
            view.page.shelves[0].layout = ShelfLayout::Episodes;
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
        // Pressed on the first episode's artwork and released off it: its play button keeps
        // focus without starting playback.
        let artwork = point(column.left() + px(60.), column.top() + px(60.));
        ui.press(artwork).await;
        ui.release(point(px(2.), px(2.)));
        ui.frame().await;
        let first_episode = ui.update(|_, window, cx| window.focused(cx).unwrap());

        ui.key("shift-tab").await;
        let next = ui.update(|view, window, cx| {
            assert_eq!(view.shelf_scroll[&0].offset().x, px(0.));
            window.focused(cx).unwrap()
        });
        assert_ne!(
            next, first_episode,
            "Shift-Tab reaches the shelf's Next arrow"
        );
        ui.key("enter").await;
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(
                view.shelf_scroll[&0].offset().x < px(0.),
                "Next scrolls the shelf"
            );
            let focused = window.focused(cx).unwrap();
            assert_ne!(focused, next, "focus leaves the arrow");
            assert_ne!(focused, first_episode, "for an episode further along");
            assert_ne!(focused, view.focus);
            assert_eq!(view.card_focus, None);
        });
    })
}

/// As on the web, Enter on a page control past an open sign-in prompt works the control and
/// closes the prompt, back on its opener, as a click there would. A prompt or menu the
/// control opens stays.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn enter_on_a_page_control_closes_an_open_sign_in_prompt() -> anyhow::Result<()> {
    use crate::app::{dialogs::SignInPrompt, sync::tests::page};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        let focused = |cx: &mut gpui::AsyncApp| {
            window
                .update(cx, |_, window, cx| window.focused(cx).unwrap())
                .unwrap()
        };
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1470.), gpui::px(760.)));
            view.sidebar_collapsed = true;
            view.account = None;
            let mut playlist = page(3, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.navigate(Route::Browse(BrowseLink::new("VLtest", "Playlist")), cx);
            reply(view, playlist, cx);
        });
        ui.frame().await;
        ui.update(|view, window, cx| view.open_playlist_find(window, cx));
        ui.frame().await;
        // Find, then Cancel, Song 1, Like, Dislike and More.
        for _ in 0..3 {
            ui.key("tab").await;
        }
        let like = focused(ui.cx);
        ui.key("tab").await;
        let dislike = focused(ui.cx);
        ui.key("tab").await;
        let more = focused(ui.cx);

        let mut enter_past_prompt = async |control: &gpui::FocusHandle| {
            ui.update(|view, window, cx| {
                window.focus(&more, cx);
                view.open_sign_in_prompt(SignInPrompt::SaveToPlaylist, window, cx);
                // Where Tab from the prompt's Sign in would take it.
                window.focus(control, cx);
            });
            ui.frame().await;
            ui.key("enter").await;
            ui.update(|view, window, cx| {
                let focused = window.focused(cx);
                (view.overlay_kind().cloned(), focused)
            })
        };

        let (overlay, focus) = enter_past_prompt(&like).await;
        assert!(overlay.is_none(), "Enter on Like closes the prompt");
        assert_eq!(focus.as_ref(), Some(&more), "back on the prompt's opener");

        let (overlay, _) = enter_past_prompt(&dislike).await;
        assert!(
            matches!(overlay, Some(Overlay::SignInPrompt(SignInPrompt::Dislike))),
            "Dislike's own prompt stays open"
        );

        let (overlay, _) = enter_past_prompt(&more).await;
        assert!(
            matches!(overlay, Some(Overlay::Track { .. })),
            "the menu More opens stays open"
        );
    })
}

/// A browser's Tab order runs through every row of a long page, not only the rows on
/// screen: Tab past the last one scrolls the page on to the next, and Shift+Tab back up.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_walks_rows_below_and_above_the_screen() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1470.), gpui::px(760.)));
            view.sidebar_collapsed = true;
            let mut playlist = page(60, false);
            playlist.header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                        "title":{"simpleText":"Playlist"}
                    }},"contents":[]}),
                "Playlist",
            )
            .unwrap()
            .header;
            view.navigate(Route::Browse(BrowseLink::new("VLtest", "Playlist")), cx);
            reply(view, playlist, cx);
        });
        ui.frame().await;
        ui.update(|view, window, cx| view.open_playlist_find(window, cx));
        ui.frame().await;
        let tabs = async |key_name: &'static str, row: usize, cx: &mut gpui::AsyncApp| {
            walk_rows(window, cx, key_name, row).await
        };
        key(window, ui.cx, "tab").await; // Cancel
        tabs("tab", 20, ui.cx).await;
        ui.update(|view, _, _| {
            assert!(view.detail_list.shows(20), "the page must follow focus");
            assert!(
                !view.detail_list.shows(1),
                "Song 20 must be below the first screen"
            );
        });
        tabs("shift-tab", 1, ui.cx).await;
        ui.update(|view, _, _| assert!(view.detail_list.shows(1)));

        ui.update(|view, window, cx| {
            let first = view.row_at(0).track().unwrap().clone();
            view.toggle_selected(&first, cx);
            view.open_playlist_find(window, cx);
        });
        ui.frame().await;
        ui.key("tab").await; // Cancel
        for (key, item) in [("tab", 13), ("shift-tab", 2)] {
            tabs(key, item, ui.cx).await;
            ui.update(|view, _, _| {
                let list = &view.detail_list.state;
                let row = list.bounds_for_item(item).unwrap();
                let viewport = list.viewport_bounds();
                let toolbar = viewport.bottom() - gpui::px(crate::app::selection::BAR_CLEARANCE);
                assert!(
                    row.top() >= viewport.top() && row.bottom() <= toolbar,
                    "{key} left the focused song at {row:?} outside {:?}..{toolbar:?}",
                    viewport.top()
                );
            });
        }

        // Scrolling away must not leave another copy of the focused song beside the toolbar.
        ui.update(|view, _, cx| {
            view.detail_list.state.scroll_to_end();
            cx.notify();
        });
        ui.frame().await;
        let gap = ui.update(|view, _, _| {
            let list = &view.detail_list.state;
            let last = list.bounds_for_item(list.item_count() - 1).unwrap();
            point(
                last.right() - gpui::px(64.),
                list.viewport_bounds().bottom() - gpui::px(68.),
            )
        });
        ui.hover(gap).await;
        ui.click(gap, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.selected_songs.len(),
                1,
                "a click past the last song changed the selection"
            );
        });
    })
}

/// In a window too short for a page's header, Tab scrolls to the header's buttons and then
/// past the shelf's heading, which has no Tab stop, to its songs.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_walks_a_header_taller_than_the_window() -> anyhow::Result<()> {
    use crate::app::sync::tests::page;

    check_cache_window(async |mut ui| {
        for (id, header, rows) in [
            ("MPREbshort", "musicResponsiveHeaderRenderer", 1),
            ("UCshort", "musicImmersiveHeaderRenderer", 2),
        ] {
            ui.update(|view, window, cx| {
                window.resize(gpui::size(gpui::px(1100.), gpui::px(300.)));
                let mut short = page(8, false);
                short.shelves[0].title = "Songs".into();
                let parsed = crate::catalog::parse_page(
                    &serde_json::json!({"header":{header:{
                        "title":{"simpleText":"Title"}
                    }},"contents":[]}),
                    "Title",
                )
                .unwrap();
                short.header = parsed.header;
                short.header.as_mut().unwrap().thumbnail = Some("https://yt3.test/art".into());
                short.description = "Words ".repeat(200);
                view.navigate(Route::Browse(BrowseLink::new(id, "Title")), cx);
                reply(view, short, cx);
            });
            ui.frame().await;
            for _ in 0..30 {
                ui.key("tab").await;
                ui.frame().await;
                if ui.update(|view, window, cx| view.detail_list.focused_item(window, cx).is_some())
                {
                    break;
                }
            }
            ui.update(|view, window, cx| {
                let list = &view.detail_list;
                assert_eq!(list.focused_item(window, cx), Some(0), "{id}");
                let header = list.state.bounds_for_item(0).unwrap();
                let viewport = list.state.viewport_bounds();
                assert!(header.size.height > viewport.size.height, "{id}");
                assert!(
                    header.bottom() < viewport.bottom() + gpui::px(40.),
                    "Tab must scroll to the buttons of {id}: {header:?} in {viewport:?}"
                );
            });
            walk_rows(ui.window, ui.cx, "tab", rows + 2).await;
            walk_rows(ui.window, ui.cx, "shift-tab", 0).await;
        }
    })
}

/// The whole grid is one list item, so the list alone never scrolls to its later rows.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_scrolls_through_a_grid_taller_than_the_window() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let genres = 40;
        ui.update(|view, window, cx| {
            window.resize(gpui::size(gpui::px(1100.), gpui::px(300.)));
            let mut page = crate::app::sync::tests::page(0, false);
            page.shelves[0].items = (0..genres)
                .map(|genre| BrowseLink::new(format!("FEgenre{genre}"), "Genre").into())
                .collect();
            page.shelves[0].layout = crate::catalog::ShelfLayout::Grid;
            let mut moods = page.shelves[0].clone();
            moods.items.truncate(4);
            page.shelves.insert(0, moods);
            let link = BrowseLink::new("FEmusic_moods_and_genres", "Moods & genres");
            view.navigate(Route::Browse(link), cx);
            reply(view, page, cx);
        });
        ui.frame().await;
        for _ in 0..30 {
            ui.key("tab").await;
            ui.frame().await;
            if ui.update(|view, window, cx| {
                let list = &view.detail_list;
                list.focused_item(window, cx) == Some(list.state.item_count() - 1)
            }) {
                break;
            }
        }
        for _ in 1..genres {
            ui.key("tab").await;
            ui.frame().await;
        }
        ui.update(|view, _, _| {
            let list = &view.detail_list.state;
            let grid = list.bounds_for_item(list.item_count() - 1).unwrap();
            let viewport = list.viewport_bounds();
            assert!(
                grid.bottom() < viewport.bottom() + gpui::px(60.),
                "Tab must scroll to the last genres: {grid:?} in {viewport:?}"
            );
        });
    })
}

/// Presses the key until focus reaches the page list's item, checking that every step
/// stays on the list and moves the right way.
async fn walk_rows(
    window: gpui::WindowHandle<crate::app::Music>,
    cx: &mut gpui::AsyncApp,
    key_name: &'static str,
    item: usize,
) {
    let mut last = None;
    for _ in 0..200 {
        key(window, cx, key_name).await;
        // A Tab that brings the next item on screen moves focus a frame later.
        wait_for_presented_frame(window, cx).await;
        wait_for_presented_frame(window, cx).await;
        let focused = window
            .update(cx, |view, window, cx| {
                view.detail_list.focused_item(window, cx)
            })
            .unwrap();
        assert!(focused.is_some(), "{key_name} must stay on the page's rows");
        if let Some(last) = last {
            assert!(
                if key_name == "tab" {
                    focused >= last
                } else {
                    focused <= last
                },
                "{key_name} went from item {last:?} to {focused:?}"
            );
        }
        if focused == Some(item) {
            return;
        }
        last = Some(focused);
    }
    panic!("{key_name} never reached item {item}");
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_like_edits_keep_keyboard_focus_on_the_same_song() -> anyhow::Result<()> {
    check_cache_window(async |mut ui| {
        let song = ui.update(|view, _, cx| {
            view.account = None;
            view.clear_account_state(cx);
            let mut songs = crate::app::sync::tests::page(60, false).tracks();
            let song = songs.pop().unwrap();
            view.library.liked = songs.into();
            view.navigate(Route::Liked, cx);
            song
        });
        ui.frame().await;
        for _ in 0..100 {
            ui.key("tab").await;
            if ui
                .update(|view, window, cx| view.detail_list.focused_item(window, cx))
                .is_some()
            {
                break;
            }
        }
        let focused = ui.update(|view, window, cx| {
            assert_eq!(view.detail_list.focused_item(window, cx), Some(0));
            window.focused(cx).unwrap()
        });
        ui.update(|view, _, cx| view.toggle_like(&song, cx));
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert_eq!(view.detail_list.focused_item(window, cx), Some(1));
            assert!(focused.is_focused(window));
            view.detail_list.state.scroll_to_reveal_item(50);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert_eq!(view.detail_list.focused_item(window, cx), Some(1));
            assert!(!view.detail_list.shows(1));
            view.toggle_like(&song, cx);
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert_eq!(view.detail_list.focused_item(window, cx), Some(0));
            assert!(!view.detail_list.shows(0));
            assert!(focused.is_focused(window));
        });
    })
}

fn populate_guest_library(view: &mut crate::app::Music) {
    use crate::{
        app::sync::tests::page,
        catalog::{Collection, PlaylistTarget},
    };
    use std::sync::Arc;

    view.sidebar_collapsed = true;
    view.account = None;
    let mut saved: Vec<_> = (0..60)
        .map(|index| Collection {
            id: format!("VLPLsaved{index}"),
            title: format!("Saved playlist {index}"),
            subtitle: "Playlist".into(),
            thumbnail: None,
            details: Default::default(),
        })
        .collect();
    saved[1].details.play = PlaylistTarget::from_navigation(&serde_json::json!({
        "watchPlaylistEndpoint": {"playlistId": "PLsaved1"}
    }))
    .map(Arc::new);
    view.library.saved = saved.into_iter().map(Arc::new).collect::<Vec<_>>().into();
    view.library.liked = page(60, false).tracks().into();
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn library_keeps_the_same_playlists_in_view_across_tiling_and_back() -> anyhow::Result<()> {
    use gpui::{ListOffset, px, size};

    check_cache_window(async |mut ui| {
        let wide = size(px(1470.), px(760.));
        ui.update(|view, window, cx| {
            populate_guest_library(view);
            window.resize(wide);
            view.navigate(Route::Saved, cx);
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            // Seven columns. The first card in this row is the 29th.
            view.detail_list.state.scroll_to(ListOffset {
                item_ix: 4,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert_eq!(view.detail_list.state.logical_scroll_top().item_ix, 4);
            view.navigate(Route::Liked, cx);
        });
        ui.frame().await;
        ui.update(|_, win, _| win.resize(size(px(436.), px(480.))));
        ui.frame().await;
        ui.key("alt-left").await;
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.route, Route::Saved));
            assert_eq!(
                view.detail_list.state.logical_scroll_top().item_ix,
                14,
                "Back lost the first visible playlist"
            );
        });
        for width in [560., 720., 940., 1240., 1470.] {
            ui.update(|_, win, _| win.resize(size(px(width), wide.height)));
            ui.frame().await;
        }
        ui.update(|view, _, _| {
            assert_eq!(
                view.detail_list.state.logical_scroll_top().item_ix,
                4,
                "resizing across several column counts lost the first playlist"
            )
        });
    })
}

/// The Library's grid of cards and a plain list of songs are long pages too: Tab carries
/// on past the cards and songs on screen, and Shift+Tab back.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn tab_walks_library_cards_and_liked_songs_below_the_screen() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        let window = ui.window;
        ui.update(|view, _, _| {
            populate_guest_library(view);
        });
        for (route, last, dimensions) in [
            (Route::Saved, None, size(px(436.), px(480.))),
            (Route::Liked, Some(30), size(px(1470.), px(760.))),
        ] {
            ui.update(|view, window, cx| {
                window.resize(dimensions);
                view.navigate(route, cx)
            });
            ui.frame().await;
            // Tab from the top of the page into its first row of cards or songs.
            let mut first = None;
            for _ in 0..100 {
                ui.key("tab").await;
                first = ui.update(|view, window, cx| view.detail_list.focused_item(window, cx));
                if first.is_some() {
                    break;
                }
            }
            assert_eq!(first, Some(0), "Tab must reach the page's first row");
            let last = if let Some(last) = last {
                last
            } else {
                // The second row already accepts Tab when only its top edge is on screen.
                walk_rows(window, ui.cx, "tab", 1).await;
                let check_ring = |ui: &mut super::NativeWindow<'_>, name| {
                    ui.update(|view, window, cx| {
                        assert_eq!(view.detail_list.focused_item(window, cx), Some(1));
                    });
                    let frame = super::render::capture_frame(window, ui.cx, name);
                    assert!(
                        frame.pixels().any(|p| p.0[..3] == [0x3e, 0xa6, 0xff]),
                        "Missing {name} focus ring"
                    );
                };
                check_ring(&mut ui, "play");
                // The buttons at opposite ends of the card no longer fit together.
                ui.update(|_, window, _| window.resize(size(px(436.), px(308.))));
                ui.frame().await;
                for (key, name) in [
                    ("tab", "more"),
                    ("tab", "title"),
                    ("shift-tab", "back-to-more"),
                ] {
                    ui.key(key).await;
                    check_ring(&mut ui, name);
                }
                ui.update(|view, _, _| view.detail_list.state.item_count() - 1)
            };
            walk_rows(window, ui.cx, "tab", last).await;
            ui.update(|view, _, _| {
                assert!(view.detail_list.shows(last), "the page must follow focus");
                assert!(
                    !view.detail_list.shows(0),
                    "item {last} must be below the first screen"
                );
            });
            walk_rows(window, ui.cx, "shift-tab", 0).await;
            ui.update(|view, _, _| assert!(view.detail_list.shows(0)));
        }
    })
}

/// Dragging selects past the visible end of a long link and goes on outside the field,
/// while a double-clicked word stays selected when the hand moves a little.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn dragging_selects_text_beyond_the_field() -> anyhow::Result<()> {
    use gpui::{px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(500.), px(800.)));
            view.share_track(&super::account::track("M_lVZIpgnjU"), window, cx);
        });
        ui.frame().await;
        let selection = |view: &mut crate::app::Music, cx: &gpui::App| {
            let Some(Overlay::Share(share)) = view.overlay_kind() else {
                panic!("Share is open");
            };
            share.link.read(cx).drawn_selection()
        };
        let (field, _) = ui.update(|view, _, cx| selection(view, cx));
        let start = point(field.left() + px(1.), field.center().y);

        ui.press(start).await;
        let beyond = point(field.right() + px(30.), field.bottom() + px(20.));
        for step in 0..20 {
            ui.drag_to(beyond + point(px((step % 2) as f32), px(0.)))
                .await;
        }
        ui.release(beyond);
        let (_, all) = ui.update(|view, _, cx| selection(view, cx));
        assert!(
            all.starts_with("https://") && all.contains("M_lVZIpgnjU"),
            "{all}"
        );
        ui.hover(start).await;
        let (_, after) = ui.update(|view, _, cx| selection(view, cx));
        assert_eq!(after, all, "releasing outside the field ends the drag");

        ui.click(start, gpui::MouseButton::Left);
        ui.frame().await;
        ui.second_press(start).await;
        let (_, word) = ui.update(|view, _, cx| selection(view, cx));
        assert!(word.len() > 1 && word.len() < all.len(), "{word}");
        ui.drag_to(start + point(px(1.), px(0.))).await;
        ui.release(start);
        let (_, after) = ui.update(|view, _, cx| selection(view, cx));
        assert_eq!(
            after, word,
            "a small movement keeps the double-clicked word"
        );
    })
}

/// A Share link too long for a narrow dialog shows its start, as on the web, when the
/// dialog opens, when Tab reaches it and when Copy selects it; End still reveals the rest.
/// Tab's selection waits on a focus event that an inactive window, like one in Xvfb
/// without a window manager, never sends.
#[test]
#[ignore = "requires a native window and isolated guest data"]
fn a_long_share_link_shows_its_start() -> anyhow::Result<()> {
    use gpui::{Focusable, px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            window.resize(size(px(500.), px(800.)));
            view.share_track(&super::account::track("M_lVZIpgnjU"), window, cx);
        });
        ui.frame().await;
        let link = |view: &crate::app::Music, window: &gpui::Window, cx: &gpui::App| {
            let Some(Overlay::Share(share)) = view.overlay_kind() else {
                panic!("Share is open");
            };
            let link = share.link.read(cx);
            (link.scroll_x(), link.focus_handle(cx).is_focused(window))
        };
        assert_eq!(
            ui.update(|v, w, cx| link(v, w, cx)),
            (px(0.), false),
            "on open"
        );
        // Tab past Close to Reddit, then shrink the row from four apps to three.
        for _ in 0..7 {
            ui.key("tab").await;
        }
        ui.update(|_, window, _| window.resize(size(px(360.), px(480.))));
        ui.frame().await;
        ui.update(|view, _, _| {
            let strip = &view.overlay_scroll;
            let reddit = strip.bounds_for_item(5).expect("Reddit");
            assert!(
                reddit.left() + strip.offset().x >= strip.bounds().left()
                    && reddit.right() + strip.offset().x <= strip.bounds().right(),
                "The focused sharing app must stay visible"
            );
        });
        // Pinterest, LinkedIn, then the link.
        for _ in 0..3 {
            ui.key("tab").await;
        }
        assert_eq!(
            ui.update(|v, w, cx| link(v, w, cx)),
            (px(0.), true),
            "after Tab"
        );
        ui.key("end").await;
        assert!(
            ui.update(|v, w, cx| link(v, w, cx)).0 > px(0.),
            "End shows the end"
        );
        ui.key("home").await;
        assert_eq!(
            ui.update(|v, w, cx| link(v, w, cx)).0,
            px(0.),
            "Home shows the start"
        );
        ui.key("end").await;
        ui.update(|view, _, cx| {
            if let Some(Overlay::Share(share)) = view.overlay_kind() {
                share.link.update(cx, |input, cx| input.select_all_text(cx));
            }
        });
        ui.frame().await;
        assert_eq!(
            ui.update(|v, w, cx| link(v, w, cx)).0,
            px(0.),
            "Copy's selection shows the start"
        );

        // Clicking the outer edge of Previous must scroll, not dismiss Share.
        let (edge, before) = ui.update(|view, _, _| {
            let strip = &view.overlay_scroll;
            let bounds = strip.bounds();
            (
                gpui::point(bounds.left() - px(32.), bounds.top() + px(36.)),
                strip.offset().x,
            )
        });
        ui.click(edge, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(matches!(view.overlay_kind(), Some(Overlay::Share(_))));
            assert!(view.overlay_scroll.offset().x > before);
        });
    })
}

/// `drop_overlay` tears down the whole `OpenOverlay` (placement and subscription) so a later
/// `CountryPicker` or `SignInPrompt` can never inherit coordinates from a dropped overlay.
#[test]
#[ignore = "requires an isolated native window"]
fn drop_overlay_clears_placement_and_subscription_before_next_overlay() -> anyhow::Result<()> {
    use crate::app::{OverlayPlacement, dialogs::SignInPrompt};
    use crate::catalog::{BrowseChoice, BrowseLink};
    use gpui::{Bounds, Subscription, point, px, size};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    check_cache_window(async |mut ui| {
        let dropped = Arc::new(AtomicBool::new(false));
        let mark_dropped = dropped.clone();
        ui.update(|view, window, cx| {
            view.page.countries = vec![BrowseChoice {
                label: "United States".into(),
                selected: true,
                target: BrowseLink::new("FEmusic_charts_us", "United States"),
            }];
            view.open_overlay(Overlay::Help, window, cx);
            let stale_bounds = Bounds::new(point(px(24.), px(32.)), size(px(40.), px(40.)));
            if let Some(overlay) = &mut view.overlay {
                overlay.placement = Some(OverlayPlacement::Button(stale_bounds));
                overlay._subscription = Some(Subscription::new(move || {
                    mark_dropped.store(true, Ordering::SeqCst);
                }));
            }
            view.drop_overlay(cx);
            assert!(view.overlay.is_none());
            assert!(
                dropped.load(Ordering::SeqCst),
                "drop_overlay must drop the overlay's subscription immediately"
            );

            // Opening a CountryPicker or SignInPrompt afterwards must not inherit the dropped
            // overlay's button coordinates.
            view.country_picker(window, cx);
            assert!(
                matches!(view.overlay_kind(), Some(Overlay::CountryPicker(_))),
                "CountryPicker should be open"
            );
            assert!(
                view.overlay
                    .as_ref()
                    .and_then(crate::app::OpenOverlay::button_bounds)
                    .is_none(),
                "CountryPicker must not inherit a dropped overlay's placement"
            );

            let stale_bounds = Bounds::new(point(px(80.), px(90.)), size(px(40.), px(40.)));
            if let Some(overlay) = &mut view.overlay {
                overlay.placement = Some(OverlayPlacement::Button(stale_bounds));
            }
            view.drop_overlay(cx);
            view.open_overlay(Overlay::SignInPrompt(SignInPrompt::Dislike), window, cx);
            assert!(
                view.overlay
                    .as_ref()
                    .and_then(|o| o.placement.as_ref())
                    .is_none(),
                "SignInPrompt must not inherit a dropped overlay's placement"
            );
        });
    })
}

/// Escape through `Music::key_down` closes the guide drawer via `close_guide_drawer` so focus
/// always returns to `guide_toggle`.
#[test]
#[ignore = "requires an isolated native window"]
fn escape_closes_guide_drawer_and_returns_focus_to_guide_toggle() -> anyhow::Result<()> {
    use gpui::{KeyDownEvent, Keystroke, Modifiers, px, size};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            window.resize(size(px(850.), px(600.)));
            view.guide_drawer = true;
            window.focus(&view.guide_focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(view.guide_drawer);
            assert!(view.guide_focus.contains_focused(window, cx));
            // Exercise Music::key_down's Escape path directly (not only the panel's listener).
            let escape = KeyDownEvent {
                keystroke: Keystroke {
                    key: "escape".into(),
                    modifiers: Modifiers::default(),
                    ..Default::default()
                },
                is_held: false,
                prefer_character_input: false,
            };
            view.key_down(&escape, window, cx);
            assert!(!view.guide_drawer, "Escape must close guide_drawer");
            assert!(
                view.guide_toggle.is_focused(window),
                "Escape must return focus to guide_toggle"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn a_held_key_keeps_changing_the_volume_but_mutes_and_changes_repeat_once() -> anyhow::Result<()> {
    use crate::library::Repeat;
    use gpui::{KeyDownEvent, Keystroke};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let mut hold = |view: &mut crate::app::Music, key: &'static str| {
                for is_held in [false, true, true] {
                    let event = KeyDownEvent {
                        keystroke: Keystroke::parse(key).unwrap(),
                        is_held,
                        prefer_character_input: false,
                    };
                    view.key_down(&event, window, cx);
                }
            };
            view.library.volume = 20.;
            hold(view, "=");
            assert_eq!(view.library.volume, 50.);
            hold(view, "m");
            assert!(view.library.muted);
            view.library.repeat = Repeat::Off;
            hold(view, "r");
            assert_eq!(view.library.repeat, Repeat::All);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window"]
fn digit_keys_seek_by_percentage_and_c_toggles_available_captions() -> anyhow::Result<()> {
    use gpui::{Context, KeyDownEvent, Keystroke, Window};

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let mut songs = crate::app::sync::tests::page(1, false).tracks();
            songs[0].duration = Some(200);
            view.library.queue.replace(songs, 0);
            view.position = 20.;
            view.keep_stopped_position();

            let press = |view: &mut crate::app::Music,
                         key: &'static str,
                         window: &mut Window,
                         cx: &mut Context<crate::app::Music>| {
                let event = KeyDownEvent {
                    keystroke: Keystroke::parse(key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                view.key_down(&event, window, cx);
            };

            press(view, "5", window, cx);
            assert_eq!(view.seek_position(), 100.);
            press(view, "9", window, cx);
            assert_eq!(view.seek_position(), 180.);
            press(view, "0", window, cx);
            assert_eq!(view.seek_position(), 0.);

            // c does not flip captions when the track has no captions.
            view.library.captions = false;
            view.library.video = false;
            press(view, "c", window, cx);
            assert!(!view.library.captions);

            // c toggles captions when playing a video with captions.
            view.library.video = true;
            view.active_id = Some(7);
            view.captions_track = Some(7);
            press(view, "c", window, cx);
            assert!(view.library.captions);
            press(view, "c", window, cx);
            assert!(!view.library.captions);
        });
    })
}
