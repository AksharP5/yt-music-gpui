use super::{
    CatalogRequests, CatalogTarget, DetailList, Playback, Query, QueueUpdate,
    acknowledge_song_change, adopt_watch_queue, apply_track_details, carousel_page,
    playlist_move_targets, visible_cards,
};
use crate::{
    account::Mutation,
    catalog::{BrowseLink, Item, Rating, Track},
    library::Queue,
    watch::Watch,
};
use gpui::{ListOffset, px};
use std::collections::{HashMap, VecDeque};

#[test]
fn regenerated_autoplay_skips_cached_and_pending_recommendations() {
    let track = |id: &str| Track {
        id: id.into(),
        title: id.into(),
        artist: String::new(),
        album: None,
        duration: None,
        thumbnail: None,
        details: Default::default(),
    };
    let mut queue = Queue::default();
    queue.replace(vec![track("seed"), track("played-autoplay")], 1);
    let mut recommendations = VecDeque::from([track("pending")]);
    super::playback::queue::append_recommendations(
        &queue,
        &mut recommendations,
        [
            track("played-autoplay"),
            track("seed"),
            track("fresh"),
            track("pending"),
            track("fresh"),
            track("next"),
        ],
    );
    assert_eq!(
        recommendations
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["pending", "fresh", "next"]
    );
    assert_eq!(queue.index, Some(1));
}

#[test]
fn errors_show_a_short_summary_with_the_diagnostic_left_intact() {
    let detail = "Could not load Home: error sending request for url (https://music.youtube.com/youtubei/v1/browse): client error (Connect): dns error: failed to lookup address information";
    assert_eq!(
        super::pages::error_summary(detail),
        "Could not connect to YouTube Music. Check your connection and try again."
    );
    assert_eq!(
        super::pages::error_summary("Could not save your music: disk full"),
        "Could not save your music"
    );
    assert!(
        super::pages::error_summary(&"long diagnostic ".repeat(100))
            .chars()
            .count()
            <= 161
    );
}

#[test]
fn collection_layout_preserves_scroll_when_the_header_moves_between_columns() {
    let mut details = DetailList::new();
    details.reset_rows(100);
    details.set_inline_header(true);
    assert_eq!(details.state.item_count(), 101);
    assert_eq!(details.state.logical_scroll_top().item_ix, 0);
    details.state.scroll_to(ListOffset {
        item_ix: 31,
        offset_in_item: px(8.),
    });
    details.set_inline_header(false);
    assert_eq!(details.state.item_count(), 100);
    assert_eq!(details.state.logical_scroll_top().item_ix, 30);
    assert_eq!(details.state.logical_scroll_top().offset_in_item, px(8.));
    details.set_inline_header(true);
    assert_eq!(details.state.logical_scroll_top().item_ix, 31);
    details.reset_rows(200);
    assert_eq!(details.state.item_count(), 201);
    assert_eq!(details.state.logical_scroll_top().item_ix, 31);
}

#[test]
fn replacing_the_list_tail_preserves_scroll_and_the_empty_list_origin() {
    let mut details = DetailList::new();
    details.reset_rows(100);
    details.set_inline_header(true);
    details.state.scroll_to(ListOffset {
        item_ix: 31,
        offset_in_item: px(8.),
    });
    details.replace_tail(100, 100);
    assert_eq!(details.state.item_count(), 201);
    assert_eq!(details.state.logical_scroll_top().item_ix, 31);
    assert_eq!(details.state.logical_scroll_top().offset_in_item, px(8.));
    details.replace_tail(180, 20);
    assert_eq!(details.state.item_count(), 201);
    assert_eq!(details.state.logical_scroll_top().item_ix, 31);

    let mut empty = DetailList::new();
    empty.state.scroll_to(ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    });
    empty.replace_tail(0, 5);
    assert_eq!(empty.state.item_count(), 5);
    assert_eq!(empty.state.logical_scroll_top().item_ix, 0);
    assert_eq!(empty.state.logical_scroll_top().offset_in_item, px(0.));
}

#[test]
fn issued_queue_adoption_preserves_manual_edits_and_the_selected_occurrence() {
    let track = |id: &str| Track {
        id: id.into(),
        title: id.into(),
        artist: "Artist".into(),
        album: None,
        duration: None,
        thumbnail: None,
        details: Default::default(),
    };
    let seed = track("abcdefghijk");
    let next = track("lmnopqrstuv");
    let watch = Watch {
        source_target: None,
        chips: Vec::new(),
        shuffle: None,
        current: Some(seed.clone()),
        current_index: Some(1),
        queue: vec![next.clone(), seed.clone(), next.clone()],
        source: None,
        lyrics: None,
        related: None,
        comments: None,
        alternatives: None,
        continuation: None,
    };
    let mut queue = Queue::default();
    queue.replace(vec![seed.clone()], 0);
    assert!(adopt_watch_queue(&mut queue, &watch, QueueUpdate::Adopt).unwrap());
    assert_eq!(queue.index, Some(1));
    assert_eq!(queue.current().unwrap().id, seed.id);
    assert_eq!(
        queue
            .tracks
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        [next.id.as_str(), seed.id.as_str(), next.id.as_str()]
    );

    queue.replace(vec![seed.clone(), track("manual-edit")], 0);
    assert!(!adopt_watch_queue(&mut queue, &watch, QueueUpdate::Adopt).unwrap());
    assert_eq!(queue.tracks[1].id, "manual-edit");
    assert_eq!(queue.index, Some(0));
    assert!(!adopt_watch_queue(&mut queue, &watch, QueueUpdate::Preserve).unwrap());
    assert_eq!(queue.tracks[1].id, "manual-edit");

    queue.replace(vec![track("new-selection")], 0);
    assert!(!adopt_watch_queue(&mut queue, &watch, QueueUpdate::Adopt).unwrap());
    assert_eq!(queue.current().unwrap().id, "new-selection");
    assert!(adopt_watch_queue(&mut queue, &watch, QueueUpdate::Replace).unwrap());
    assert_eq!(queue.current().unwrap().id, seed.id);
}

#[test]
fn page_refresh_preserves_sidebar_requests() {
    let mut requests = CatalogRequests::new();
    requests.request(Query::Home, 0, 0, 0, None).unwrap();
    let old_page = requests.generations[CatalogTarget::Page as usize]
        .load(std::sync::atomic::Ordering::Relaxed);
    requests
        .request(Query::SidebarPlaylists, 0, 0, 0, None)
        .unwrap();
    requests.request(Query::Explore, 0, 0, 0, None).unwrap();
    let pending = std::iter::from_fn(|| requests.pending.try_recv().ok()).collect::<Vec<_>>();
    assert_eq!(pending.len(), 2);
    for target in [CatalogTarget::Page, CatalogTarget::Sidebar] {
        assert_eq!(
            pending
                .iter()
                .filter(|job| job.query.target() == target)
                .count(),
            1
        );
    }
    assert!(
        pending
            .iter()
            .any(|job| matches!(job.query, Query::Explore))
    );
    assert!(!requests.finish(CatalogTarget::Page, old_page));
}

#[test]
fn carousel_only_renders_nearby_cards_and_clamps_after_a_shorter_refresh() {
    assert_eq!(visible_cards(100, 0., 612., 204.), 0..4);
    assert_eq!(visible_cards(100, 2040., 612., 204.), 10..14);
    assert_eq!(visible_cards(100, 100000., 612., 204.), 96..100);
    assert_eq!(visible_cards(2, 100000., 612., 204.), 0..2);
    assert_eq!(visible_cards(0, 0., 612., 204.), 0..0);
}

#[test]
fn carousel_buttons_move_a_whole_page_of_cards() {
    // The web's 1280px Explore shelf: five 146.4px cards with 24px gaps in 828px.
    assert_eq!(carousel_page(828., 146.4, 24.), 5. * 170.4);
    // At 900px four 180px cards fit in the 828px bleed, even with a fifth partly shown.
    assert_eq!(carousel_page(828., 180., 16.), 4. * 196.);
    // A card wider than the shelf still moves one card.
    assert_eq!(carousel_page(300., 436., 16.), 452.);
}

#[test]
fn narrow_grids_drop_columns_at_the_webs_breakpoints() {
    use super::pages::PageLayout;

    let columns = |window: f32| {
        let layout = PageLayout::new(window, window);
        (
            layout.small_grid().0,
            layout.video_grid().0,
            layout.mood_columns(),
        )
    };
    assert_eq!(columns(400.), (2, 1, 2));
    assert_eq!(columns(500.), (3, 1, 2));
    assert_eq!(columns(700.), (4, 2, 3));
    assert_eq!(columns(800.), (5, 2, 3));
}

#[test]
fn music_videos_stay_four_across_on_the_widest_windows() {
    use super::pages::PageLayout;

    for window in [936., 1280., 1920., 2560.] {
        assert_eq!(PageLayout::new(window, window - 240.).video_grid().0, 4);
    }
}

#[test]
fn page_layout_centers_columns_in_the_full_area_beside_the_guide() {
    use super::pages::PageLayout;

    // 850px with 72px rail: 654px browse column at x=134, 560px search at x=181,
    // 666px collection track list at x=128.
    let narrow = PageLayout::new(850., 850. - 72.);
    assert_eq!(narrow.column, 654.);
    assert_eq!(72. + narrow.inset, 134.);
    assert_eq!(72. + narrow.search_inset(), 181.);
    assert_eq!(72. + narrow.collection_inset(true), 128.);
    assert_eq!(850. - 72. - 2. * narrow.collection_inset(true), 666.);

    // 935px with 72px rail: 751px collection track list at x=128.
    let narrow_max = PageLayout::new(935., 935. - 72.);
    assert_eq!(72. + narrow_max.collection_inset(true), 128.);
    assert_eq!(935. - 72. - 2. * narrow_max.collection_inset(true), 751.);

    // Without a rail, album track lists keep 16px and playlists 22px from the
    // edges, centered at most 555 and 549px wide.
    let phone = PageLayout::new(400., 400.);
    assert_eq!(
        (phone.collection_inset(true), phone.collection_inset(false)),
        (16., 22.)
    );
    // Measured at 400px: a 368px browse column at x=16 and 160px cards.
    assert_eq!((phone.inset, phone.column), (16., 368.));
    assert_eq!(phone.card_width(), 160.);
    assert_eq!((phone.search_inset(), phone.search_width()), (22., 356.));
    let wide_phone = PageLayout::new(600., 600.);
    assert_eq!(
        (
            wide_phone.collection_inset(true),
            wide_phone.collection_inset(false)
        ),
        (22.5, 25.5)
    );

    // 936px with 240px guide: 572px browse column at x=302.
    let medium = PageLayout::new(936., 936. - 240.);
    assert_eq!(medium.column, 572.);
    assert_eq!(240. + medium.inset, 302.);

    // 1150px with 240px guide: 698px browse column at x=346, and search results at most
    // 112px narrower than the page: 786px at x=302.
    let wide = PageLayout::new(1150., 1150. - 240.);
    assert_eq!(wide.column, 698.);
    assert_eq!(240. + wide.inset, 346.);
    assert_eq!(wide.search_width(), 786.);
    assert_eq!(240. + wide.search_inset(), 302.);

    // 1440px with 240px guide: 988px browse at x=346, 860px search at x=410,
    // stacked album/playlist header at x=308 and tracks at x=609.
    let large = PageLayout::new(1440., 1440. - 240.);
    assert_eq!(large.column, 988.);
    assert_eq!(240. + large.inset, 346.);
    assert_eq!(240. + large.search_inset(), 410.);
    let (header_left, rows_left) = large.stacked_columns();
    assert_eq!(240. + header_left, 308.);
    assert_eq!(240. + rows_left, 609.);
}

#[test]
fn header_search_field_starts_where_the_web_puts_it() {
    use super::header::search_left;

    // The field's left edge on music.youtube.com in Chrome, signed out, as measured on
    // 2026-12-25: (window width, guide collapsed, search results, x).
    let measured = [
        (1000., false, false, 296.),
        (1150., false, false, 340.),
        (1920., false, false, 340.),
        (2200., false, false, 475.),
        (1150., true, false, 172.),
        (1920., true, false, 251.),
        (936., false, true, 296.),
        (1150., false, true, 296.),
        (1180., false, true, 296.),
        (1250., false, true, 309.),
        (2200., false, true, 784.),
        (936., true, true, 258.),
        (1149., true, true, 364.5),
        (1150., true, true, 175.),
    ];
    for (width, compact, search, web) in measured {
        assert_eq!(
            search_left(width, compact, search),
            web,
            "{width}px, guide collapsed: {compact}, search: {search}"
        );
    }
}

#[test]
fn window_buttons_move_the_search_field_only_where_it_would_crowd_the_logo() {
    use super::header::{search_field_left, search_left};

    let buttons = 72.;
    let closest_to_logo = search_left(1150., true, false);
    for width in 936..=2400 {
        let width = width as f32;
        for (compact, search) in [(false, false), (false, true), (true, false), (true, true)] {
            if compact && !search && width < 1150. {
                continue;
            }
            let web = search_left(width, compact, search);
            let case = format!("{width}px, guide collapsed: {compact}, search: {search}");
            assert_eq!(search_field_left(width, compact, search, 0.), web, "{case}");
            let field = search_field_left(width, compact, search, buttons);
            if web >= buttons + closest_to_logo {
                assert_eq!(field, web, "{case}");
            } else {
                assert_eq!(field, buttons + closest_to_logo, "{case}");
            }
        }
    }
}

#[test]
fn page_refresh_keeps_the_pending_sidebar_and_rejects_older_pages() {
    let mut requests = CatalogRequests::new();
    requests.request(Query::Home, 0, 0, 0, None).unwrap();
    let old_page = requests.pending.try_recv().unwrap();
    requests
        .request(Query::SidebarPlaylists, 0, 0, 0, None)
        .unwrap();
    requests.request(Query::Explore, 1, 0, 0, None).unwrap();
    let sidebar = requests.pending.try_recv().unwrap();
    let page = requests.pending.try_recv().unwrap();
    assert!(matches!(sidebar.query, Query::SidebarPlaylists));
    assert!(matches!(page.query, Query::Explore));
    assert!(requests.pending.try_recv().is_err());
    assert!(!requests.finish(CatalogTarget::Page, old_page.id));
    assert!(requests.is_loading(CatalogTarget::Page));
    assert!(requests.finish(CatalogTarget::Page, page.id));
    assert!(requests.is_loading(CatalogTarget::Sidebar));
    assert!(requests.finish(CatalogTarget::Sidebar, sidebar.id));
    assert!(!requests.is_loading(CatalogTarget::Page));
    assert!(!requests.is_loading(CatalogTarget::Sidebar));
}

#[test]
fn pause_and_resume_keep_the_clock_frozen_until_buffering_finishes() {
    let playing = Playback::Loaded {
        paused: false,
        buffering: false,
    };
    let buffering = playing.with_buffering(true);
    assert!(!buffering.is_advancing());
    let paused = buffering.with_pause(true);
    assert!(paused.is_paused());
    assert!(!paused.is_advancing());
    let resumed = paused.with_pause(false);
    assert!(!resumed.is_paused());
    assert!(!resumed.is_advancing());
    assert!(resumed.with_buffering(false).is_advancing());
    assert!(!paused.with_buffering(false).is_advancing());
}

#[test]
fn the_playing_song_keeps_its_explicit_badge_when_its_details_arrive() {
    let song: Track = serde_json::from_value(serde_json::json!({
        "id": "abcdefghijk", "title": "Song", "artist": "Artist"
    }))
    .unwrap();
    let mut queued = song.clone();
    queued.details.explicit = true;
    let mut queue = Queue::default();
    queue.replace(vec![queued], 0);
    let saved = queue.clone();
    apply_track_details(&mut queue, &mut HashMap::new(), &song, true);
    assert!(queue.tracks[0].details.explicit);
    assert!(std::sync::Arc::ptr_eq(&saved.tracks, &queue.tracks));
}

#[test]
fn an_album_song_keeps_its_video_when_its_details_arrive() {
    let song: Track = serde_json::from_value(serde_json::json!({
        "id": "abcdefghijk", "title": "Song", "artist": "Artist"
    }))
    .unwrap();
    let mut video = song.clone();
    video.id = "bcdefghijkl".into();
    video.details.video = true;
    let mut queued = song.clone();
    queued.details.pair = Some(std::sync::Arc::new(crate::watch::MediaPair {
        song: song.clone(),
        video,
    }));
    let mut queue = Queue::default();
    queue.replace(vec![queued], 0);
    let mut reply = song;
    reply.details.explicit = true;
    apply_track_details(&mut queue, &mut HashMap::new(), &reply, true);
    assert!(queue.tracks[0].details.explicit);
    assert_eq!(queue.tracks[0].version(true).id, "bcdefghijkl");
}

#[test]
fn a_queued_search_result_keeps_the_length_its_details_give() {
    let mut reply: Track = serde_json::from_value(serde_json::json!({
        "id": "abcdefghijk", "title": "Song", "artist": "Artist"
    }))
    .unwrap();
    let mut queue = Queue::default();
    queue.replace(vec![reply.clone()], 0);
    reply.duration = Some(223);
    apply_track_details(&mut queue, &mut HashMap::new(), &reply, false);
    assert_eq!(queue.tracks[0].duration, Some(223));
}

#[test]
fn acknowledged_song_state_survives_old_reads_and_fresh_reads_can_remove_it() {
    let mut song: Track = serde_json::from_value(serde_json::json!({
        "id": "abcdefghijk", "title": "Song", "artist": "Artist"
    }))
    .unwrap();
    song.details.rating = Some(Rating::Indifferent);
    song.details.in_library = Some(false);
    song.details.add_library = Some("synthetic-add".into());
    song.details.remove_library = Some("synthetic-remove".into());
    let mut other = song.clone();
    other.id = "different01".into();
    let mut tracks = vec![song.clone(), song.clone(), other];
    tracks[0].details.set_video_id = Some("first".into());
    tracks[1].details.set_video_id = Some("second".into());
    let mut queue = Queue::default();
    queue.replace(tracks, 0);
    let mut ratings = HashMap::new();
    let like = Mutation::RateSong {
        track: song.clone(),
        rating: Rating::Like,
    };
    let saved = queue.clone();
    acknowledge_song_change(&mut queue, &mut ratings, &like);
    assert_eq!(saved.tracks[0].details.rating, Some(Rating::Indifferent));
    assert!(std::sync::Arc::ptr_eq(&queue.tracks[2], &saved.tracks[2]));
    let snapshot = queue.tracks.clone();
    acknowledge_song_change(&mut queue, &mut ratings, &like);
    assert!(std::sync::Arc::ptr_eq(&queue.tracks, &snapshot));
    acknowledge_song_change(
        &mut queue,
        &mut ratings,
        &Mutation::SongLibrary {
            track: song.clone(),
            save: true,
        },
    );
    apply_track_details(&mut queue, &mut ratings, &song, false);
    assert_eq!(ratings[&song.id], Rating::Like);
    assert!(
        queue
            .iter()
            .take(2)
            .all(|track| track.details.rating == Some(Rating::Like)
                && track.details.in_library == Some(true))
    );

    apply_track_details(&mut queue, &mut ratings, &song, true);
    assert_eq!(ratings[&song.id], Rating::Indifferent);
    assert!(std::sync::Arc::ptr_eq(&queue.tracks[2], &saved.tracks[2]));
    assert!(
        queue
            .iter()
            .take(2)
            .all(|track| track.details.in_library == Some(false))
    );
    assert_eq!(
        queue.tracks[0].details.set_video_id.as_deref(),
        Some("first")
    );
    assert_eq!(
        queue.tracks[1].details.set_video_id.as_deref(),
        Some("second")
    );

    song.details.rating = None;
    song.details.in_library = None;
    apply_track_details(&mut queue, &mut ratings, &song, true);
    assert!(!ratings.contains_key(&song.id));
    assert!(
        queue
            .iter()
            .take(2)
            .all(|track| track.details.rating.is_none() && track.details.in_library.is_none())
    );
}

#[test]
fn acknowledged_library_changes_update_visible_songs_without_copying_the_queue() {
    let mut song: Track = serde_json::from_value(serde_json::json!({
        "id":"abcdefghijk", "title":"Visible song", "artist":"Artist"
    }))
    .unwrap();
    song.details.in_library = Some(false);
    song.details.add_library = Some("synthetic-add".into());
    song.details.remove_library = Some("synthetic-remove".into());

    let mut page = super::sync::tests::page(1, false);
    let mut queue = Queue::default();
    queue.replace(page.tracks(), 0);
    page.shelves[0].items[0] = Item::from(song.clone());
    let mut back = page.clone();
    let snapshot = queue.tracks.clone();
    let mut ratings = HashMap::new();
    for save in [true, false] {
        let mutation = Mutation::SongLibrary {
            track: song.clone(),
            save,
        };
        acknowledge_song_change(&mut queue, &mut ratings, &mutation);
        assert!(std::sync::Arc::ptr_eq(&queue.tracks, &snapshot));
        for visible in [&mut page, &mut back] {
            super::sync::patch_page(visible, &super::Route::Home, &mutation);
            let Item::Track(track) = &visible.shelves[0].items[0] else {
                panic!("expected song")
            };
            assert_eq!(track.details.in_library, Some(save));
            assert_eq!(track.details.add_library.as_deref(), Some("synthetic-add"));
            assert_eq!(
                track.details.remove_library.as_deref(),
                Some("synthetic-remove")
            );
        }
    }
}

#[test]
fn playlist_move_targets_use_occurrences_and_respect_the_loaded_boundary() {
    let track = |occurrence: Option<&str>| {
        let mut track: Track = serde_json::from_value(serde_json::json!({
            "id": "abcdefghijk", "title": "Repeated song", "artist": "Artist"
        }))
        .unwrap();
        track.details.set_video_id = occurrence.map(str::to_owned);
        Item::from(track)
    };
    let more = || Item::from(BrowseLink::new("VLrelated", "Related"));
    let mut rows = [
        track(Some("first")),
        more(),
        track(Some("second")),
        more(),
        track(Some("third")),
        more(),
    ];
    assert_eq!(
        playlist_move_targets(&rows, 0, true),
        [None, Some(Some("third"))]
    );
    assert_eq!(
        playlist_move_targets(&rows, 2, true),
        [Some(Some("first")), None]
    );
    assert_eq!(
        playlist_move_targets(&rows, 2, false),
        [Some(Some("first")), Some(None)]
    );
    assert_eq!(
        playlist_move_targets(&rows, 4, false),
        [Some(Some("second")), None]
    );
    assert_eq!(playlist_move_targets(&rows, 5, false), [None, None]);

    rows[4] = track(None);
    assert_eq!(playlist_move_targets(&rows, 0, false), [None, None]);
}

#[test]
fn a_load_retries_once_and_pause_changes_do_not_reset_its_budget() {
    for paused in [false, true] {
        let mut playback = Playback::Loading {
            paused,
            retried: false,
            full_lookup: false,
        };
        assert!(playback.retry());
        assert_eq!(playback.is_paused(), paused);
        playback = playback.with_pause(!paused);
        assert_eq!(playback.is_paused(), !paused);
        assert!(!playback.retry());
    }
    for mut playback in [
        Playback::Stopped,
        Playback::Loaded {
            paused: false,
            buffering: false,
        },
        Playback::Loaded {
            paused: true,
            buffering: false,
        },
        Playback::Loaded {
            paused: false,
            buffering: true,
        },
    ] {
        assert!(!playback.retry());
    }
}

#[test]
fn play_starts_a_stopped_wait_and_loading_toggles_preserve_the_retry_budget() {
    let playing = Playback::Loaded {
        paused: false,
        buffering: false,
    };
    let paused = Playback::Loaded {
        paused: true,
        buffering: false,
    };
    assert_eq!(Playback::Stopped.toggled(), playing);
    assert_eq!(paused.toggled(), playing);
    assert_eq!(playing.toggled(), paused);
    let loading = Playback::Loading {
        paused: false,
        retried: true,
        full_lookup: false,
    };
    assert_eq!(
        loading.toggled(),
        Playback::Loading {
            paused: true,
            retried: true,
            full_lookup: false,
        }
    );
    assert_eq!(loading.toggled().toggled(), loading);
}

#[test]
fn a_failed_stream_keeps_its_song_on_the_full_lookup_after_quality_changes() {
    let mut loading = Playback::Loading {
        paused: false,
        retried: false,
        full_lookup: false,
    };
    assert!(loading.retry());
    assert!(!loading.retry());
    // A quality change resets only the retry budget, as the setters do.
    if let Playback::Loading { retried, .. } = &mut loading {
        *retried = false;
    }
    assert!(loading.retry());
    assert!(matches!(
        loading.with_pause(true),
        Playback::Loading {
            paused: true,
            full_lookup: true,
            ..
        }
    ));
}

#[test]
fn displayed_durations_round_partial_seconds_up_like_the_web() {
    for (seconds, expected) in [
        // Levitating's video measures 230.121 s; the web shows 3:51.
        (230.121, "3:51"),
        (337.8, "5:38"),
        (59.5, "1:00"),
        (3599.5, "1:00:00"),
        (266., "4:26"),
        (-1., "0:00"),
    ] {
        assert_eq!(super::clock(seconds), expected);
    }
}

#[test]
fn the_seek_preview_counts_whole_seconds_under_the_pointer() {
    // Hover times music.youtube.com showed across Levitating's 230.121 s video.
    for (at, expected) in [(0.0874, "0:20"), (0.5874, "2:15"), (0.9824, "3:46")] {
        assert_eq!(super::seek_label(at, 230.121), expected);
    }

    // Pixel 348 of 1200 is exactly 58 seconds into a 200-second song.
    assert_eq!(super::seek_label(348. / 1200., 200.), "0:58");
    assert_eq!(super::seek_label(347. / 1200., 200.), "0:57");
}

#[test]
fn the_restored_position_applies_once_and_only_to_its_song() {
    let track = |id: &str| Track {
        id: id.into(),
        title: id.into(),
        artist: String::new(),
        album: None,
        duration: Some(200),
        thumbnail: None,
        details: Default::default(),
    };
    let restored = || crate::library::LastPosition {
        track_id: "stopped".into(),
        seconds: 42.,
        duration: None,
    };
    let mut listening = super::playback::listening::ListeningState::default();
    listening.restored = Some(restored());
    assert_eq!(listening.take_restored(Some(&track("other"))), None);
    assert_eq!(listening.take_restored(Some(&track("stopped"))), None);
    listening.restored = Some(restored());
    assert_eq!(listening.take_restored(Some(&track("stopped"))), Some(42.));
    assert_eq!(listening.take_restored(Some(&track("stopped"))), None);
}

#[test]
fn the_window_reopens_on_its_display_sized_to_fit_or_centered_without_it() {
    use super::lifecycle::{SavedWindow, Screen, reopened_window};
    use gpui::{Bounds, DisplayId, WindowBounds, point, size};

    let laptop = Screen {
        id: DisplayId::new(1),
        uuid: "laptop".into(),
        bounds: Bounds::new(point(px(0.), px(0.)), size(px(1512.), px(982.))),
        visible_bounds: Bounds::new(point(px(0.), px(33.)), size(px(1512.), px(949.))),
    };
    let monitor = Screen {
        id: DisplayId::new(2),
        uuid: "monitor".into(),
        bounds: Bounds::new(point(px(0.), px(0.)), size(px(3840.), px(2160.))),
        visible_bounds: Bounds::new(point(px(0.), px(25.)), size(px(3840.), px(2135.))),
    };
    let saved = |display: &str, x: f32, width: f32, height: f32, maximized| SavedWindow {
        display: Some(display.into()),
        bounds: Bounds::new(point(px(x), px(90.)), size(px(width), px(height))),
        maximized,
    };
    let at = |x: f32, width: f32, height: f32| {
        Bounds::new(point(px(x), px(90.)), size(px(width), px(height)))
    };
    let screens = [laptop, monitor];

    assert_eq!(
        reopened_window(&saved("monitor", 2500., 1100., 720., false), &screens),
        Some((
            DisplayId::new(2),
            WindowBounds::Windowed(at(2500., 1100., 720.))
        ))
    );
    assert_eq!(
        reopened_window(&saved("laptop", 140., 1100., 720., true), &screens),
        Some((
            DisplayId::new(1),
            WindowBounds::Maximized(at(140., 1100., 720.))
        ))
    );
    assert_eq!(
        reopened_window(&saved("laptop", -100., 2400., 1300., false), &screens),
        Some((
            DisplayId::new(1),
            WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(33.)),
                size(px(1512.), px(949.))
            ))
        )),
        "All of a window larger than the display must show"
    );
    // A window opens at the size it is given, below its resize minimum too, so a saved
    // size below it comes back at the minimum: wider on macOS for the window buttons.
    let minimum = if cfg!(target_os = "macos") {
        432.
    } else {
        360.
    };
    assert_eq!(
        reopened_window(&saved("laptop", 140., 200., 100., false), &screens),
        Some((
            DisplayId::new(1),
            WindowBounds::Windowed(at(140., minimum, 480.))
        ))
    );
    assert_eq!(
        reopened_window(&saved("laptop", 140., 200., 700., false), &screens),
        Some((
            DisplayId::new(1),
            WindowBounds::Windowed(at(140., minimum, 700.))
        ))
    );
    // Windows can give the same monitor another name when it is plugged in again.
    let by_place = cfg!(windows).then(|| {
        (
            DisplayId::new(1),
            WindowBounds::Windowed(at(140., 1100., 720.)),
        )
    });
    assert_eq!(
        reopened_window(&saved("unplugged", 140., 1100., 720., false), &screens),
        by_place
    );
    assert_eq!(
        reopened_window(&saved("unplugged", 9000., 1100., 720., false), &screens),
        None
    );
    assert_eq!(
        reopened_window(&saved("laptop", 2500., 1100., 720., false), &screens),
        None
    );
    let unknown_display = SavedWindow {
        display: None,
        ..saved("laptop", 140., 1100., 720., false)
    };
    assert_eq!(reopened_window(&unknown_display, &screens), by_place);
}

#[test]
fn the_saved_window_survives_a_restart_and_a_missing_or_damaged_record_is_ignored() {
    use super::lifecycle::{SavedWindow, WINDOW_FILE, read_saved_window, write_saved};
    use gpui::{Bounds, point, size};

    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().join("new");
    assert_eq!(read_saved_window(&directory, WINDOW_FILE), None);

    let saved = SavedWindow {
        display: Some("monitor".into()),
        bounds: Bounds::new(point(px(140.), px(90.)), size(px(1100.), px(720.))),
        maximized: true,
    };
    write_saved(&directory, WINDOW_FILE, &saved).unwrap();
    assert_eq!(read_saved_window(&directory, WINDOW_FILE), Some(saved));

    std::fs::write(directory.join(WINDOW_FILE), "{").unwrap();
    assert_eq!(read_saved_window(&directory, WINDOW_FILE), None);
}

#[test]
fn append_recommendations_deduplicates_incoming_against_queue_and_existing() {
    let make = |id: &str| Track {
        id: id.into(),
        title: id.into(),
        artist: String::new(),
        album: None,
        duration: None,
        thumbnail: None,
        details: Default::default(),
    };
    let mut queue = Queue::default();
    queue.replace(vec![make("q1"), make("q2")], 0);
    let mut recs = std::collections::VecDeque::from([make("r1")]);
    super::playback::queue::append_recommendations(
        &queue,
        &mut recs,
        vec![
            make("q1"),
            make("new1"),
            make("r1"),
            make("new1"),
            make("new2"),
            make("q2"),
        ],
    );
    let ids: Vec<_> = recs.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["r1", "new1", "new2"]);
}
