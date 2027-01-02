use crate::{
    app::{CatalogTarget, Music, Playback, Route, Startup},
    auth,
    catalog::{BrowseLink, Catalog, Track},
    queue_source::{CollectionPlayback, PageRequest, PlaybackOrder},
};
use anyhow::{Context as _, Result, ensure};
use gpui::{AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};
use std::time::{Duration, Instant, SystemTime};
use std::{collections::HashSet, path::PathBuf};

fn continuation_page(indices: std::ops::Range<usize>, token: Option<&str>) -> crate::catalog::Page {
    crate::app::sync::tests::response(&[("Songs", indices.collect())], token, true)
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn guest_history_follows_started_songs_without_reloading() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.clear_account_state(cx);
            let songs = view.page.tracks()[..2].to_vec();
            view.library.queue.replace(songs.clone(), 0);
            view.navigate(Route::Recent, cx);
            assert!(view.guest_empty_prompt());
            for track_id in 1..=2 {
                view.library.queue.select(track_id as usize - 1);
                view.active_id = Some(track_id);
                view.player_event(
                    crate::player::PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                assert!(!view.guest_empty_prompt());
                assert!(
                    view.page
                        .tracks()
                        .iter()
                        .eq(view.library.recent.iter().map(AsRef::as_ref))
                );
            }
            assert_eq!(view.page.tracks(), [songs[1].clone(), songs[0].clone()]);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn signing_in_ends_the_age_check() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            let signed_in = view.account.take();
            view.library.queue.replace(view.page.tracks(), 0);
            view.active_id = Some(1);
            view.player_event(
                crate::player::PlayerEvent::AgeRestricted { track_id: 1 },
                cx,
            );
            assert!(view.age_restricted.is_some());
            view.account = signed_in;
            view.clear_account_state(cx);
            assert!(view.age_restricted.is_none());
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn paused_watch_history_records_and_reports_no_play() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.library.pause_history = true;
            let (commands, reports) = async_channel::bounded(8);
            view.account_commands = commands;
            let songs = view.page.tracks()[..2].to_vec();
            let recent = view.library.recent.clone();
            for track_id in 1..=2 {
                if track_id == 2 {
                    view.account = None;
                    view.clear_account_state(cx);
                }
                view.library
                    .queue
                    .replace(songs.clone(), track_id as usize - 1);
                view.active_id = Some(track_id);
                view.player_event(
                    crate::player::PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
            }
            assert!(
                reports.try_recv().is_err(),
                "Signed in, YouTube hears of no play"
            );
            assert_eq!(
                view.library.recent, recent,
                "Signed out, History keeps no play"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop and libmpv; stopped player, null audio, synthetic radio"]
fn next_reaches_radio_past_a_disliked_queue_tail() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| check_radio_tail(view, cx));
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn removing_the_only_queued_song_moves_on_to_autoplay() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let songs = continuation_page(0..3, None).tracks();
            for (autoplay, paused, expected) in [
                (true, false, &["Song 2"][..]),
                (true, true, &["Song 2"]),
                (false, false, &[]),
            ] {
                let (player, _requests) = crate::player::record_play_requests();
                super::isolate_playback(view);
                view.account = None;
                view.player = Some(player);
                view.library.autoplay = autoplay;
                view.library.queue.replace(vec![songs[0].clone()], 0);
                view.play_current_at(None, paused, crate::watch::WatchMode::Details, cx);
                view.autoplay_tracks = songs[1..].to_vec().into();
                view.remove_queue_track(0, cx);
                let titles: Vec<_> = view
                    .library
                    .queue
                    .tracks
                    .iter()
                    .map(|track| track.title.as_str())
                    .collect();
                assert_eq!(titles, expected);
                if autoplay {
                    assert_eq!(view.library.queue.index, Some(0));
                    assert_ne!(view.playback, Playback::Stopped);
                    assert_eq!(view.playback.is_paused(), paused);
                    assert_eq!(view.autoplay_tracks.len(), 1);
                } else {
                    assert_eq!(view.playback, Playback::Stopped);
                }
            }
        });
    })
}

fn check_radio_tail(view: &mut Music, cx: &mut gpui::Context<Music>) {
    use crate::{
        app::{PlaybackQuery, PlaybackResult},
        catalog::Rating,
        player::{Player, PlayerOptions},
        queue_source::tests::watch,
        watch::WatchPage,
    };

    view.account = None;
    view.account_operation = None;
    view.startup_settled = false; // Do not prepare synthetic song IDs for playback.
    view.library.autoplay = true;
    view.player = Some(
        Player::new(PlayerOptions {
            audio_output: Some("null".into()),
            volume: 0.,
            ..Default::default()
        })
        .unwrap(),
    );
    // Inspect the real continuation requests and answer them locally.
    let (jobs, pending) = async_channel::bounded(1);
    view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
    let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc", "ddddddddddd"];
    let songs = watch(&ids, None, None).queue;
    view.ratings.insert(songs[1].id.clone(), Rating::Dislike);
    view.ratings.insert(songs[3].id.clone(), Rating::Dislike);
    for tail in 0..=8 {
        for paged in [false, true] {
            view.stop_playback(cx);
            let mut tracks = vec![songs[0].clone()];
            tracks.extend(std::iter::repeat_n(songs[1].clone(), tail));
            view.library.queue.replace(tracks, 0);
            view.now_playing = Some(if paged {
                watch(&ids[..1], Some("page-1"), None)
            } else {
                watch(&[ids[0], ids[2]], None, None)
            });
            view.extend_autoplay(cx);

            assert!(view.transport().can_go_next, "tail={tail} paged={paged}");
            view.skip_next(cx);
            if paged {
                assert_eq!(
                    view.transport().status,
                    crate::media_controls::PlaybackStatus::Stopped,
                    "Next while stopped must keep Play available during the recommendation request"
                );
                view.desktop_event(crate::media_controls::Event::Pause, cx);
                // The first page has no playable recommendation either.
                for (token, song, more) in [
                    ("page-1", &songs[3], Some("page-2")),
                    ("page-2", &songs[2], None),
                ] {
                    let job = view.playback_jobs.captured().try_recv().unwrap();
                    assert!(matches!(job.query, PlaybackQuery::More(c) if c.token() == token));
                    view.playback_result(
                        PlaybackResult::More {
                            id: job.id,
                            session_rejected: false,
                            result: Ok(WatchPage {
                                queue: vec![song.clone()],
                                continuation: watch(&ids[..1], more, None).continuation,
                                ..Default::default()
                            }),
                        },
                        cx,
                    );
                }
            }
            assert_eq!(
                view.library.queue.current(),
                Some(&songs[2]),
                "tail={tail} paged={paged}"
            );
            assert_eq!(view.playback, Playback::Stopped);
            assert!(view.pending_advance.is_none());
        }
    }
}

/// Autoplay starts from the song's details, so they load again when they failed the first time.
#[test]
#[ignore = "requires an isolated desktop; no player, synthetic queue and autoplay"]
fn autoplay_continues_after_a_songs_details_failed_to_load() -> Result<()> {
    use crate::{
        app::{PlaybackJob, PlaybackQuery},
        queue_source::tests::watch,
        watch::WatchMode,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            view.library.repeat = crate::library::Repeat::Off;
            let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb"];
            let details = |view: &Music| -> PlaybackJob {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(
                    &job.query,
                    PlaybackQuery::Watch { track, mode: WatchMode::Details } if track.id == ids[0]
                ));
                job
            };
            let fail = |view: &mut Music, cx: &mut gpui::Context<Music>| {
                let job = details(view);
                view.playback_result(job.watch_result(Err(anyhow::anyhow!("offline"))), cx);
            };

            view.play_track(watch(&ids[..1], None, None).queue.remove(0), cx);
            fail(view, cx);
            assert!(view.transport().can_go_next);
            view.next(true, cx);
            fail(view, cx);
            assert_eq!(view.playback, Playback::Stopped, "a second failure ends it");
            assert!(view.playback_jobs.captured().try_recv().is_err());

            view.toggle_play(cx);
            fail(view, cx);
            view.next(true, cx);
            let job = details(view);
            view.playback_result(job.watch_result(Ok(watch(&ids, None, None))), cx);
            assert_eq!(view.library.queue.current().unwrap().id, ids[1]);
            assert!(view.active_id.is_some());
        });
    })
}

/// The next song still starts when Song or Video is chosen while autoplay looks for it.
#[test]
#[ignore = "requires an isolated desktop; no player, synthetic autoplay"]
fn autoplay_continues_after_switching_versions_while_it_waits() -> Result<()> {
    use crate::{app::PlaybackQuery, queue_source::tests::watch, watch::MediaPair};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            view.library.video = false;
            view.library.repeat = crate::library::Repeat::Off;
            let [song, video] = ["aaaaaaaaaaa", "vvvvvvvvvvv"];
            let details = |view: &Music, id: &str| {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(&job.query, PlaybackQuery::Watch { track, .. } if track.id == id));
                job
            };
            let pair = watch(&[song, video], None, None).queue;

            view.play_track(pair[0].clone(), cx);
            details(view, song);
            view.watch_pending = None;
            view.media_pair = Some(Box::new(MediaPair {
                song: pair[0].clone(),
                video: pair[1].clone(),
            }));
            view.next(true, cx);
            assert!(view.active_id.is_none());
            assert!(matches!(view.playback, Playback::Loading { .. }));
            details(view, song);

            view.set_video_mode(true, cx);
            let job = details(view, video);
            let reply = watch(&[video, "bbbbbbbbbbb"], None, None);
            view.playback_result(job.watch_result(Ok(reply)), cx);
            assert_eq!(view.library.queue.current().unwrap().id, "bbbbbbbbbbb");
            assert!(view.active_id.is_some());
        });
    })
}

/// A recommendation page with no playable rows ends autoplay instead of requesting page after
/// page while Next waits.
#[test]
#[ignore = "requires an isolated desktop; no player, synthetic radio"]
fn radio_page_without_playable_rows_ends_autoplay() -> Result<()> {
    use crate::{
        app::{PlaybackQuery, PlaybackResult},
        queue_source::tests::watch,
        watch::WatchPage,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            let ids = ["aaaaaaaaaaa"];
            view.library.queue.replace(watch(&ids, None, None).queue, 0);
            view.now_playing = Some(watch(&ids, Some("page-1"), None));
            view.extend_autoplay(cx);
            view.skip_next(cx);

            let job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(job.query, PlaybackQuery::More(c) if c.token() == "page-1"));
            view.playback_result(
                PlaybackResult::More {
                    id: job.id,
                    session_rejected: false,
                    result: Ok(WatchPage {
                        continuation: watch(&ids, Some("page-2"), None).continuation,
                        ..Default::default()
                    }),
                },
                cx,
            );
            assert!(view.radio.is_none());
            assert!(view.playback_jobs.captured().try_recv().is_err());
            assert!(view.pending_advance.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic queue and autoplay"]
fn removing_the_playing_last_row_moves_on_like_next() -> Result<()> {
    use crate::{library::Repeat, queue_source::tests::watch};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            view.player = None;
            view.library.autoplay = true;
            let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc", "ddddddddddd"];
            let songs = watch(&ids, None, None).queue;
            let radio = watch(&ids[..1], Some("page-1"), None).continuation;
            for (repeat, next, autoplay) in [
                (Repeat::Off, &songs[3], vec![]),
                (Repeat::All, &songs[0], vec![songs[3].clone()]),
            ] {
                view.library.repeat = repeat;
                view.library.queue.replace(songs[..3].to_vec(), 2);
                view.autoplay_tracks = [songs[3].clone()].into();
                view.radio = radio.clone();
                view.active_id = Some(1);
                view.playback = Playback::Loaded {
                    paused: false,
                    buffering: false,
                };

                view.remove_queue_track(2, cx);
                assert_eq!(view.library.queue.current(), Some(next), "{repeat:?}");
                assert!(!view.library.queue.iter().any(|track| track == &songs[2]));
                assert_eq!(view.autoplay_tracks, autoplay, "{repeat:?}");
                assert!(view.radio.is_some(), "Autoplay keeps its next page");
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; recorded player, synthetic queue"]
fn removing_the_playing_row_wraps_to_the_only_playable_row_with_repeat_all() -> Result<()> {
    use crate::{catalog::Rating, library::Repeat, queue_source::tests::watch};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            view.library.autoplay = false;
            view.library.repeat = Repeat::All;
            let songs = watch(&["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"], None, None).queue;
            // A B with B playing, and A B C with B playing and C disliked.
            for (rows, disliked) in [(2, None), (3, Some(&songs[2]))] {
                view.stop_playback(cx);
                view.ratings.clear();
                if let Some(song) = disliked {
                    view.ratings.insert(song.id.clone(), Rating::Dislike);
                }
                let (player, requests) = crate::player::record_play_requests();
                view.player = Some(player);
                view.library.queue.replace(songs[..rows].to_vec(), 1);
                view.active_id = Some(1);
                view.playback = Playback::Loaded {
                    paused: false,
                    buffering: false,
                };

                view.remove_queue_track(1, cx);
                assert_eq!(view.library.queue.current(), Some(&songs[0]), "{rows}");
                assert_eq!(
                    requests(),
                    [(0., false)],
                    "Next from the removed row starts A ({rows} rows)"
                );
                assert_ne!(view.playback, Playback::Stopped, "{rows}");
                assert!(
                    !view.transport().can_go_next,
                    "Next still never restarts the only playable song ({rows} rows)"
                );
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; synthetic mix and queue responses"]
fn removing_an_old_queue_row_keeps_the_start_of_a_loading_mix() -> Result<()> {
    use crate::queue_source::{Worker, tests::watch};
    use gpui::MouseButton;

    super::navigation::check_cache_window(async |mut ui| {
        let mut selected = Vec::new();
        for (old_rows, incomplete, next) in [
            (2, false, false),
            (1, false, false),
            (1, true, false),
            (2, false, true),
        ] {
            let mix = watch(&["rrrrrrrrrrr", "sssssssssss"], None, None);
            let (job, events) = ui.update(|view, _, cx| {
                let (jobs, pending) = async_channel::bounded(1);
                view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
                view.account = None;
                view.account_operation = None;
                view.player = None;
                view.library.repeat = crate::library::Repeat::Off;
                view.library.autoplay = false;
                let (source, events) =
                    Worker::with_page_loader(|| Ok(continuation_page(0..0, None)));
                view.queue_source = source;
                view.queue_source.replace_queue(
                    &mut view.library.queue,
                    &continuation_page(0..old_rows, incomplete.then_some("tail")),
                    0,
                    PageRequest::Collection("VLold".into()),
                    None,
                );
                view.start_queue(super::playlist("mix"), cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                if next {
                    view.next(false, cx);
                }
                (job, events)
            });
            ui.frame().await;
            let position = ui.update(|view, _, _| {
                let queue = view.player_page.queue_bounds.get();
                point(queue.left() + px(80.), queue.top() + px(28.))
            });
            ui.click(position, MouseButton::Right);
            ui.frame().await;
            ui.key("home").await;
            for _ in 0..5 {
                ui.key("down").await;
            }
            ui.key("enter").await;
            let reopened = ui.update(|view, _, _| {
                assert_eq!(view.library.queue.tracks.len(), old_rows - 1);
                view.queue_source.can_continue()
            });
            if reopened {
                let event = events.recv().await.unwrap();
                ui.update(|view, _, cx| view.queue_source_result(event, cx));
            }
            ui.update(|view, _, cx| {
                view.playback_result(job.watch_result(Ok(mix)), cx);
                selected.push((
                    view.library.queue.current().map(|track| track.id.clone()),
                    reopened,
                ));
            });
        }
        assert_eq!(
            selected,
            ["rrrrrrrrrrr", "rrrrrrrrrrr", "rrrrrrrrrrr", "sssssssssss"]
                .map(|id| (Some(id.to_owned()), false)),
            "Remove only affects the old queue. An explicit Next advances the new mix."
        );
    })
}

#[test]
#[ignore = "requires an isolated desktop; recorded player commands and synthetic watch details"]
fn a_song_waiting_for_play_loads_its_player_page() -> Result<()> {
    use crate::{
        app::PlaybackQuery,
        library::{LibraryWriter, Store},
        queue_source::tests::watch,
        watch::{Watch, WatchMode},
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
                view.account = None;
                view.account_operation = None;
                view.startup_settled = false;
                view.player = None;
                view.library.autoplay = true;
                let (jobs, pending) = async_channel::bounded(1);
                view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
                let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc", "ddddddddddd"];
                let songs = watch(&ids, None, None).queue;
                let details = |current: usize| Watch {
                    current: Some(songs[current].clone()),
                    current_index: Some(0),
                    queue: songs[current..].to_vec(),
                    source: Some(format!("{} Mix", ids[current])),
                    lyrics: Some("MPLYt_lyrics".into()),
                    related: Some("MPTRt_related".into()),
                    comments: crate::catalog::Continuation::from_response(
                        "comments",
                        &serde_json::json!({}),
                        None,
                    )
                    .ok(),
                    alternatives: None,
                    continuation: None,
                    source_target: None,
                    chips: Vec::new(),
                    shuffle: None,
                };

                // A restored song, then Next before Play, each wait stopped for Play.
                let data = tempfile::tempdir().unwrap();
                let library_path = data.path().join("library.json");
                for (queue, select, current) in [(1, false, 0), (2, true, 1)] {
                    view.stop_playback(cx);
                    view.library.queue.replace(songs[..queue].to_vec(), 0);
                    if queue == 1 {
                        let (mut store, _) = Store::open(library_path.clone()).unwrap();
                        store.save(&view.library).unwrap();
                        view.store = Some(LibraryWriter::new(store).0);
                    }
                    if select {
                        view.next(false, cx);
                    } else {
                        view.load_current_details(cx);
                    }
                    let job = view.playback_jobs.captured().try_recv().unwrap();
                    assert!(matches!(
                        &job.query,
                        PlaybackQuery::Watch { track, mode: WatchMode::Details } if track.id == ids[current]
                    ));
                    view.playback_result(job.watch_result(Ok(details(current))), cx);

                    assert_eq!(view.playback, Playback::Stopped, "Details must not start the song");
                    assert!(view.active_id.is_none());
                    assert_eq!(view.library.queue.current(), Some(&songs[current]));
                    let watch = view.current_watch().expect("The waiting song has its details");
                    assert!(watch.lyrics.is_some() && watch.related.is_some() && watch.comments.is_some());
                    if queue == 1 {
                        assert_eq!(view.library.queue.playing_from.as_deref(), Some("aaaaaaaaaaa Mix"));
                        drop(view.store.take());
                        let (_, saved) = Store::open(library_path.clone()).unwrap();
                        assert_eq!(saved.queue.playing_from.as_deref(), Some("aaaaaaaaaaa Mix"));
                    }
                    assert_eq!(view.autoplay_tracks.front(), songs.get(current + 1));
                    assert!(view.playback_jobs.captured().is_empty());
                }

                // Go back and press Play while the first song's details are still loading.
                let (player, plays) = crate::player::record_play_requests();
                view.player = Some(player);
                view.previous(cx);
                let loading = view.playback_jobs.captured().try_recv().unwrap();
                view.toggle_play(cx);
                assert_eq!(plays(), [(0., false)]);
                view.playback_result(loading.watch_result(Ok(details(0))), cx);
                assert!(view.current_watch().is_some(), "Play discarded the pending details");
                assert!(view.playback_jobs.captured().is_empty());
            });
    })
}

#[test]
#[ignore = "requires an isolated desktop, private D-Bus and libmpv; no audio playback"]
fn now_playing_keeps_artist_links_missing_from_watch_details() -> Result<()> {
    use super::navigation::check_cache_window;
    use crate::app::{PlaybackResult, QueueUpdate};
    use crate::watch::Watch;
    use std::sync::atomic::Ordering;

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let artists = [
                BrowseLink::new("UCfirst", "First Artist"),
                BrowseLink::new("UCsecond", "Second Artist"),
            ];
            let album = BrowseLink::new("MPREalbum", "Album");
            use crate::app::playback::queue::artist_links::{run, search, watch};
            use serde_json::json;
            let queued = search(&[
                run("First Artist", "UCfirst", "catalog"),
                json!({"text":" & "}),
                run("Second Artist", "UCsecond", "catalog"),
            ]);
            for known in [&artists[..0], &artists[..1], &artists[1..]] {
                let mut expected = artists.to_vec();
                let issued_artist = |artist: &BrowseLink| {
                    if known.contains(artist) {
                        run(&artist.title, &artist.id, "from-watch")
                    } else {
                        json!({"text":artist.title})
                    }
                };
                let issued = watch(&[
                    issued_artist(&artists[0]),
                    json!({"text":" & "}),
                    issued_artist(&artists[1]),
                    json!({"text":" • "}),
                    run("Album", "MPREalbum", "album"),
                    json!({"text":" • 2024"}),
                ]);
                for link in &mut expected {
                    link.params = Some(
                        if known.contains(link) {
                            "from-watch"
                        } else {
                            "catalog"
                        }
                        .into(),
                    );
                }
                let mut album = album.clone();
                album.params = Some("album".into());
                expected.push(album);
                view.library.queue.replace(vec![queued.clone()], 0);
                view.playback_result(
                    PlaybackResult::Watch {
                        id: view.playback_generation.load(Ordering::Relaxed),
                        account_revision: view.account_revision,
                        update: QueueUpdate::Preserve,
                        collection: None,
                        result: Ok(Box::new(Watch {
                            current: Some(issued),
                            current_index: Some(0),
                            ..Watch::default()
                        })),
                        session_rejected: false,
                    },
                    cx,
                );
                let scratch = tempfile::tempdir().unwrap();
                let file = scratch.path().join("library.json");
                let (mut store, _) = crate::library::Store::open(file.clone()).unwrap();
                store.save(&view.library).unwrap();
                let (_, restored) = crate::library::Store::open(file).unwrap();
                let restored = restored.queue.current().unwrap();
                assert_eq!(restored.album.as_deref(), Some("Album"));
                let saved = crate::catalog::CreditRun::join(
                    restored.artist_runs(),
                    [Some(restored.album_run("Album"))],
                );
                let issued = view.current_watch().unwrap().current.as_ref().unwrap();
                for runs in [issued.visible_runs(), saved] {
                    assert_eq!(
                        runs.into_iter()
                            .filter_map(|r| r.link().cloned())
                            .collect::<Vec<_>>(),
                        expected
                    );
                }
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop, private D-Bus and libmpv; no audio playback"]
fn a_playing_songs_menu_stays_open_when_its_details_arrive() -> Result<()> {
    use super::navigation::check_cache_window;
    use crate::app::{PlaybackResult, QueueUpdate};
    use crate::watch::Watch;
    use std::sync::atomic::Ordering;

    check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            view.account = None;
            view.library
                .queue
                .replace(view.page.tracks()[..2].to_vec(), 0);
            view.player_open = true;
            view.open_queue_menu(0, window, cx);
            let current = view.library.queue.current().cloned();
            view.playback_result(
                PlaybackResult::Watch {
                    id: view.playback_generation.load(Ordering::Relaxed),
                    account_revision: view.account_revision,
                    update: QueueUpdate::Preserve,
                    collection: None,
                    result: Ok(Box::new(Watch {
                        current,
                        current_index: Some(0),
                        ..Watch::default()
                    })),
                    session_rejected: false,
                },
                cx,
            );
        });
        ui.frame().await;
        ui.update(|view, _, _| {
            assert!(
                view.overlay.is_some(),
                "Loading a song's details must not close its menu"
            );
        });
        ui.key("home").await;
        for _ in 0..5 {
            ui.key("down").await;
        }
        ui.key("enter").await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.library
                    .queue
                    .tracks
                    .iter()
                    .map(|track| track.title.as_str())
                    .collect::<Vec<_>>(),
                ["Song 2"],
                "Remove from queue must still be in the menu"
            );
        });
    })
}

#[cfg(target_os = "linux")]
fn start_sampled_song(view: &mut Music, cx: &mut gpui::Context<Music>) {
    use crate::player::PlayerEvent;

    let mut songs = continuation_page(0..1, None).tracks();
    songs[0].duration = Some(180);
    view.library.queue.replace(songs, 0);
    view.play_current(cx);
    let track_id = view.active_id.unwrap();
    view.player_event(
        PlayerEvent::Started {
            track_id,
            paused: false,
            captions: false,
            live: false,
        },
        cx,
    );
    for seconds in [9., 10.] {
        view.player_event(PlayerEvent::Position { track_id, seconds }, cx);
    }
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn changing_quality_between_samples_keeps_the_running_position() -> Result<()> {
    use crate::player::{AudioQuality, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = record_play_requests();
        ui.update(|view, _, cx| {
            view.account = None;
            view.media_controls = Some(crate::media_controls::MediaControls::new().unwrap());
            view.player = Some(player);
            view.library.quality = AudioQuality::Normal;
            start_sampled_song(view, cx);
        });
        assert_eq!(requests(), [(0., false)]);
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(150))
            .await;
        ui.update(|view, _, cx| view.set_audio_quality(AudioQuality::High, cx));
        let replay = requests();
        assert!(
            matches!(replay.as_slice(), [(start, false)] if *start >= 10.1),
            "{replay:?}"
        );
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn quitting_between_position_samples_saves_the_running_clock() -> Result<()> {
    use crate::{
        app::{CatalogRequests, lifecycle},
        library::Store,
        player::record_play_requests,
    };

    super::run_window_test("Quit during playback", None, |cx| {
        let (player, requests) = record_play_requests();
        lifecycle::open(cx, |window, cx| {
            let mut view = Music::new_with_workers(
                Startup::Guest,
                window,
                cx,
                |_| Ok(player),
                crate::account::start,
                |_| CatalogRequests::new(),
            );
            start_sampled_song(&mut view, cx);
            view
        })
        .unwrap();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            drop(requests);
        })
    })?;
    let (_, saved) = Store::load()?;
    let position = saved.last_position.context("missing resume position")?;
    ensure!(
        position.seconds >= 10.1,
        "saved the last sample: {position:?}"
    );
    Ok(())
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[ignore = "requires an isolated desktop; synthetic update swap lock only"]
fn quitting_waits_for_linux_file_swap_before_quit_timeout() -> Result<()> {
    use crate::{
        app::{CatalogRequests, lifecycle},
        player::record_play_requests,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let finished = Arc::new(AtomicBool::new(false));
    let mark = finished.clone();
    let (started_tx, started_rx) = mpsc::channel();
    let swap = std::thread::spawn(move || {
        let _replacing = crate::updates::finish_staged_update();
        let _ = started_tx.send(());
        std::thread::sleep(Duration::from_millis(250));
        mark.store(true, Ordering::SeqCst);
    });
    started_rx.recv().context("swap lock did not start")?;

    super::run_window_test("Quit during Linux update swap", None, |cx| {
        let (player, _requests) = record_play_requests();
        lifecycle::open(cx, |window, cx| {
            Music::new_with_workers(
                Startup::Guest,
                window,
                cx,
                |_| Ok(player),
                crate::account::start,
                |_| CatalogRequests::new(),
            )
        })
        .unwrap();
        cx.spawn(async move |_| {})
    })?;
    ensure!(
        finished.load(Ordering::SeqCst),
        "quitting returned before the in-flight Linux update finished replacing files"
    );
    swap.join().ok();
    Ok(())
}

#[test]
#[ignore = "requires an isolated desktop; synthetic player startup failure"]
fn play_after_navigation_shows_why_the_player_could_not_start() -> Result<()> {
    use crate::app::{CatalogRequests, lifecycle};

    const CAUSE: &str = "Missing audio helper. Install it, then restart the app.";
    super::run_window_test("Player startup failure", None, |cx| {
        let window = lifecycle::open(cx, |window, cx| {
            Music::new_with_workers(
                Startup::Guest,
                window,
                cx,
                |_| anyhow::bail!(CAUSE),
                crate::account::start,
                |_| CatalogRequests::new(),
            )
        })
        .unwrap();
        cx.spawn(async move |cx| {
            window
                .update(cx, |view, _, cx| {
                    assert_eq!(view.error.as_deref(), Some(CAUSE));
                    view.navigate(Route::Saved, cx);
                    assert!(view.error.is_none());
                    view.library
                        .queue
                        .replace(continuation_page(0..1, None).tracks(), 0);
                    view.toggle_play(cx);
                    assert_eq!(view.error.as_deref(), Some(CAUSE));
                })
                .unwrap();
        })
    })
}

#[test]
#[ignore = "requires an isolated desktop and libmpv; invalid audio option, no playback"]
fn play_after_navigation_preserves_a_failed_player_thread_start() -> Result<()> {
    use crate::{
        app::{CatalogRequests, lifecycle},
        player::Player,
    };

    super::run_window_test("Player thread startup failure", None, |cx| {
        let window = lifecycle::open(cx, |window, cx| {
            Music::new_with_workers(
                Startup::Guest,
                window,
                cx,
                |mut options| {
                    options.audio_output = Some("null\0".into());
                    options.volume = 0.;
                    Player::with_extractor(options, PathBuf::from("unused"))
                },
                crate::account::start,
                |_| CatalogRequests::new(),
            )
        })
        .unwrap();
        cx.spawn(async move |cx| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let cause = loop {
                if let Some(error) = window.update(cx, |view, _, _| view.error.clone()).unwrap() {
                    assert!(error.starts_with("Invalid mpv startup option"), "{error}");
                    break error;
                }
                assert!(Instant::now() < deadline, "Missing player startup error");
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            };
            window
                .update(cx, |view, _, cx| {
                    view.navigate(Route::Saved, cx);
                    assert!(view.error.is_none());
                    view.library
                        .queue
                        .replace(continuation_page(0..1, None).tracks(), 0);
                    view.toggle_play(cx);
                    assert_eq!(view.error.as_ref(), Some(&cause));
                })
                .unwrap();
        })
    })
}

#[test]
#[ignore = "requires an isolated desktop, private D-Bus and libmpv; uses null audio"]
fn restored_song_preparation_preserves_the_player_startup_error() -> Result<()> {
    use super::navigation::{check_cache_window, reply};
    use crate::player::{Player, PlayerEvent, PlayerOptions};

    check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.startup_settled = false;
            view.navigate(Route::Home, cx);
            let page = continuation_page(0..1, None);
            view.library.queue.replace(page.tracks(), 0);
            let mut player = Player::new(PlayerOptions {
                audio_output: Some("null".into()),
                volume: 0.,
                ..Default::default()
            })
            .unwrap();
            player.shutdown().unwrap();
            view.player = Some(player);
            let error = "Could not initialize mpv";
            view.player_event(
                PlayerEvent::Error {
                    track_id: None,
                    message: error.into(),
                    lookup_failed: false,
                },
                cx,
            );

            reply(view, page, cx);
            assert_eq!(view.error.as_deref(), Some(error));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn stopped_seeks_follow_the_selected_track_and_its_saved_progress() -> Result<()> {
    use crate::app::{AccountOperation, PendingAdvance, PlaybackIntent, QueueAdvance};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.library.autoplay = false;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let mut songs = continuation_page(0..2, None).tracks();
            for song in &mut songs {
                song.duration = Some(180);
            }
            songs[1].details.episode = Some(Default::default());
            view.library
                .positions
                .set("guest", &songs[1], 24., 180., false);
            view.library.queue.replace(songs, 1);

            view.account_operation = Some(AccountOperation::Restoring(auth::Operation::default()));
            assert_eq!(
                view.seek_position(),
                0.,
                "hide guest progress during account restore"
            );
            view.seek_by(10., cx);
            assert_eq!(
                view.position, 0.,
                "no guest seek while restoring the account"
            );
            let advance = QueueAdvance {
                natural: false,
                playback: Playback::Stopped,
            };
            view.account_operation = Some(AccountOperation::RefreshFailed {
                resume: Some(PlaybackIntent::Advance(advance)),
            });
            view.seek_by(10., cx);
            assert_eq!(
                view.position, 0.,
                "Play will retry Next, not the old episode"
            );

            view.account_operation = None;
            view.seek_by(10., cx);
            assert_eq!(view.position, 34., "step from the episode's resume point");
            view.pending_advance = Some(PendingAdvance::Autoplay(advance));
            view.seek_by(10., cx);
            assert_eq!(
                view.position, 34.,
                "no seek while waiting for the next track"
            );
            view.pending_advance = None;

            view.previous(cx);
            assert!(requests().is_empty(), "Previous must stay silent");
            assert_eq!(view.library.queue.index, Some(1));
            view.toggle_play(cx);
            assert_eq!(
                requests(),
                [(0., false)],
                "Previous must rewind the episode"
            );

            view.stop_playback(cx);
            view.seek_current(34., cx);
            view.stop_playback(cx);
            assert_eq!(view.seek_position(), 34.);
            assert!(view.library.last_position.is_none());
            view.seek_current(0., cx);
            assert_eq!(view.seek_position(), 0.);
            view.seek_by(10., cx);
            assert_eq!(
                view.position, 10.,
                "rewinding overrides the saved episode time"
            );

            let episode = view.library.queue.current().unwrap().clone();
            view.remove_queue_track(1, cx);
            assert_eq!(view.library.positions.get("guest", &episode), 10.);
            view.seek_by(10., cx);
            view.toggle_play(cx);
            assert_eq!(requests(), [(10., false)], "seek the remaining song");

            view.stop_playback(cx);
            let song = view.library.queue.current().unwrap().clone();
            view.library.queue.replace(vec![song; 3], 2);
            view.seek_current(60., cx);
            view.remove_queue_track(0, cx);
            assert_eq!(view.playback_position(), 60., "the selected copy remains");

            view.remove_queue_track(1, cx);
            assert_eq!(view.playback_position(), 0.);
            view.toggle_play(cx);
            assert_eq!(requests(), [(0., false)], "the removed copy owned the seek");
            assert!(view.library.last_position.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn quitting_during_a_seek_restores_the_position_shown_in_the_player() -> Result<()> {
    use crate::library::{LibraryWriter, Store};
    use crate::player::PlayerEvent;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let mut songs = continuation_page(0..1, None).tracks();
            songs[0].duration = Some(360);
            songs[0].details.episode = Some(Box::default());
            view.library.queue.replace(songs, 0);
            for (started, failure) in [(false, false), (true, false), (true, true)] {
                view.play_current_at(Some(15.), true, crate::watch::WatchMode::Details, cx);
                let (store, _) = Store::load().unwrap();
                view.store = Some(LibraryWriter::new(store).0);
                view.save();
                if started {
                    let track_id = view.active_id.unwrap();
                    view.player_event(
                        PlayerEvent::Started {
                            track_id,
                            paused: true,
                            captions: false,
                            live: false,
                        },
                        cx,
                    );
                }
                let target = if started { 120. } else { 30. };
                view.seek_current(target, cx);
                assert_eq!(view.seek_position(), target);
                if failure {
                    view.player_event(
                        PlayerEvent::Error {
                            track_id: None,
                            message: "Playback failed during seek".into(),
                            lookup_failed: false,
                        },
                        cx,
                    );
                }
                let expected = if failure { 15. } else { target };
                assert_eq!(view.seek_position(), expected);
                view.finish_listening(false);
                drop(view.store.take());
                let (_, saved) = Store::load().unwrap();
                let episode = saved.queue.current().unwrap();
                assert_eq!(
                    saved.last_position.as_ref().map(|p| p.seconds),
                    Some(expected)
                );
                assert_eq!(saved.positions.get("guest", episode), expected);
                assert_eq!(saved.recent.len(), usize::from(started));
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn pausing_or_seeking_a_song_saves_the_queue_position_before_quit() -> Result<()> {
    use crate::{
        library::{LibraryWriter, Store},
        player::PlayerEvent,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let mut songs = continuation_page(0..1, None).tracks();
            songs[0].duration = Some(180);
            view.library.queue.replace(songs, 0);
            view.play_current(cx);
            let track_id = view.active_id.unwrap();
            view.player_event(
                PlayerEvent::Started {
                    track_id,
                    paused: false,
                    captions: false,
                    live: false,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::Position {
                    track_id,
                    seconds: 24.,
                },
                cx,
            );
            for (target, expected) in [(None, Some(24.)), (Some(67.), Some(67.)), (Some(0.), None)]
            {
                let (mut store, _) = Store::load().unwrap();
                store.save(&view.library).unwrap();
                view.store = Some(LibraryWriter::with_initial(store, view.library.clone()).0);
                let event = match target {
                    None => PlayerEvent::Paused {
                        track_id,
                        paused: true,
                    },
                    Some(seconds) => {
                        view.seek_current(seconds, cx);
                        PlayerEvent::SeekFinished {
                            track_id,
                            revision: view.pending_seek.unwrap().revision,
                            result: Ok(seconds),
                        }
                    }
                };
                view.player_event(event, cx);
                // Drain just the writer, without the final position update on quit.
                drop(view.store.take());
                let (_, saved) = Store::load().unwrap();
                let song = saved.queue.current().unwrap();
                let position = saved.last_position.as_ref().map(|p| p.seconds);
                assert_eq!(position, expected);
                assert_eq!(saved.positions.get("guest", song), 0.);
            }
        });
    })
}

/// The UI may already display the requested position before the actor gets the load.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn play_requests_use_the_latest_listening_position() -> Result<()> {
    use crate::{
        library::{LastPosition, LibraryWriter, Store},
        player::{AudioQuality, PlayerEvent, record_play_requests},
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb"];
            let mut songs = crate::queue_source::tests::watch(&ids, None, None).queue;
            songs[0].duration = Some(180);
            let episode = &mut songs[1];
            episode.details.episode = Some(Default::default());
            episode.duration = Some(100);
            view.library
                .positions
                .set("guest", episode, 24., 100., false);
            view.library.queue.replace(songs, 0);

            // A queue reopened at 0:00 has no saved position yet.
            view.seek_by(10., cx);
            assert_eq!(view.playback_position(), 10.);
            assert!(
                requests().is_empty(),
                "Seeking before Play must stay silent"
            );
            view.toggle_play(cx);
            assert_eq!(requests(), [(10., false)]);

            for seek in [None, Some(0.), Some(13.)] {
                for stop in [false, true] {
                    view.stop_playback(cx);
                    let checkpoint = LastPosition {
                        track_id: ids[0].into(),
                        seconds: 7.,
                        duration: None,
                    };
                    view.position = checkpoint.seconds;
                    view.listening.restored = Some(checkpoint.clone());
                    view.library.last_position = Some(checkpoint);
                    if let Some(seconds) = seek {
                        view.seek_current(seconds, cx);
                    }
                    if stop {
                        view.stop_playback(cx);
                    }
                    view.toggle_play(cx);
                    let start = if stop { 0. } else { seek.unwrap_or(7.) };
                    assert_eq!(requests(), [(start, false)], "seek={seek:?}, stop={stop}");
                }
            }

            view.desktop_event(crate::media_controls::Event::Pause, cx);
            view.skip_next(cx);
            assert_eq!(requests(), [(24., false)]);

            view.player_event(
                PlayerEvent::Started {
                    track_id: view.active_id.unwrap(),
                    paused: false,
                    captions: false,
                    live: false,
                },
                cx,
            );
            view.desktop_event(crate::media_controls::Event::Pause, cx);

            // Check the actual checkpoint before a clean shutdown can replace it.
            for (seeks, expected) in [([28., 30.], Some(30.)), ([12., 0.], None)] {
                let (mut store, _) = Store::load().unwrap();
                store.save(&view.library).unwrap();
                view.store = Some(LibraryWriter::with_initial(store, view.library.clone()).0);
                for seconds in seeks {
                    view.seek_current(seconds, cx);
                    let seek = view.pending_seek.unwrap();
                    view.player_event(
                        PlayerEvent::SeekFinished {
                            track_id: seek.track_id,
                            revision: seek.revision,
                            result: Ok(seconds),
                        },
                        cx,
                    );
                }
                drop(view.store.take());
                let (_, saved) = Store::load().unwrap();
                let episode = saved.queue.current().unwrap();
                assert_eq!(
                    saved.positions.get("guest", episode),
                    expected.unwrap_or(0.)
                );
                assert_eq!(
                    saved
                        .last_position
                        .map(|last| (last.track_id, last.seconds)),
                    expected.map(|seconds| (episode.id.clone(), seconds)),
                    "queue and episode must resume together"
                );
            }

            view.seek_current(32., cx);
            view.set_audio_quality(AudioQuality::Low, cx);
            assert_eq!(requests(), [(32., true)]);

            // A relaunch shows where the episode stopped and how long it is, as for songs.
            view.player_event(
                PlayerEvent::Position {
                    track_id: view.active_id.unwrap(),
                    seconds: 40.,
                },
                cx,
            );
            view.finish_listening(false);
            let last = view.library.last_position.clone().unwrap();
            assert_eq!(
                (last.track_id.as_str(), last.seconds, last.duration),
                (ids[1], 40., Some(100.))
            );

            // Moving the stopped episode before Play survives the song details loading.
            view.stop_playback(cx);
            view.position = last.seconds;
            view.listening.restored = Some(last);
            view.seek_current(70., cx);
            view.toggle_play(cx);
            assert_eq!(requests(), [(70., false)]);
            view.resume_account_position(cx);
            assert_eq!(view.position, 70.);

            // Listening while the episode's details load isn't a newer place to resume from.
            view.stop_playback(cx);
            view.library.queue.select(1);
            view.play_current(cx);
            let [(start, _)] = requests()[..] else {
                panic!("Expected one play")
            };
            view.position = start + 4.;
            view.resume_account_position(cx);
            assert_eq!(view.position, start + 4.);
            let episode = view.library.queue.current().unwrap().clone();
            view.library
                .positions
                .set("guest", &episode, 90., 100., false);
            view.resume_account_position(cx);
            assert_eq!(view.position, 90.);
            requests();

            // Choosing the restored song starts it over; only Play picks up where it stopped.
            view.stop_playback(cx);
            let song = view.library.queue.track(0).unwrap().clone();
            view.listening.restored = Some(LastPosition {
                track_id: song.id.clone(),
                seconds: 7.,
                duration: None,
            });
            view.play_track(song, cx);
            assert_eq!(requests(), [(0., false)]);
            view.library.queue.replace(vec![episode], 0);

            view.stop_playback(cx);
            let session = super::account::session("episode-resume");
            view.account = Some(super::account::connection(session.clone()));
            *view.session.write().unwrap() = Some(session.clone());
            view.library.positions.set(
                &session.resume_scope(),
                view.library.queue.current().unwrap(),
                42.,
                100.,
                false,
            );
            let (commands, pending) = async_channel::bounded(64);
            view.account_commands = commands;
            view.account_operation =
                Some(crate::app::AccountOperation::RefreshFailed { resume: None });
            view.toggle_play(cx);
            let crate::account::Command::Refresh { operation, .. } = pending.try_recv().unwrap()
            else {
                panic!("Play must retry the failed account refresh");
            };
            assert!(requests().is_empty(), "Playback must wait for the account");
            view.toggle_play(cx);
            view.account_event(
                crate::account::Event::Connected {
                    operation,
                    result: Ok(Some(super::account::connection(session.clone()))),
                    save_session: false,
                },
                Some(window),
                cx,
            );
            assert_eq!(
                requests(),
                [(42., true)],
                "Play after reconnect must resume the account's episode position and honor Pause"
            );

            view.stop_playback(cx);
            view.account_operation =
                Some(crate::app::AccountOperation::RefreshFailed { resume: None });
            view.toggle_play(cx);
            let crate::account::Command::Refresh { operation, .. } = pending.try_recv().unwrap()
            else {
                panic!("Play must reconnect before resuming the episode");
            };
            view.account_event(
                crate::account::Event::Connected {
                    operation,
                    result: Err("Offline".into()),
                    save_session: false,
                },
                Some(window),
                cx,
            );
            view.seek_current(0., cx);
            view.seek_by(10., cx);
            assert_eq!(
                view.playback_position(),
                10.,
                "step from the explicit rewind"
            );

            view.stop_playback(cx);
            let previous = super::account::session_for("old-episode-resume", "previous-user||");
            *view.session.write().unwrap() = Some(previous.clone());
            view.account = Some(super::account::connection(previous.clone()));
            view.library.positions.set(
                &previous.resume_scope(),
                view.library.queue.current().unwrap(),
                68.,
                100.,
                false,
            );
            view.account_operation = Some(crate::app::AccountOperation::Activating {
                operation: auth::Operation::default(),
                resume: None,
            });
            view.toggle_play(cx);
            assert!(
                requests().is_empty(),
                "Play must wait for credential activation"
            );
            view.account_event(
                crate::account::Event::PlaybackReported {
                    session: previous,
                    video_id: ids[1].into(),
                    result: Ok(()),
                    session_rejected: false,
                    watchtime: false,
                    resume_seconds: Some(61.),
                },
                Some(window),
                cx,
            );
            let Some(crate::app::AccountOperation::Activating { resume, .. }) =
                view.account_operation.take()
            else {
                panic!("Playback must still be waiting for credential activation");
            };
            *view.session.write().unwrap() = Some(session.clone());
            view.account = Some(super::account::connection(session));
            view.clear_account_state(cx);
            view.finish_account_playback(resume, false, cx);
            assert_eq!(
                requests(),
                [(42., false)],
                "Use the activated account's episode position"
            );
        });
    })
}

/// A failed history start sends no listening time YouTube would refuse, and a renewed session
/// keeps saving the resumed episode's position without a second history entry.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn account_listening_stops_after_a_failed_start_and_survives_renewal() -> Result<()> {
    use crate::{
        account::{Command, Event},
        app::{PlaybackIntent, PlaybackResume},
        player::{PlayerEvent, record_play_requests},
        watch::WatchMode,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let session = super::account::session("listening-before-renewal");
            *view.session.write().unwrap() = Some(session.clone());
            view.account = Some(super::account::connection(session.clone()));
            let (commands, pending) = async_channel::bounded(64);
            view.account_commands = commands;
            let mut songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            songs[0].details.episode = Some(Default::default());
            songs[0].duration = Some(100);
            let episode = songs[0].clone();
            view.library.queue.replace(songs, 0);
            view.toggle_play(cx);
            requests();
            let started = |view: &mut Music, cx: &mut gpui::Context<Music>| {
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                track_id
            };
            let listen = |view: &mut Music, seconds: &[f64], cx: &mut gpui::Context<Music>| {
                let track_id = view.active_id.unwrap();
                for &seconds in seconds {
                    view.player_event(PlayerEvent::Position { track_id, seconds }, cx);
                }
                view.player_event(
                    PlayerEvent::Paused {
                        track_id,
                        paused: true,
                    },
                    cx,
                );
            };

            started(view, cx);
            assert!(matches!(
                pending.try_recv(),
                Ok(Command::ReportPlayback { .. })
            ));
            view.account_event(
                Event::PlaybackReported {
                    session: session.clone(),
                    video_id: episode.id.clone(),
                    result: Err("synthetic history failure".into()),
                    session_rejected: false,
                    watchtime: false,
                    resume_seconds: None,
                },
                Some(window),
                cx,
            );
            let error = view.error.clone();
            assert!(
                error
                    .as_deref()
                    .is_some_and(|error| error.contains("synthetic history failure"))
            );
            listen(view, &[0.5, 1.], cx);
            assert!(
                pending.try_recv().is_err(),
                "No listening time may follow a failed history start"
            );
            assert_eq!(view.error, error, "The history failure stays visible");

            let renewed = super::account::session("listening-after-renewal");
            *view.session.write().unwrap() = Some(renewed.clone());
            view.account = Some(super::account::connection(renewed.clone()));
            view.finish_account_playback(
                Some(PlaybackIntent::Track(PlaybackResume {
                    video_id: episode.id.clone(),
                    position: Some(20.),
                    paused: false,
                    mode: WatchMode::Details,
                    watch: None,
                    record_history: false,
                    advance: None,
                })),
                true,
                cx,
            );
            assert_eq!(requests(), [(20., false)]);
            started(view, cx);
            assert!(
                pending.try_recv().is_err(),
                "The renewed play is already in history"
            );
            listen(view, &[40.], cx);
            view.finish_listening(false);
            assert_eq!(
                view.library
                    .positions
                    .get(&renewed.resume_scope(), &episode),
                40.,
                "The episode keeps saving where it stopped after the renewal"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn retry_video_preserves_the_paused_position_after_the_picture_drops() -> Result<()> {
    use crate::player::{PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = record_play_requests();
        let track_id = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.player = Some(player);
            view.library
                .queue
                .replace(continuation_page(0..2, None).tracks(), 0);
            view.library.video = true;
            view.player_open = true;
            view.play_current_at(Some(31.), true, crate::watch::WatchMode::Details, cx);
            let track_id = view.active_id.unwrap();
            view.player_event(
                PlayerEvent::Started {
                    track_id,
                    paused: true,
                    captions: false,
                    live: false,
                },
                cx,
            );
            view.player_event(PlayerEvent::VideoStreamInterrupted { track_id }, cx);
            track_id
        });
        ui.frame().await;
        assert_eq!(requests(), [(31., true)], "Keep the original paused stream");
        let retry = ui.update(|view, _, _| {
            let center = view.player_page.video_bounds.get().unwrap().center();
            point(center.x, center.y + px(25.))
        });
        ui.click(retry, gpui::MouseButton::Left);
        ui.frame().await;
        assert!(
            requests().is_empty(),
            "Retry must not replace the audio stream"
        );
        ui.update(|view, _, cx| {
            assert!(view.video_error.is_none());
            assert_eq!(view.active_id, Some(track_id));
            assert!(view.playback.is_paused());
            assert_eq!(view.playback_position(), 31.);
            view.next(false, cx);
            view.player_event(PlayerEvent::VideoStreamInterrupted { track_id }, cx);
            assert!(
                view.video_error.is_none(),
                "A late error must not cover the next song"
            );
        });
    })
}

/// A long stream can drop more than once. Each drop after real progress reopens it.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn interrupted_streams_reopen_after_progress_but_not_in_place() -> Result<()> {
    use crate::player::{PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.toggle_play(cx);
            requests();
            for (seek_to, seconds, reopened) in [
                (None, 600., true),
                (Some(120.), 155., true),
                (None, 1800., true),
                (Some(1900.), 1905., false),
            ] {
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                if let Some(seconds) = seek_to {
                    view.seek_current(seconds, cx);
                    let seek = view.pending_seek.unwrap();
                    view.player_event(
                        PlayerEvent::SeekFinished {
                            track_id,
                            revision: seek.revision,
                            result: Ok(seconds),
                        },
                        cx,
                    );
                }
                view.player_event(
                    PlayerEvent::StreamInterrupted {
                        track_id,
                        seconds,
                        no_audio_output: false,
                    },
                    cx,
                );
                if reopened {
                    assert_eq!(requests(), [(seconds, false)], "drop at {seconds}s");
                    assert_eq!(view.error, None);
                } else {
                    assert_eq!(requests(), []);
                    assert_eq!(
                        view.error.as_deref(),
                        Some("The stream stopped early. Press Play to try again.")
                    );
                    view.toggle_play(cx);
                    assert_eq!(requests(), [(seconds, false)], "Play resumes the song");
                }
            }
        });
    })
}

/// Losing the audio output mid-song keeps the usual reopen, then says why if it fails again.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn losing_the_audio_output_reopens_once_then_names_the_output() -> Result<()> {
    use crate::player::{NO_AUDIO_OUTPUT, PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.toggle_play(cx);
            let lose_output = |view: &mut Music, cx: &mut gpui::Context<Music>, seconds| {
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                view.player_event(
                    PlayerEvent::StreamInterrupted {
                        track_id,
                        seconds,
                        no_audio_output: true,
                    },
                    cx,
                );
            };
            requests();
            lose_output(view, cx, 90.);
            assert_eq!(requests(), [(90., false)], "The song reopens once");
            assert_eq!(view.error, None);
            lose_output(view, cx, 90.);
            assert_eq!(requests(), []);
            assert_eq!(view.error.as_deref(), Some(NO_AUDIO_OUTPUT));
            view.toggle_play(cx);
            assert_eq!(
                requests(),
                [(90., false)],
                "Play resumes where the song stopped"
            );
        });
    })
}

/// A reopen after the audio output was lost can fail at the stream lookup, before mpv
/// gets to fail on the output again. The output is still the reason nothing plays.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn a_failed_lookup_after_losing_the_audio_output_still_names_the_output() -> Result<()> {
    use crate::player::{NO_AUDIO_OUTPUT, PlayerEvent, record_play_requests};
    const STREAM_UNAVAILABLE: &str =
        "YouTube could not provide this stream. Try another track or update yt-dlp.";

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            let fail =
                |view: &mut Music, cx: &mut gpui::Context<Music>, message: &str, lookup_failed| {
                    view.player_event(
                        PlayerEvent::Error {
                            track_id: view.active_id,
                            message: message.into(),
                            lookup_failed,
                        },
                        cx,
                    );
                };
            // The reopen's lookup fails, or mpv rejects the stream it found with the same
            // words as a failed lookup.
            for (message, lookup_failed, shown) in [
                (STREAM_UNAVAILABLE, true, NO_AUDIO_OUTPUT),
                (STREAM_UNAVAILABLE, false, STREAM_UNAVAILABLE),
            ] {
                view.toggle_play(cx);
                requests();
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                view.player_event(
                    PlayerEvent::StreamInterrupted {
                        track_id,
                        seconds: 90.,
                        no_audio_output: true,
                    },
                    cx,
                );
                fail(view, cx, message, lookup_failed);
                assert_eq!(requests(), [(90., false)], "The song reopens once, no more");
                assert_eq!(view.error.as_deref(), Some(shown));
            }
            // Play starts a new attempt, so its own failed lookups keep their own message.
            view.toggle_play(cx);
            assert_eq!(
                requests(),
                [(90., false)],
                "Play resumes where the song stopped"
            );
            for _ in 0..2 {
                fail(view, cx, STREAM_UNAVAILABLE, true);
            }
            assert_eq!(view.error.as_deref(), Some(STREAM_UNAVAILABLE));
        });
    })
}

/// mpv alone takes up to a minute to notice that the connection is back, and gives up on a
/// longer outage, so the app reopens the song where it stopped.
#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn a_song_goes_on_where_it_stopped_when_the_connection_returns() -> Result<()> {
    use crate::app::{Playback, window::Network};
    use crate::player::{CONNECTION_FAILED, PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        let (requests, hour_ago) = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            let play_to = |view: &mut Music, cx: &mut gpui::Context<Music>, seconds| {
                let track_id = view.active_id.unwrap();
                for event in [
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    PlayerEvent::Position { track_id, seconds },
                    PlayerEvent::Buffering {
                        track_id,
                        buffering: true,
                    },
                ] {
                    view.player_event(event, cx);
                }
                track_id
            };
            let fail = |view: &mut Music, cx: &mut gpui::Context<Music>| {
                view.player_event(
                    PlayerEvent::Error {
                        track_id: view.active_id,
                        message: CONNECTION_FAILED.into(),
                        lookup_failed: false,
                    },
                    cx,
                );
            };
            view.toggle_play(cx);
            requests();

            let track_id = play_to(view, cx, 40.);
            assert!(view.stall_check.is_some());
            view.stalled(track_id, false, cx);
            assert!(matches!(view.network, Network::Offline(_)));
            assert!(
                view.network_recheck.is_some() && view.stall_check.is_none(),
                "Only the offline banner should keep checking the connection"
            );
            assert_eq!(requests(), [], "Nothing to reopen while offline");
            view.back_online(cx);
            assert_eq!(requests(), [(40., false)]);

            // mpv gave up on the stream during the outage.
            let track_id = play_to(view, cx, 80.);
            view.stalled(track_id, false, cx);
            view.player_event(
                PlayerEvent::StreamInterrupted {
                    track_id,
                    seconds: 81.,
                    no_audio_output: false,
                },
                cx,
            );
            assert_eq!(requests(), []);
            view.back_online(cx);
            assert_eq!(requests(), [(81., false)]);

            // The connection dropped again before the song could reopen.
            fail(view, cx);
            assert_eq!(requests(), [(81., false)], "A failed lookup runs once more");
            fail(view, cx);
            assert_eq!(view.playback, Playback::Stopped);
            assert_eq!(view.error.as_deref(), Some(CONNECTION_FAILED));

            // A song started offline waits too, and pausing it meanwhile holds.
            view.toggle_play(cx);
            fail(view, cx);
            requests();
            fail(view, cx);
            assert_eq!(view.error, None, "The banner already says so");
            view.toggle_play(cx);
            view.back_online(cx);
            assert_eq!(requests(), [(81., true)]);

            // The connection works, but this stream's own is dead. It reopens once per spot.
            view.toggle_play(cx);
            let track_id = play_to(view, cx, 120.);
            view.stalled(track_id, true, cx);
            assert_eq!(requests(), [(120., false)]);
            let track_id = play_to(view, cx, 121.);
            view.stalled(track_id, true, cx);
            assert_eq!(requests(), []);

            // Pause while a seek waits for the connection. mpv gets there first,
            // but there won't be a moving position to show that it recovered.
            view.seek_current(250., cx);
            view.stalled(track_id, false, cx);
            view.toggle_play(cx);
            view.player_event(
                PlayerEvent::Buffering {
                    track_id,
                    buffering: false,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::SeekFinished {
                    track_id,
                    revision: view.pending_seek.unwrap().revision,
                    result: Ok(250.),
                },
                cx,
            );
            view.back_online(cx);
            assert!(view.playback.is_paused());
            assert_eq!(view.playback_position(), 250.);
            assert!(requests().is_empty(), "The paused seek already recovered");

            // Only the latest seek counts. A newer one still needs reopening.
            view.toggle_play(cx);
            view.seek_current(280., cx);
            let revision = view.pending_seek.unwrap().revision;
            view.seek_current(300., cx);
            view.stalled(track_id, false, cx);
            view.player_event(
                PlayerEvent::Buffering {
                    track_id,
                    buffering: false,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::SeekFinished {
                    track_id,
                    revision,
                    result: Ok(280.),
                },
                cx,
            );
            view.back_online(cx);
            assert_eq!(requests(), [(300., false)]);
            // Music never starts unexpectedly long after it stopped.
            let track_id = play_to(view, cx, 310.);
            let hour_ago = SystemTime::now() - Duration::from_secs(3600);
            view.wait_for_connection(track_id, hour_ago, cx);
            view.back_online(cx);
            assert_eq!(requests(), [(310., true)]);

            let track_id = play_to(view, cx, 320.);
            view.wait_for_connection(track_id, hour_ago, cx);
            (requests, hour_ago)
        });

        // The open stream recovers before the app detects the connection.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ui.update(|view, _, _| view.playback.is_paused()) {
            assert!(
                Instant::now() < deadline,
                "mpv could resume after a long outage"
            );
            ui.frame().await;
        }
        ui.update(|view, _, cx| {
            let track_id = view.active_id.unwrap();
            view.player_event(
                PlayerEvent::Buffering {
                    track_id,
                    buffering: false,
                },
                cx,
            );
            assert!(view.playback.is_paused());
            view.back_online(cx);
            assert!(requests().is_empty(), "mpv already recovered");

            view.wait_for_connection(track_id, hour_ago, cx);
            view.toggle_play(cx);
            view.back_online(cx);
            assert_eq!(requests(), [(320., false)], "Play renewed the wait");
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn stalled_live_streams_keep_buffering_and_stalled_songs_fetch_fresh_streams() -> Result<()> {
    use crate::app::{Network, Playback};
    use crate::player::{PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);

            // Live stream buffering with reachable network must not tear down the HLS download.
            view.toggle_play(cx);
            requests();
            let live_id = view.active_id.unwrap();
            view.player_event(
                PlayerEvent::Started {
                    track_id: live_id,
                    paused: false,
                    captions: false,
                    live: true,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::Buffering {
                    track_id: live_id,
                    buffering: true,
                },
                cx,
            );
            view.stalled(live_id, true, cx);
            assert!(
                requests().is_empty(),
                "A live stream that omits buffered telemetry must not reload while online"
            );
            assert!(view.interruption_retry.is_none());

            // Real outage on a live stream still enters offline recovery and reopens when online.
            view.stalled(live_id, false, cx);
            assert!(matches!(view.network, Network::Offline(_)));
            view.back_online(cx);
            assert_eq!(requests().len(), 1);

            // Non-live song stalling while online must reload with full_lookup=true (fresh stream).
            let song_id = view.active_id.unwrap();
            view.live_track = None;
            view.interruption_retry = None;
            view.player_event(
                PlayerEvent::Started {
                    track_id: song_id,
                    paused: false,
                    captions: false,
                    live: false,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::Position {
                    track_id: song_id,
                    seconds: 42.,
                },
                cx,
            );
            view.player_event(
                PlayerEvent::Buffering {
                    track_id: song_id,
                    buffering: true,
                },
                cx,
            );
            view.stalled(song_id, true, cx);
            assert_eq!(requests(), [(42., false)]);
            assert_eq!(
                view.playback,
                Playback::Loading {
                    paused: false,
                    retried: true,
                    full_lookup: true,
                }
            );
            assert_eq!(view.interruption_retry, view.active_id.map(|id| (id, 42.)));
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn a_song_retried_after_a_live_stream_plays() -> Result<()> {
    use crate::app::Playback;
    use crate::player::{PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(
                &["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"],
                None,
                None,
            )
            .queue;
            view.library.queue.replace(songs, 0);
            for (index, live) in [(0, true), (1, false)] {
                view.library.queue.select(index);
                view.play_current(cx);
                view.reload_stream().unwrap();
                let started = PlayerEvent::Started {
                    track_id: view.active_id.unwrap(),
                    paused: false,
                    captions: false,
                    live,
                };
                view.player_event(started, cx);
                assert_eq!(view.library.queue.index, Some(index));
                assert!(matches!(view.playback, Playback::Loaded { .. }));
                assert_eq!(view.plays_live(), live);
            }
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn seeking_during_a_reopen_keeps_the_retry_guard() -> Result<()> {
    use crate::player::{AudioQuality, PlayerEvent, record_play_requests};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = record_play_requests();
            view.player = Some(player);
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.toggle_play(cx);
            let started = |view: &mut Music, cx: &mut gpui::Context<Music>| {
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                track_id
            };
            let track_id = started(view, cx);
            view.player_event(
                PlayerEvent::StreamInterrupted {
                    track_id,
                    seconds: 600.,
                    no_audio_output: false,
                },
                cx,
            );
            requests();
            let reopening = view.active_id.unwrap();
            view.seek_current(400., cx);
            view.seek_current(300., cx);
            view.seek_current(300., cx);
            assert_eq!(view.seek_position(), 300.);
            assert!(requests().is_empty(), "seeking must not reopen the stream");
            let track_id = started(view, cx);
            assert_eq!(track_id, reopening);
            view.player_event(
                PlayerEvent::SeekFinished {
                    track_id,
                    revision: view.pending_seek.unwrap().revision,
                    result: Ok(300.),
                },
                cx,
            );
            // A quality change can reopen at the target before mpv confirms the seek.
            view.seek_current(420., cx);
            view.set_audio_quality(AudioQuality::Low, cx);
            assert_eq!(requests(), [(420., false)]);
            let track_id = started(view, cx);
            view.player_event(
                PlayerEvent::StreamInterrupted {
                    track_id,
                    seconds: 425.,
                    no_audio_output: false,
                },
                cx,
            );
            assert_eq!(requests(), []);
            assert_eq!(
                view.error.as_deref(),
                Some("The stream stopped early. Press Play to try again.")
            );
            view.seek_current(200., cx);
            assert_eq!(view.position, 200., "the seek bar moves while stopped");
            view.toggle_play(cx);
            assert_eq!(requests(), [(200., false)]);
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; uses fixture comments"]
fn a_comment_button_from_the_previous_view_cannot_crash_the_app() -> Result<()> {
    use crate::app::player_page::PlayerTab;

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let button = ui.update(|view, window, cx| {
            view.account = None;
            view.player_open = true;
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            view.library.queue.replace(songs, 0);
            view.seed_comments_for_render();
            view.select_player_tab(PlayerTab::Comments, cx);
            view.focus_first_comment_reply_for_test(window, cx)
                .expect("The fixture must show a Replies button")
        });
        ui.frame().await;
        ui.cx
            .update_window(window.into(), |root, window, cx| {
                assert!(button.is_focused(window));
                let view = root.downcast::<Music>().unwrap();
                let keystroke = gpui::Keystroke::parse("enter").unwrap();
                window.dispatch_keystroke(keystroke.clone(), cx);
                // Comments reset before Enter is released and the button is redrawn.
                view.update(cx, |view, _| view.player_page.reset_account());
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                    cx,
                );
            })
            .unwrap();
    })
}

fn collection_source() -> CollectionPlayback {
    let details = crate::catalog::parse_page(&serde_json::json!({
        "header":{"musicResponsiveHeaderRenderer":{"title":{"simpleText":"Synthetic playlist"},"buttons":[
            {"musicPlayButtonRenderer":{"playNavigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"PLsynthetic","params":"original%3D"}}}},
            {"menuRenderer":{"items":[{"menuNavigationItemRenderer":{"icon":{"iconType":"MUSIC_SHUFFLE"},"navigationEndpoint":{"watchPlaylistEndpoint":{"playlistId":"PLsynthetic","params":"shuffle%3D"}}}}]}}
        ]}},"contents":[]
    }), "Synthetic playlist").unwrap().header.unwrap().collection;
    CollectionPlayback::new("VLPLsynthetic", &details, PlaybackOrder::Original).unwrap()
}

fn artist_source(mix: bool, paired: bool) -> CollectionPlayback {
    use crate::{
        catalog::{CollectionDetails, PlaybackActions, PlaylistTarget},
        watch::QueueShuffle,
    };
    use std::sync::Arc;
    let target = |playlist: &str, params: &str| {
        Arc::new(
            PlaylistTarget::from_navigation(&serde_json::json!({
                "watchPlaylistEndpoint":{"playlistId":playlist,"params":params}
            }))
            .unwrap(),
        )
    };
    let details = CollectionDetails {
        shuffle: Some(target("RDAOsynthetic", "header-shuffle%3D")),
        mix: Some(target("RDEMsynthetic", "header-mix%3D")),
        ..Default::default()
    };
    let mut source = if mix {
        CollectionPlayback::mix("UCsynthetic", &details).unwrap()
    } else {
        CollectionPlayback::new("UCsynthetic", &details, PlaybackOrder::Shuffled).unwrap()
    };
    if paired {
        let playlist = if mix {
            "RDEMsynthetic"
        } else {
            "RDAOsynthetic"
        };
        source.apply_watch(&crate::watch::Watch {
            current: None,
            current_index: None,
            queue: Vec::new(),
            source: None,
            lyrics: None,
            related: None,
            comments: None,
            alternatives: None,
            continuation: None,
            source_target: None,
            chips: Vec::new(),
            shuffle: Some(QueueShuffle {
                shuffled: false,
                actions: Arc::new(PlaybackActions {
                    play: target(playlist, "queue-original%3D"),
                    shuffle: target(playlist, "queue-shuffle%3D"),
                }),
            }),
        });
    }
    source
}

#[test]
#[ignore = "requires a native window and isolated guest data"]
fn shuffle_toggles_autoplay_and_uses_the_radio_queues_issued_order() -> Result<()> {
    use crate::{
        app::PlaybackQuery,
        catalog::{PlaybackActions, PlaylistTarget},
        library::RadioShuffle,
        watch::QueueShuffle,
    };
    use std::sync::Arc;

    super::navigation::check_cache_window(async |mut ui| {
        let actions = Arc::new(PlaybackActions {
            play: Arc::new(
                PlaylistTarget::from_navigation(&serde_json::json!({
                    "watchPlaylistEndpoint": {"playlistId": "RDAMVMabcdefghijk", "params": "play"}
                }))
                .unwrap(),
            ),
            shuffle: Arc::new(
                PlaylistTarget::from_navigation(&serde_json::json!({
                    "watchPlaylistEndpoint": {"playlistId": "RDAMVMabcdefghijk", "params": "shuffle"}
                }))
                .unwrap(),
            ),
        });
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            view.library
                .queue
                .replace(crate::app::sync::tests::page(1, false).tracks(), 0);
            view.library.queue.radio_shuffle = Some(RadioShuffle::Autoplay(false));
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        for expected in [true, false] {
            ui.key("s").await;
            ui.update(|view, _, _| {
                assert!(matches!(
                    view.library.queue.radio_shuffle,
                    Some(RadioShuffle::Autoplay(shuffled)) if shuffled == expected
                ));
                assert!(view.playback_jobs.captured().try_recv().is_err());
                assert!(view.toast.is_none());
            });
        }
        ui.update(|view, _, _| {
            view.library.queue.radio_shuffle = None;
        });
        ui.key("s").await;
        ui.update(|view, _, _| {
            assert!(
                view.toast.is_none(),
                "a manual queue with no tail did not shuffle"
            );
            view.library.queue.radio_shuffle = Some(RadioShuffle::Issued(QueueShuffle {
                shuffled: false,
                actions: actions.clone(),
            }));
        });
        for expected in [&actions.shuffle, &actions.play] {
            ui.key("s").await;
            ui.update(|view, _, _| {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(job.query, PlaybackQuery::Playlist(target) if Arc::ptr_eq(&target, expected)));
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playlist commands only"]
fn desktop_shuffle_sets_the_requested_order_without_repeating_pending_requests() -> Result<()> {
    use crate::{app::PlaybackQuery, media_controls::Event};

    super::navigation::check_cache_window(async |mut ui| {
        for source in [
            collection_source(),
            artist_source(false, true),
            artist_source(true, true),
        ] {
            ui.update(|view, _, cx| {
            let (jobs, pending) = async_channel::bounded(4);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.account = None;
            view.account_operation = None;
            view.watch_pending = None;
            view.library.autoplay = false;
            view.library.queue.replace(continuation_page(0..3, None).tracks(), 1);
            view.library.queue.collection = Some(source);
            view.desktop_event(Event::Shuffle(false), cx);
            assert!(view.playback_jobs.captured().is_empty());
            view.desktop_event(Event::Shuffle(true), cx);
            view.desktop_event(Event::Shuffle(true), cx);
            let shuffled = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(shuffled.query, PlaybackQuery::Collection(source) if source.order == PlaybackOrder::Shuffled));
            assert!(view.playback_jobs.captured().is_empty());
            view.desktop_event(Event::Shuffle(false), cx);
            view.desktop_event(Event::Shuffle(false), cx);
            let original = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(original.query, PlaybackQuery::Collection(source) if source.order == PlaybackOrder::Original));
            assert!(original.id > shuffled.id);
            assert!(view.playback_jobs.captured().is_empty());
            view.watch_pending = None;
            view.library.queue.collection = None;
            let tracks = view.library.queue.tracks.clone();
            view.desktop_event(Event::Shuffle(true), cx);
            view.desktop_event(Event::Shuffle(false), cx);
            assert!(view.playback_jobs.captured().is_empty());
            assert_eq!(view.library.queue.tracks, tracks);
        });
        }
    })
}

#[cfg(target_os = "linux")]
const DESKTOP_PLAYER_NAME: &str = "org.mpris.MediaPlayer2.yt_music_gpui";

#[cfg(target_os = "linux")]
async fn start_test_desktop_controls(
    window: gpui::WindowHandle<Music>,
    cx: &mut gpui::AsyncApp,
) -> zbus::blocking::Connection {
    use crate::{
        media_controls::MediaControls,
        player::{Player, PlayerOptions},
    };
    let connection = zbus::blocking::Connection::session().unwrap();
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
    let name = DESKTOP_PLAYER_NAME;
    let owns_name = || bus.name_has_owner(name.try_into().unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while owns_name() {
        assert!(
            Instant::now() < deadline,
            "The initial desktop service must stop"
        );
        cx.background_executor()
            .timer(Duration::from_millis(10))
            .await;
    }
    window
        .update(cx, |view, _, _| {
            view.media_controls = Some(MediaControls::new().unwrap());
            view.player = Some(
                Player::new(PlayerOptions {
                    audio_output: Some("null".into()),
                    volume: 0.,
                    ..Default::default()
                })
                .unwrap(),
            );
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !owns_name() {
        assert!(
            Instant::now() < deadline,
            "The test desktop service must start"
        );
        cx.background_executor()
            .timer(Duration::from_millis(10))
            .await;
    }
    connection
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn removing_the_last_loaded_song_updates_desktop_metadata_while_loading_more() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;
        let (source, events) = crate::queue_source::Worker::with_page_loader(|| {
            let mut tail = continuation_page(2..3, None);
            let track = tail.shelves[0].items[0]
                .track_mut()
                .expect("Expected one song in the continuation");
            track.duration = Some(64);
            Ok(tail)
        });
        ui.update(move |view, _, _| {
            view.account = None;
            view.account_operation = None;
            view.library.autoplay = false;
            view.queue_source = source;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &continuation_page(0..2, Some("tail")),
                1,
                PageRequest::Browse,
                None,
            );
            view.library.queue.track_mut(0).duration = Some(83);
            view.library.queue.track_mut(1).duration = Some(232);
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 232.));
            view.publish_desktop();
        });

        let player = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&connection)
            .destination(DESKTOP_PLAYER_NAME)
            .unwrap()
            .path("/org/mpris/MediaPlayer2")
            .unwrap()
            .interface("org.mpris.MediaPlayer2.Player")
            .unwrap()
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .unwrap();
        let current = || {
            let metadata: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
                player.get_property("Metadata").unwrap();
            (
                <&str>::try_from(&metadata["xesam:title"])
                    .unwrap()
                    .to_owned(),
                i64::try_from(&metadata["mpris:length"]).unwrap(),
            )
        };
        assert_eq!(current(), ("Song 2".into(), 232_000_000));
        ui.update(|view, _, cx| {
            view.remove_queue_track(1, cx);
            assert!(
                view.pending_advance
                    .is_some_and(crate::app::PendingAdvance::is_queue)
            );
        });
        assert_eq!(current(), ("Song 1".into(), 83_000_000));

        let event = events.recv().await.unwrap();
        ui.update(move |view, _, cx| {
            view.queue_source_result(event, cx);
            assert_eq!(view.playback, Playback::Stopped);
        });
        assert_eq!(current(), ("Song 3".into(), 64_000_000));
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn desktop_metadata_follows_stopped_queue_selection() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;
        ui.update(|view, window, cx| {
            let mut tracks = continuation_page(0..3, None).tracks();
            tracks[0].duration = Some(232);
            tracks[1].duration = Some(83);
            tracks[2].duration = None;
            view.account = None;
            view.account_operation = None;
            tracks[1].details.episode = Some(Default::default());
            view.library
                .positions
                .set("guest", &tracks[1], 24., 83., false);
            view.library.queue.replace(tracks, 0);
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 232.));
            view.publish_desktop();
            window.focus(&view.focus, cx);
        });
        ui.frame().await;

        let player = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&connection)
            .destination(DESKTOP_PLAYER_NAME)
            .unwrap()
            .path("/org/mpris/MediaPlayer2")
            .unwrap()
            .interface("org.mpris.MediaPlayer2.Player")
            .unwrap()
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .unwrap();
        let expect_track = |title, duration, position| {
            let metadata: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
                player.get_property("Metadata").unwrap();
            assert_eq!(<&str>::try_from(&metadata["xesam:title"]).unwrap(), title);
            assert_eq!(
                metadata
                    .get("mpris:length")
                    .map(|length| i64::try_from(length).unwrap()),
                duration
            );
            assert_eq!(
                player.get_property::<String>("PlaybackStatus").unwrap(),
                "Stopped"
            );
            assert_eq!(
                player.get_property::<i64>("Position").unwrap(),
                position,
                "stopped position for {title}"
            );
        };
        for (key, title, duration, position) in [
            ("j", "Song 2", Some(83_000_000), 24_000_000),
            ("j", "Song 3", None, 0),
            ("k", "Song 2", Some(83_000_000), 24_000_000),
            ("k", "Song 1", Some(232_000_000), 0),
        ] {
            ui.key(key).await;
            expect_track(title, duration, position);
        }

        ui.update(|view, _, _| {
            let song = view.library.queue.current().unwrap().clone();
            let mut video = continuation_page(3..4, None).tracks().remove(0);
            video.title = "Matching video".into();
            video.duration = Some(191);
            view.library.video = false;
            view.media_pair = Some(Box::new(crate::watch::MediaPair { song, video }));
        });
        for (video, title, duration) in [
            (true, "Matching video", 191_000_000),
            (false, "Song 1", 232_000_000),
        ] {
            ui.update(|view, _, cx| view.set_video_mode(video, cx));
            expect_track(title, Some(duration), 0);
        }
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn switching_from_video_to_song_gives_the_new_stream_a_retry() -> Result<()> {
    use crate::{
        player::{PlayerEvent, record_play_requests},
        watch::WatchMode,
    };

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = record_play_requests();
        let failure = |track_id| PlayerEvent::Error {
            track_id: Some(track_id),
            message: "Synthetic stream open failure".into(),
            lookup_failed: false,
        };
        let video_retry = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let mut track = continuation_page(0..1, None).tracks().remove(0);
            track.details.wide_thumbnail = true;
            view.library.queue.replace(vec![track], 0);
            view.library.autoplay = false;
            view.library.video = true;
            view.toggle_player_page(cx);
            view.play_current_at(Some(19.), true, WatchMode::Details, cx);
            view.player_event(failure(view.active_id.unwrap()), cx);
            view.active_id.unwrap()
        });
        assert_eq!(requests(), [(19., true), (19., true)]);

        ui.frame().await;
        let song_button = ui.update(|view, _, _| {
            point(
                view.player_page.video_bounds.get().unwrap().center().x - px(30.),
                view.player_page.tabs_scroll.bounds().top() + px(18.),
            )
        });
        ui.click(song_button, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|view, _, cx| {
            assert!(!view.library.video, "The Song control must switch modes");
            let song = view.active_id.unwrap();
            assert_ne!(song, video_retry);
            assert!(matches!(
                view.playback,
                Playback::Loading {
                    full_lookup: true,
                    ..
                }
            ));
            view.player_event(failure(video_retry), cx);
            assert_eq!(
                requests(),
                [(19., true)],
                "Only the mode switch should load"
            );
            view.player_event(failure(song), cx);
            assert_eq!(
                requests(),
                [(19., true)],
                "The new Song stream gets its own retry"
            );
            view.player_event(failure(view.active_id.unwrap()), cx);
            assert!(requests().is_empty(), "Retry only once for this mode");
            assert_eq!(view.playback, Playback::Stopped);
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn the_player_media_pauses_on_a_click_and_fills_the_screen_on_a_double_click() -> Result<()> {
    use crate::{app::VideoFullscreen, player::record_play_requests, watch::WatchMode};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, _requests) = record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let mut track = continuation_page(0..1, None).tracks().remove(0);
            track.details.wide_thumbnail = true;
            view.library.queue.replace(vec![track], 0);
            view.library.autoplay = false;
            view.library.video = true;
            view.toggle_player_page(cx);
            view.play_current_at(None, false, WatchMode::Details, cx);
        });
        ui.frame().await;
        let video = ui.update(|view, _, _| view.player_page.video_bounds.get().unwrap().center());

        ui.second_click(video);
        ui.update(|view, _, _| {
            assert_eq!(
                view.video_fullscreen,
                VideoFullscreen::Off,
                "The first click of this double-click was on the page the player covered"
            );
        });

        for video_mode in [true, false] {
            let media = ui.update(|view, window, cx| {
                view.library.video = video_mode;
                cx.notify();
                let size = window.viewport_size();
                if video_mode {
                    video
                } else {
                    gpui::point(video.x, size.height / 2.)
                }
            });
            ui.frame().await;
            ui.click(media, gpui::MouseButton::Left);
            ui.update(|view, _, _| {
                assert!(view.playback.is_paused(), "One click pauses at once");
            });
            ui.second_click(media);
            ui.update(|view, _, _| {
                assert!(
                    !view.playback.is_paused(),
                    "The second click of a double-click undoes the first one's pause"
                );
                assert_ne!(view.video_fullscreen, VideoFullscreen::Off);
                view.video_fullscreen = VideoFullscreen::Off;
            });
        }

        ui.click(video, gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            assert!(view.playback.is_paused());
            let clicked = view.media_clicked.as_mut().unwrap();
            *clicked -= Duration::from_secs(5);
        });
        ui.second_click(video);
        ui.update(|view, _, _| {
            assert!(
                view.playback.is_paused() && view.video_fullscreen == VideoFullscreen::Off,
                "The video's last click was too long ago to be the first of this double-click"
            );
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn choosing_song_or_video_over_the_cover_leaves_it_playing() -> Result<()> {
    use crate::{player::record_play_requests, watch::WatchMode};
    use gpui::{point, px, size};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, _requests) = record_play_requests();
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            window.resize(size(px(920.), px(640.)));
            view.account = None;
            view.player = Some(player);
            let mut track = continuation_page(0..1, None).tracks().remove(0);
            track.details.wide_thumbnail = true;
            view.library.queue.replace(vec![track], 0);
            view.library.autoplay = false;
            view.library.video = true;
            view.toggle_player_page(cx);
            view.play_current_at(None, false, WatchMode::Details, cx);
        });
        ui.frame().await;
        // The choices stay above the video, in the same place as over the cover.
        let choices = ui.update(|view, _, _| {
            let video = view.player_page.video_bounds.get().unwrap();
            point(video.center().x, video.top() - px(30.))
        });
        for (video, x) in [(false, -30.), (false, -30.), (true, 30.)] {
            ui.click(choices + point(px(x), px(0.)), gpui::MouseButton::Left);
            ui.frame().await;
            ui.update(|view, _, _| {
                assert_eq!(view.library.video, video);
                assert!(!view.playback.is_paused());
            });
        }
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn the_screen_stays_on_only_while_a_playing_video_shows() -> Result<()> {
    use crate::{player::record_play_requests, watch::WatchMode};

    super::navigation::check_cache_window(async |mut ui| {
        let (player, _requests) = record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            view.library
                .queue
                .replace(continuation_page(0..1, None).tracks(), 0);
            view.library.autoplay = false;
            view.library.video = true;
            view.toggle_player_page(cx);
            view.play_current_at(None, false, WatchMode::Details, cx);
        });
        ui.frame().await;
        ui.update(|view, _, _| assert!(view.screen_awake.is_some()));

        type Change = fn(&mut Music, &mut gpui::Context<Music>);
        let stops: [(&str, Change, Change); 4] = [
            ("paused", Music::toggle_play, Music::toggle_play),
            (
                "behind another page",
                Music::toggle_player_page,
                Music::toggle_player_page,
            ),
            (
                "playing only its sound",
                |view, cx| {
                    view.library.video = false;
                    cx.notify();
                },
                |view, cx| {
                    view.library.video = true;
                    cx.notify();
                },
            ),
            (
                "in a hidden window",
                |view, cx| view.set_window_visible(false, cx),
                |view, cx| {
                    view.set_window_visible(true, cx);
                    cx.notify();
                },
            ),
        ];
        for (state, leave, back) in stops {
            ui.update(|view, _, cx| leave(view, cx));
            ui.frame().await;
            ui.update(|view, _, cx| {
                assert!(view.screen_awake.is_none(), "The video is {state}");
                back(view, cx);
            });
            ui.frame().await;
            ui.update(|view, _, _| {
                assert!(view.screen_awake.is_some(), "No longer {state}");
            });
        }
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn seek_drag_does_not_seek_a_replacement_song() -> Result<()> {
    use crate::{media_controls::Event, player::PlayerEvent};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let _connection = start_test_desktop_controls(window, ui.cx).await;

        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.library.autoplay = false;
            view.library
                .queue
                .replace(continuation_page(0..2, None).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 100.));
            view.position = 10.;
            cx.notify();
        });
        ui.frame().await;

        let position = ui.update(|view, _, _| view.seek_bounds.get().center());
        let [press, release] = super::left_click(position);
        ui.click(position, gpui::MouseButton::Left);
        ui.update(|view, _, cx| {
            assert_eq!(view.playback_position(), 50., "The displayed bar must seek");
            let seek = view.pending_seek.unwrap();
            view.player_event(
                PlayerEvent::SeekFinished {
                    track_id: seek.track_id,
                    revision: seek.revision,
                    result: Ok(50.),
                },
                cx,
            );
        });
        ui.frame().await;

        ui.dispatch([press]);
        ui.update(|view, _, cx| {
            // A stopped transport keeps selection local. Next changes the
            // selected song and duration without resolving a remote track.
            view.desktop_event(Event::Stop, cx);
            view.desktop_event(Event::Next, cx);
            assert_eq!(view.library.queue.index, Some(1));
            view.active_id = Some(2);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 80.));
            view.position = 2.;
            view.notify_playback(cx);
        });
        ui.frame().await;
        ui.dispatch([release]);
        ui.update(|view, _, _| {
            assert_eq!(
                view.playback_position(),
                2.,
                "Releasing an old seek drag must leave the replacement song alone"
            );
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn desktop_previous_follows_the_restart_position() -> Result<()> {
    use crate::{app::playback::SeekIntent, player::PlayerEvent};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;

        ui.update(|view, _, _| {
            view.account = None;
            view.account_operation = None;
            view.library
                .queue
                .replace(continuation_page(0..2, None).tracks(), 0);
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.position = 0.;
            view.publish_desktop();
        });
        let properties = zbus::blocking::Proxy::new(
            &connection,
            DESKTOP_PLAYER_NAME,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .unwrap();
        let get = |name: &str| -> zbus::zvariant::OwnedValue {
            properties
                .call("Get", &("org.mpris.MediaPlayer2.Player", name))
                .unwrap()
        };
        let previous = || bool::try_from(get("CanGoPrevious")).unwrap();
        let position = || i64::try_from(get("Position")).unwrap();

        ui.update(|_, _, cx| cx.notify());
        ui.frame().await;
        let mut available = previous();
        for (seconds, expected) in [
            (2.75, false),
            (3., false),
            (3.25, true),
            (3., false),
            (3.25, true),
        ] {
            let renders = ui.update(|view, _, cx| view.player_bar.read(cx).renders);
            ui.update(|view, _, cx| {
                view.player_event(
                    PlayerEvent::Position {
                        track_id: 1,
                        seconds,
                    },
                    cx,
                );
            });
            assert_eq!(previous(), expected, "Previous at {seconds} seconds");
            ui.frame().await;
            if available != expected {
                ui.update(|view, _, cx| {
                    assert!(
                        view.player_bar.read(cx).renders > renders,
                        "Previous must redraw when its availability changes at {seconds} seconds"
                    );
                });
            }
            available = expected;
        }

        ui.update(|view, _, _| {
            view.pending_seek = Some(SeekIntent {
                track_id: 1,
                revision: 2,
                seconds: 0.,
            });
            view.publish_desktop();
        });
        assert!(
            !previous(),
            "The first queue row must use the pending seek position"
        );
        assert_eq!(
            position(),
            0,
            "The desktop must show the same rewind as the player"
        );

        ui.update(|view, _, cx| {
            view.player_event(
                PlayerEvent::SeekFinished {
                    track_id: 1,
                    revision: 2,
                    result: Err("Synthetic seek failed".into()),
                },
                cx,
            );
        });
        assert!(previous(), "A rejected seek restores the prior capability");
        assert_eq!(
            position(),
            3_250_000,
            "A rejected seek restores the prior position"
        );

        ui.update(|view, _, _| {
            view.library.queue.select(1);
            view.position = 0.;
            view.publish_desktop();
        });
        assert!(previous(), "A later queue row always has a previous row");

        ui.update(|view, window, cx| {
            view.active_id = None;
            view.playback = Playback::Stopped;
            view.library.queue.select(0);
            let restored = crate::library::LastPosition {
                track_id: view.library.queue.current().unwrap().id.clone(),
                seconds: 2.,
                duration: None,
            };
            view.position = restored.seconds;
            view.listening.restored = Some(restored.clone());
            view.library.last_position = Some(restored);
            view.publish_desktop();
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        assert!(!previous());
        super::render::key(ui.window, ui.cx, "k").await;
        let position =
            ui.update(|_, window, _| point(px(26.), window.viewport_size().height - px(36.)));
        ui.click(position, gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            assert_eq!(view.playback_position(), 2.);
            assert_eq!(view.library.last_position.as_ref().unwrap().seconds, 2.);
            assert_eq!(view.library.queue.index, Some(0));
            assert!(!view.player_open);
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn relative_seeks_use_the_running_clock_then_the_pending_target() -> Result<()> {
    use crate::{media_controls::Event, player::PlayerEvent};

    super::navigation::check_cache_window(async |mut ui| {
        let _connection = start_test_desktop_controls(ui.window, ui.cx).await;
        ui.update(|view, _, cx| {
            view.account = None;
            view.library
                .queue
                .replace(continuation_page(0..1, None).tracks(), 0);
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 60.));
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.seekable = true;
            view.publish_desktop();
            for seconds in [9., 10.] {
                view.player_event(
                    PlayerEvent::Position {
                        track_id: 1,
                        seconds,
                    },
                    cx,
                );
            }
        });
        // Playback advances between the whole-second samples delivered to the UI.
        ui.cx
            .background_executor()
            .timer(Duration::from_millis(150))
            .await;
        ui.update(|view, _, cx| {
            view.seek_by(1., cx);
            let target = view.playback_position();
            assert!(target >= 11.1, "step started at the last sample: {target}");
            view.desktop_event(
                Event::Seek {
                    track_id: 1,
                    offset: 5.,
                },
                cx,
            );
            assert_eq!(view.playback_position(), target + 5.);
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn desktop_seek_past_end_uses_next_availability() -> Result<()> {
    use crate::media_controls::Event;

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;

        let events = ui.update(|view, _, _| {
            view.account = None;
            view.account_operation = None;
            view.library.autoplay = false;
            view.library.repeat = crate::library::Repeat::Off;
            view.library
                .queue
                .replace(continuation_page(0..1, None).tracks(), 0);
            view.watch_pending = None;
            view.active_id = Some(1);
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.seekable = true;
            view.measured_duration = Some((view.library.queue.current().unwrap().id.clone(), 30.));
            view.position = 20.;
            view.publish_desktop();
            view.media_controls.as_ref().unwrap().events()
        });
        let properties = zbus::blocking::Proxy::new(
            &connection,
            DESKTOP_PLAYER_NAME,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .unwrap();
        let interface = "org.mpris.MediaPlayer2.Player";
        let can_go_next: zbus::zvariant::OwnedValue =
            properties.call("Get", &(interface, "CanGoNext")).unwrap();
        assert!(!bool::try_from(can_go_next).unwrap());
        let player = zbus::blocking::Proxy::new(
            &connection,
            DESKTOP_PLAYER_NAME,
            "/org/mpris/MediaPlayer2",
            interface,
        )
        .unwrap();
        let _: () = player.call("Next", &()).unwrap();
        ui.update(|view, _, cx| {
            view.desktop_event(events.try_recv().unwrap(), cx);
            assert_eq!(
                view.active_id,
                Some(1),
                "Next must leave the last song playing"
            );
            assert_eq!(view.position, 20.);
        });

        ui.update(|view, window, cx| window.focus(&view.focus, cx));
        super::render::key(ui.window, ui.cx, "j").await;
        ui.update(|view, _, _| {
            assert_eq!(
                view.active_id,
                Some(1),
                "J must leave the last song playing"
            );
            assert_eq!(view.position, 20.);
        });
        let next =
            ui.update(|_, window, _| point(px(138.), window.viewport_size().height - px(36.)));
        ui.click(next, gpui::MouseButton::Left);
        ui.update(|view, _, _| {
            assert_eq!(
                view.active_id,
                Some(1),
                "Unavailable Next must leave playback alone"
            );
            assert!(!view.player_open);
        });

        let _: () = player.call("Seek", &(20_000_000_i64,)).unwrap();
        let event = events.try_recv().unwrap();
        assert!(matches!(event, Event::Seek { track_id: 1, offset } if offset == 20.));

        ui.update(|view, _, cx| {
            view.desktop_event(event, cx);
            assert_eq!(view.library.queue.index, Some(0));
            assert_eq!(
                view.active_id,
                Some(1),
                "Next is unavailable at the end of the queue"
            );
            assert_eq!(
                view.playback,
                Playback::Loaded {
                    paused: false,
                    buffering: false
                }
            );
            assert_eq!(view.position, 20.);
            view.player_event(crate::player::PlayerEvent::Ended { track_id: 1 }, cx);
            assert_eq!(view.playback, Playback::Stopped);
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic account and playlist commands only"]
fn account_changes_cancel_pending_shuffle_in_desktop_controls() -> Result<()> {
    use crate::{
        app::{AccountOperation, BrowserConnection, PlaybackQuery},
        media_controls::Event,
        watch::WatchMode,
    };
    #[derive(Clone, Copy, Debug)]
    enum Transition {
        SignOut,
        SignIn,
        CancelRefresh,
        SwitchAccount,
    }
    use Transition::*;

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;
        let properties = zbus::blocking::Proxy::new(
            &connection,
            DESKTOP_PLAYER_NAME,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .unwrap();
        let shuffle = || {
            let value: zbus::zvariant::OwnedValue = properties
                .call("Get", &("org.mpris.MediaPlayer2.Player", "Shuffle"))
                .unwrap();
            bool::try_from(value).unwrap()
        };
        let mut observed = Vec::new();
        for transition in [SignOut, SignIn, CancelRefresh, SwitchAccount] {
            let operation = auth::Operation::default();
            let commands = ui.update(|view, _, cx| {
                    let (jobs, pending) = async_channel::bounded(1);
                    view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
                    let (commands, pending) = async_channel::bounded(8);
                    view.account_commands = commands;
                    view.account = Some(super::account::connection(super::account::session(
                        "shuffle-before",
                    )));
                    view.account_operation = match transition {
                        SignOut => None,
                        SignIn => Some(AccountOperation::Connecting(
                            operation.clone(),
                            BrowserConnection::Reading(serde_json::from_value(serde_json::json!({
                                "browser":"Synthetic browser","name":"Synthetic profile","path":"/synthetic/profile"
                            })).unwrap()),
                        )),
                        CancelRefresh => Some(AccountOperation::Refreshing {
                            operation: operation.clone(),
                            retry_change: false,
                            resume: None,
                        }),
                        SwitchAccount => Some(AccountOperation::Refreshing {
                            operation: operation.clone(),
                            retry_change: false,
                            resume: None,
                        }),
                    };
                    view.overlay = None;
                    view.watch_pending = None;
                    view.library.autoplay = false;
                    view.library
                        .queue
                        .replace(continuation_page(0..3, None).tracks(), 1);
                    view.library.queue.collection = Some(collection_source());
                    view.notify_playback(cx);
                    pending
                });
            assert!(!shuffle());
            let job = ui.update(|view, _, cx| {
                view.desktop_event(Event::Shuffle(true), cx);
                view.playback_jobs.captured().try_recv().ok()
            });
            assert!(
                shuffle(),
                "Pending shuffle must be published for {transition:?}"
            );
            ui.update(|view, window, cx| match transition {
                SignOut => view.disconnect_account(cx),
                SignIn => {
                    view.account_event(
                        crate::account::Event::Connected {
                            operation: operation.clone(),
                            result: Ok(Some(super::account::connection(super::account::session(
                                "shuffle-after",
                            )))),
                            save_session: false,
                        },
                        Some(window),
                        cx,
                    );
                    assert!(matches!(
                        view.account_operation,
                        Some(AccountOperation::Activating { .. })
                    ));
                }
                CancelRefresh => view.cancel_connection(cx),
                SwitchAccount => {
                    view.account_event(
                        crate::account::Event::Connected {
                            operation: operation.clone(),
                            result: Err("Synthetic refresh failure".into()),
                            save_session: false,
                        },
                        Some(window),
                        cx,
                    );
                    assert!(matches!(
                        view.account_operation,
                        Some(AccountOperation::RefreshFailed { resume: Some(_) })
                    ));
                    view.connect_account(window, cx);
                    assert!(matches!(
                        view.account_operation,
                        Some(AccountOperation::Connecting(_, _))
                    ));
                }
            });
            let immediate = shuffle();
            let deadline = Instant::now() + Duration::from_secs(5);
            while ui.update(|view, _, _| {
                matches!(
                    view.account_operation,
                    Some(AccountOperation::Activating { .. })
                )
            }) {
                assert!(
                    Instant::now() < deadline,
                    "Synthetic activation must finish"
                );
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }
            ui.update(|view, window, cx| {
                if matches!(transition, SignOut) {
                    let crate::account::Command::Disconnect { operation, .. } =
                        commands.try_recv().unwrap()
                    else {
                        panic!("Sign-out must request account cleanup")
                    };
                    view.account_event(
                        crate::account::Event::Disconnected {
                            operation,
                            result: Ok(()),
                        },
                        Some(window),
                        cx,
                    );
                }
                if let Some(job) = job {
                    view.playback_result(
                        job.watch_result(Err(anyhow::anyhow!("Late cancelled shuffle"))),
                        cx,
                    );
                }
                view.desktop_event(Event::Shuffle(false), cx);
                // A new account reloads only the stopped song's details, not the shuffle.
                let details = |query: &PlaybackQuery| {
                    matches!(
                        query,
                        PlaybackQuery::Watch {
                            mode: WatchMode::Details,
                            ..
                        }
                    )
                };
                assert!(
                    view.watch_pending
                        .as_ref()
                        .is_none_or(|pending| details(&pending.request))
                );
                assert_eq!(
                    view.library.queue.collection.as_ref().unwrap().order,
                    PlaybackOrder::Original
                );
                assert!(
                    std::iter::from_fn(|| view.playback_jobs.captured().try_recv().ok())
                        .all(|job| details(&job.query))
                );
            });
            observed.push((transition, immediate, shuffle()));
        }
        assert!(
            observed
                .iter()
                .all(|(_, immediate, settled)| !immediate && !settled),
            "Cancelled shuffle must publish Original immediately and after late replies: {observed:?}"
        );
    })
}

/// A playlist started while the account connects plays once it has, with the songs added to the
/// queue meanwhile.
#[test]
#[ignore = "requires an isolated native desktop and libmpv; synthetic account and null audio"]
fn a_playlist_started_while_the_account_connects_still_plays() -> Result<()> {
    use crate::{
        app::AccountOperation,
        library::QueuePlace,
        player::{Player, PlayerOptions},
        watch::Watch,
    };
    use std::sync::Arc;

    super::navigation::check_cache_window(async |mut ui| {
        for restoring in [true, false] {
            let songs = continuation_page(0..4, None).tracks();
            let old = super::account::session("connecting");
            let mut fields = serde_json::to_value(&*old).unwrap();
            fields["client_version"] = serde_json::json!("next");
            let next = Arc::new(serde_json::from_value::<auth::Session>(fields).unwrap());
            let (commands, _requests) = async_channel::bounded(8);
            ui.update(|view, window, cx| {
                super::isolate_playback(view);
                view.player = Some(
                    Player::new(PlayerOptions {
                        audio_output: Some("null".into()),
                        volume: 0.,
                        ..Default::default()
                    })
                    .unwrap(),
                );
                view.account_commands = commands;
                view.account = (!restoring).then(|| super::account::connection(old.clone()));
                *view.session.write().unwrap() = (!restoring).then(|| old.clone());
                view.next_session_refresh = None;
                let restore = auth::Operation::default();
                view.account_operation =
                    restoring.then(|| AccountOperation::Restoring(restore.clone()));
                view.library.queue.replace(vec![songs[0].clone()], 0);
                view.start_queue(super::playlist("PLconnecting"), cx);
                view.add_to_queue(QueuePlace::End, vec![songs[2].clone()], cx);
                if !restoring {
                    assert!(view.refresh_session(false, cx));
                    view.add_to_queue(QueuePlace::End, vec![songs[3].clone()], cx);
                }
                view.playback_jobs.captured().try_recv().ok();
                let operation = match &view.account_operation {
                    Some(AccountOperation::Refreshing { operation, .. }) => operation.clone(),
                    _ => restore,
                };
                view.account_event(
                    crate::account::Event::Connected {
                        operation,
                        result: Ok(Some(super::account::connection(next.clone()))),
                        save_session: false,
                    },
                    Some(window),
                    cx,
                );
                assert!(matches!(
                    view.account_operation,
                    Some(AccountOperation::Activating { .. })
                ));
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            let job = loop {
                if let Ok(job) = ui.update(|view, _, _| view.playback_jobs.captured().try_recv()) {
                    break job;
                }
                assert!(Instant::now() < deadline, "the playlist is requested again");
                ui.cx
                    .background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            };
            assert_eq!(super::playlist_id(&job.query), "PLconnecting");
            assert!(
                job.session
                    .as_ref()
                    .is_some_and(|session| Arc::ptr_eq(session, &next))
            );
            ui.update(|view, _, cx| {
                let reply = job.watch_result(Ok(Watch {
                    current: Some(songs[1].clone()),
                    current_index: Some(0),
                    queue: vec![songs[1].clone()],
                    ..Watch::default()
                }));
                view.playback_result(reply, cx);
                let queue = view.library.queue.iter().map(|track| track.title.as_str());
                let expected = if restoring { 1..3 } else { 1..4 };
                assert!(queue.eq(songs[expected].iter().map(|song| song.title.as_str())));
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic account activation only"]
fn collection_shuffle_refreshes_actions_only_when_the_account_changes() -> Result<()> {
    use crate::app::{AccountOperation, BrowserConnection, PlaybackQuery};
    use crate::player::{Player, PlayerOptions};
    use std::sync::Arc;

    super::navigation::check_cache_window(async |mut ui| {
        for (source, expected_saved) in [
            (
                collection_source(),
                serde_json::json!({"id":"VLPLsynthetic","order":"Shuffled"}),
            ),
            (
                artist_source(false, false),
                serde_json::json!({"id":"UCsynthetic","order":"Original","artist_action":"Shuffle"}),
            ),
            (
                artist_source(false, true),
                serde_json::json!({"id":"UCsynthetic","order":"Shuffled","artist_action":"Shuffle"}),
            ),
            (
                artist_source(true, false),
                serde_json::json!({"id":"UCsynthetic","order":"Shuffled","artist_action":"Mix"}),
            ),
            (
                artist_source(true, true),
                serde_json::json!({"id":"UCsynthetic","order":"Shuffled","artist_action":"Mix"}),
            ),
        ] {
            for (guest, same_account) in [(false, false), (true, false), (false, true)] {
                let old = super::account::session("old-actions");
                let mut fields = serde_json::to_value(&*old).unwrap();
                fields["client_version"] = serde_json::json!("new-session");
                if !same_account {
                    fields["data_sync_id"] = serde_json::json!("different-user||");
                }
                let next = Arc::new(serde_json::from_value::<auth::Session>(fields).unwrap());
                ui.update(|view, window, cx| {
                if view.player.is_none() {
                    view.player = Some(Player::new(PlayerOptions { audio_output:Some("null".into()), volume:0., ..Default::default() }).unwrap());
                }
                let (jobs, pending) = async_channel::bounded(1);
                view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
                view.watch_pending = None;
                view.account = (!guest).then(|| super::account::connection(old.clone()));
                *view.session.write().unwrap() = (!guest).then(|| old.clone());
                view.library.queue.replace(continuation_page(0..3,None).tracks(), 1);
                view.library.queue.collection = Some(source.clone());
                let operation = auth::Operation::default();
                view.account_operation = Some(if same_account {
                    AccountOperation::Refreshing { operation:operation.clone(), retry_change:false, resume:None }
                } else {
                    AccountOperation::Connecting(operation.clone(), BrowserConnection::Reading(serde_json::from_value(serde_json::json!({
                        "browser":"Synthetic browser","name":"Synthetic profile","path":"/synthetic/profile"
                    })).unwrap()))
                });
                view.account_event(crate::account::Event::Connected {
                    operation, result:Ok(Some(super::account::connection(next.clone()))), save_session:false,
                },Some(window),cx);
                assert!(matches!(view.account_operation, Some(AccountOperation::Activating { .. })));
                view.shuffle_queue(cx);
                assert!(view.playback_jobs.captured().is_empty());
            });
                let deadline = Instant::now() + Duration::from_secs(5);
                while ui.update(|view, _, _| {
                    matches!(
                        view.account_operation,
                        Some(AccountOperation::Activating { .. })
                    )
                }) {
                    assert!(
                        Instant::now() < deadline,
                        "Synthetic player must acknowledge account activation"
                    );
                    ui.cx
                        .background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                ui.update(|view,_,_| {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(job.session.is_some_and(|session| Arc::ptr_eq(&session,&next)));
                let PlaybackQuery::Collection(collection) = job.query else { panic!("Activation must replay the requested collection order") };
                let expected = if same_account {
                    source.toggled()
                } else {
                    serde_json::from_value(expected_saved.clone()).unwrap()
                };
                assert_eq!(collection,expected,"A new account must refresh actions; the same account can retain its issued pair");
                assert!(view.playback_jobs.captured().is_empty());
            });
            }
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playlist response only"]
fn a_playlists_shuffle_choice_survives_a_refresh() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.navigate(
                Route::Browse(BrowseLink::new("VLPLshuffle", "Playlist")),
                cx,
            );
            let mut page = continuation_page(0..3, None);
            page.header = crate::catalog::parse_page(
                &serde_json::json!({"header": {"musicResponsiveHeaderRenderer": {
                        "title": {"simpleText": "Playlist"}
                    }}, "contents": []}),
                "Playlist",
            )
            .unwrap()
            .header;
            page.header.as_mut().unwrap().collection.playlist_shuffle = Some(false);
            super::navigation::reply(view, page.clone(), cx);
            fn shuffled(view: &mut Music) -> &mut bool {
                let header = view.page.header.as_mut().unwrap();
                header.collection.playlist_shuffle.as_mut().unwrap()
            }
            *shuffled(view) = true;
            view.revalidate_page(cx);
            super::navigation::reply(view, page, cx);
            assert!(*shuffled(view));
        });
        ui.frame().await;
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playlist only"]
fn collection_shuffle_stays_on_the_open_page() -> Result<()> {
    use crate::app::PlaybackQuery;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.account = None;
            view.library
                .queue
                .replace(continuation_page(0..3, None).tracks(), 1);
            view.library.queue.collection = Some(collection_source());
            view.player_open = false;
            window.focus(&view.focus, cx);
        });
        for order in [PlaybackOrder::Shuffled, PlaybackOrder::Original] {
            ui.key("s").await;
            ui.update(|view, _, _| {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(
                    matches!(job.query, PlaybackQuery::Collection(source) if source.order == order)
                );
                assert!(
                    !view.player_open,
                    "Shuffle must not open the player page, as on the web"
                );
            });
        }
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playlist responses only"]
fn collection_shuffle_toggles_pending_requests_and_ignores_stale_results() -> Result<()> {
    use crate::app::{AccountOperation, PlaybackIntent, PlaybackQuery};
    use std::sync::atomic::Ordering;

    super::navigation::check_cache_window(async |mut ui| {
        let source = collection_source();
        let tracks = continuation_page(0..3, None).tracks();
        let watch = |shuffled| {
            let queue = if shuffled {
                vec![tracks[1].clone(), tracks[2].clone(), tracks[0].clone()]
            } else {
                tracks.clone()
            };
            crate::watch::Watch {
                current: Some(queue[0].clone()),
                current_index: Some(0),
                queue,
                source: Some("Synthetic playlist".into()),
                ..crate::watch::Watch::default()
            }
        };
        ui.update(|view, window, cx| {
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.account = None;
            view.account_operation = None;
            view.library.autoplay = false;
            view.library.queue.replace(tracks.clone(), 2);
            view.library.queue.collection = Some(source.clone());
            view.library.queue.playing_from = Some("Synthetic playlist".into());
            view.player_open = true;
            view.position = 14.7;
            view.library.last_position = Some(crate::library::LastPosition {
                track_id: tracks[2].id.clone(),
                seconds: 14.7,
                duration: None,
            });
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.error = None;
            window.focus(&view.focus, cx);
            cx.notify();
        });
        ui.frame().await;
        ui.update(|_, window, _| {
            super::render::capture(window, "collection-shuffle-before");
        });
        ui.key("s").await;
        let first = ui.update(|view, _, _| {
            assert_eq!(view.position, 0.);
            assert!(matches!(view.playback, Playback::Loading { paused: false, .. }));
            let job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(&job.query, PlaybackQuery::Collection(source) if source.order == PlaybackOrder::Shuffled));
            job
        });
        ui.key("s").await;
        ui.update(|view, _, cx| {
            let latest = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(&latest.query, PlaybackQuery::Collection(source) if source.order == PlaybackOrder::Original));
            assert!(latest.id > first.id);
            view.playback_result(first.watch_result(Ok(watch(true))), cx);
            assert_eq!(view.library.queue.index, Some(2));
            assert_eq!(view.library.queue.collection.as_ref().unwrap().order, PlaybackOrder::Original);
            view.playback_result(
                latest.watch_result(Err(anyhow::anyhow!("Synthetic unavailable playlist"))),
                cx,
            );
            assert_eq!(view.library.queue.index, Some(2));
            assert_eq!(view.error.as_deref(), Some("Synthetic unavailable playlist"));
            assert_eq!(view.playback, Playback::Stopped);
            assert_eq!(view.position, 14.7, "Play goes on where the song was");
            assert!(view.listening.restored.is_some());
            view.error = None;
        });
        ui.key("s").await;
        ui.update(|view, _, cx| {
            let job = view.playback_jobs.captured().try_recv().unwrap();
            let PlaybackQuery::Collection(_) = &job.query else {
                panic!("Shuffle needs its collection source")
            };
            view.playback_result(job.watch_result(Ok(watch(true))), cx);
            assert!(view.library.queue.iter().eq(&watch(true).queue));
            assert_eq!(view.library.queue.index, Some(0));
            assert!(
                !view.library.queue.shuffled,
                "Service queues must not enable local reshuffling or eager continuation loading"
            );
            assert_eq!(
                view.library.queue.collection.as_ref().unwrap().order,
                PlaybackOrder::Shuffled
            );
        });
        ui.frame().await;
        ui.update(|view, window, cx| {
            super::render::capture(window, "collection-shuffle-active");
            view.remove_queue_track(1, cx);
            assert_eq!(view.library.queue.tracks.len(), 2);
            // A current-song details read must not hide or replace the queue's source.
            view.playback_request(
                PlaybackQuery::Watch {
                    track: Box::new(view.library.queue.current().unwrap().clone()),
                    mode: crate::watch::WatchMode::Details,
                },
                cx,
            );
            view.playback_jobs.captured().try_recv().unwrap();
        });
        ui.key("s").await;
        ui.update(|view, _, cx| {
            let job = view.playback_jobs.captured().try_recv().unwrap();
            let PlaybackQuery::Collection(collection) = &job.query else {
                panic!("Unshuffle needs its collection source")
            };
            assert_eq!(collection.order, PlaybackOrder::Original);
            let issued_id = job.id;
            view.playback_result(job.watch_result(Ok(watch(false))), cx);
            assert!(view.library.queue.iter().eq(&tracks));
            assert_eq!(view.library.queue.index, Some(0));
            view.library.queue =
                serde_json::from_value(serde_json::to_value(&view.library.queue).unwrap()).unwrap();
            view.account_operation = Some(AccountOperation::Refreshing {
                operation: auth::Operation::default(),
                retry_change: false,
                resume: None,
            });
            view.shuffle_queue(cx);
            view.shuffle_queue(cx);
            let Some(AccountOperation::Refreshing {
                resume:
                    Some(PlaybackIntent::Queue {
                        query: PlaybackQuery::Collection(collection),
                        ..
                    }),
                ..
            }) = &view.account_operation
            else {
                panic!("Account recovery must retain the latest shuffle action")
            };
            assert_eq!(collection.order, PlaybackOrder::Original);
            assert!(view.playback_jobs.captured().is_empty());
            assert!(view.playback_generation.load(Ordering::Relaxed) > issued_id);
            view.account_operation = None;
        });
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic queue and local connection failures only"]
fn natural_advancement_retries_a_failed_prefetch_and_continues_the_queue() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let mut calls = 0;
        let (source, events) = crate::queue_source::Worker::with_page_loader(move || {
            calls += 1;
            if calls <= 2 {
                return Err(client
                    .get("http://127.0.0.1:0")
                    .send()
                    .unwrap_err()
                    .without_url()
                    .into());
            }
            Ok(continuation_page(100..102, None))
        });
        ui.update(move |view, _, cx| {
            view.account = None;
            view.library.autoplay = false;
            view.queue_source = source;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &continuation_page(0..100, Some("tail")),
                99,
                PageRequest::Browse,
                None,
            );
            view.playback = Playback::Stopped;
            view.error = None;
            view.prefetch_queue(cx);
        });
        for _ in 0..2 {
            let event = events.recv().await.unwrap();
            ui.update(move |view, _, cx| view.queue_source_result(event, cx));
        }
        ui.update(|view, _, cx| {
            assert!(view.queue_source.error().is_some());
            assert_eq!(view.library.queue.tracks.len(), 100);
            assert_eq!(view.library.queue.index, Some(99));
            view.next(true, cx);
            assert!(
                view.pending_advance
                    .is_some_and(crate::app::PendingAdvance::is_queue),
                "A natural end must retry the failed prefetch"
            );
            assert!(view.queue_source.error().is_none());
        });
        let event = events.recv().await.unwrap();
        ui.update(move |view, _, cx| {
            view.queue_source_result(event, cx);
            assert_eq!(view.library.queue.index, Some(100));
            assert_eq!(view.library.queue.current().unwrap().id, "00000000100");
            assert_eq!(view.library.queue.tracks.len(), 102);
            assert!(!view.library.queue.incomplete);
            assert!(view.pending_advance.is_none());
            assert!(view.error.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window and synthetic queue"]
fn quitting_mid_skip_restores_the_last_song_without_adding_it_to_history() -> Result<()> {
    use crate::library::{LibraryWriter, Store};
    use crate::player::PlayerEvent;

    super::navigation::check_cache_window(async |mut ui| {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("library.json");
        let (player, _requests) = crate::player::record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            let mut tracks = continuation_page(0..4, None).tracks();
            tracks[0].details.episode = Some(Box::default());
            tracks[0].duration = Some(3600);
            view.library.queue.replace(tracks, 0);
            let (store, _) = Store::open(file.clone()).unwrap();
            view.store = Some(LibraryWriter::new(store).0);
            view.play_current(cx);
            // Leave an episode and a song, then skip twice before the next one starts.
            for seconds in [75., 0.1] {
                let track_id = view.active_id.unwrap();
                view.player_event(
                    PlayerEvent::Started {
                        track_id,
                        paused: false,
                        captions: false,
                        live: false,
                    },
                    cx,
                );
                view.player_event(PlayerEvent::Position { track_id, seconds }, cx);
                view.skip_next(cx);
            }
            view.skip_next(cx);
            view.previous(cx);
            assert!(matches!(view.playback, Playback::Loading { .. }));
            drop(view.store.take());
        });
        let (_, saved) = Store::open(file).unwrap();
        assert_eq!(saved.queue.index, Some(2));
        assert!(saved.last_position.is_none());
        let tracks = &saved.queue.tracks;
        assert_eq!(saved.positions.get("guest", &tracks[0]), 75.);
        assert_eq!(
            saved.recent.as_slice(),
            [tracks[1].clone(), tracks[0].clone()]
        );
    })
}

#[test]
#[ignore = "requires an isolated native window and synthetic queue"]
fn quitting_during_shuffle_restores_the_partial_order() -> Result<()> {
    use crate::library::{LibraryWriter, Store};
    let (send, order) = std::sync::mpsc::channel();
    super::navigation::check_cache_window(async move |mut ui| {
        let mut pages = [
            continuation_page(3..6, Some("last")),
            continuation_page(6..9, None),
        ]
        .into_iter();
        let (source, events) =
            crate::queue_source::Worker::with_page_loader(move || Ok(pages.next().unwrap()));
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.queue_source = source;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &continuation_page(0..3, Some("next")),
                1,
                PageRequest::Collection("VLPLnative".into()),
                None,
            );
            view.playback = Playback::Stopped;
            let (store, _) = Store::load().unwrap();
            view.store = Some(LibraryWriter::new(store).0);
            window.focus(&view.focus, cx);
        });
        ui.key("s").await;
        ui.update(|view, _, _| assert!(view.library.queue.shuffled));
        let event = events.recv().await.unwrap();
        ui.update(|view, _, cx| {
            view.queue_source_result(event, cx);
            send.send(view.library.queue.tracks.clone()).unwrap();
        });
    })?;
    let (_, saved) = Store::load()?;
    let expected = order.recv()?;
    assert!(saved.queue.shuffled && saved.queue.incomplete);
    assert_eq!(saved.queue.index, Some(1));
    assert_eq!(saved.queue.tracks.len(), 6);
    assert!(
        saved
            .queue
            .tracks
            .iter()
            .map(|track| &track.id)
            .eq(expected.iter().map(|track| &track.id))
    );
    assert!(saved.queue.source.is_some());
    Ok(())
}

#[test]
#[ignore = "requires an isolated native window and synthetic queue"]
fn restored_likes_only_save_when_the_queue_changes() -> Result<()> {
    use crate::library::{LibraryWriter, Store};
    super::navigation::check_cache_window(async |mut ui| {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("library.json");
        let mut pages = [
            continuation_page(0..2, Some("next")),
            continuation_page(2..3, None),
        ]
        .into_iter();
        let (source, events) =
            crate::queue_source::Worker::with_page_loader(move || Ok(pages.next().unwrap()));
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.queue_source = source;
            let mut page = continuation_page(0..2, None);
            page.saved_without_rest = true;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &page,
                1,
                PageRequest::for_page("VLLM"),
                None,
            );
            view.playback = Playback::Stopped;
            view.next(true, cx);
        });
        for first in [true, false] {
            let event = events.recv().await.unwrap();
            ui.update(|view, _, cx| {
                let (store, _) = Store::open(file.clone()).unwrap();
                view.store = Some(LibraryWriter::new(store).0);
                view.queue_source_result(event, cx);
                drop(view.store.take());
            });
            if first {
                assert!(
                    !file.exists(),
                    "replaying existing likes rewrote the library"
                );
            }
        }
        let (_, saved) = Store::open(file).unwrap();
        assert_eq!(saved.queue.tracks.len(), 3);
        assert_eq!(saved.queue.index, Some(2));
        assert!(!saved.queue.incomplete);
    })
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic queue and local connection failures only"]
fn queue_retry_keeps_the_next_intent_and_a_stopped_retry_cannot_play() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", busy.local_addr().unwrap());
        std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            for stream in busy.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 1024]).unwrap();
                stream
                    .write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            }
        });
        let mut calls = 0;
        let (source, events) = crate::queue_source::Worker::with_page_loader(move || {
            calls += 1;
            if calls <= 4 {
                let error = client
                    .get(&address)
                    .send()
                    .and_then(reqwest::blocking::Response::error_for_status)
                    .unwrap_err()
                    .without_url();
                return Err(error).context("The continuation request for the remaining playlist tracks failed before the next page arrived");
            }
            Ok(continuation_page(1..2, None))
        });
        ui.update(move |view, _, cx| {
            view.account = None;
            view.library.autoplay = false;
            view.queue_source = source;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &continuation_page(0..1, Some("tail")),
                0,
                PageRequest::Collection("VLqueue-retry".into()),
                None,
            );
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            view.player_open = true;
            view.error = None;
            view.prefetch_queue(cx);
        });
        for _ in 0..2 {
            let event = events.recv().await.unwrap();
            ui.update(move |view, _, cx| view.queue_source_result(event, cx));
        }
        ui.update(|view, _, cx| {
            assert!(
                view.playback.is_paused(),
                "Failed prefetch must not change the current song's pause state"
            );
            view.next(false, cx);
            let intent = view.pending_advance.unwrap().intent().playback;
            assert!(
                intent != Playback::Stopped && !intent.is_paused(),
                "Next from pause plays the song it reaches, as on the web"
            );
        });
        let event = events.recv().await.unwrap();
        ui.update(move |view, _, cx| {
            view.queue_source_result(event, cx);
            assert_eq!(view.playback, Playback::Stopped);
            assert!(matches!(
                view.pending_advance,
                Some(crate::app::PendingAdvance::Queue {
                    intent,
                    failed_at: Some(_)
                }) if !intent.playback.is_paused()
            ));
            assert!(view.queue_source.error().is_some());
            assert!(view.library.queue.incomplete);
            assert_eq!(view.library.queue.index, Some(0));
        });
        super::layout::retry_compact_queue(window, ui.cx, &events).await;
        ui.update(|view, _, cx| {
            assert!(
                view.queue_source.error().is_none(),
                "Clicking Retry must dispatch a new continuation request"
            );
            assert!(matches!(
                view.pending_advance,
                Some(crate::app::PendingAdvance::Queue {
                    intent,
                    failed_at: None
                }) if !intent.playback.is_paused()
            ));
            assert!(
                matches!(view.playback, Playback::Loading { paused: false, .. }),
                "Retry must preserve the queue's intent"
            );
            view.stop_playback(cx);
        });
        let event = events.recv().await.unwrap();
        ui.update(move |view, _, cx| {
            view.queue_source_result(event, cx);
            assert_eq!(view.library.queue.tracks.len(), 2);
            assert_eq!(view.library.queue.index, Some(0));
            assert_eq!(view.playback, Playback::Stopped);
            assert!(view.active_id.is_none());
            assert!(view.pending_advance.is_none());
            assert!(view.error.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated native window; synthetic queue and local connection failures only"]
fn the_rest_of_a_playlist_loads_once_the_connection_returns() -> Result<()> {
    use crate::app::{PendingAdvance, window::Network};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    super::navigation::check_cache_window(async |mut ui| {
        for (waited, plays) in [
            (None, None),
            (Some(0), Some(true)),
            (Some(3600), Some(false)),
        ] {
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap();
            let offline = Arc::new(AtomicBool::new(true));
            let connection = offline.clone();
            let (source, events) = crate::queue_source::Worker::with_page_loader(move || {
                if connection.load(Ordering::Relaxed) {
                    let error = client.get("http://127.0.0.1:0").send().unwrap_err();
                    return Err(error).context("The rest of the playlist could not load");
                }
                Ok(continuation_page(1..2, None))
            });
            ui.update(move |view, _, cx| {
                super::isolate_playback(view);
                view.account = None;
                view.account_operation = None;
                view.library.autoplay = false;
                view.network = Network::Online;
                view.error = None;
                view.queue_source = source;
                view.queue_source.replace_queue(
                    &mut view.library.queue,
                    &continuation_page(0..1, Some("tail")),
                    0,
                    PageRequest::Collection("VLqueue-outage".into()),
                    None,
                );
                view.playback = Playback::Loaded {
                    paused: false,
                    buffering: false,
                };
                match waited {
                    None => view.prefetch_queue(cx),
                    Some(_) => view.next(true, cx),
                }
            });
            for _ in 0..2 {
                let event = events.recv().await.unwrap();
                ui.update(move |view, _, cx| view.queue_source_result(event, cx));
            }
            offline.store(false, Ordering::Relaxed);
            ui.update(|view, _, cx| {
                assert!(matches!(view.network, Network::Offline(_)));
                assert_eq!(view.error, None, "The banner already says so");
                if let Some(seconds) = waited {
                    assert_eq!(view.playback, Playback::Stopped);
                    let Some(PendingAdvance::Queue { failed_at, .. }) = &mut view.pending_advance
                    else {
                        panic!("The next song waits for the rest of the playlist")
                    };
                    *failed_at = failed_at.unwrap().checked_sub(Duration::from_secs(seconds));
                }
                view.back_online(cx);
                assert_eq!(view.error, None);
                if let Some(plays) = plays {
                    assert_eq!(view.playback, Playback::loading(!plays));
                }
            });
            let event = events.recv().await.unwrap();
            ui.update(move |view, _, cx| {
                view.queue_source_result(event, cx);
                assert_eq!(view.library.queue.tracks.len(), 2);
                assert_eq!(
                    view.library.queue.index,
                    Some(usize::from(waited.is_some()))
                );
            });
        }
    })
}

#[test]
#[ignore = "requires isolated desktop/D-Bus and network; set YT_MUSIC_NATIVE_TESTS=1"]
fn fallback_notice_survives_playback_and_shuffle_loads_the_whole_playlist() -> Result<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    super::isolate()?;
    // Stand in for the yt-dlp the app would run, reporting an unreviewed version
    // so the account falls back to guest streams.
    let ytdlp = crate::player::find_ytdlp()?;
    let ytdlp = ytdlp
        .to_str()
        .filter(|path| !path.contains('\''))
        .context("Unquotable yt-dlp path")?;
    let wrapper =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("Set private runtime")?)
            .join("yt-dlp");
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&wrapper)?.write_all(format!(
        "#!/bin/sh\nfor arg; do\n  if [ \"$arg\" = --version ]; then echo native-test-mismatch; exit 0; fi\ndone\nexec '{ytdlp}' \"$@\"\n"
    ).as_bytes())?;
    crate::player::TEST_YTDLP
        .set(wrapper)
        .ok()
        .context("yt-dlp stand-in already set")?;

    let (completed, result) = async_channel::bounded::<Result<()>>(1);
    gpui_platform::application().with_assets(crate::assets::Assets).run(move |cx| {
        crate::assets::load_fonts(cx).unwrap();
        crate::input::init(cx);
        let window = cx.open_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(40.), px(40.)), size(px(1320.), px(860.))))),
            titlebar: Some(TitlebarOptions { title: Some("Music playback integration test".into()), ..Default::default() }),
            focus: true,
            ..Default::default()
        }, |window, cx| cx.new(|cx| {
            let mut music = Music::new(Startup::Guest, None, window, cx);
            for target in CatalogTarget::ALL { music.catalog_requests.cancel(target); }
            music.library.queue.replace(vec![Track {
                id: "dQw4w9WgXcQ".into(), title: "Never Gonna Give You Up".into(), artist: "Rick Astley".into(),
                album: None, duration: None, thumbnail: None, details: Default::default(),
            }], 0);
            music.library.autoplay = false;
            music.library.video = false;
            music.library.volume = 0.;
            let player = music.player.as_ref().unwrap();
            player.set_volume(0.).unwrap_or_else(|error| panic!("{error:#}; startup events: {:?}", std::iter::from_fn(|| player.try_recv()).collect::<Vec<_>>()));
            music.player_open = true;
            music
        })).unwrap();
        cx.activate(true);
        cx.spawn(async move |cx| {
            let outcome: Result<()> = async {
                let response = window.update(cx, |music, _, _| {
                    music.player.as_ref().unwrap().set_credentials(auth::PlaybackCredentials {
                        message: [br##"{"cookies":"# Netscape HTTP Cookie File\n","account":{"authuser":"0","delegated_session_id":null,"data_sync_id":"synthetic||"}}"##.as_slice(), b"\n"].concat(),
                    })
                })??;
                response.recv().await.context("Player closed credential response")?.map_err(anyhow::Error::msg)?;
                // Account activation and play_current both replace transient notices.
                cx.background_executor().timer(Duration::from_millis(200)).await;
                window.update(cx, |music, _, cx| music.play_current(cx))?;
                let deadline = Instant::now() + Duration::from_secs(40);
                loop {
                    if window.update(cx, |music, _, _| music.position > 0. && matches!(music.playback, Playback::Loaded { .. }))? { break; }
                    ensure!(Instant::now() < deadline, "Guest fallback did not start audio");
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let notice = window.update(cx, |music, _, _| music.notice.clone())?;
                    if notice.as_deref().is_some_and(|notice| notice.contains("Playing public streams as a guest")) { break; }
                    ensure!(Instant::now() < deadline, "Version mismatch notice was erased before playback: {notice:?}");
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                }
                cx.background_executor().timer(Duration::from_millis(500)).await;
                println!("UI_NOTICE_READY pid={}", std::process::id());
                cx.background_executor().timer(Duration::from_secs(3)).await;
                window.update(cx, |music, _, cx| music.stop_playback(cx))?;
                let page = cx.background_executor().spawn(async {
                    Catalog::new()?.browse(&BrowseLink::new("VLPL979721712CED57BB", "The 200 Greatest Rock & Pop Songs Of All Time"))
                }).await?;
                let initial = page.tracks();
                ensure!(!initial.is_empty() && page.continuation.is_some(), "Use a playlist with continuation pages");
                let first = initial[0].id.clone();
                let initial_count = initial.len();
                let initial_ids: HashSet<_> = initial.into_iter().map(|track| track.id).collect();
                window.update(cx, |music, _, cx| {
                    music.queue_source.replace_queue(&mut music.library.queue, &page, 0, PageRequest::Browse, None);
                    music.route = Route::Browse(BrowseLink::new("VLPL979721712CED57BB", page.title.clone()));
                    music.page = page;
                    music.rebuild_rows();
                    music.error = None;
                    music.shuffle_queue(cx);
                })?;
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    let (incomplete, error) = window.update(cx, |music, _, _| (music.library.queue.incomplete, music.error.clone()))?;
                    ensure!(error.is_none(), "Playlist shuffle failed: {error:?}");
                    if !incomplete { break; }
                    ensure!(Instant::now() < deadline, "Shuffle did not finish all continuation pages");
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                }
                window.update(cx, |music, _, _| -> Result<()> {
                    let queue = &music.library.queue;
                    ensure!(queue.tracks.len() > initial_count, "Shuffle did not fetch continuation tracks");
                    ensure!(queue.current().is_some_and(|track| track.id == first) && queue.index == Some(0), "Shuffle moved the current track");
                    ensure!(queue.tracks.iter().skip(1).take(initial_count - 1).any(|track| !initial_ids.contains(&track.id)), "Continuation pages were not mixed into the upcoming queue");
                    ensure!(music.toast.as_ref().map(|toast| toast.text.as_ref()) == Some("Upcoming songs shuffled"));
                    println!("SHUFFLE_LOADED initial={initial_count} total={} current_preserved=true", queue.tracks.len());
                    Ok(())
                })??;
                Ok(())
            }.await;
            if let Err(error) = &outcome { eprintln!("Native playback check: {error:#}"); }
            let _ = completed.send_blocking(outcome);
            cx.update(|cx| cx.quit());
        }).detach();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(120)).await;
            cx.update(|cx| cx.quit());
        }).detach();
    });
    result
        .try_recv()
        .context("Native playback check did not finish")?
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic account and watch replies only"]
fn an_older_watch_reply_cannot_undo_a_confirmed_library_change() -> Result<()> {
    check_older_watch_reply_after_song_menu_edit(true, false)
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic account and watch replies only"]
fn an_older_watch_reply_cannot_undo_a_confirmed_like() -> Result<()> {
    check_older_watch_reply_after_song_menu_edit(false, false)
}

#[test]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic account and watch replies only"]
fn an_older_watch_reply_cannot_undo_a_like_after_refresh() -> Result<()> {
    check_older_watch_reply_after_song_menu_edit(false, true)
}

fn check_older_watch_reply_after_song_menu_edit(library: bool, refresh: bool) -> Result<()> {
    use crate::account::{self, Effect, Mutation};
    use crate::app::PlaybackQuery;
    use crate::catalog::Rating;
    use crate::watch::{Watch, WatchMode};

    super::navigation::check_cache_window(async move |mut ui| {
        let window = ui.window;
        let (sender, commands) = async_channel::unbounded();
        let (song, job) = ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account_commands = sender;
            view.library.autoplay = false;
            let mut song = view.page.tracks()[0].clone();
            song.details.in_library = library.then_some(false);
            song.details.add_library = library.then(|| "fixture-save".into());
            song.details.remove_library = library.then(|| "fixture-remove".into());
            song.details.rating = (!library).then_some(Rating::Indifferent);
            view.library.queue.replace(vec![song.clone()], 0);
            view.load_current_details(cx);
            let job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(&job.query, PlaybackQuery::Watch {
                    track, mode: WatchMode::Details
                } if track.id == song.id));
            (song, job)
        });

        async fn choose_song_edit(window: gpui::WindowHandle<Music>, cx: &mut gpui::AsyncApp) {
            window
                .update(cx, |view, window, cx| {
                    let song = view.library.queue.current().unwrap().clone();
                    view.open_track_menu(song, None, window, cx);
                })
                .unwrap();
            super::render::wait_for_presented_frame(window, cx).await;
            super::render::key(window, cx, "home").await;
            for _ in 0..3 {
                super::render::key(window, cx, "down").await;
            }
            super::render::key(window, cx, "enter").await;
        }

        let matches_command = |mutation: &Mutation, enable| match mutation {
            Mutation::SongLibrary { track, save } => {
                library && track.id == song.id && *save == enable
            }
            Mutation::RateSong { track, rating } => {
                !library
                    && track.id == song.id
                    && *rating
                        == if enable {
                            Rating::Like
                        } else {
                            Rating::Indifferent
                        }
            }
            _ => false,
        };
        choose_song_edit(window, ui.cx).await;
        let account::Command::Apply { session, mutation } = commands.try_recv().unwrap() else {
            panic!("The song menu must submit an account edit");
        };
        assert!(matches_command(&mutation, true));
        ui.update(|view, window, cx| {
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
            let current = view.library.queue.current().unwrap();
            if library {
                assert_eq!(current.details.in_library, Some(true));
            } else {
                assert!(view.is_liked(current));
            }
            if refresh {
                view.refresh_remote(cx);
            }
            let mut issued = song.clone();
            issued.details.in_library = Some(!library);
            let watch = Watch {
                current: Some(issued.clone()),
                queue: vec![issued],
                current_index: Some(0),
                ..Watch::default()
            };
            view.playback_result(job.watch_result(Ok(watch)), cx);
            assert!(
                view.current_watch().is_some(),
                "The song still needs its playback details"
            );
            assert_eq!(
                view.library.queue.current().unwrap().details.in_library,
                Some(true),
                "Keep the confirmed save and accept library details independently of ratings"
            );
        });

        choose_song_edit(window, ui.cx).await;
        let account::Command::Apply { mutation, .. } = commands.try_recv().unwrap() else {
            panic!("The reopened song menu must submit an account edit");
        };
        assert!(
            matches_command(&mutation, false),
            "The old reply must leave the confirmed edit available to undo"
        );
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window and guest data"]
fn desktop_speed_and_repeat_survive_quitting_before_the_player_replies() -> Result<()> {
    use crate::{
        library::{LibraryWriter, Repeat, Store},
        media_controls::Event,
        player::{PlaybackSpeed, PlayerEvent},
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            let (mut store, _) = Store::load().unwrap();
            store.save(&view.library).unwrap();
            view.store = Some(LibraryWriter::with_initial(store, view.library.clone()).0);
            let (player, commands) = crate::player::record_mpv_commands();
            view.player = Some(player);
            let speed = PlaybackSpeed::try_from(1.25).unwrap();
            let faster = PlaybackSpeed::try_from(1.75).unwrap();
            view.desktop_event(Event::Rate(speed), cx);
            view.desktop_event(Event::Rate(faster), cx);
            // Each mpv reply arrives one choice late.
            view.player_event(PlayerEvent::Speed(speed), cx);
            for _ in 0..2 {
                view.desktop_event(Event::Rate(speed), cx);
                view.desktop_event(Event::LoopStatus(Repeat::One), cx);
            }
            view.player_event(PlayerEvent::Speed(faster), cx);
            drop(view.store.take());
            let (_, saved) = Store::load().unwrap();
            assert_eq!(saved.speed, speed);
            assert_eq!(saved.repeat, Repeat::One);
            assert_eq!(
                commands(),
                [1.25, 1.75, 1.25].map(|rate| serde_json::json!(["set_property", "speed", rate]))
            );
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn settings_speed_and_radio_shuffle_sync_to_desktop_controls() -> Result<()> {
    use crate::{library::RadioShuffle, media_controls::Event, player::PlaybackSpeed};

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;
        let player = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&connection)
            .destination(DESKTOP_PLAYER_NAME)
            .unwrap()
            .path("/org/mpris/MediaPlayer2")
            .unwrap()
            .interface("org.mpris.MediaPlayer2.Player")
            .unwrap()
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .unwrap();

        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.library.autoplay = false;
            view.library
                .queue
                .replace(continuation_page(0..1, None).tracks(), 0);
            view.library.video = false;
            view.player_open = false;
            view.set_playback_speed(PlaybackSpeed::try_from(1.5).unwrap(), cx);
            view.set_video_preference(true, cx);
            assert!(view.library.video);
            assert!(
                !view.player_open,
                "toggling the video preference in Settings must not open the Player Page"
            );
        });
        assert_eq!(player.get_property::<f64>("Rate").unwrap(), 1.5);

        ui.update(|view, _, _| {
            view.library.queue.radio_shuffle = Some(RadioShuffle::Autoplay(true));
            view.publish_desktop();
        });
        assert!(player.get_property::<bool>("Shuffle").unwrap());

        ui.update(|view, _, cx| {
            view.desktop_event(Event::Shuffle(false), cx);
        });
        assert!(!player.get_property::<bool>("Shuffle").unwrap());
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn live_streams_play_at_normal_speed() -> Result<()> {
    use crate::player::{PlaybackSpeed, PlayerEvent, record_mpv_commands};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, commands) = record_mpv_commands();
            view.player = Some(player);
            view.library
                .queue
                .replace(continuation_page(0..2, None).tracks(), 0);
            let speeds = || {
                let commands = commands();
                let speeds = commands.iter().filter(|command| command[1] == "speed");
                speeds
                    .map(|command| command[2].as_f64().unwrap())
                    .collect::<Vec<_>>()
            };
            let start = |view: &mut Music, index, live, cx: &mut gpui::Context<Music>| {
                view.library.queue.select(index);
                view.play_current(cx);
                view.reload_stream().unwrap();
                let started = PlayerEvent::Started {
                    track_id: view.active_id.unwrap(),
                    paused: false,
                    captions: false,
                    live,
                };
                view.player_event(started, cx);
            };
            let double = PlaybackSpeed::try_from(2.).unwrap();

            view.set_playback_speed(PlaybackSpeed::try_from(1.5).unwrap(), cx);
            start(view, 0, true, cx);
            assert_eq!(speeds(), [1.5, 1.]);
            view.set_playback_speed(double, cx);
            assert_eq!(speeds(), [0.; 0], "The new speed waits for the next song");
            start(view, 1, false, cx);
            assert_eq!(speeds(), [2.]);
        });
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn podcast_episodes_remember_their_own_playback_speed() -> Result<()> {
    use crate::player::{PlaybackSpeed, PlayerEvent, record_mpv_commands};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, commands) = record_mpv_commands();
            view.player = Some(player);
            let mut tracks = continuation_page(0..2, None).tracks();
            tracks[1].details.episode = Some(Box::default());
            view.library.queue.replace(tracks, 0);
            let speeds = || {
                commands()
                    .iter()
                    .filter(|command| command[1] == "speed")
                    .map(|command| command[2].as_f64().unwrap())
                    .collect::<Vec<_>>()
            };
            let start = |view: &mut Music, index, live, cx: &mut gpui::Context<Music>| {
                view.library.queue.select(index);
                view.play_current(cx);
                view.reload_stream().unwrap();
                let started = PlayerEvent::Started {
                    track_id: view.active_id.unwrap(),
                    paused: false,
                    captions: false,
                    live,
                };
                view.player_event(started, cx);
            };
            let fast = PlaybackSpeed::try_from(1.5).unwrap();

            start(view, 0, false, cx);
            assert_eq!(speeds(), [0.; 0]);
            start(view, 1, false, cx);
            assert_eq!(speeds(), [0.; 0]);

            // Stepping speed while playing an episode saves a separate podcast speed.
            view.step_playback_speed(true, cx);
            view.step_playback_speed(true, cx);
            assert_eq!(view.library.speed, PlaybackSpeed::default());
            assert_eq!(view.library.podcast_speed, Some(fast));
            assert_eq!(speeds(), [1.25, 1.5]);

            // Returning to a song restores music speed; moving back to the episode restores 1.5x.
            start(view, 0, false, cx);
            assert_eq!(speeds(), [1.]);
            start(view, 1, false, cx);
            assert_eq!(speeds(), [1.5]);

            // A live episode still drops to 1x until a recorded episode plays.
            start(view, 1, true, cx);
            assert_eq!(speeds(), [1.]);
            start(view, 1, false, cx);
            assert_eq!(speeds(), [1.5]);
        });
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; tests episode progress reset without network"]
fn reset_episode_progress_clears_bookmark_and_snaps_stopped_seek_bar() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let mut tracks = continuation_page(0..2, None).tracks();
            for episode in &mut tracks {
                episode.duration = Some(1800);
                episode.details.episode = Some(Box::default());
            }
            let first = tracks[0].clone();
            let second = tracks[1].clone();
            view.library.queue.replace(tracks, 0);
            view.library
                .positions
                .set("guest", &first, 420., 1800., false);
            view.library
                .positions
                .set("guest", &second, 600., 1800., false);
            view.library.last_position = Some(crate::library::LastPosition {
                track_id: first.id.clone(),
                seconds: 420.,
                duration: Some(1800.),
            });

            assert_eq!(view.seek_position(), 420.);

            // Resetting a non-current episode clears only its bookmark.
            view.reset_episode_progress(&second, cx);
            assert_eq!(view.library.positions.get("guest", &second), 0.);
            assert_eq!(view.library.positions.get("guest", &first), 420.);
            assert_eq!(view.seek_position(), 420.);

            // Resetting the current stopped episode clears its bookmark and snaps seek_position to 0.
            view.reset_episode_progress(&first, cx);
            assert_eq!(view.library.positions.get("guest", &first), 0.);
            assert_eq!(view.seek_position(), 0.);
            assert!(view.library.last_position.is_none());
        });
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; tests player bar speed indicator and reset"]
fn speed_indicator_redraws_player_bar_and_resets_music_or_podcast_speed() -> Result<()> {
    use crate::player::PlaybackSpeed;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            win.resize(size(px(1200.), px(700.)));
            let mut tracks = continuation_page(0..2, None).tracks();
            tracks[1].details.episode = Some(Box::default());
            view.library.queue.replace(tracks, 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;
        let before = ui.update(|view, _, cx| view.player_bar.read(cx).renders);

        // Changing music speed redraws the player bar and reset returns it to 1x.
        ui.update(|view, _, cx| {
            view.set_playback_speed(PlaybackSpeed::try_from(1.25).unwrap(), cx);
        });
        ui.frame().await;
        let after_speed = ui.update(|view, _, cx| view.player_bar.read(cx).renders);
        assert!(
            after_speed > before,
            "changing speed must redraw player bar"
        );

        // On a podcast episode while music speed is 1.25x, reset pins podcast speed to 1x without altering music speed.
        ui.update(|view, _, cx| {
            view.library.queue.select(1);
            view.set_podcast_speed(Some(PlaybackSpeed::try_from(1.75).unwrap()), cx);
        });
        ui.frame().await;
        ui.update(|view, _, cx| {
            view.reset_playback_speed(cx);
            assert_eq!(view.library.speed, PlaybackSpeed::try_from(1.25).unwrap());
            assert_eq!(view.library.podcast_speed, Some(PlaybackSpeed::default()));
        });

        // Back on a song, reset brings music speed back to 1x.
        ui.update(|view, _, cx| {
            view.library.queue.select(0);
            view.reset_playback_speed(cx);
            assert_eq!(view.library.speed, PlaybackSpeed::default());
        });
    })
}

#[test]
#[cfg(unix)]
#[ignore = "requires an isolated native window; tests sleep timer player bar indicator"]
fn sleep_timer_indicator_updates_player_bar_on_minute_tick_and_expiry() -> Result<()> {
    use crate::app::playback::sleep::SleepChoice;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, win, cx| {
            super::isolate_playback(view);
            win.resize(size(px(1200.), px(700.)));
            view.library
                .queue
                .replace(continuation_page(0..1, None).tracks(), 0);
            view.playback = Playback::Loaded {
                paused: true,
                buffering: false,
            };
            cx.notify();
        });
        ui.frame().await;

        ui.update(|view, _, cx| {
            view.set_sleep_timer(SleepChoice::Minutes(15), cx);
        });
        ui.frame().await;
        let after_set = ui.update(|view, _, cx| view.player_bar.read(cx).renders);

        // Minute ticks redraw the player bar even while no overlay is open.
        ui.update(|view, _, cx| {
            view.sleep_minute(14, cx);
            assert_eq!(view.sleep_label(), "14 min left");
        });
        ui.frame().await;
        let after_tick = ui.update(|view, _, cx| view.player_bar.read(cx).renders);
        assert!(after_tick > after_set, "sleep tick must redraw player bar");

        // Expiry clears the indicator and redraws the player bar.
        ui.update(|view, _, cx| {
            view.sleep_minute(0, cx);
            assert_eq!(view.sleep_choice(), SleepChoice::Off);
        });
        ui.frame().await;
        let after_expire = ui.update(|view, _, cx| view.player_bar.read(cx).renders);
        assert!(
            after_expire > after_tick,
            "sleep expiry must redraw player bar"
        );
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn queued_songs_with_videos_start_as_the_chosen_kind() -> Result<()> {
    use crate::watch::{MediaPair, WatchMode};
    use std::sync::Arc;

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = crate::player::record_song_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            view.library.autoplay = false;
            view.library.video = true;
            let track = super::account::track;
            let paired = |n: usize| {
                let mut song = track(&format!("song{n:07}"));
                let video = track(&format!("video{n:06}"));
                song.details.pair = Some(Arc::new(MediaPair {
                    song: song.clone(),
                    video,
                }));
                song.details.playlist_row = Some(("VLPLpairs".into(), n - 1));
                song
            };
            view.library.queue.replace(
                vec![track("video000001"), paired(2), paired(3), paired(4)],
                0,
            );
            view.play_current_at(None, false, WatchMode::Details, cx);
            let prepared = |view: &Music| view.player.as_ref().unwrap().next_preparation();
            assert!(prepared(view).unwrap().ends_with("video000002"));

            view.next(false, cx);
            assert!(prepared(view).unwrap().ends_with("video000003"));
            view.library.queue.select(3);
            view.follow_queue_selection(view.playback, cx);
            view.library.video = false;
            view.previous(cx);
            assert!(
                view.library
                    .queue
                    .current()
                    .unwrap()
                    .same_playlist_entry(&paired(3))
            );

            view.stop_playback(cx);
            view.library.video = true;
            view.seek_current(10., cx);
            view.toggle_play(cx);
        });
        let played: Vec<_> = requests()
            .into_iter()
            .filter(|(kind, _)| *kind == "play")
            .map(|(_, id)| id)
            .collect();
        assert_eq!(
            played,
            [
                "video000001",
                "video000002",
                "video000004",
                "song0000003",
                "video000003"
            ]
        );
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn switching_from_longer_video_to_shorter_song_clamps_position() -> Result<()> {
    use crate::{
        library::{LibraryWriter, Store},
        player::{PlayerEvent, record_play_requests},
        watch::WatchMode,
    };

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            let (store, _) = Store::load().unwrap();
            view.store = Some(LibraryWriter::with_initial(store, view.library.clone()).0);
            view.player = Some(player);
            let mut tracks = continuation_page(0..2, None).tracks();
            let mut song = tracks.remove(0);
            song.duration = Some(180);
            let mut video = tracks.remove(0);
            video.duration = Some(300);
            view.library.queue.replace(vec![video.clone()], 0);
            view.library.video = true;
            view.media_pair = Some(Box::new(crate::watch::MediaPair { song, video }));
            view.play_current_at(Some(245.), true, WatchMode::Details, cx);
            view.player_event(
                PlayerEvent::Started {
                    track_id: view.active_id.unwrap(),
                    paused: true,
                    captions: false,
                    live: false,
                },
                cx,
            );
            view.set_video_mode(false, cx);

            // Quit before the replacement stream starts.
            view.finish_listening(false);
            drop(view.store.take());
            let (_, saved) = Store::load().unwrap();
            let position = saved.last_position.unwrap();
            assert_eq!(
                position.track_id,
                saved.queue.current().unwrap().id,
                "resume the new song"
            );
            assert_eq!(position.seconds, 179.);
            assert_eq!(position.duration, Some(180.));
        });
        assert_eq!(requests(), [(245., true), (179., true)]);
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires an isolated native window; records player commands without loading media"]
fn switching_to_video_while_a_songs_playlist_loads_keeps_the_playlist() -> Result<()> {
    use crate::{
        app::PlaybackQuery,
        player::record_play_requests,
        watch::{MediaPair, Watch, WatchMode},
    };

    super::navigation::check_cache_window(async |mut ui| {
        let (player, _requests) = record_play_requests();
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.player = Some(player);
            view.library.autoplay = false;
            let mut tracks = continuation_page(0..4, None).tracks();
            let video = tracks.remove(3);
            let song = tracks[1].clone();
            let pair = MediaPair {
                song: song.clone(),
                video: video.clone(),
            };
            for loaded in [true, false] {
                view.library.video = false;
                view.media_pair = Some(Box::new(pair.clone()));
                view.library.queue.replace(vec![song.clone()], 0);
                view.play_current_at(Some(0.), false, WatchMode::Issued, cx);
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(&job.query, PlaybackQuery::Watch {
                    track, mode: WatchMode::Issued
                } if track.id == song.id));

                view.set_video_mode(true, cx);
                let reply = if loaded {
                    Ok(Watch {
                        current: Some(song.clone()),
                        queue: tracks.clone(),
                        current_index: Some(1),
                        source: Some("Album".into()),
                        alternatives: Some(Box::new(pair.clone())),
                        ..Watch::default()
                    })
                } else {
                    Err(anyhow::anyhow!("Synthetic playlist failure"))
                };
                view.playback_result(job.watch_result(reply), cx);
                // A Details lookup for the video follows the switch.
                view.playback_jobs.captured().try_recv().ok();

                let queue = &view.library.queue;
                assert_eq!(
                    queue.tracks.len(),
                    if loaded { 3 } else { 1 },
                    "The song's playlist must still replace the queue"
                );
                assert_eq!(
                    queue.current().unwrap().id,
                    video.id,
                    "Play the video the user switched to"
                );
                assert!(view.library.video);
                assert!(view.active_id.is_some());
                if !loaded {
                    assert!(
                        view.notice
                            .as_deref()
                            .is_some_and(|notice| notice.starts_with("Could not load the playlist")),
                        "Keep the playlist failure visible"
                    );
                }
            }
        });
    })
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires desktop, private D-Bus and isolated runtime/data; synthetic playback only"]
fn playback_state_machines_clear_empty_player_open_can_pause_chip_and_reload() -> Result<()> {
    use crate::{
        app::{PendingAdvance, Playback, PlaybackQuery, RadioRequest, SeekIntent},
        player::record_play_requests,
        watch::{Watch, WatchMode},
    };

    super::navigation::check_cache_window(async |mut ui| {
        let window = ui.window;
        let connection = start_test_desktop_controls(window, ui.cx).await;
        let mpris = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(&connection)
            .destination(DESKTOP_PLAYER_NAME)
            .unwrap()
            .path("/org/mpris/MediaPlayer2")
            .unwrap()
            .interface("org.mpris.MediaPlayer2.Player")
            .unwrap()
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .unwrap();
        let (player, _requests) = record_play_requests();
        let (source, events) = crate::queue_source::Worker::with_page_loader(|| {
            Err(anyhow::anyhow!("synthetic continuation failure"))
        });

        // 1. start_queue failure on an empty queue never leaves player_open stuck true.
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.player = Some(player);
            view.library.queue = Default::default();
            view.player_open = false;
            let (jobs, pending) = async_channel::bounded(2);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.start_queue(super::playlist("mix"), cx);
            assert!(
                !view.player_open && !view.header_solid(),
                "empty-queue start_queue must not mark player_open while loading"
            );
            let job = view.playback_jobs.captured().try_recv().unwrap();
            view.playback_result(job.watch_result(Err(anyhow::anyhow!("network down"))), cx);
            assert!(
                !view.player_open,
                "failed empty start_queue must clear player_open"
            );
            assert!(!view.open_player_on_queue);
            assert!(!view.header_solid());
            assert_eq!(view.playback, Playback::Stopped);

            // Succeeding on an empty queue opens the player page once tracks arrive.
            let seed = continuation_page(0..1, None).tracks().remove(0);
            view.start_queue(super::playlist("mix"), cx);
            let job = view.playback_jobs.captured().try_recv().unwrap();
            view.playback_result(
                job.watch_result(Ok(Watch {
                    current: Some(seed.clone()),
                    current_index: Some(0),
                    queue: vec![seed],
                    ..Watch::default()
                })),
                cx,
            );
            assert!(
                view.player_open,
                "successful empty start_queue opens player_open"
            );
        });

        // 2. RadioRequest::Chip survives discarding a stale queued More job.
        ui.update(|view, _, cx| {
            let (jobs, pending) = async_channel::bounded(2);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            view.radio_request = None;
            let continuation =
                crate::queue_source::tests::watch(&["00000000000"], Some("tok"), None)
                    .continuation
                    .unwrap();
            view.playback_request(PlaybackQuery::More(continuation), cx);
            let Some(RadioRequest::More(more_id)) = view.radio_request else {
                panic!("expected RadioRequest::More");
            };
            // Simulate a newer Chip request superseding radio_generation while the stale More
            // job still sits in playback_jobs' pending slot.
            let chip_id = view
                .radio_generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            let filter = RadioRequest::Chip(chip_id, crate::app::ChipSection::Queue);
            view.radio_request = Some(filter);
            view.discard_pending_playback();
            assert_eq!(
                view.radio_request,
                Some(filter),
                "discarding a stale More job must not clear an active Chip fetch"
            );
            assert_ne!(more_id, chip_id);
        });

        // 3. reload_stream clears stale pending_seek, captions_track, buffered, and audio_output_reopen.
        ui.update(|view, _, _| {
            let old_id = view.active_id.unwrap();
            view.pending_seek = Some(SeekIntent {
                track_id: old_id,
                revision: 3,
                seconds: 42.,
            });
            view.captions_track = Some(old_id);
            view.buffered = Some((old_id, 60.));
            view.audio_output_reopen = Some(old_id);
            view.reload_stream().unwrap();
            assert_ne!(view.active_id, Some(old_id));
            assert!(view.pending_seek.is_none());
            assert!(view.captions_track.is_none());
            assert!(view.buffered.is_none());
            assert!(view.audio_output_reopen.is_none());
        });

        // 4. PendingAdvance::Queue { failed_at: Some(_) } stops advertising CanPause: true over MPRIS.
        ui.update(move |view, _, cx| {
            view.library.autoplay = false;
            view.queue_source = source;
            view.queue_source.replace_queue(
                &mut view.library.queue,
                &continuation_page(0..1, Some("tail")),
                0,
                PageRequest::Collection("VLfailed-advance".into()),
                None,
            );
            view.active_id = Some(99);
            view.playback = Playback::Loaded {
                paused: false,
                buffering: false,
            };
            view.next(false, cx);
            assert!(matches!(
                view.pending_advance,
                Some(PendingAdvance::Queue {
                    failed_at: None,
                    ..
                })
            ));
        });
        assert!(
            mpris.get_property::<bool>("CanPause").unwrap(),
            "an active pending queue advance may still be paused"
        );
        let event = events.recv().await.unwrap();
        ui.update(move |view, _, cx| {
            view.queue_source_result(event, cx);
            assert_eq!(view.playback, Playback::Stopped);
            assert!(matches!(
                view.pending_advance,
                Some(PendingAdvance::Queue {
                    failed_at: Some(_),
                    ..
                })
            ));
        });
        assert!(
            !mpris.get_property::<bool>("CanPause").unwrap(),
            "a failed stopped queue advance must not advertise CanPause: true"
        );

        // 5. A play waiting on account recovery can be paused from the desktop, as in the app.
        ui.update(|view, _, _| {
            use crate::app::{AccountOperation, PlaybackIntent, PlaybackResume};
            let track = view.library.queue.current().unwrap().clone();
            view.pending_advance = None;
            view.stop_stream();
            view.playback = Playback::loading(false);
            view.account_operation = Some(AccountOperation::RefreshFailed {
                resume: Some(PlaybackIntent::Track(PlaybackResume {
                    video_id: track.id,
                    position: None,
                    paused: false,
                    mode: WatchMode::Details,
                    watch: None,
                    record_history: true,
                    advance: None,
                })),
            });
            view.publish_desktop();
        });
        assert_eq!(
            mpris.get_property::<String>("PlaybackStatus").unwrap(),
            "Playing"
        );
        assert!(
            mpris.get_property::<bool>("CanPause").unwrap(),
            "a play deferred by account recovery must accept the desktop's Pause"
        );
        ui.update(|view, _, _| {
            view.playback = Playback::Stopped;
            view.publish_desktop();
        });
        assert!(mpris.get_property::<bool>("CanPlay").unwrap());
        assert!(
            !mpris.get_property::<bool>("CanPause").unwrap(),
            "while stopped, the desktop can retry Play but cannot pause the reconnect"
        );
        ui.update(|view, _, _| {
            view.account_operation = None;
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; no player"]
fn an_artists_shuffle_button_takes_focus_from_the_search_box() -> Result<()> {
    use crate::catalog::PlaylistTarget;
    use gpui::Focusable as _;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, window, cx| {
            super::isolate_playback(view);
            window.resize(gpui::size(px(1280.), px(800.)));
            view.route = Route::Browse(BrowseLink::new("UCshuffle", "Artist"));
            view.page = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicImmersiveHeaderRenderer":{
                    "title":{"simpleText":"Artist"}
                }},"contents":[]}),
                "Artist",
            )
            .unwrap();
            let shuffle = PlaylistTarget::from_navigation(&serde_json::json!({
                "watchPlaylistEndpoint": {"playlistId": "RDAOshuffle", "params": "shuffle%3D"}
            }));
            view.page.header.as_mut().unwrap().shuffle = shuffle.map(Into::into);
            view.catalog_requests.cancel(CatalogTarget::Page);
            view.rebuild_rows();
            window.focus(&view.search.focus_handle(cx), cx);
            cx.notify();
        });
        ui.frame().await;
        let shuffle = point(px(410.), px(364.));
        ui.hover(shuffle).await;
        ui.click(shuffle, gpui::MouseButton::Left);
        ui.frame().await;
        ui.update(|view, window, cx| {
            assert!(view.playback_jobs.captured().try_recv().is_ok());
            assert!(!view.search.focus_handle(cx).is_focused(window));
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; no player"]
fn a_mix_started_while_an_account_connects_plays_under_that_account() -> Result<()> {
    use crate::{
        app::{PlaybackIntent, PlaybackQuery, PlaybackResume},
        watch::WatchMode,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.account = None;
            let songs = crate::queue_source::tests::watch(&["aaaaaaaaaaa"], None, None).queue;
            let watch = songs[0].mix().details.watch;
            view.library.queue.replace(songs, 0);
            view.finish_account_playback(
                Some(PlaybackIntent::Track(PlaybackResume {
                    video_id: "aaaaaaaaaaa".into(),
                    position: None,
                    paused: false,
                    mode: WatchMode::Issued,
                    watch: watch.clone(),
                    record_history: true,
                    advance: None,
                })),
                false,
                cx,
            );
            assert_eq!(view.error, None);
            let job = view.playback_jobs.captured().try_recv().unwrap();
            let PlaybackQuery::Watch { track, mode } = &job.query else {
                panic!("Expected the mix");
            };
            assert!(*mode == WatchMode::Issued && track.details.watch == watch);
        });
    })
}

#[test]
#[ignore = "requires a native window and isolated guest data; no player"]
fn pressing_a_song_looks_it_up_and_only_its_click_plays_it() -> Result<()> {
    use crate::catalog::ShelfLayout;

    super::navigation::check_cache_window(async |mut ui| {
        let (player, requests) = crate::player::record_song_requests();
        let mut player = Some(player);
        let elsewhere = point(px(2.), px(2.));
        for (layout, spot) in [
            (ShelfLayout::Songs, point(px(32.), px(28.))),
            (ShelfLayout::Cards, point(px(80.), px(80.))),
        ] {
            ui.update(|view, _, cx| {
                super::isolate_playback(view);
                view.account = None;
                view.library.video = false;
                view.library.queue = Default::default();
                if let Some(player) = player.take() {
                    view.player = Some(player);
                }
                view.route = Route::Home;
                view.page = crate::app::sync::tests::page(8, false);
                view.page.shelves[0].layout = layout;
                view.player_open = false;
                view.shelf_scroll.clear();
                view.catalog_requests.cancel(CatalogTarget::Page);
                view.rebuild_rows();
                cx.notify();
            });
            let mut shelf = None;
            for _ in 0..10 {
                ui.frame().await;
                shelf = ui.update(|view, _, _| view.shelf_scroll.get(&0)?.bounds_for_item(0));
                if shelf.is_some() {
                    break;
                }
            }
            let first = shelf.expect("the shelf is drawn");
            let song = first.origin + spot;
            let id = "00000000000".to_owned();
            requests();

            ui.hover(song).await;
            ui.press(song).await;
            assert_eq!(requests(), [("look up", id.clone())], "{layout:?}");
            ui.release(elsewhere);
            ui.frame().await;
            assert_eq!(requests(), [], "{layout:?}");

            if layout == ShelfLayout::Cards {
                let card = ui.update(|view, window, _| view.page_layout(window).card_width());
                let menu = first.origin + point(px(card - 22.), px(26.));
                ui.update(|view, window, cx| window.focus(&view.focus, cx));
                ui.hover(menu).await;
                ui.click(menu, gpui::MouseButton::Left);
                ui.frame().await;
                ui.update(|view, _, cx| {
                    let overlay = view.overlay.as_ref().unwrap();
                    assert!(overlay.kind.is_more_menu());
                    assert!(
                        overlay.opener.as_ref().is_some_and(|it| *it != view.focus),
                        "closing the menu returns focus to its button"
                    );
                    view.drop_overlay(cx);
                });
                ui.frame().await;
                assert_eq!(requests(), [], "opening a card's menu plays nothing");
            }

            ui.hover(song).await;
            ui.click(song, gpui::MouseButton::Left);
            ui.frame().await;
            assert_eq!(
                requests(),
                [("look up", id.clone()), ("play", id)],
                "{layout:?}"
            );
        }

        ui.update(|view, _, cx| {
            let songs = crate::app::sync::tests::page(4, false).tracks();
            view.library.queue.replace(songs, 0);
            view.player_open = true;
            cx.notify();
        });
        ui.frame().await;
        let queue = ui.update(|view, _, _| view.player_page.queue_bounds.get());
        let row = queue.top() + px(57. * 2. + 28.);
        ui.hover(point(queue.left() + px(80.), row)).await;
        ui.press(point(queue.left() + px(80.), row)).await;
        assert_eq!(requests(), [("look up", "00000000002".to_owned())]);
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic cached album"]
fn playing_a_cached_album_keeps_playlist_and_collection_metadata() -> Result<()> {
    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);

            let mut page = crate::app::sync::tests::page(3, false);
            let mut header = crate::catalog::parse_page(
                &serde_json::json!({"header":{"musicResponsiveHeaderRenderer":{
                    "title":{"simpleText":"Cached Album"}
                }},"contents":[]}),
                "Cached Album",
            )
            .unwrap()
            .header
            .unwrap();
            header.collection.play = None;
            header.collection.shuffle = None;
            header.collection.playlist_id = Some("OLAK5uy_cached".into());
            page.header = Some(header);
            view.route = Route::Browse(BrowseLink::new("MPREb_cached", "Cached Album"));
            view.page = page;
            view.rebuild_rows();

            view.replace_page_queue(0, cx);
            assert_eq!(
                view.library.queue.playlist.as_deref(),
                Some("OLAK5uy_cached")
            );
            assert_eq!(
                view.library.queue.collection,
                crate::queue_source::CollectionPlayback::from_page("MPREb_cached")
            );
            assert_eq!(view.shuffle_state(), Some(false));
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic queue"]
fn shuffling_skips_in_flight_replacement_and_replacing_queue_dismisses_undo() -> Result<()> {
    use crate::{
        app::{PlaybackQuery, ToastAction},
        catalog::PlaylistTarget,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            let (jobs, pending) = async_channel::bounded(4);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);

            let songs = crate::app::sync::tests::page(5, false).tracks();
            view.library.queue.replace(songs.clone(), 0);
            view.shuffle_queue(cx);
            assert!(matches!(
                view.toast.as_ref().and_then(|toast| toast.action.as_ref()),
                Some(ToastAction::RestoreOrder { .. })
            ));
            view.clear_queue(cx);
            assert!(
                view.toast.is_none(),
                "clearing the queue must dismiss a stale shuffle Undo toast"
            );

            view.page = crate::app::sync::tests::page(5, false);
            view.rebuild_rows();
            view.library.queue.replace(songs.clone(), 0);
            view.shuffle_queue(cx);
            assert!(matches!(
                view.toast.as_ref().and_then(|toast| toast.action.as_ref()),
                Some(ToastAction::RestoreOrder { .. })
            ));
            view.replace_page_queue(0, cx);
            assert!(
                view.toast.is_none(),
                "replacing the queue from a page must dismiss a stale shuffle Undo toast"
            );

            view.library.queue.replace(songs, 0);
            view.shuffle_queue(cx);
            let before_ids: Vec<_> = view
                .library
                .queue
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect();
            let target = PlaylistTarget::from_navigation(&serde_json::json!({
                "watchEndpoint": {"playlistId": "RDAMVM00000000000"}
            }))
            .unwrap();
            view.start_queue_with_pause(
                PlaybackQuery::Playlist(std::sync::Arc::new(target)),
                false,
                cx,
            );
            assert!(view.replacing_queue());
            assert!(view.toast.is_none());
            view.shuffle_queue(cx);
            let after_ids: Vec<_> = view
                .library
                .queue
                .tracks
                .iter()
                .map(|track| track.id.clone())
                .collect();
            assert_eq!(after_ids, before_ids);
            assert!(view.toast.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic queue chips"]
fn queue_chip_updates_or_clears_radio_shuffle_from_the_loaded_mix() -> Result<()> {
    use crate::{
        app::{ChipSection, RadioRequest},
        catalog::{PlaybackActions, PlaylistTarget, WatchTarget},
        library::RadioShuffle,
        queue_source::tests::watch,
        watch::QueueShuffle,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);

            let target = |id: &str| {
                std::sync::Arc::new(
                    PlaylistTarget::from_navigation(&serde_json::json!({
                        "watchEndpoint": {"playlistId": id}
                    }))
                    .unwrap(),
                )
            };
            let old_shuffle = QueueShuffle {
                shuffled: false,
                actions: std::sync::Arc::new(PlaybackActions {
                    play: target("RDAMVMoldplay"),
                    shuffle: target("RDAMVMoldshuf"),
                }),
            };
            let new_shuffle = QueueShuffle {
                shuffled: true,
                actions: std::sync::Arc::new(PlaybackActions {
                    play: target("RDAMVMnewplay"),
                    shuffle: target("RDAMVMnewshuf"),
                }),
            };

            let current = watch(&["aaaaaaaaaaa", "bbbbbbbbbbb"], None, None);
            view.library.queue.replace(current.queue.clone(), 0);
            view.library.queue.radio_shuffle = Some(RadioShuffle::Issued(old_shuffle));

            // Loading a generated queue chip with its own shuffle replaces the previous radio_shuffle.
            let mut next_mix = watch(&["aaaaaaaaaaa", "ccccccccccc"], None, None);
            next_mix.source_target = Some(
                WatchTarget::try_from(serde_json::json!({"playlistId": "RDAMVMaaaaaaaaaaa"}))
                    .unwrap(),
            );
            next_mix.shuffle = Some(new_shuffle.clone());
            view.radio_request = Some(RadioRequest::Chip(1, ChipSection::Queue));
            view.queue_chip_loaded(0, 1, None, Ok(next_mix), cx);
            assert!(matches!(
                &view.library.queue.radio_shuffle,
                Some(RadioShuffle::Issued(shuffle))
                    if shuffle.shuffled && shuffle.actions.shuffle == new_shuffle.actions.shuffle
            ));

            // Loading a queue chip without shuffle actions clears radio_shuffle instead of keeping stale targets.
            let plain_mix = watch(&["aaaaaaaaaaa", "ddddddddddd"], None, None);
            view.radio_request = Some(RadioRequest::Chip(2, ChipSection::Queue));
            view.queue_chip_loaded(0, 2, None, Ok(plain_mix), cx);
            assert!(view.library.queue.radio_shuffle.is_none());
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic autoplay"]
fn removing_upcoming_queue_songs_near_the_end_fetches_autoplay() -> Result<()> {
    use crate::{app::PlaybackQuery, queue_source::tests::watch};

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            let (jobs, pending) = async_channel::bounded(4);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);

            let songs = [
                "aaaaaaaaaaa",
                "bbbbbbbbbbb",
                "ccccccccccc",
                "ddddddddddd",
                "eeeeeeeeeee",
                "fffffffffff",
            ];
            let initial = watch(&songs, Some("more-autoplay"), None);
            view.library.queue.replace(initial.queue.clone(), 0);
            view.radio = initial.continuation.clone();
            view.autoplay_seeded = true;

            // With 5 upcoming tracks, removing 1 (leaving 4 > 3) does not fetch yet.
            view.remove_queue_track(5, cx);
            assert!(view.playback_jobs.captured().try_recv().is_err());

            // Removing another leaves 3 upcoming tracks, which immediately asks for autoplay.
            view.remove_queue_track(4, cx);
            let job = view
                .playback_jobs
                .captured()
                .try_recv()
                .expect("removing upcoming tracks down to 3 must trigger autoplay fetch");
            assert!(matches!(job.query, PlaybackQuery::More(_)));
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic queue"]
fn dismissing_the_queue_offers_undo_that_restores_the_queue() -> Result<()> {
    use crate::app::ToastAction;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            super::isolate_playback(view);
            view.account = None;
            view.account_operation = None;
            let (player, requests) = crate::player::record_play_requests();
            view.player = Some(player);

            let songs = crate::app::sync::tests::page(4, false).tracks();
            let duration = (songs[1].id.clone(), 240.);
            view.library.queue.replace(songs, 1);
            view.position = 150.;
            view.measured_duration = Some(duration.clone());
            view.library.queue.playing_from = Some("Road trip".into());

            view.dismiss_queue_with_undo(cx);
            assert!(view.library.queue.tracks.is_empty());
            assert_eq!(
                view.toast.as_ref().map(|toast| toast.text.as_ref()),
                Some("Queue dismissed")
            );
            assert!(matches!(
                view.toast.as_ref().and_then(|toast| toast.action.as_ref()),
                Some(ToastAction::RestoreQueue { .. })
            ));

            view.measured_duration = None;
            assert!(view.run_toast_action(cx));
            assert_eq!(view.library.queue.tracks.len(), 4);
            assert_eq!(view.library.queue.index, Some(1));
            assert_eq!(
                view.library.queue.playing_from.as_deref(),
                Some("Road trip")
            );
            assert!(view.toast.is_none());
            assert_eq!(view.seek_position(), 150.);
            assert_eq!(view.measured_duration, Some(duration));
            assert!(requests().is_empty());
            view.toggle_play(cx);
            assert_eq!(requests(), [(150., false)]);
        });
    })
}

/// Music goes on after a single, and Up next lists what follows an album as it starts.
#[test]
#[ignore = "requires an isolated desktop; no player, synthetic album and autoplay"]
fn autoplay_follows_an_album_with_its_own_mix() -> Result<()> {
    use crate::{
        app::{PlaybackQuery, PlaybackResult},
        queue_source::tests::watch,
        watch::WatchPage,
    };

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            let (jobs, pending) = async_channel::bounded(1);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);
            let album = [
                "aaaaaaaaaaa",
                "bbbbbbbbbbb",
                "ccccccccccc",
                "ddddddddddd",
                "eeeeeeeeeee",
            ];
            let answer = |view: &mut Music, result, cx: &mut gpui::Context<Music>| {
                let job = view.playback_jobs.captured().try_recv().unwrap();
                assert!(matches!(&job.query, PlaybackQuery::More(more) if more.starts_mix()));
                let id = job.id;
                view.playback_result(
                    PlaybackResult::More {
                        id,
                        session_rejected: false,
                        result,
                    },
                    cx,
                );
            };
            let play = |view: &mut Music, songs: &[&str], cx: &mut gpui::Context<Music>| {
                view.stop_playback(cx);
                let played = watch(songs, None, None);
                view.library.queue.replace(played.queue.clone(), 0);
                view.library.queue.playlist = Some("OLAK5uy_album".into());
                view.now_playing = Some(played);
                view.extend_autoplay(cx);
            };

            play(view, &album, cx);
            let similar = watch(&["fffffffffff"], Some("page-2"), None);
            answer(
                view,
                Ok(WatchPage {
                    queue: similar.queue,
                    continuation: similar.continuation,
                    ..Default::default()
                }),
                cx,
            );
            assert_eq!(view.autoplay_tracks.len(), 1);
            view.extend_autoplay(cx);
            assert!(
                view.playback_jobs.captured().try_recv().is_err(),
                "the next page waits for the end of the album"
            );

            play(view, &album[..1], cx);
            assert!(view.transport().can_go_next);
            answer(view, Err("no mix".into()), cx);
            assert!(view.error.is_none());
            assert!(view.radio.is_none());
            assert!(view.playback_jobs.captured().try_recv().is_err());
        });
    })
}

#[test]
#[ignore = "requires an isolated desktop; no player, synthetic playlist and autoplay"]
fn failed_playlist_mix_falls_back_to_song_mix_after_starting_a_queue() -> Result<()> {
    use crate::{
        app::{PlaybackQuery, PlaybackResult, QueueUpdate},
        catalog::WatchTarget,
        queue_source::tests::watch,
        watch::{WatchMode, WatchPage},
    };
    use std::sync::atomic::Ordering;

    super::navigation::check_cache_window(async |mut ui| {
        ui.update(|view, _, cx| {
            view.account = None;
            view.account_operation = None;
            view.startup_settled = false;
            let (player, _requests) = crate::player::record_play_requests();
            view.player = Some(player);
            view.library.autoplay = true;
            let (jobs, pending) = async_channel::bounded(4);
            view.playback_jobs = crate::app::PlaybackJobs::capture(jobs, pending);

            // Guest starts a 1-song private playlist via start_queue (QueueUpdate::Replace).
            let mut single = watch(&["aaaaaaaaaaa"], None, None);
            single.source_target = Some(
                WatchTarget::try_from(serde_json::json!({"playlistId": "PLprivate"})).unwrap(),
            );
            let id = view.playback_generation.load(Ordering::Relaxed);
            view.playback_result(
                PlaybackResult::Watch {
                    id,
                    account_revision: view.account_revision,
                    update: QueueUpdate::Replace,
                    collection: None,
                    result: Ok(Box::new(single)),
                    session_rejected: false,
                },
                cx,
            );

            // First job is RDAMPL playlist mix. Failing it must request the song's own mix.
            let mix_job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(&mix_job.query, PlaybackQuery::More(more) if more.starts_mix()));
            view.playback_result(
                PlaybackResult::More {
                    id: mix_job.id,
                    session_rejected: false,
                    result: Err("no mix".into()),
                },
                cx,
            );
            let details_job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(
                &details_job.query,
                PlaybackQuery::Watch {
                    track,
                    mode: WatchMode::Details
                } if track.id == "aaaaaaaaaaa"
            ));

            // Song mix arrives -> autoplay seeds its recommendations.
            let song_mix = watch(
                &["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"],
                Some("more"),
                None,
            );
            view.playback_result(
                PlaybackResult::Watch {
                    id: details_job.id,
                    account_revision: view.account_revision,
                    update: QueueUpdate::Preserve,
                    collection: None,
                    result: Ok(Box::new(song_mix)),
                    session_rejected: false,
                },
                cx,
            );
            assert_eq!(
                view.autoplay_tracks
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["bbbbbbbbbbb", "ccccccccccc"]
            );

            // When WatchMode::Details arrives before RDAMPL fails (signed-in path),
            // failing RDAMPL seeds from that song mix immediately without another request.
            view.stop_playback(cx);
            let mut single = watch(&["ddddddddddd"], None, None);
            single.source_target = Some(
                WatchTarget::try_from(serde_json::json!({"playlistId": "PLprivate2"})).unwrap(),
            );
            let id = view.playback_generation.load(Ordering::Relaxed);
            view.playback_result(
                PlaybackResult::Watch {
                    id,
                    account_revision: view.account_revision,
                    update: QueueUpdate::Replace,
                    collection: None,
                    result: Ok(Box::new(single)),
                    session_rejected: false,
                },
                cx,
            );
            let mix_job = view.playback_jobs.captured().try_recv().unwrap();
            assert!(matches!(&mix_job.query, PlaybackQuery::More(more) if more.starts_mix()));
            let song_mix = watch(&["ddddddddddd", "eeeeeeeeeee"], None, None);
            let details_id = view.playback_generation.load(Ordering::Relaxed);
            view.playback_result(
                PlaybackResult::Watch {
                    id: details_id,
                    account_revision: view.account_revision,
                    update: QueueUpdate::Preserve,
                    collection: None,
                    result: Ok(Box::new(song_mix)),
                    session_rejected: false,
                },
                cx,
            );
            assert!(view.autoplay_tracks.is_empty());
            view.playback_result(
                PlaybackResult::More {
                    id: mix_job.id,
                    session_rejected: false,
                    result: Err::<WatchPage, _>("no mix".into()),
                },
                cx,
            );
            assert_eq!(
                view.autoplay_tracks
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["eeeeeeeeeee"]
            );
            assert!(view.playback_jobs.captured().try_recv().is_err());
        });
    })
}
